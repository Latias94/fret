//! Strict lowering from the Native syntax tree into the shared blueprint compiler.

mod body;
mod styles;

use std::sync::Arc;

use fret_syntax::{
    ParseLimits, SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange,
    ast::{AstNode, Expr},
};
use rustc_hash::FxHashMap;
use smol_str::SmolStr;

use crate::asset::AssetRef;
use crate::blueprint::{Parsed, SpanCheck, invalid, need};
use crate::{
    BlueprintEntry as Entry, BlueprintNode as Node, PropExpr, SourceSnapshot, SourceSpan,
    UiBlueprint, UiValue,
};

/// Parses a Native module. Imports are resolved by the injected asset loader.
pub fn parse_native_blueprint(source: &str) -> Parsed<UiBlueprint> {
    parse_native_blueprint_document(source, 0)
}

/// Parses a Native module and assigns its byte ranges to `file_id`.
pub fn parse_native_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    parse_native_blueprint_document(source, file_id)
}

/// Parses a Native document with strict syntax and declaration lowering.
pub fn parse_native_blueprint_document(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    parse_document_with_limits(source, file_id, ParseLimits::default())
        .map_err(|error| error.with_source(Arc::new(SourceSnapshot::anonymous(source))))
}

pub(crate) fn parse_document_with_limits(
    source: &str,
    file_id: u32,
    limits: ParseLimits,
) -> Parsed<UiBlueprint> {
    let parse = fret_syntax::parse_with_limits(source, limits);
    lower_document(&parse, file_id)
}

fn lower_document(parse: &fret_syntax::Parse, file_id: u32) -> Parsed<UiBlueprint> {
    if let Some(diagnostic) = parse.diagnostics().first() {
        return Err(invalid(
            span(file_id, diagnostic.range),
            diagnostic.message.clone(),
        ));
    }
    let root = parse.root();
    let mut lower = Lower {
        file_id,
        actions: FxHashMap::default(),
        pack: None,
    };
    let mut signatures = FxHashMap::default();
    for node in children(&root, K::Action) {
        let alias = lower.ident(&node, 1)?;
        let action = lower.action_name(&node, &alias, "host-action")?;
        let payload = child(&node, K::TypeExpr);
        let codec = lower.directive_string(&node, "codec")?;
        let declared = crate::action_wire::NativeActionSignature::from_syntax(
            payload.as_ref(),
            codec.as_deref(),
        )
        .map_err(|message| lower.error(&node, message))?;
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
            .insert(alias, (action, payload.map(|ty| compact(&ty))))
            .is_some()
        {
            return Err(lower.error(&node, "duplicate action alias"));
        }
    }
    let mut declarations = Vec::new();
    for node in root.children().filter(|node| node.kind() != K::FretHeader) {
        lower.declaration(&node, &mut declarations, None)?;
    }
    Ok(UiBlueprint {
        declarations,
        native: true,
        ..UiBlueprint::default()
    })
}

struct Lower {
    file_id: u32,
    actions: FxHashMap<SmolStr, (SmolStr, Option<String>)>,
    pack: Option<SmolStr>,
}

