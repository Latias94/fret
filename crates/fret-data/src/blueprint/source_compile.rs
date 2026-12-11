use smol_str::SmolStr;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use fret_compiler::{CompileOptions, CompilerDiagnostic, MemoryPackageFs, PackageFs, Severity};
use fret_syntax::ast::{self, AstNode};
use fret_syntax::{BuiltinDirective, ParseLimits, TextRange, decode_string_literal};

use super::{BlueprintEntry, BlueprintManifest, BlueprintNode, Diagnostic, Parsed, PropExpr};
use super::{SourceSnapshot, SourceSpan, UiBlueprint, invalid, source_span};
use crate::{UiValue, wire::write_json_string};

#[derive(Clone, PartialEq)]
pub(crate) struct SourceCompilation {
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) warnings: Vec<Diagnostic>,
    pub(crate) standalone_file: Option<u32>,
    pub(crate) declarations: Arc<[BlueprintNode]>,
    pub(crate) host_types: fret_compiler::HostTypes,
    pub(crate) node_sources: NodeSources,
    pub(crate) row_templates: BTreeMap<(u32, SmolStr), SmolStr>,
    pub(crate) internal_row_entries: BTreeSet<SmolStr>,
    pub(crate) icons: Arc<[([u8; 16], fret_render::Icon)]>,
}

impl std::fmt::Debug for SourceCompilation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceCompilation")
            .field("byte_len", &self.bytes.len())
            .field("warnings", &self.warnings)
            .finish()
    }
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct NodeSources(BTreeMap<u16, SourceLocations>);

#[derive(Clone, PartialEq)]
struct SourceLocations {
    file_id: u32,
    checkpoints: Vec<SourceCheckpoint>,
    deltas: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
struct SourceCheckpoint {
    record: u32,
    start: u32,
    offset: usize,
}

impl NodeSources {
    fn new<'a>(
        sources: &[fret_compiler::NodeSource],
        snapshot: impl Fn(&str) -> Option<(u32, &'a Arc<SourceSnapshot>)>,
    ) -> Self {
        // Within one owner, ROM records and source starts share preorder. Delta
        // encoding keeps the optional debug map small, with bounded lookup work.
        Self(
            sources
                .chunk_by(|a, b| a.owner == b.owner)
                .filter_map(|nodes| {
                    let first = nodes.first()?;
                    let (file_id, _) = snapshot(&first.path)?;
                    let mut checkpoints = Vec::with_capacity(nodes.len().div_ceil(64));
                    let mut deltas = Vec::new();
                    for chunk in nodes.chunks(64) {
                        let first = chunk.first()?;
                        let (mut record, (mut start, _)) = (first.record, first.span);
                        checkpoints.push(SourceCheckpoint {
                            record,
                            start,
                            offset: deltas.len(),
                        });
                        for node in chunk {
                            let (lo, hi) = node.span;
                            write_delta(&mut deltas, node.record.checked_sub(record)?);
                            write_delta(&mut deltas, lo.checked_sub(start)?);
                            write_delta(&mut deltas, hi.checked_sub(lo)?);
                            (record, start) = (node.record, lo);
                        }
                    }
                    deltas.shrink_to_fit();
                    Some((
                        first.owner,
                        SourceLocations {
                            file_id,
                            checkpoints,
                            deltas,
                        },
                    ))
                })
                .collect(),
        )
    }

