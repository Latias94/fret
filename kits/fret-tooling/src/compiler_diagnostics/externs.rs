use fret_syntax::{
    SyntaxKind as K, SyntaxNode, TextRange,
    ast::{AstNode, Expr},
    is_value_name,
};

use crate::{
    DocumentIndex,
    diagnostics::unique_typo,
    machine_fix::{bindings, lint_edits::set_edits},
    semantic::{
        SymbolKind, SymbolSite, bytes,
        index::{child, enclosing_node, name, trimmed},
    },
};

use super::*;

pub(super) fn undeclared(
    module: &CompiledModule,
    uri: &str,
    tags: &[CustomTagSpec],
    standalone_packages: bool,
) -> Vec<Diagnostic> {
    let blueprint = module.documents();
    let declared: BTreeSet<_> = blueprint
        .declarations("extern")
        .filter_map(|declaration| declaration.arg(0)?.as_str())
        .collect();
    let module_values: BTreeSet<_> = blueprint
        .declarations("state")
        .chain(blueprint.declarations("computed"))
        .filter(|declaration| declaration.span.file_id == 0 || declaration.exported)
        .filter_map(|declaration| {
            let name = declaration.arg(0)?.as_str()?;
            Some(blueprint.canonical_name(declaration.span.file_id, name))
        })
        .collect();
    let Ok(manifest) = module.manifest_all() else {
        return Vec::new();
    };
    let mut documents = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut diagnostics = Vec::new();
    for (entry, write) in manifest
        .write_paths
        .iter()
        .map(|entry| (entry, true))
        .chain(manifest.read_paths.iter().map(|entry| (entry, false)))
    {
        let path = entry.name.as_str();
        let head = path.split('.').next().unwrap_or_default();
        if entry.instance_local
            || !path.split('.').all(is_value_name)
            || declared.contains(path)
            || declared.contains(head)
            || module_values.contains(path)
            || module_values.contains(head)
        {
            continue;
        }
        let Some(snapshot) = blueprint.source_snapshot(entry.span.file_id) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(snapshot.bytes()) else {
            continue;
        };
        let index = documents
            .entry(entry.span.file_id)
            .or_insert_with(|| DocumentIndex::new(source_uri(Some(snapshot), uri), text));
        let Some(site) = path_site(index, entry.span.into(), path) else {
            continue;
        };
        let range = trimmed(&site).1;
        if !seen.insert((index.uri().to_owned(), bytes(range), path)) {
            continue;
        }
        let span = SourceSpan {
            file_id: entry.span.file_id,
            start: range.start as usize,
            len: range.len() as usize,
        };
        if !write && let Some(property) = unquoted_enum(&site, tags) {
            let replacement = format!("\"{path}\"");
            let mut issue = Diagnostic::warning_at(
                Some(snapshot),
                span,
                uri,
                "authoring.unquoted-enum",
                format!("`{property}` takes a quoted keyword"),
                format!("Use `{replacement}`"),
            );
            issue.severity = Severity::Error;
            set_edits(&mut issue, vec![text_edit(range, replacement)]);
            diagnostics.push(issue);
            continue;
        }
        let typo = if write {
            None
        } else {
            text_extern_typo(blueprint, span.file_id, index, &site)
        };
        if standalone_packages
            && !write
            && typo.is_none()
            && snapshot.uri().and_then(AssetUri::package_id).is_some()
        {
            continue;
        }
        let declaration = if write {
            "extern name: Type"
        } else {
            "extern readonly name: Type"
        };
        let declaration = if path.contains('.') {
            format!("{declaration} = \"{path}\"")
        } else {
            declaration.replace("name", path)
        };
        let help = if write {
            format!(
                "Verify the host grants writes, then use `{declaration}` or bind to writable `state`."
            )
        } else {
            format!("Use `{declaration}` with the host value's type, or quote literal text.")
        };
        let mut issue = Diagnostic::warning_at(
            Some(snapshot),
            span,
            uri,
            "W121_UNDECLARED_EXTERN",
            format!("Host path `{path}` has no `extern` declaration"),
            help,
        );
        issue.help_only = true;
        if let Some((range, replacement)) = typo {
            issue.fix = Some(format!("Use the declared extern `{replacement}`"));
            set_edits(&mut issue, vec![text_edit(range, replacement)]);
        }
        diagnostics.push(issue);
    }
    diagnostics
}