#[cfg(test)]
mod tests;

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

    fn string(&self, token: &SyntaxToken) -> Parsed<String> {
        crate::expr::decode_native_string(token)
            .map_err(|error| invalid(span(self.file_id, token.range()), error.to_string()))
    }

    fn action_name(&self, node: &SyntaxNode, alias: &SmolStr, directive: &str) -> Parsed<SmolStr> {
        self.directive_string(node, directive)
            .map(|name| name.map_or_else(|| alias.clone(), Into::into))
    }

    fn directive_string(&self, node: &SyntaxNode, name: &str) -> Parsed<Option<String>> {
        directive(node, name)
            .and_then(|directive| child(&directive, K::DirectivePayload))
            .and_then(|payload| strings(&payload).next())
            .map(|token| self.string(&token))
            .transpose()
    }

    fn node(
        &self,
        syntax: &SyntaxNode,
        tag: impl Into<SmolStr>,
        entries: Vec<Entry>,
        children: Vec<Node>,
    ) -> Node {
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

    fn value(&self, node: &SyntaxNode, name: Option<&str>) -> Parsed<Entry> {
        if let Some(value) = crate::expr::native_leaf_literal(node)
            .map_err(|error| self.error(node, error.to_string()))?
        {
            return Ok(self.literal(node, name, value));
        }
        if node.kind() == K::NameExpr
            && let Some((action, _)) = self.actions.get(compact(node).as_str())
        {
            return Ok(self.literal(node, name, action.as_str()));
        }
        if let Some(path) = crate::expr::native_query_path(node)
            .map_err(|error| self.error(node, error.to_string()))?
            && !path.starts_with("$self.")
        {
            return Ok(self.entry(node, name, PropExpr::Token(path)));
        }
        Ok(self.entry(node, name, PropExpr::NativeExpression(node.text().into())))
    }

    fn declaration(
        &mut self,
        node: &SyntaxNode,
        out: &mut Vec<Node>,
        layer: Option<&str>,
    ) -> Parsed<()> {
        let declaration = match node.kind() {
            K::Import => {
                let asset = need(strings(node).next(), self.at(node), "missing import path")?;
                let reference = AssetRef::new(&self.string(&asset)?)
                    .map_err(|error| self.error(node, error.to_string()))?;
                let mut entries = vec![Entry {
                    span: span(self.file_id, asset.range()),
                    ..self.entry(node, None, PropExpr::Asset(reference))
                }];
                if let Some(alias) = tokens(node).filter(|token| token.kind() == K::Ident).nth(2) {
                    entries.push(self.literal(node, Some("as"), alias.text()));
                }
                self.node(node, "import", entries, Vec::new())
            }
            K::Template => {
                let name = compact(&self.get(node, K::Name)?);
                let body: Vec<_> = items(node).collect();
                self.pack = None;
                let params: Vec<_> = body.iter().filter(|item| item.kind() == K::Param).collect();
                for (index, param) in params.iter().enumerate() {
                    if has_token(param, K::Ellipsis) {
                        self.at(param).ensure(
                            self.pack.is_none() && index + 1 == params.len(),
                            "Props pack must be the last and only pack parameter",
                        )?;
                        self.pack = Some(self.ident(param, 1)?);
                    }
                }
                let mut entries = vec![self.literal(node, None, name)];
                if let Some(pack) = &self.pack {
                    entries.push(self.literal(node, Some("@props-pack"), pack.clone()));
                }
                let output = self.body(&body, false)?;
                self.pack = None;
                self.node(node, "template", entries, output)
            }
            K::State | K::Computed | K::Extern | K::Action => self.value_declaration(node)?,
            K::LayerBlock => {
                let name = self.ident(node, 1)?;
                for item in items(node) {
                    self.declaration(&item, out, Some(&name))?;
                }
                return Ok(());
            }
            K::Recipe => return self.recipe(node, out, layer),
            K::SharedStyle => self.style(node, layer, &[], false)?,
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
                    if self.ident(&field, 0)? == "palette" {
                        let palette = need(
                            strings(&field).next(),
                            self.at(&field),
                            "missing theme palette",
                        )?;
                        entries.push(self.literal(
                            &field,
                            Some("color-scheme"),
                            self.string(&palette)?,
                        ));
                    } else {
                        entries.push(self.literal(
                            &field,
                            Some("high-contrast"),
                            self.ident(&field, 1)? == "true",
                        ));
                    }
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
            K::StandaloneLeaf if directive_key(node).as_deref() == Some("story") => return Ok(()),
            _ => return Err(self.error(node, "unsupported Native declaration")),
        };
        out.push(declaration);
        Ok(())
    }

    fn value_declaration(&self, node: &SyntaxNode) -> Parsed<Node> {
        let tag = self.ident(node, 0)?;
        let alias = self.ident(node, 1)?;
        let name = match tag.as_str() {
            "extern" => self.action_name(node, &alias, "host-path")?,
            "action" => self.action_name(node, &alias, "host-action")?,
            _ => alias.clone(),
        };
        let mut entries = vec![self.literal(node, None, name.as_str())];
        if tag == "extern" && alias != name {
            entries[0].annotation = Some(alias.clone());
        }
        let ty = child(node, K::TypeExpr);
        if tag == "action"
            && let Some(ty) = &ty
        {
            entries.push(self.literal(ty, Some("@payload"), compact(ty)));
        }
        if matches!(tag.as_str(), "extern" | "action")
            && let Some(codec) = self.directive_string(node, "codec")?
        {
            if tag == "extern" {
                let resolved = need(
                    crate::action_wire::NativeCodec::named(&codec),
                    self.at(node),
                    "unknown Native codec",
                )?;
                let kind = ty.as_ref().and_then(|ty| {
                    crate::ValueKind::named(value_type(&compact(ty)).trim_end_matches('?'))
                });
                self.at(node).ensure(
                    kind == Some(resolved.kind()),
                    "Native codec is incompatible with the declared type",
                )?;
            }
            entries.push(self.literal(node, Some("@codec"), codec));
        }
        let expression = expressions(node).next();
        if let Some(expr) = &expression {
            let mut entry = self.value(expr, None)?;
            if ty
                .as_ref()
                .is_some_and(|ty| matches!(compact(ty).trim_end_matches('?'), "Number" | "Angle"))
                && let PropExpr::Literal(UiValue::I64(value)) = entry.value
                && value.unsigned_abs() <= 1 << 53
            {
                entry.value = PropExpr::Literal(UiValue::F64(value as f64));
            }
            if tag == "computed" && matches!(entry.value, PropExpr::Literal(_)) {
                entry.value = PropExpr::NativeExpression(expr.text().into());
            }
            entries.push(entry);
        }
        if let Some(ty) = ty {
            let text = compact(&ty);
            if matches!(tag.as_str(), "param" | "state" | "computed") {
                entries.push(self.literal(&ty, Some("type"), value_type(&text)));
            } else if tag == "extern" {
                entries.push(self.literal(&ty, None, value_type(&text).trim_end_matches('?')));
                if text.ends_with('?') {
                    entries.push(self.literal(&ty, Some("@nullable"), true));
                }
            }
        }
        if tag == "param" && expression.is_none() {
            entries.push(self.literal(node, Some("required"), true));
        }
        if directive(node, "read-only").is_some() {
            entries.push(self.literal(node, Some("read-only"), true));
        }
        if tag == "param"
            && let Some(inout) = directive(node, "inout")
        {
            entries.push(self.literal(&inout, Some("inout"), true));
            if child(&self.get(&inout, K::DirectivePayload)?, K::DirectiveField)
                .is_some_and(|field| tokens(&field).any(|token| token.text() == "true"))
            {
                self.at(&inout).ensure(
                    expression.is_none(),
                    "required write route cannot have a default",
                )?;
                entries.push(self.literal(&inout, Some("inout-required"), true));
            }
        }
        Ok(self.node(node, tag, entries, Vec::new()))
    }
}