    pub(crate) fn get(&self, (owner, target): (u16, u32)) -> Option<SourceSpan> {
        let locations = self.0.get(&owner)?;
        let checkpoints = &locations.checkpoints;
        let next = checkpoints.partition_point(|checkpoint| checkpoint.record <= target);
        let SourceCheckpoint {
            mut record,
            mut start,
            offset,
        } = *checkpoints.get(next.checked_sub(1)?)?;
        let end = checkpoints
            .get(next)
            .map_or(locations.deltas.len(), |row| row.offset);
        let mut deltas = locations.deltas.get(offset..end)?.iter().copied();
        for _ in 0..64 {
            record = record.checked_add(read_delta(&mut deltas)?)?;
            start = start.checked_add(read_delta(&mut deltas)?)?;
            let len = read_delta(&mut deltas)?;
            if record >= target {
                return (record == target)
                    .then(|| source_span(locations.file_id, start as usize, len as usize));
            }
        }
        None
    }
}

fn write_delta(bytes: &mut Vec<u8>, mut value: u32) {
    while value >= 128 {
        bytes.push((value as u8) | 128);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn read_delta(bytes: &mut impl Iterator<Item = u8>) -> Option<u32> {
    let mut value = 0;
    for shift in (0..32).step_by(7) {
        let byte = bytes.next()?;
        value |= u32::from(byte & 127) << shift;
        if byte < 128 {
            return Some(value);
        }
    }
    None
}

/// Compiles a self-contained `@fret(1)` document using `fret-compiler`.
pub fn parse_blueprint(source: &str) -> Parsed<UiBlueprint> {
    parse_blueprint_document(source, 0)
}

/// Compiles an `@fret(1)` document and assigns its diagnostics to `file_id`.
pub fn parse_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    parse_blueprint_document(source, file_id)
}

/// Compiles an `@fret(1)` document and retains the authored component names and byte spans.
pub fn parse_blueprint_document(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    const ENTRY: &str = "src/blueprint.fret";
    let snapshot = Arc::new(SourceSnapshot::anonymous(source));
    let declarations = source_metadata(&snapshot, file_id, ParseLimits::default())?;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(fret_compiler::MANIFEST_FILENAME, document_manifest(ENTRY));
    fs.insert_text(ENTRY, source);
    let mut compilation =
        compile_document(&fs, |path| (path == ENTRY).then_some((file_id, &snapshot)))?;
    compilation.standalone_file = Some(file_id);
    compilation.declarations = declarations.as_slice().into();
    Ok(UiBlueprint {
        declarations,
        source_snapshots: vec![snapshot],
        compilation: Some(Arc::new(compilation)),
        ..UiBlueprint::default()
    })
}

pub(crate) fn document_manifest(entry: &str) -> String {
    let mut text = String::from(
        "[package]\nname = \"blueprint\"\nversion = \"0.0.0\"\nrole = \"app\"\nentry = ",
    );
    write_json_string(entry, &mut text);
    text.push('\n');
    text
}

pub(crate) fn compile_document<'a>(
    fs: &dyn PackageFs,
    snapshot: impl Fn(&str) -> Option<(u32, &'a Arc<SourceSnapshot>)>,
) -> Parsed<SourceCompilation> {
    let output = fret_compiler::compile_package(fs, "", None, &CompileOptions::default());
    finish_compilation(output, snapshot)
}

pub(crate) fn finish_compilation<'a>(
    output: fret_compiler::CompileOutput,
    snapshot: impl Fn(&str) -> Option<(u32, &'a Arc<SourceSnapshot>)>,
) -> Parsed<SourceCompilation> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut primary = None;
    for CompilerDiagnostic {
        code,
        severity,
        path,
        span,
        message,
    } in output.diagnostics
    {
        let range = span.unwrap_or_default();
        let message = format!("{code}: {message}");
        let source = snapshot(&path);
        let location = source_span(
            source.map_or(0, |(id, _)| id),
            range.0 as usize,
            range.1.saturating_sub(range.0) as usize,
        );
        if severity == Severity::Error && primary.is_none() {
            primary = Some(invalid(location, message.clone()));
        }
        if let Some((_, source)) = source {
            let diagnostic = Diagnostic::new(Arc::clone(source), location, message, None);
            if severity == Severity::Error {
                errors.push(diagnostic);
            } else {
                warnings.push(diagnostic);
            }
        }
    }
    if let Some(mut error) = primary {
        error.diagnostics = errors;
        return Err(error);
    }
    let bytes = output.fretb.ok_or_else(|| {
        invalid(
            SourceSpan::default(),
            "compiler did not emit an ABI v1 App bundle",
        )
    })?;
    let row_templates = output
        .row_templates
        .into_iter()
        .filter_map(|entry| {
            let (file_id, _) = snapshot(&entry.path)?;
            Some((
                (file_id, SmolStr::new(entry.reference)),
                SmolStr::new(entry.rom_entry),
            ))
        })
        .collect();
    let internal_row_entries = output
        .internal_row_entries
        .into_iter()
        .map(SmolStr::new)
        .collect();
    let icons: Arc<[([u8; 16], fret_render::Icon)]> = output
        .icon_assets
        .into_iter()
        .filter_map(|(digest, bytes)| Some((digest, fret_render::Icon::from_svg_bytes(&bytes)?)))
        .collect();
    Ok(SourceCompilation {
        bytes: bytes.into(),
        warnings,
        standalone_file: None,
        declarations: Arc::default(),
        host_types: output.host_types,
        node_sources: NodeSources::new(&output.node_sources, snapshot),
        row_templates,
        internal_row_entries,
        icons,
    })
}

pub(crate) fn source_metadata(
    snapshot: &Arc<SourceSnapshot>,
    file_id: u32,
    limits: ParseLimits,
) -> Parsed<Vec<BlueprintNode>> {
    let source = std::str::from_utf8(snapshot.bytes()).map_err(|error| {
        invalid(
            source_span(file_id, error.valid_up_to(), 1),
            "E101: source contains invalid UTF-8",
        )
        .with_source(Arc::clone(snapshot))
    })?;
    let parse = fret_syntax::parse_with_limits(source, limits);
    if let Some(first) = parse.diagnostics().first() {
        let mut error = invalid(span(file_id, first.range), first.message.clone());
        error.diagnostics = parse
            .diagnostics()
            .iter()
            .map(|diagnostic| {
                Diagnostic::new(
                    Arc::clone(snapshot),
                    span(file_id, diagnostic.range),
                    diagnostic.message.clone(),
                    None,
                )
            })
            .collect();
        return Err(error);
    }
    let root = parse.root();
    let Some(module) = ast::Module::cast(root) else {
        return Err(invalid(
            SourceSpan::default(),
            "expected an @fret(1) module",
        ));
    };
    let mut declarations = Vec::new();
    for item in module.items() {
        let node = item.syntax();
        let visibility = ast::child::<ast::PackageVisibility>(node);
        let start = |tag, text, range| BlueprintNode {
            tag,
            entries: Arc::from([BlueprintEntry {
                name: None,
                value: PropExpr::Literal(UiValue::from(text)),
                annotation: None,
                span: span(file_id, range),
            }]),
            children: Vec::new(),
            span: span(file_id, node.range()),
            exported: visibility.is_some(),
            has_block: false,
        };
        let name = || ast::child::<ast::Name>(node)?.segments().next();
        use fret_syntax::SyntaxKind as K;
        let mut declaration = match node.kind() {
            K::Component => {
                let Some(component) = ast::Component::cast(node.clone()) else {
                    continue;
                };
                let Some(name) = component.name().and_then(|name| name.segments().next()) else {
                    continue;
                };
                start("component".into(), name.text().to_owned(), name.range())
            }
            K::Tokens => {
                let Some(name) = name() else { continue };
                start("tokens".into(), name.text().to_owned(), name.range())
            }
            K::Extern => {
                let Some(extern_) = ast::Extern::cast(node.clone()) else {
                    continue;
                };
                let Some(name) = name() else { continue };
                let host = extern_
                    .host_name()
                    .and_then(|host| decode_string_literal(host.text()));
                let mut declaration = start(
                    "extern".into(),
                    host.unwrap_or_else(|| name.text().to_owned()),
                    name.range(),
                );
                if extern_.is_readonly() {
                    flag(&mut declaration, "read-only", file_id, node.range());
                }
                declaration
            }
            K::Action => {
                let Some(action) = ast::Action::cast(node.clone()) else {
                    continue;
                };
                let Some(name) = name() else { continue };
                let host = action
                    .host_name()
                    .and_then(|host| decode_string_literal(host.text()));
                start(
                    "action".into(),
                    host.unwrap_or_else(|| name.text().to_owned()),
                    name.range(),
                )
            }
            _ => continue,
        };
        if let Some(visibility) = visibility
            .as_ref()
            .filter(|visibility| visibility.is_package())
        {
            flag(
                &mut declaration,
                "@export-package",
                file_id,
                visibility.syntax().range(),
            );
        }
        declarations.push(declaration);
    }
    Ok(declarations)
}

fn flag(declaration: &mut BlueprintNode, name: &str, file_id: u32, range: TextRange) {
    let mut entries = declaration.entries.to_vec();
    entries.push(BlueprintEntry {
        name: Some(name.into()),
        value: PropExpr::Literal(UiValue::Bool(true)),
        annotation: None,
        span: span(file_id, range),
    });
    declaration.entries = entries.into();
}

pub(crate) fn document_capabilities(source: &UiBlueprint) -> BlueprintManifest {
    let mut manifest = BlueprintManifest::default();
    for declaration in &source.declarations {
        let Ok(name) = declaration.name() else {
            continue;
        };
        let entry = super::ManifestEntry {
            name: name.into(),
            span: declaration.span,
            channel: None,
            instance_local: false,
            local_declaration: None,
        };
        match declaration.tag.as_str() {
            "component" => manifest.templates.push(entry),
            "action" => manifest.actions.push(entry),
            "extern" => {
                if !declaration.flag("read-only") {
                    manifest.write_paths.push(entry.clone());
                }
                manifest.read_paths.push(entry);
            }
            _ => {}
        }
    }
    manifest
}

/// Invalid identity metadata in a module's `@story` directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoryIdError {
    /// The module supplied more than one story directive.
    #[error("multiple module `@story` directives")]
    Duplicate,
    /// The directive requires one non-empty string literal.
    #[error("`@story` requires one non-empty string literal")]
    Invalid,
}

