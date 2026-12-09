use super::types;
#[path = "aliases.rs"]
pub(super) mod aliases;
#[path = "body.rs"]
mod body;
#[path = "material.rs"]
pub(super) mod material;
#[path = "output_cycles.rs"]
pub(super) mod output_cycles;
#[path = "portal.rs"]
mod portal;
#[path = "styles.rs"]
mod styles;
use std::sync::Arc;

use fret_syntax::{
    ParseLimits, SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange,
    ast::{AstNode, DirectiveField, Expr},
};
use rustc_hash::FxHashMap;
use smol_str::SmolStr;

use crate::asset::AssetRef;
use crate::blueprint::{BlueprintError, Diagnostic, Parsed, SpanCheck, invalid, need};
use crate::{
    BlueprintEntry as Entry, BlueprintNode as Node, PropExpr, SourceSnapshot, SourceSpan,
    UiBlueprint, UiValue,
};

/// Parses an @fret(1) module. Imports are resolved by the injected asset loader.
pub fn parse_blueprint(source: &str) -> Parsed<UiBlueprint> {
    parse_blueprint_document(source, 0)
}

/// Parses an @fret(1) module and assigns its byte ranges to `file_id`.
pub fn parse_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    parse_blueprint_document(source, file_id)
}

/// Parses an @fret(1) document with strict syntax and declaration lowering.
pub fn parse_blueprint_document(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    let snapshot = Arc::new(SourceSnapshot::anonymous(source));
    let mut blueprint =
        parse_document_with_limits(source, file_id, ParseLimits::default(), || {
            Arc::clone(&snapshot)
        })?;
    if file_id == 0 {
        blueprint.source_snapshots.push(snapshot);
    }
    Ok(blueprint)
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
///
/// The span uses file ID zero. This metadata query leaves general syntax and lowering
/// diagnostics to [`parse_blueprint`]. A module without a story directive returns `None`.
pub fn parse_story_id(source: &str) -> Result<Option<(String, SourceSpan)>, StoryIdError> {
    let parsed = fret_syntax::parse(source);
    let root = parsed.root();
    let mut stories = children(&root, K::StandaloneLeaf)
        .filter(|node| directive_key(node).as_deref() == Some("story"));
    let Some(directive) = stories.next() else {
        return Ok(None);
    };
    if stories.next().is_some() {
        return Err(StoryIdError::Duplicate);
    }
    let payload = child(&directive, K::DirectivePayload).ok_or(StoryIdError::Invalid)?;
    let mut values = tokens(&payload);
    let value = values.next().ok_or(StoryIdError::Invalid)?;
    if values.next().is_some() || !matches!(value.kind(), K::String | K::Raw) {
        return Err(StoryIdError::Invalid);
    }
    let id = fret_syntax::decode_string_literal(value.text())
        .filter(|id| !id.trim().is_empty())
        .ok_or(StoryIdError::Invalid)?;
    Ok(Some((id, span(0, value.range()))))
}

pub(crate) fn parse_document_with_limits(
    source: &str,
    file_id: u32,
    limits: ParseLimits,
    snapshot: impl FnOnce() -> Arc<SourceSnapshot>,
) -> Parsed<UiBlueprint> {
    let parse = fret_syntax::parse_with_limits(source, limits);
    if let Some(first) = parse.diagnostics().first() {
        let snapshot = snapshot();
        return Err(BlueprintError {
            span: span(file_id, first.range),
            message: first.message.clone(),
            diagnostics: parse
                .diagnostics()
                .iter()
                .map(|diagnostic| {
                    Diagnostic::new(
                        Arc::clone(&snapshot),
                        span(file_id, diagnostic.range),
                        diagnostic.message.clone(),
                        None,
                    )
                })
                .collect(),
            control: None,
        });
    }
    lower_document(&parse, file_id).map_err(|error| error.with_source(snapshot()))
}

fn lower_document(parse: &fret_syntax::Parse, file_id: u32) -> Parsed<UiBlueprint> {
    let root = parse.root();
    let mut lower = Lower {
        file_id,
        actions: FxHashMap::default(),
        const_initializers: FxHashMap::default(),
        module_layer: None,
        templates: children(&root, K::Template)
            .filter_map(|node| child(&node, K::Name).map(|name| compact(&name).into()))
            .collect(),
    };
    for node in root
        .children()
        .filter(|node| matches!(node.kind(), K::ConstDecl | K::Let))
    {
        if let Some(value) = expressions(&node).next() {
            lower
                .const_initializers
                .insert(lower.pure_value_name(&node)?, value);
        }
    }
    for node in children(&root, K::StandaloneLeaf)
        .filter(|node| directive_key(node).as_deref() == Some("layer"))
    {
        lower
            .at(&node)
            .ensure(lower.module_layer.is_none(), "duplicate module layer")?;
        lower.module_layer = Some(lower.ident(&lower.get(&node, K::DirectivePayload)?, 0)?);
    }
    let mut signatures = FxHashMap::default();
    let mut action_declarations = Vec::new();
    for node in children(&root, K::Action) {
        let declaration = lower.value_declaration(&node)?;
        let alias = lower.ident(&node, 1)?;
        let action = SmolStr::new(declaration.name()?);
        let payload = declaration.text("@type");
        let declared = (
            payload.is_some(),
            declaration.text("@codec").map(SmolStr::new),
            declaration
                .children
                .iter()
                .map(|field| Ok(SmolStr::new(field.name()?)))
                .collect::<Parsed<Vec<_>>>()?,
        );
        if let Some(registered) = signatures.get(&action) {
            lower.at(&node).ensure(
                *registered == declared,
                "incompatible signatures for the same host action",
            )?;
        } else {
            signatures.insert(action.clone(), declared);
        }
        if lower
            .actions
            .insert(alias, (action, payload.map(str::to_owned)))
            .is_some()
        {
            return Err(lower.error(&node, "duplicate action alias"));
        }
        action_declarations.push(declaration);
    }
    let mut declarations = Vec::new();
    let mut action_declarations = action_declarations.into_iter();
    for node in root.children().filter(|node| node.kind() != K::FretHeader) {
        if node.kind() == K::Action {
            declarations.push(
                action_declarations
                    .next()
                    .expect("indexed action declaration"),
            );
        } else {
            lower.declaration(&node, &mut declarations, None)?;
        }
    }
    Ok(UiBlueprint {
        declarations,
        ..UiBlueprint::default()
    })
}

struct Lower {
    file_id: u32,
    actions: FxHashMap<SmolStr, (SmolStr, Option<String>)>,
    const_initializers: FxHashMap<SmolStr, SyntaxNode>,
    module_layer: Option<SmolStr>,
    templates: rustc_hash::FxHashSet<SmolStr>,
}

impl Lower {
    fn at(&self, node: &SyntaxNode) -> SourceSpan {
        span(self.file_id, node.range())
    }

    fn error(&self, node: &SyntaxNode, message: impl Into<String>) -> crate::BlueprintError {
        invalid(self.at(node), message)
    }

    fn get(&self, node: &SyntaxNode, kind: K) -> Parsed<SyntaxNode> {
        need(child(node, kind), self.at(node), "missing syntax child")
    }

    fn ident(&self, node: &SyntaxNode, index: usize) -> Parsed<SmolStr> {
        need(
            tokens(node)
                .filter(|token| token.kind() == K::Ident)
                .nth(index),
            self.at(node),
            "missing identifier",
        )
        .map(|token| token.text().into())
    }

    fn pure_value_name(&self, node: &SyntaxNode) -> Parsed<SmolStr> {
        let exported = tokens(node)
            .next()
            .is_some_and(|token| token.text() == "export");
        self.ident(node, usize::from(exported) + 1)
    }

    fn string(&self, token: &SyntaxToken) -> Parsed<String> {
        crate::expr::decode_string(token)
            .map_err(|error| invalid(span(self.file_id, token.range()), error.to_string()))
    }

    fn field_name(&self, field: &SyntaxNode) -> Parsed<SmolStr> {
        Ok(compact(&self.get(field, K::SurfaceKey)?).into())
    }

    fn field_token(&self, field: &SyntaxNode) -> Parsed<SyntaxToken> {
        need(
            DirectiveField::cast(field.clone()).and_then(|field| field.value_token()),
            self.at(field),
            "missing directive field value",
        )
    }

    fn action_name(&self, node: &SyntaxNode, alias: &SmolStr) -> Parsed<SmolStr> {
        strings(node)
            .next()
            .map(|token| self.string(&token).map(Into::into))
            .transpose()
            .map(|name| name.unwrap_or_else(|| alias.clone()))
    }

    fn directive_string(&self, node: &SyntaxNode, name: &str) -> Parsed<Option<String>> {
        directive(node, name)
            .and_then(|directive| child(&directive, K::DirectivePayload))
            .and_then(|payload| strings(&payload).next())
            .map(|token| self.string(&token))
            .transpose()
    }

    fn validate_declaration_attachments(&self, node: &SyntaxNode) -> Parsed<()> {
        let mut seen = rustc_hash::FxHashSet::default();
        for attachment in children(node, K::DirectiveAttachment) {
            let key = directive_key(&attachment).unwrap_or_default();
            let allowed = match key.as_str() {
                "anchor" => true,
                "codec" => matches!(node.kind(), K::Extern | K::Action),
                "theme" => node.kind() == K::Theme,
                "deprecated" => true,
                "input-seat" => node.kind() == K::Template,
                _ => false,
            };
            if !allowed {
                return Err(self.error(
                    &attachment,
                    format!("unsupported declaration attachment @{key}"),
                ));
            }
            if !seen.insert(key.clone()) {
                return Err(self.error(
                    &attachment,
                    format!("duplicate declaration attachment @{key}"),
                ));
            }
        }
        Ok(())
    }

    fn push_deprecation(&self, node: &SyntaxNode, entries: &mut Vec<Entry>) -> Parsed<()> {
        for attachment in children(node, K::DirectiveAttachment)
            .filter(|attachment| directive_key(attachment).as_deref() == Some("deprecated"))
        {
            let payload = self.get(&attachment, K::DirectivePayload)?;
            for field in children(&payload, K::DirectiveField) {
                let key = format!("@deprecated:{}", self.field_name(&field)?);
                self.at(&field).ensure(
                    !entries.iter().any(|entry| entry.field() == key),
                    "duplicate deprecation attachment",
                )?;
                let token = need(
                    strings(&field).next(),
                    self.at(&field),
                    "expected deprecation text",
                )?;
                entries.push(self.literal(&field, Some(&key), self.string(&token)?));
            }
        }
        Ok(())
    }

    fn payload_fields(&self, node: &SyntaxNode) -> Parsed<Vec<Node>> {
        let mut names = rustc_hash::FxHashSet::default();
        children(node, K::PayloadField)
            .map(|field| {
                let name = self.ident(&field, 0)?;
                self.at(&field)
                    .ensure(names.insert(name.clone()), "duplicate payload field")?;
                let ty = self.get(&field, K::TypeExpr)?;
                Ok(self.node(
                    &field,
                    "@payload-field",
                    vec![
                        self.literal(&field, None, name),
                        self.literal(&ty, Some("@type"), compact(&ty)),
                    ],
                    Vec::new(),
                ))
            })
            .collect()
    }

    fn declared_body(&self, node: &SyntaxNode) -> Parsed<Option<Entry>> {
        if let Some(block) = child(node, K::PureBlock) {
            let mut entry = self.entry(&block, None, PropExpr::Expression(block.text().into()));
            entry.annotation = Some("@pure-block".into());
            Ok(Some(entry))
        } else {
            expressions(node)
                .next()
                .map(|expr| {
                    let mut entry = self.value(&expr, None)?;
                    if matches!(entry.value, PropExpr::Literal(UiValue::F64(_)))
                        && let Some(unit @ ("Duration" | "Angle")) = types::literal_unit(&expr)
                    {
                        entry.annotation = Some(format!("@unit:{unit}").into());
                    }
                    Ok(entry)
                })
                .transpose()
        }
    }

    fn push_source_anchor(&self, anchor: &SyntaxNode, entries: &mut Vec<Entry>) -> Parsed<()> {
        self.at(anchor).ensure(
            !entries.iter().any(|entry| entry.field() == "@anchor"),
            "duplicate source anchor attachment",
        )?;
        let payload = self.get(anchor, K::DirectivePayload)?;
        let label = need(
            strings(&payload).next(),
            self.at(anchor),
            "missing source anchor",
        )?;
        entries.push(self.literal(anchor, Some("@anchor"), self.string(&label)?));
        Ok(())
    }

    fn node(
        &self,
        syntax: &SyntaxNode,
        tag: impl Into<SmolStr>,
        mut entries: Vec<Entry>,
        children: Vec<Node>,
    ) -> Node {
        if let Some(visibility) = child(syntax, K::PackageVisibility) {
            entries.push(self.literal(&visibility, Some("@export-package"), true));
        }
        Node {
            tag: tag.into(),
            entries: entries.into(),
            children,
            span: self.at(syntax),
            exported: tokens(syntax)
                .next()
                .is_some_and(|token| token.text() == "export"),
            has_block: has_token(syntax, K::LBrace),
        }
    }

    fn entry(&self, syntax: &SyntaxNode, name: Option<&str>, value: PropExpr) -> Entry {
        Entry {
            name: name.map(Into::into),
            value,
            annotation: None,
            span: self.at(syntax),
        }
    }

    fn literal(&self, syntax: &SyntaxNode, name: Option<&str>, value: impl Into<UiValue>) -> Entry {
        self.entry(syntax, name, PropExpr::Literal(value.into()))
    }

    fn type_parameters(&self, node: &SyntaxNode, entries: &mut Vec<Entry>) {
        if let Some(params) = child(node, K::TypeParams) {
            entries.push(self.literal(&params, Some("@type-params"), compact(&params)));
        }
    }

    fn value(&self, node: &SyntaxNode, name: Option<&str>) -> Parsed<Entry> {
        if let Some(value) =
            crate::expr::leaf_literal(node).map_err(|error| self.error(node, error.to_string()))?
        {
            return Ok(self.literal(node, name, value));
        }
        if let Some(path) =
            crate::expr::query_path(node).map_err(|error| self.error(node, error.to_string()))?
            && !path.starts_with("$self.")
        {
            return Ok(self.entry(node, name, PropExpr::Token(path)));
        }
        Ok(self.entry(node, name, PropExpr::Expression(node.text().into())))
    }

    fn value_with_unit(&self, node: &SyntaxNode, name: Option<&str>) -> Parsed<Entry> {
        let mut entry = self.value(node, name)?;
        if matches!(entry.value, PropExpr::Literal(UiValue::F64(_)))
            && matches!(types::literal_unit(node), Some("Duration" | "Angle"))
        {
            entry.value = PropExpr::Expression(node.text().into());
        }
        Ok(entry)
    }

    fn declaration(
        &mut self,
        node: &SyntaxNode,
        out: &mut Vec<Node>,
        layer: Option<&str>,
    ) -> Parsed<()> {
        match node.kind() {
            K::State | K::Computed | K::Extern | K::Action => {
                out.push(self.value_declaration(node)?);
                return Ok(());
            }
            K::SharedStyle => return self.style(node, layer, out),
            _ => {}
        }
        self.validate_declaration_attachments(node)?;
        let mut declaration = match node.kind() {
            K::TypeAlias | K::ConstDecl | K::FnDecl | K::ContextDecl | K::Let => {
                let name = if node.kind() == K::TypeAlias {
                    compact(&self.get(node, K::Name)?).into()
                } else {
                    self.pure_value_name(node)?
                };
                let mut entries = vec![self.literal(node, None, name)];
                if let Some(ty) = child(node, K::TypeExpr) {
                    entries.push(self.literal(&ty, Some("@type"), compact(&ty)));
                }
                self.type_parameters(node, &mut entries);
                let tag = match node.kind() {
                    K::TypeAlias => "@alias",
                    K::ConstDecl | K::Let => "@const",
                    K::ContextDecl => "@context",
                    _ => "@fn",
                };
                if tag == "@context" {
                    if let Some(default) = expressions(node).next() {
                        entries.push(self.value_with_unit(&default, Some("default"))?);
                    }
                } else if tag != "@alias" {
                    // Keep pure bodies in CST form until their lexical declarations are linked.
                    let body = child(node, K::PureBlock).or_else(|| expressions(node).next());
                    let body = need(body, self.at(node), "missing pure declaration body")?;
                    let mut entry =
                        self.entry(&body, None, PropExpr::Expression(body.text().into()));
                    if body.kind() == K::PureBlock {
                        entry.annotation = Some("@pure-block".into());
                    }
                    entries.push(entry);
                }
                let mut params = Vec::new();
                if let Some(list) = child(node, K::FnParams) {
                    for param in children(&list, K::FnParam) {
                        let name = self.ident(&param, 0)?;
                        let ty = self.get(&param, K::TypeExpr)?;
                        params.push(self.node(
                            &param,
                            "@fn-param",
                            vec![
                                self.literal(&param, None, name),
                                self.literal(&ty, Some("@type"), compact(&ty)),
                            ],
                            Vec::new(),
                        ));
                    }
                }
                self.node(node, tag, entries, params)
            }
            K::Import => {
                let asset = need(strings(node).next(), self.at(node), "missing import path")?;
                let reference = AssetRef::new(&self.string(&asset)?)
                    .map_err(|error| self.error(node, error.to_string()))?;
                let mut entries = vec![Entry {
                    span: span(self.file_id, asset.range()),
                    ..self.entry(node, None, PropExpr::Asset(reference))
                }];
                if let Some(alias) = tokens(node).skip_while(|token| token.text() != "as").nth(1) {
                    let mut entry = self.literal(node, Some("as"), alias.text());
                    entry.span = span(self.file_id, alias.range());
                    entries.push(entry);
                }
                let mut selected = Vec::new();
                if let Some(list) = child(node, K::ImportList) {
                    entries.push(self.literal(&list, Some("@selective-import"), true));
                    for item in children(&list, K::ImportItem) {
                        let mut identifiers =
                            tokens(&item).filter(|token| token.kind() == K::Ident);
                        let name =
                            need(identifiers.next(), self.at(&item), "missing imported name")?;
                        let mut source = self.literal(&item, None, name.text());
                        source.span = span(self.file_id, name.range());
                        let mut names = vec![source];
                        if let Some(alias) = identifiers.nth(1) {
                            let mut entry = self.literal(&item, Some("as"), alias.text());
                            entry.span = span(self.file_id, alias.range());
                            names.push(entry);
                        }
                        selected.push(self.node(&item, "@import-item", names, Vec::new()));
                    }
                }
                self.node(node, "import", entries, selected)
            }
            K::Template => {
                let name = compact(&self.get(node, K::Name)?);
                let mut entries = vec![self.literal(node, None, name)];
                self.type_parameters(node, &mut entries);
                let seat = |item: &SyntaxNode| {
                    matches!(item.kind(), K::DirectiveAttachment | K::StandaloneLeaf)
                        && directive_key(item).as_deref() == Some("input-seat")
                };
                for item in node.children().filter(seat) {
                    self.input_seat(&item, &mut entries)?;
                }
                let body: Vec<_> = items(node).filter(|item| !seat(item)).collect();
                for forward in children(node, K::Forward) {
                    self.at(&forward).ensure(
                        !entries.iter().any(|entry| entry.field() == "@props-pack"),
                        "duplicate root grant",
                    )?;
                    let mut groups = Vec::new();
                    for token in tokens(&forward).filter(|t| t.kind() == K::Ident).skip(3) {
                        let group = need(
                            crate::schema::StyleGroup::named(token.text()),
                            span(self.file_id, token.range()),
                            "unknown Props group",
                        )?;
                        span(self.file_id, token.range())
                            .ensure(!groups.contains(&group), "duplicate Props group")?;
                        groups.push(group);
                    }
                    entries.push(
                        self.literal(
                            &forward,
                            Some("@props-pack"),
                            groups
                                .iter()
                                .map(|group| group.source_name())
                                .collect::<Vec<_>>()
                                .join(","),
                        ),
                    );
                }
                let output = self.body(&body, false)?;
                self.node(node, "template", entries, output)
            }
            K::Enum | K::Struct => {
                let mut entries =
                    vec![self.literal(node, None, compact(&self.get(node, K::Name)?))];
                self.type_parameters(node, &mut entries);
                let mut members = Vec::new();
                for member in node
                    .children()
                    .filter(|item| matches!(item.kind(), K::EnumCase | K::Field))
                {
                    let name = self.ident(&member, 0)?;
                    let mut entries = vec![self.literal(&member, None, name)];
                    if let Some(ty) = child(&member, K::TypeExpr) {
                        entries.push(self.literal(&ty, Some("@type"), compact(&ty)));
                    }
                    if let Some(default) = expressions(&member).next() {
                        entries.push(self.value(&default, Some("default"))?);
                    }
                    self.validate_declaration_attachments(&member)?;
                    self.push_deprecation(&member, &mut entries)?;
                    members.push(self.node(
                        &member,
                        "@member",
                        entries,
                        self.payload_fields(&member)?,
                    ));
                }
                self.node(
                    node,
                    if node.kind() == K::Enum {
                        "@enum"
                    } else {
                        "@struct"
                    },
                    entries,
                    members,
                )
            }
            K::StandaloneBlock if directive_key(node).as_deref() == Some("style-facts") => {
                let facts = children(node, K::StyleFact)
                    .map(|fact| {
                        let name = compact(&self.get(&fact, K::SurfaceKey)?);
                        let ty = self.get(&fact, K::TypeExpr)?;
                        Ok(self.node(
                            &fact,
                            "@fact-declaration",
                            vec![
                                self.literal(&fact, None, name),
                                self.literal(&ty, Some("@type"), compact(&ty)),
                            ],
                            Vec::new(),
                        ))
                    })
                    .collect::<Parsed<_>>()?;
                self.node(node, "@style-facts", Vec::new(), facts)
            }
            K::LayerBlock => {
                let name = self.ident(node, 1)?;
                for item in items(node) {
                    self.declaration(&item, out, Some(&name))?;
                }
                return Ok(());
            }
            K::Theme => {
                let offset = usize::from(
                    tokens(node)
                        .next()
                        .is_some_and(|token| token.text() == "export"),
                );
                let mut entries =
                    vec![self.literal(node, None, self.ident(node, offset + 1)?.as_str())];
                if let Some(theme) = directive(node, "theme") {
                    let payload = self.get(&theme, K::DirectivePayload)?;
                    let field = self.get(&payload, K::DirectiveField)?;
                    let property = match self.field_name(&field)?.as_str() {
                        "palette" => "color-scheme",
                        "contrast" => "high-contrast",
                        _ => return Err(self.error(&field, "unknown theme classification")),
                    };
                    entries.push(self.field_entry(&field, property)?);
                }
                let mut output = Vec::new();
                for item in items(node) {
                    self.declaration(&item, &mut output, None)?;
                }
                self.node(node, "theme", entries, output)
            }
            K::Keyframes => self.keyframes(node)?,
            K::Keymap => self.keymap(node)?,
            K::StandaloneBlock if directive_key(node).as_deref() == Some("tokens") => {
                self.token_block(node)?
            }
            K::StandaloneLeaf
                if matches!(directive_key(node).as_deref(), Some("story" | "layer")) =>
            {
                return Ok(());
            }
            _ => return Err(self.error(node, "unsupported declaration")),
        };
        let mut attachments = children(node, K::DirectiveAttachment)
            .filter(|attachment| {
                matches!(
                    directive_key(attachment).as_deref(),
                    Some("anchor" | "deprecated")
                )
            })
            .peekable();
        if attachments.peek().is_some() {
            let mut entries = declaration.entries.to_vec();
            for anchor in attachments
                .filter(|attachment| directive_key(attachment).as_deref() == Some("anchor"))
            {
                self.push_source_anchor(&anchor, &mut entries)?;
            }
            self.push_deprecation(node, &mut entries)?;
            declaration.entries = entries.into();
        }
        out.push(declaration);
        Ok(())
    }

    fn value_declaration(&self, node: &SyntaxNode) -> Parsed<Node> {
        self.validate_declaration_attachments(node)?;
        let tag = self.ident(node, 0)?;
        let alias = need(
            tokens(node)
                .filter(|token| token.kind() == K::Ident)
                .skip(1)
                .find(|token| {
                    !matches!(
                        (tag.as_str(), token.text()),
                        ("extern", "readonly" | "secret") | ("param", "inout")
                    )
                })
                .map(|token| SmolStr::new(token.text())),
            self.at(node),
            "missing declaration name",
        )?;
        let name = match tag.as_str() {
            "extern" => self.action_name(node, &alias)?,
            "action" => self.action_name(node, &alias)?,
            _ => alias.clone(),
        };
        let mut entries = vec![self.literal(node, None, name.as_str())];
        if matches!(tag.as_str(), "extern" | "action") && alias != name {
            entries[0].annotation = Some(alias.clone());
        }
        let ty = child(node, K::TypeExpr);
        if let Some(ty) = &ty {
            entries.push(self.literal(ty, Some("@type"), compact(ty)));
        }
        if matches!(tag.as_str(), "extern" | "action")
            && let Some(codec) = self.directive_string(node, "codec")?
        {
            entries.push(self.literal(node, Some("@codec"), codec));
        }
        let mut expression = self.declared_body(node)?;
        if let Some(entry) = &mut expression {
            if ty
                .as_ref()
                .is_some_and(|ty| matches!(compact(ty).trim_end_matches('?'), "Number" | "Angle"))
                && let PropExpr::Literal(UiValue::I64(value)) = entry.value
                && value.unsigned_abs() <= 1 << 53
            {
                entry.value = PropExpr::Literal(UiValue::F64(value as f64));
            }
            if matches!(tag.as_str(), "computed" | "out")
                && matches!(entry.value, PropExpr::Literal(_))
            {
                entry.annotation = None;
                entry.value = PropExpr::Expression(
                    expressions(node)
                        .next()
                        .expect("literal initializer")
                        .text()
                        .into(),
                );
            }
        }
        let has_initializer = expression.is_some();
        entries.extend(expression);
        if tag == "param" && !has_initializer {
            entries.push(self.literal(node, Some("required"), true));
        }
        if tag == "extern" {
            for (modifier, field) in [("readonly", "read-only"), ("secret", "@secret")] {
                if tokens(node).any(|token| token.text() == modifier) {
                    entries.push(self.literal(node, Some(field), true));
                }
            }
        }
        if tag == "param" && tokens(node).any(|token| token.text() == "inout") {
            entries.push(self.literal(node, Some("inout"), true));
            if has_token(node, K::Bang) {
                self.at(node).ensure(
                    !has_initializer,
                    "required write route cannot have a default",
                )?;
                entries.push(self.literal(node, Some("inout-required"), true));
            }
        }
        for anchor in children(node, K::DirectiveAttachment)
            .filter(|attachment| directive_key(attachment).as_deref() == Some("anchor"))
        {
            self.push_source_anchor(&anchor, &mut entries)?;
        }
        let fields = self.payload_fields(node)?;
        if !fields.is_empty() && entries.iter().any(|entry| entry.field() == "@codec") {
            return Err(self.error(node, "@codec requires a single positional payload"));
        }
        self.push_deprecation(node, &mut entries)?;
        Ok(self.node(node, tag, entries, fields))
    }
}

pub(super) fn children(node: &SyntaxNode, kind: K) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children().filter(move |child| child.kind() == kind)
}