pub(crate) fn value_type(name: &str) -> String {
    let (base, suffix) = name
        .strip_suffix('?')
        .map_or((name, ""), |base| (base, "?"));
    let kind = match base.split('<').next().unwrap_or(base) {
        "Bool" => "bool",
        "Int" => "int",
        "u64" => "u64",
        "Number" | "Angle" | "Duration" => "float",
        "Action" => "action",
        "String" | "Enum" | "Filter" | "Role" | "PartName" | "NodeRef" => "string",
        "Length" => "length",
        "Color" => "color",
        "Vec2" => "vec2",
        "Vec3" => "vec3",
        "Vec4" => "vec4",
        "Texture" => "texture",
        "List" => "list",
        "Map" => "object",
        "Value" | "RowKey" => "any",
        "Material" => "int",
        _ => "object",
    };
    format!("{kind}{suffix}")
}

fn children(node: &SyntaxNode, kind: K) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children().filter(move |child| child.kind() == kind)
}

fn child(node: &SyntaxNode, kind: K) -> Option<SyntaxNode> {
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
                | K::Theme
                | K::LayerBlock
                | K::SharedStyle
                | K::InlineStyle
                | K::Recipe
                | K::RecipeCase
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
                | K::PackSpread
                | K::StandaloneBlock
                | K::StandaloneLeaf
                | K::SetOp
                | K::EmitOp
                | K::IfHandler
        )
    })
}

fn expressions(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children()
        .filter(|child| Expr::cast(child.clone()).is_some())
}

fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

fn has_token(node: &SyntaxNode, kind: K) -> bool {
    tokens(node).any(|token| token.kind() == kind)
}

fn strings(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    tokens(node).filter(|token| matches!(token.kind(), K::String | K::Raw))
}

fn compact(node: &SyntaxNode) -> String {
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

fn span(file_id: u32, range: TextRange) -> SourceSpan {
    SourceSpan {
        file_id,
        start: range.start as usize,
        len: (range.end - range.start) as usize,
    }
}
