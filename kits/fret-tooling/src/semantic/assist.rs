use std::collections::BTreeMap;

use fret_data::{
    asset::AssetUri,
    patch::CustomTagSpec,
    schema::{BUILTIN_TAGS, GENERAL_PROPS, PropType, canonical_property, property_kind},
};

use super::{
    Kind, Resolver, SemanticIndex,
    document::identifier_char,
    syntax::{Cursor, Field},
};
use crate::{ByteSpan, ProjectSchema, docs};

const DECLARATIONS: &[&str] = &[
    "action",
    "computed",
    "extern",
    "export",
    "import",
    "key-context",
    "keyframes",
    "keymap",
    "layer",
    "state",
    "style",
    "template",
    "theme",
    "tokens",
];
const FLOW: &[&str] = &[
    "computed", "consume", "else", "else-if", "for", "if", "on", "param", "provide", "slot",
    "state", "tokens", "use",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Tag,
    Property,
    Value,
    Template,
    Variable,
    Slot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub kind: CompletionKind,
    pub replace: ByteSpan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hover {
    pub text: String,
    pub span: ByteSpan,
}

impl SemanticIndex {
    pub fn completions(
        &self,
        uri: &AssetUri,
        byte: usize,
        tags: &[CustomTagSpec],
    ) -> Vec<Completion> {
        let Some(source) = self
            .source(uri)
            .filter(|source| source.text().is_char_boundary(byte))
        else {
            return Vec::new();
        };
        let cursor = Cursor::at(source.text(), byte);
        if cursor.hidden {
            return Vec::new();
        }
        let resolver = self.resolver(uri);
        let mut choices = BTreeMap::new();
        let mut replace = cursor.span;
        let mut prefix = cursor.prefix;
        let tag = cursor.header.tag();
        let style = cursor.style_target();
        if let Some((word, span)) = expression_word(&cursor, byte) {
            replace = span;
            prefix = word;
            resolver.variables(&mut choices, byte, word.starts_with('$'));
        } else if !cursor.quoted && prefix.starts_with('$') && !matches!(cursor.field, Field::Tag) {
            resolver.variables(&mut choices, byte, true);
        } else {
            match cursor.field {
                Field::Tag if let Some(target) = style => {
                    properties(&mut choices, target, tags);
                }
                Field::Tag => {
                    let parent = cursor.parents.last().map(|parent| parent.tag());
                    match parent {
                        None if cursor.header.start().is_some() => {
                            add(&mut choices, ["style", "template"], CompletionKind::Tag);
                        }
                        None => add(
                            &mut choices,
                            DECLARATIONS.iter().copied(),
                            CompletionKind::Tag,
                        ),
                        Some("theme") => add(
                            &mut choices,
                            ["import", "layer", "style", "tokens", "export"],
                            CompletionKind::Tag,
                        ),
                        Some("layer") => {
                            add(&mut choices, ["style", "export"], CompletionKind::Tag)
                        }
                        Some("tokens") => {}
                        _ => {
                            if let Some(parent) = parent.filter(|parent| is_element(parent, tags)) {
                                properties(&mut choices, parent, tags);
                            }
                            add(
                                &mut choices,
                                tags.iter().chain(BUILTIN_TAGS).map(|spec| spec.tag),
                                CompletionKind::Tag,
                            );
                            add(&mut choices, FLOW.iter().copied(), CompletionKind::Tag);
                        }
                    }
                }
                Field::Argument | Field::Value("row-template")
                    if tag == "use" || matches!(cursor.field, Field::Value(_)) =>
                {
                    add(
                        &mut choices,
                        resolver.names(Kind::Template, byte),
                        CompletionKind::Template,
                    );
                }
                Field::Argument if tag == "slot" => {
                    if let Some(template) = cursor
                        .parents
                        .last()
                        .filter(|parent| parent.tag() == "use")
                        .and_then(|parent| parent.first_argument())
                    {
                        add(
                            &mut choices,
                            resolver
                                .members(template, Kind::Slot, byte)
                                .into_iter()
                                .map(|(_, slot)| slot.name.as_str()),
                            CompletionKind::Slot,
                        );
                    } else {
                        add(&mut choices, ["default"], CompletionKind::Slot);
                    }
                }
                Field::Argument if tag == "set" => resolver.variables(&mut choices, byte, false),
                Field::Property
                    if cursor.header.first_argument().is_none()
                        && let Some(target) = cursor.property_node_target(tag, tags) =>
                {
                    values(&mut choices, &cursor, target, tag, tags, &resolver, byte);
                }
                Field::Property if !cursor.quoted => {
                    let prefix_kind = prefix.starts_with("bind:");
                    if tag == "use" {
                        if let Some(template) = cursor.header.first_argument() {
                            for (_, param) in resolver.members(template, Kind::Parameter, byte) {
                                let name = if prefix_kind {
                                    format!("bind:{}", param.name)
                                } else {
                                    param.name.clone()
                                };
                                choices.insert(name, CompletionKind::Property);
                            }
                        }
                        add(
                            &mut choices,
                            ["id", "key", "theme", "fallback", "when", "merge-props"],
                            CompletionKind::Property,
                        );
                    } else if let Some(props) = declaration_properties(tag) {
                        add(
                            &mut choices,
                            props.iter().copied(),
                            CompletionKind::Property,
                        );
                    } else if style.is_none() {
                        properties(&mut choices, tag, tags);
                        if prefix_kind {
                            choices = choices
                                .into_iter()
                                .map(|(name, kind)| (format!("bind:{name}"), kind))
                                .collect();
                        }
                    }
                    for used in cursor.header.properties() {
                        choices.remove(used);
                    }
                }
                Field::Value(property) => {
                    values(&mut choices, &cursor, tag, property, tags, &resolver, byte);
                }
                _ => {}
            }
        }
        choices
            .into_iter()
            .filter(|(label, _)| label.starts_with(prefix))
            .map(|(label, kind)| Completion {
                label,
                kind,
                replace,
            })
            .collect()
    }

    pub fn hover(
        &self,
        uri: &AssetUri,
        byte: usize,
        schema: &ProjectSchema,
        tags: &[CustomTagSpec],
    ) -> Option<Hover> {
        let source = self.source(uri)?;
        if !source.text().is_char_boundary(byte) {
            return None;
        }
        let resolver = self.resolver(uri);
        if let Some((_, site)) = self.site_at(uri, byte) {
            let resolved = resolver.resolve(site);
            let mut declarations = Vec::new();
            for location in &resolved.locations {
                let Some((doc, target)) = self.site_at(&location.uri, location.span.start) else {
                    continue;
                };
                let Some(node) = resolver.declaring_node(&location.uri, target) else {
                    continue;
                };
                if let Some(text) = docs::declaration_docs(
                    &doc.blueprint,
                    node,
                    &site.name,
                    doc.source.uri(),
                    site.kind == Kind::Token,
                ) {
                    declarations.push(text);
                }
            }
            if !declarations.is_empty() {
                declarations.dedup();
                return Some(Hover {
                    text: declarations.join("\n\n"),
                    span: resolved.span,
                });
            }
            if matches!(site.kind, Kind::Alias | Kind::Import)
                && let Some(target) = self.definitions(uri, byte).first()
            {
                return Some(Hover {
                    text: format!("import {}", target.uri.as_str()),
                    span: site.span,
                });
            }
        }
        let cursor = Cursor::at(source.text(), byte);
        if cursor.hidden || cursor.word.is_empty() {
            return None;
        }
        let tag = cursor.header.tag();
        let text = match cursor.field {
            Field::Tag => match cursor.property_node_target(cursor.word, tags) {
                Some(target) => docs::property_docs(target, cursor.word, tags),
                None => docs::symbol_docs(schema, cursor.word, tags),
            },
            Field::Property
                if cursor.header.first_argument().is_none()
                    && let Some(owner) = cursor.property_node_target(tag, tags) =>
            {
                value_docs(&cursor, owner, tag, schema, tags)
            }
            Field::Property if !cursor.quoted => docs::property_docs(tag, cursor.word, tags),
            Field::Value(property) => value_docs(&cursor, tag, property, schema, tags),
            _ => None,
        }?;
        Some(Hover {
            text,
            span: cursor.span,
        })
    }
}

impl Cursor<'_> {
    fn control<'a>(&self, tags: &'a [CustomTagSpec]) -> Option<&'a CustomTagSpec> {
        let skip =
            usize::from(self.header.tag() == "part" && matches!(self.field, Field::Property));
        self.parents.iter().rev().skip(skip).find_map(|parent| {
            tags.iter()
                .find(|tag| tag.tag == parent.tag() && !tag.parts().is_empty())
        })
    }

    fn style_target(&self) -> Option<&str> {
        let style = self
            .parents
            .iter()
            .rev()
            .find(|node| node.tag() == "style")?;
        Some(
            style
                .first_argument()
                .unwrap_or("")
                .trim()
                .split(['.', '#', ':', '['])
                .next()
                .filter(|value| *value != "*")
                .unwrap_or_default(),
        )
    }

    fn property_node_target(&self, property: &str, tags: &[CustomTagSpec]) -> Option<&str> {
        self.style_target().or_else(|| {
            let parent = self.parents.last()?.tag();
            (is_element(parent, tags)
                && !is_element(property, tags)
                && property_kind(parent, property, tags).is_some())
            .then_some(parent)
        })
    }

    fn expects_expression(&self) -> bool {
        let tag = self.header.tag();
        match self.field {
            Field::Value(property) => {
                property.starts_with("bind:")
                    || property == "when"
                    || tag == "for" && property == "in"
            }
            _ => {
                tag.starts_with("bind:")
                    || matches!(tag, "if" | "else-if")
                    || matches!(tag, "computed" | "provide" | "set")
                        && self.header.first_argument().is_some()
            }
        }
    }
}