pub(super) fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
    children(node, kind).next()
}

fn items(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> {
    node.children().filter(|child| {
        matches!(
            child.kind(),
            K::Import
                | K::Template
                | K::Extern
                | K::State
                | K::Computed
                | K::Action
                | K::Param
                | K::Forward
                | K::Out
                | K::Let
                | K::Event
                | K::Choreo
                | K::RootBlock
                | K::NestedStyle
                | K::Theme
                | K::LayerBlock
                | K::SharedStyle
                | K::InlineStyle
                | K::Keyframes
                | K::Frame
                | K::Keymap
                | K::Node
                | K::Property
                | K::IfNode
                | K::MatchNode
                | K::NodeArm
                | K::ForNode
                | K::Slot
                | K::Provide
                | K::Consume
                | K::CommandContext
                | K::ContextEntry
                | K::On
                | K::StandaloneBlock
                | K::StandaloneLeaf
                | K::SetOp
                | K::EmitOp
                | K::IfHandler
                | K::MatchHandler
        )
    })
}

pub(super) fn bindable(name: &str) -> bool {
    !matches!(name, "true" | "false" | "null" | "match" | "auto" | "let")
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.split('_').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

pub(super) fn expressions(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children()
        .filter(|child| Expr::cast(child.clone()).is_some())
}

pub(super) fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

pub(super) fn has_token(node: &SyntaxNode, kind: K) -> bool {
    tokens(node).any(|token| token.kind() == kind)
}

pub(super) fn strings(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    tokens(node).filter(|token| matches!(token.kind(), K::String | K::Raw))
}

pub(super) fn compact(node: &SyntaxNode) -> String {
    fn append(node: &SyntaxNode, output: &mut String) {
        for element in node.children_with_tokens() {
            match element {
                SyntaxElement::Node(child) => append(&child, output),
                SyntaxElement::Token(token) if !token.kind().is_trivia() => {
                    output.push_str(token.text())
                }
                _ => {}
            }
        }
    }
    let mut output = String::new();
    append(node, &mut output);
    output
}

fn directive_key(node: &SyntaxNode) -> Option<SmolStr> {
    child(node, K::SurfaceKey).map(|key| compact(&key).into())
}

fn directive(node: &SyntaxNode, key: &str) -> Option<SyntaxNode> {
    children(node, K::DirectiveAttachment)
        .find(|directive| directive_key(directive).as_deref() == Some(key))
}

pub(super) fn span(file_id: u32, range: TextRange) -> SourceSpan {
    SourceSpan {
        file_id,
        start: range.start as usize,
        len: (range.end - range.start) as usize,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::UiTree;
    use fret_syntax::{GreenElement, GreenNode};
    use std::fmt::Write;

    #[test]
    fn mounted_blueprint_releases_all_green_nodes() {
        const NODE_COUNT: usize = 10_000;
        let mut source = String::from("@fret(1)\nexport template Main {\n");
        for index in 1..NODE_COUNT {
            writeln!(source, "    text &item_{index} {{ value: \"item\"; }}").unwrap();
        }
        source.push('}');
        let parse = fret_syntax::parse(&source);
        let root = parse.root();
        let mut pending = vec![root.green()];
        let mut green_handles = Vec::new();
        while let Some(green) = pending.pop() {
            green_handles.push(Arc::<GreenNode>::downgrade(green));
            pending.extend(green.children().iter().filter_map(|element| match element {
                GreenElement::Node(child) => Some(child),
                GreenElement::Token(_) => None,
            }));
        }
        let module = lower_document(&parse, 0).unwrap().compile(&[]).unwrap();
        drop((source, root, parse));
        let mut tree = UiTree::new();
        let mut store = crate::DataStore::new();
        let mounted = module
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        assert_eq!(tree.children(mounted.root()).len(), NODE_COUNT - 1);
        assert!(green_handles.iter().all(|node| node.upgrade().is_none()));
    }

    #[test]
    fn declaration_attachments_are_consumed_once_and_checked_at_their_span() {
        let source = r#"@fret(1)
    state count: Int = 1 @anchor("count")
    action save(Length) = "host.id" @codec("logical-px") @anchor("save")
    "#;
        let parsed = parse_blueprint(source).unwrap();
        let count = parsed.declarations("state").next().unwrap();
        assert_eq!(count.prop("@anchor").unwrap().as_str(), Some("count"));
        let action = parsed.declarations("action").next().unwrap();
        assert_eq!(action.name().unwrap(), "host.id");
        assert_eq!(action.text("@codec"), Some("logical-px"));
        assert_eq!(action.text("@anchor"), Some("save"));
        let duplicate = source.replace(
            "@anchor(\"count\")",
            "@anchor(\"count\") @anchor(\"second\")",
        );
        let error = parse_blueprint(&duplicate).unwrap_err();
        assert!(error.message.contains("duplicate"), "{error:?}");
        for (declaration, attachment) in [
            ("action save()", "@host-action"),
            ("extern path: String", "@host-path"),
        ] {
            let legacy = format!("@fret(1)\n{declaration} {attachment}(\"host.id\")\n");
            let error = parse_blueprint(&legacy).unwrap_err();
            assert!(error.message.contains(attachment), "{error:?}");
            assert_eq!(error.span.start, legacy.find(attachment).unwrap());
        }
    }
}