/// Extracts the module-level `@story` ID and the byte span of its string literal.
pub fn parse_story_id(source: &str) -> Result<Option<(String, SourceSpan)>, StoryIdError> {
    let parsed = fret_syntax::parse(source);
    let root = parsed.root();
    let mut stories = ast::children::<ast::Directive>(&root)
        .filter_map(|directive| directive.attachment())
        .filter(|attachment| attachment.builtin() == Some(BuiltinDirective::Story));
    let Some(directive) = stories.next() else {
        return Ok(None);
    };
    if stories.next().is_some() {
        return Err(StoryIdError::Duplicate);
    }
    let payload = directive.payload().ok_or(StoryIdError::Invalid)?;
    let mut args = payload.arguments();
    let argument = args.next().ok_or(StoryIdError::Invalid)?;
    if args.next().is_some() || argument.key().is_some() {
        return Err(StoryIdError::Invalid);
    }
    let expression = argument.value().ok_or(StoryIdError::Invalid)?;
    let string = ast::LiteralExpr::cast(expression.syntax().clone())
        .and_then(|literal| literal.value())
        .ok_or(StoryIdError::Invalid)?;
    let id = decode_string_literal(string.text())
        .filter(|id| !id.trim().is_empty())
        .ok_or(StoryIdError::Invalid)?;
    Ok(Some((id, span(0, string.range()))))
}