fn path_site(index: &DocumentIndex, span: ByteSpan, path: &str) -> Option<SyntaxNode> {
    let root = index.parse().root();
    let site = enclosing_node(&root, span, |node| {
        bytes(trimmed(node).1) == span
            && (node.kind() == K::Writable || Expr::cast(node.clone()).is_some())
    })?;
    let matches = |node: &SyntaxNode| {
        matches!(node.kind(), K::NameExpr | K::PostfixField | K::Writable)
            && trimmed(node).0 == path
    };
    if matches(&site) {
        return Some(site);
    }
    let mut nested = site.descendants().filter(matches);
    let match_site = nested.next()?;
    nested.next().is_none().then_some(match_site)
}

fn text_edit(range: TextRange, replacement: String) -> TextEdit {
    TextEdit {
        start: range.start as usize,
        end: range.end as usize,
        replacement,
    }
}

fn unquoted_enum(site: &SyntaxNode, tags: &[CustomTagSpec]) -> Option<String> {
    let value = bindings::bare_value(site)?;
    let binding = site.parent().filter(|node| node.kind() == K::Binding)?;
    let property = binding.parent()?;
    let parent = property.parent()?;
    let node = match property.kind() {
        K::Property => parent,
        K::Actual => parent.parent()?,
        _ => return None,
    };
    let (key, _) = bindings::binding_key(property)?;
    let tag = name(node)?;
    if node.kind() != K::Node || !tags.iter().chain(BUILTIN_TAGS).any(|spec| spec.tag == tag) {
        return None;
    }
    let PropType::Enum(values) = property_kind(&tag, &key, tags)? else {
        return None;
    };
    values.contains(&value.text()).then_some(key)
}

fn text_extern_typo(
    blueprint: &UiBlueprint,
    file_id: u32,
    index: &DocumentIndex,
    site: &SyntaxNode,
) -> Option<(TextRange, String)> {
    let parent = site.parent()?;
    let node = match parent.kind() {
        K::Actual => parent.parent()?.parent()?,
        K::Binding => {
            let property = parent.parent().filter(|node| node.kind() == K::Property)?;
            let (key, _) = bindings::binding_key(property)?;
            if !matches!(key.as_str(), "label" | "value") {
                return None;
            }
            property.parent()?
        }
        _ => return None,
    };
    if node.kind() != K::Node || name(node)?.as_str() != "text" {
        return None;
    }
    let value = bindings::bare_value(site)?;
    let offset = value.range().start as usize;
    let visible = |symbol: &&crate::semantic::Symbol| {
        (symbol.kind.is_value() || symbol.kind == SymbolKind::Action)
            && symbol.scope.start <= offset
            && offset < symbol.scope.end
    };
    let linked = blueprint.visible_bindings(file_id);
    let mut linked_values = linked
        .iter()
        .filter(|binding| binding.kind == fret_data::SymbolKind::Value);
    let replacement = unique_typo(
        value.text(),
        index
            .symbols()
            .iter()
            .filter(visible)
            .map(|symbol| symbol.name.as_str())
            .chain(linked_values.clone().map(|binding| binding.spelling)),
    )?;
    if bindings::has_pattern_shadow(site, replacement)
        || linked_values.any(|binding| binding.spelling == replacement)
    {
        return None;
    }
    let mut candidates = index
        .symbols()
        .iter()
        .enumerate()
        .filter(|(_, symbol)| symbol.name == replacement && visible(symbol));
    let (id, symbol) = candidates.next()?;
    if symbol.kind != SymbolKind::Extern || candidates.next().is_some() {
        return None;
    }
    let declaration = SymbolSite { index, id }.syntax()?;
    let ty = child(&declaration, K::TypeExpr)?;
    (ty.text().trim() == "String").then(|| (value.range(), replacement.to_owned()))
}