fn is_element(tag: &str, tags: &[CustomTagSpec]) -> bool {
    tags.iter().chain(BUILTIN_TAGS).any(|spec| spec.tag == tag)
}

fn value_docs(
    cursor: &Cursor<'_>,
    tag: &str,
    property: &str,
    schema: &ProjectSchema,
    tags: &[CustomTagSpec],
) -> Option<String> {
    if property == "part" {
        let owner = cursor.control(tags)?;
        let part = owner.parts().iter().find(|part| part.name == cursor.word)?;
        Some(docs::part_docs(owner.tag, part))
    } else if cursor.word.starts_with('$') {
        docs::symbol_docs(schema, cursor.word, tags)
    } else if matches!(property_kind(tag, property, tags), Some(PropType::Enum(values)) if values.contains(&cursor.word))
    {
        docs::property_docs(tag, property, tags)
    } else {
        None
    }
}

impl Resolver<'_> {
    fn names(&self, kind: Kind, byte: usize) -> impl Iterator<Item = String> + '_ {
        self.declarations(kind, byte)
            .into_iter()
            .map(move |(projection, site)| self.visible_name(kind, projection, site))
    }

    fn variables(
        &self,
        choices: &mut BTreeMap<String, CompletionKind>,
        byte: usize,
        tokens_only: bool,
    ) {
        if !tokens_only {
            add(
                choices,
                self.names(Kind::Path, byte),
                CompletionKind::Variable,
            );
        }
        add(
            choices,
            self.names(Kind::Token, byte).map(|name| format!("${name}")),
            CompletionKind::Variable,
        );
        add(
            choices,
            self.palette_tokens().keys().map(|name| format!("${name}")),
            CompletionKind::Variable,
        );
        add(
            choices,
            crate::SEMANTIC_TOKENS.iter().map(|name| format!("${name}")),
            CompletionKind::Variable,
        );
    }
}

