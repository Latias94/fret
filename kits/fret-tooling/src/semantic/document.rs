use fret_data::{
    BlueprintEntry, BlueprintNode, PathId, PropExpr, UiBlueprint,
    asset::{AssetUri, PackageRoots},
    expr::{CompiledExpr, PathAccess},
    schema::selector_variants,
};

use crate::{ByteSpan, Source};

use super::syntax::{self, Spelling, entry_tokens, tag_token};
use super::{Kind, tail};

#[derive(Debug)]
pub(super) struct Document {
    pub(super) source: Source,
    pub(super) blueprint: UiBlueprint,
    pub(super) complete: bool,
    pub(super) imports: Vec<Import>,
    pub(super) sites: Vec<Site>,
    pub(super) themes: Vec<(ByteSpan, String)>,
}

#[derive(Debug)]
pub(super) struct Import {
    pub(super) target: AssetUri,
    pub(super) path: ByteSpan,
    pub(super) alias: Option<(String, ByteSpan)>,
    pub(super) theme: Option<String>,
}

#[derive(Debug)]
pub(super) struct Site {
    pub(super) name: String,
    pub(super) kind: Kind,
    pub(super) span: ByteSpan,
    pub(super) prefixes: Vec<(usize, ByteSpan)>,
    pub(super) role: Role,
}

#[derive(Debug)]
pub(super) enum Role {
    Declaration {
        node: ByteSpan,
        scope: Option<ByteSpan>,
        theme: Option<String>,
        exported: bool,
    },
    Reference,
    Member(String),
    Import(AssetUri),
}

impl Site {
    pub(super) fn declared(&self) -> bool {
        matches!(self.role, Role::Declaration { .. })
    }

    pub(super) fn scope(&self) -> Option<ByteSpan> {
        match self.role {
            Role::Declaration { scope, .. } => scope,
            _ => None,
        }
    }