fn span(file_id: u32, range: TextRange) -> SourceSpan {
    source_span(
        file_id,
        range.start as usize,
        range.end.saturating_sub(range.start) as usize,
    )
}

#[cfg(test)]
mod tests {
    use fret_core::UiTree;

    use super::*;
    use crate::{
        DataStore,
        patch::{MountOptions, mount_blueprint},
    };

    const APP: &str = r#"@fret(1)
extern readonly title: String = "app.title"
export component Main() { text &label(title) }
"#;

    #[test]
    fn source_mount_projects_host_updates_and_preserves_reload_survivors() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let title = store.path("app.title");
        assert!(store.set(title, "Initial".into()));
        let source = parse_blueprint_with_file_id(APP, 7).unwrap();
        assert!(source.source_snapshot(7).is_some());
        let module = source.compile(&[]).unwrap();
        assert_eq!(
            module.manifest("Main").unwrap().read_paths[0].name,
            "app.title"
        );
        let mut mounted = module
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let root = mounted.root();
        let label = mounted.named_node("label").unwrap();
        assert!(mounted.take_delta(&mut store).spawned.contains(&label));
        assert_eq!(
            tree.text_content(label).map(|text| text.as_str()),
            Some("Initial")
        );
        assert!(store.set(title, "Updated".into()));
        store.flush_mounts(&mut tree, [&mut mounted]).unwrap();
        assert!(mounted.bundle_projection_error().is_none());
        assert_eq!(
            tree.text_content(label).map(|text| text.as_str()),
            Some("Updated")
        );
        #[cfg(feature = "hot-reload")]
        {
            use crate::patch::patch_blueprint;
            patch_blueprint(
                &mut tree,
                &mut store,
                &mut mounted,
                parse_blueprint(APP).unwrap(),
            )
            .unwrap();
            let replacement =
                parse_blueprint(&APP.replace("text &label(title)", "text &label(\"Other\")"))
                    .unwrap();
            patch_blueprint(&mut tree, &mut store, &mut mounted, replacement).unwrap();
            assert_eq!(mounted.root(), root);
            assert_eq!(mounted.named_node("label"), Some(label));
            assert_eq!(
                tree.text_content(label).map(|text| text.as_str()),
                Some("Other")
            );
        }
        mounted.unmount(&mut tree, &mut store);
        assert!(tree.kind(root).is_none());
    }

    #[test]
    fn source_mount_rejects_edits_to_compiled_metadata() {
        let mut source = parse_blueprint(APP).unwrap();
        source.declarations.clear();
        assert!(
            mount_blueprint(
                &mut UiTree::new(),
                &mut DataStore::new(),
                source,
                "Main",
                None
            )
            .is_err()
        );
        assert!(parse_blueprint("@fret(1)\ntemplate Main { text { value: \"old\" } }").is_err());
    }
}