fn add(
    choices: &mut BTreeMap<String, CompletionKind>,
    labels: impl IntoIterator<Item = impl Into<String>>,
    kind: CompletionKind,
) {
    choices.extend(labels.into_iter().map(|label| (label.into(), kind)));
}

fn properties(choices: &mut BTreeMap<String, CompletionKind>, tag: &str, tags: &[CustomTagSpec]) {
    let canonical = |name: &'static str| canonical_property(tag, name);
    add(
        choices,
        GENERAL_PROPS.iter().map(|prop| canonical(prop.name)),
        CompletionKind::Property,
    );
    add(
        choices,
        tags.iter()
            .chain(BUILTIN_TAGS)
            .filter(|spec| tag.is_empty() || spec.tag == tag)
            .flat_map(CustomTagSpec::properties)
            .map(|prop| canonical(prop.name)),
        CompletionKind::Property,
    );
}

fn declaration_properties(tag: &str) -> Option<&'static [&'static str]> {
    match tag {
        "import" => Some(&["as"]),
        "extern" => Some(&["read-only"]),
        "param" => Some(&["default", "required", "type"]),
        "for" => Some(&["in", "item", "key"]),
        "theme" => Some(&["color-scheme", "high-contrast"]),
        "consume" => Some(&["as"]),
        "provide" => Some(&["writable"]),
        "state" => Some(&["type"]),
        _ => None,
    }
}