    pub(super) fn theme(&self) -> Option<&str> {
        match &self.role {
            Role::Declaration { theme, .. } => theme.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Context<'a> {
    parent: &'a str,
    parent_scope: Option<ByteSpan>,
    template: Option<ByteSpan>,
    theme: Option<&'a str>,
    used_template: Option<&'a str>,
}

impl Document {
    pub(super) fn new(source: Source, uri: &AssetUri, roots: &PackageRoots) -> Self {
        let (blueprint, complete) = syntax::parse(source.text());
        let mut scan = Scan {
            text: source.text(),
            uri,
            roots,
            sites: Vec::new(),
            imports: Vec::new(),
            themes: Vec::new(),
        };
        scan.nodes(&blueprint.declarations, Context::default());
        scan.sites.sort_by_key(|site| (site.span, site.kind));
        scan.sites
            .dedup_by(|a, b| (a.span, a.kind) == (b.span, b.kind));
        let Scan {
            imports,
            sites,
            themes,
            ..
        } = scan;
        Self {
            source,
            blueprint,
            complete,
            imports,
            sites,
            themes,
        }
    }

    pub(super) fn node(&self, span: ByteSpan) -> Option<&BlueprintNode> {
        fn find(nodes: &[BlueprintNode], span: ByteSpan) -> Option<&BlueprintNode> {
            let node = nodes.iter().find(|node| {
                let range = ByteSpan::from(node.span);
                range.start <= span.start && span.end <= range.end
            })?;
            if ByteSpan::from(node.span) == span {
                Some(node)
            } else {
                find(&node.children, span)
            }
        }
        find(&self.blueprint.declarations, span)
    }

    pub(super) fn top_level_tokens(&self) -> impl Iterator<Item = &Site> {
        self.sites.iter().filter(|site| {
            site.kind == Kind::Token
                && matches!(
                    site.role,
                    Role::Declaration {
                        scope: None,
                        theme: None,
                        ..
                    }
                )
        })
    }
}

struct Scan<'a> {
    text: &'a str,
    uri: &'a AssetUri,
    roots: &'a PackageRoots,
    sites: Vec<Site>,
    imports: Vec<Import>,
    themes: Vec<(ByteSpan, String)>,
}

impl Scan<'_> {
    fn nodes(&mut self, nodes: &[BlueprintNode], context: Context<'_>) {
        for node in nodes {
            let tag = node.tag.as_str();
            let arg = node.arg(0).and_then(BlueprintEntry::as_str);
            let span = ByteSpan::from(node.span);
            let scope = match tag {
                "template" | "import" | "style" => None,
                "slot" | "param" | "state" | "computed" => context.template,
                "for" => Some(ByteSpan {
                    start: node
                        .entries
                        .last()
                        .map_or(span.start, |entry| ByteSpan::from(entry.span).end),
                    end: span.end,
                }),
                "consume" => Some(span),
                _ => (context.parent == "tokens")
                    .then_some(context.parent_scope)
                    .flatten(),
            };
            let declaration = || Role::Declaration {
                node: span,
                scope,
                theme: context.theme.map(str::to_owned),
                exported: node.exported,
            };
            if context.parent == "tokens"
                || context.parent == "theme"
                    && !matches!(tag, "import" | "style" | "layer" | "tokens")
            {
                if let Some(spelling) =
                    tag_token(self.text, node).and_then(|token| Spelling::new(token, tag))
                {
                    self.name(Kind::Token, tag, &spelling, 0, declaration());
                }
            } else {
                match tag {
                    "import" if context.parent.is_empty() || context.parent == "theme" => {
                        self.import(node, context.theme, declaration())
                    }
                    "template" => self.argument(node, Kind::Template, declaration()),
                    "use" => self.argument(node, Kind::Template, Role::Reference),
                    "param" => self.argument(node, Kind::Parameter, declaration()),
                    "slot" if let Some(target) = context.used_template => {
                        self.argument(node, Kind::Slot, Role::Member(target.to_owned()))
                    }
                    "slot" => self.argument(node, Kind::Slot, declaration()),
                    "state" | "computed" | "extern" => {
                        self.argument(node, Kind::Path, declaration())
                    }
                    "set" => self.argument(node, Kind::Path, Role::Reference),
                    "style" => self.selector(node, declaration),
                    "for" => {
                        if let Some(entry) = node.prop("item") {
                            self.literal(entry, Kind::Path, declaration());
                        }
                    }
                    "consume" => {
                        if let Some(entry) = node.prop("as").or_else(|| node.arg(0)) {
                            self.literal(
                                entry,
                                Kind::Path,
                                Role::Declaration {
                                    node: span,
                                    scope: context.parent_scope,
                                    theme: None,
                                    exported: false,
                                },
                            );
                        }
                    }
                    "class" if context.template.is_some() => {
                        if let Some(entry) = node.arg(0) {
                            self.classes(entry);
                        }
                    }
                    "tokens" | "theme" | "layer" => {}
                    _ if context.template.is_some() => {
                        if let Some(class) = tag.strip_prefix("class:")
                            && let Some(spelling) = tag_token(self.text, node)
                                .and_then(|token| Spelling::new(token, tag))
                        {
                            self.name(
                                Kind::Class,
                                class,
                                &spelling,
                                "class:".len(),
                                Role::Reference,
                            );
                        }
                    }
                    _ => {}
                }
            }
            let theme = if tag == "theme" {
                arg
            } else {
                node.prop("theme").and_then(BlueprintEntry::as_str)
            };
            if let Some(theme) = theme {
                self.themes.push((span, theme.to_owned()));
            }
            for entry in node.entries.iter() {
                if let Some(property) = entry.name.as_deref() {
                    if tag == "use"
                        && let Some(target) = arg
                    {
                        let name = property.strip_prefix("bind:").unwrap_or(property);
                        if let Some(spelling) = entry_tokens(self.text, entry)
                            .next()
                            .and_then(|token| Spelling::new(token, property))
                        {
                            self.name(
                                Kind::Parameter,
                                name,
                                &spelling,
                                property.len() - name.len(),
                                Role::Member(target.to_owned()),
                            );
                        }
                    }
                    if property == "class" {
                        self.classes(entry);
                    } else if let Some(name) = property.strip_prefix("class:")
                        && let Some(spelling) = entry_tokens(self.text, entry)
                            .next()
                            .and_then(|token| Spelling::new(token, property))
                    {
                        self.name(
                            Kind::Class,
                            name,
                            &spelling,
                            "class:".len(),
                            Role::Reference,
                        );
                    } else if property == "row-template" {
                        self.literal(entry, Kind::Template, Role::Reference);
                    }
                }
                self.expression(entry, context.template.is_some());
            }
            self.nodes(
                &node.children,
                Context {
                    parent: tag,
                    parent_scope: match tag {
                        "tokens" => context.parent_scope,
                        "theme" => None,
                        _ => Some(span),
                    },
                    template: if tag == "template" {
                        Some(span)
                    } else {
                        context.template
                    },
                    theme: if tag == "theme" { arg } else { context.theme },
                    used_template: if tag == "use" { arg } else { None },
                },
            );
        }
    }