fn values(
    choices: &mut BTreeMap<String, CompletionKind>,
    cursor: &Cursor<'_>,
    target: &str,
    property: &str,
    tags: &[CustomTagSpec],
    resolver: &Resolver<'_>,
    byte: usize,
) {
    match property {
        "part" => {
            if let Some(owner) = cursor.control(tags) {
                add(
                    choices,
                    owner.parts().iter().map(|part| part.name),
                    CompletionKind::Value,
                );
            }
        }
        "class" => add(
            choices,
            resolver.names(Kind::Class, byte),
            CompletionKind::Value,
        ),
        _ => {
            match property_kind(target, property, tags) {
                Some(PropType::Enum(values)) => {
                    add(choices, values.iter().copied(), CompletionKind::Value)
                }
                Some(PropType::Bool) if !cursor.quoted => {
                    add(choices, ["#true", "#false"], CompletionKind::Value)
                }
                _ => {}
            }
            if !cursor.quoted {
                resolver.variables(choices, byte, true);
            }
        }
    }
}

fn expression_word<'a>(cursor: &Cursor<'a>, byte: usize) -> Option<(&'a str, ByteSpan)> {
    if !cursor.quoted {
        return None;
    }
    let mut before = cursor.prefix;
    let bare = cursor.expects_expression() && !cursor.word.trim_start().starts_with('{');
    let mut open = bare;
    let mut quote = None;
    while let Some(ch) = before.chars().next() {
        before = &before[ch.len_utf8()..];
        if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            } else if ch == '\\'
                && let Some(escaped) = before.chars().next()
            {
                before = &before[escaped.len_utf8()..];
            }
        } else {
            match ch {
                '{' | '}' if !bare && before.starts_with(ch) => before = &before[1..],
                '{' => open = true,
                '}' => open = false,
                '\'' | '"' if open => quote = Some(ch),
                _ => {}
            }
        }
    }
    if !open || quote.is_some() {
        return None;
    }
    let valid = |ch| identifier_char(ch) || matches!(ch, '.' | ':' | '$');
    let mut start = cursor
        .prefix
        .rmatch_indices(|ch| !valid(ch))
        .next()
        .map_or(0, |(at, ch)| at + ch.len());
    if !cursor.prefix[start..].starts_with('$')
        && let Some(minus) = cursor.prefix[start..].rfind('-')
    {
        start += minus + 1;
    }
    let prefix = &cursor.prefix[start..];
    let rest = &cursor.word[cursor.prefix.len()..];
    let end = rest.find(|ch| !valid(ch)).unwrap_or(rest.len());
    Some((
        prefix,
        ByteSpan {
            start: byte - prefix.len(),
            end: byte + end,
        },
    ))
}