    fn import(&mut self, node: &BlueprintNode, theme: Option<&str>, alias_role: Role) {
        let Some(entry) = node.arg(0) else { return };
        let PropExpr::Asset(reference) = &entry.value else {
            return;
        };
        let Ok(target) = self.roots.resolve_ref(self.uri, reference) else {
            return;
        };
        // The loader normalizes the path. Keep the exact authored spelling for path edits.
        let path = entry.span.into();
        let alias = node.prop("as").and_then(|entry| {
            let name = entry.as_str()?;
            let spelling = spelling(self.text, entry, name)?;
            let span = self.name(Kind::Alias, name, &spelling, 0, alias_role)?;
            Some((name.to_owned(), span))
        });
        self.imports.push(Import {
            target: target.clone(),
            path,
            alias,
            theme: theme.map(str::to_owned),
        });
        self.sites.push(Site {
            name: reference.as_str().to_owned(),
            kind: Kind::Import,
            span: path,
            prefixes: Vec::new(),
            role: Role::Import(target),
        });
    }

    fn argument(&mut self, node: &BlueprintNode, kind: Kind, role: Role) {
        if let Some(entry) = node.arg(0) {
            self.literal(entry, kind, role);
        }
    }

    fn literal(&mut self, entry: &BlueprintEntry, kind: Kind, role: Role) {
        if let Some(value) = entry.as_str()
            && let Some(spelling) = spelling(self.text, entry, value)
        {
            self.name(kind, value, &spelling, 0, role);
        }
    }

    fn classes(&mut self, entry: &BlueprintEntry) {
        if let Some(value) = entry.as_str()
            && let Some(spelling) = spelling(self.text, entry, value)
        {
            for name in value.split_whitespace() {
                let at = name.as_ptr().addr() - value.as_ptr().addr();
                self.name(Kind::Class, name, &spelling, at, Role::Reference);
            }
        }
    }

    fn selector(&mut self, node: &BlueprintNode, role: impl Fn() -> Role) {
        let Some(entry) = node.arg(0) else { return };
        let Some(value) = entry
            .as_str()
            .filter(|value| selector_variants(value).is_some())
        else {
            return;
        };
        let Some(spelling) = spelling(self.text, entry, value) else {
            return;
        };
        let mut attribute = false;
        let mut quote = None;
        for (byte, ch) in value.char_indices() {
            if let Some(open) = quote {
                if ch == open {
                    quote = None;
                }
                continue;
            }
            match ch {
                '[' => attribute = true,
                ']' => attribute = false,
                '\'' | '"' if attribute => quote = Some(ch),
                '.' if !attribute => {
                    let start = byte + 1;
                    let rest = &value[start..];
                    let end = rest
                        .find(|ch: char| !identifier_char(ch))
                        .unwrap_or(rest.len());
                    self.name(Kind::Class, &rest[..end], &spelling, start, role());
                }
                _ => {}
            }
        }
    }

    fn expression(&mut self, entry: &BlueprintEntry, in_template: bool) {
        let (code, interpolate) = match &entry.value {
            PropExpr::Token(value) => {
                if let Some(spelling) = spelling(self.text, entry, value) {
                    self.name(Kind::Token, value, &spelling, 0, Role::Reference);
                }
                return;
            }
            PropExpr::Binding(code) => (code.as_str(), true),
            PropExpr::Expression(code) => (code.as_str(), false),
            _ => return,
        };
        let Some(spelling) = spelling(self.text, entry, code) else {
            return;
        };
        let mut paths = Vec::new();
        let mut slots = Vec::new();
        let base = code.as_ptr().addr();
        let resolve = |access: &str| {
            if let Some(name) = access.strip_prefix("@slot:") {
                if in_template {
                    slots.push(name.to_owned());
                }
                return Ok(PathAccess::whole(PathId(0)));
            }
            let name = access.split('[').next().unwrap_or(access).trim_end();
            if let Some(start) = name.as_ptr().addr().checked_sub(base)
                && code.get(start..start.saturating_add(name.len())) == Some(name)
            {
                paths.push((start, name.len()));
            }
            Ok(PathAccess::whole(PathId(0)))
        };
        let _ = if interpolate {
            CompiledExpr::compile_template_with_access(code, resolve)
        } else {
            CompiledExpr::compile_expr_with_access(code, resolve)
        };
        for (start, len) in paths {
            let name = &code[start..start + len];
            let kind = if name.starts_with('$') {
                Kind::Token
            } else {
                Kind::Path
            };
            self.name(kind, name, &spelling, start, Role::Reference);
        }
        if !slots.is_empty() {
            // The compiler identifies slot reads. Their spelling needs a separate span because
            // the resolver receives a synthesized path instead of a slice of the expression.
            for (name, literal) in slots
                .into_iter()
                .zip(syntax::slot_literals(code, interpolate))
            {
                if let Some(span) = spelling.span(literal.start, literal.end) {
                    self.sites.push(Site {
                        name,
                        kind: Kind::Slot,
                        span,
                        prefixes: Vec::new(),
                        role: Role::Reference,
                    });
                }
            }
        }
    }

    fn name(
        &mut self,
        kind: Kind,
        name: &str,
        spelling: &Spelling<'_>,
        start: usize,
        role: Role,
    ) -> Option<ByteSpan> {
        let bare = if kind == Kind::Token {
            name.strip_prefix('$').unwrap_or(name)
        } else {
            name
        };
        if bare.is_empty() {
            return None;
        }
        let start = start + name.len() - bare.len();
        let qualified = matches!(kind, Kind::Template | Kind::Token | Kind::Path);
        let leaf = if qualified { tail(bare) } else { bare };
        let leaf_start = start + bare.len() - leaf.len();
        let span = spelling.span(leaf_start, start + bare.len())?;
        if qualified && !matches!(role, Role::Declaration { .. }) {
            let mut from = 0;
            for (separator, _) in bare.match_indices("::") {
                if let Some(span) = spelling.span(start + from, start + separator) {
                    self.sites.push(Site {
                        name: bare[..separator].to_owned(),
                        kind: Kind::Alias,
                        span,
                        role: Role::Reference,
                        prefixes: Vec::new(),
                    });
                }
                from = separator + 2;
            }
        }
        let prefixes = if kind == Kind::Path && !matches!(role, Role::Declaration { .. }) {
            leaf.match_indices('.')
                .rev()
                .filter_map(|(byte, _)| {
                    let end = leaf_start + byte;
                    Some((end - start, spelling.span(leaf_start, end)?))
                })
                .collect()
        } else {
            Vec::new()
        };
        self.sites.push(Site {
            name: bare.to_owned(),
            kind,
            span,
            prefixes,
            role,
        });
        Some(span)
    }
}

fn spelling<'a>(text: &'a str, entry: &BlueprintEntry, value: &str) -> Option<Spelling<'a>> {
    Spelling::new(entry_tokens(text, entry).last()?, value)
}

pub(super) fn identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '-' | '_')
}
