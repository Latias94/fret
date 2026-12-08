use std::fmt::Write as _;

use fret_data::{
    asset::AssetUri,
    schema::{
        DescriptorCatalog, Members, PayloadDescriptor, TagDescriptor, Type, TypeGraph, TypeId,
    },
};
use fret_syntax::{SyntaxKind as K, SyntaxNode};
use fret_tooling::{
    ByteSpan,
    catalog::{TagScope, canonical_descriptor_property},
    semantic::{CompletionKind, DocumentIndex, SymbolKind},
};
use tower_lsp_server::ls_types::CompletionItemKind as Item;

use crate::{
    index::Index,
    project::LinkedDocument,
    syntax::{
        ancestors, bytes, child, contains, context, declaration_name, has_export, identifiers,
        name, spelling, tokens,
    },
};

pub(crate) struct Candidate {
    pub(crate) label: String,
    pub(crate) detail: String,
    pub(crate) kind: Item,
    pub(crate) suffix: &'static str,
}

impl Candidate {
    pub(crate) fn new(label: impl Into<String>, kind: Item, detail: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            kind,
            suffix: "",
        }
    }
}

struct Declaration<'a> {
    document: &'a DocumentIndex,
    node: SyntaxNode,
}

pub(crate) struct Assist<'a> {
    pub(crate) index: &'a Index,
    pub(crate) uri: &'a AssetUri,
    pub(crate) document: &'a DocumentIndex,
    pub(crate) catalog: &'a DescriptorCatalog,
    pub(crate) scope: &'a TagScope,
    pub(crate) linked: Option<&'a LinkedDocument>,
}

impl Assist<'_> {
    fn visible(&self, byte: usize, kinds: &[K]) -> Vec<(String, Declaration<'_>)> {
        std::iter::once((None, self.document))
            .chain(self.index.visible_imports(self.uri, byte))
            .flat_map(|(alias, document)| {
                document
                    .parse()
                    .root()
                    .children()
                    .filter_map(move |node| {
                        if !kinds.contains(&node.kind())
                            || (document.uri() != self.document.uri() && !has_export(&node))
                        {
                            return None;
                        }
                        let (name, _) = declaration_name(&node)?;
                        let name = if let Some(alias) = &alias {
                            format!("{alias}::{name}")
                        } else {
                            name
                        };
                        Some((name, Declaration { document, node }))
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn find(&self, byte: usize, kinds: &[K], name: &str) -> Option<Declaration<'_>> {
        let mut matches = self
            .visible(byte, kinds)
            .into_iter()
            .filter(|(candidate, _)| candidate == name);
        let (_, first) = matches.next()?;
        if first.document.uri() == self.document.uri() {
            return Some(first);
        }
        matches.next().is_none().then_some(first)
    }

    fn tag(&self, owner: &str) -> Option<&TagDescriptor> {
        self.scope.resolve(self.catalog, owner).ok().flatten()
    }

    fn members(&self, owner: &str, byte: usize, kind: K) -> Vec<Candidate> {
        if let Some(template) = self.find(byte, &[K::Template], owner) {
            let members: Vec<_> = if kind == K::ExportPart {
                template
                    .node
                    .descendants()
                    .filter(|node| node.kind() == kind)
                    .collect()
            } else {
                template
                    .node
                    .children()
                    .filter(|node| node.kind() == kind)
                    .collect()
            };
            return members
                .iter()
                .filter_map(|node| {
                    let (label, _) = declaration_name(node)?;
                    let kind = match kind {
                        K::Event => Item::EVENT,
                        K::Param => Item::FIELD,
                        _ => Item::REFERENCE,
                    };
                    let mut choice = Candidate::new(label, kind, signature(node));
                    if node.kind() == K::Param {
                        choice.suffix = if tokens(node).any(|token| token.kind() == K::Bang) {
                            " <=> "
                        } else {
                            ": "
                        };
                    }
                    Some(choice)
                })
                .collect();
        }
        let Some(tag) = self.tag(owner) else {
            return Vec::new();
        };
        match kind {
            K::Event => event_choices(tag, "root").collect(),
            K::Slot => tag
                .slots
                .iter()
                .map(|slot| {
                    Candidate::new(&slot.id, Item::REFERENCE, format!("{:?} slot", slot.mode))
                })
                .collect(),
            K::ExportPart => tag
                .public_parts
                .iter()
                .map(|part| {
                    Candidate::new(
                        &part.key,
                        Item::REFERENCE,
                        format!("{:?} public part", part.cardinality),
                    )
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn owner(&self, node: &SyntaxNode) -> Option<String> {
        name(ancestors(node).find(|node| node.kind() == K::Node)?)
    }

    fn events(&self, on: &SyntaxNode, byte: usize) -> Vec<Candidate> {
        let mut nodes = ancestors(on).filter(|node| node.kind() == K::Node);
        let Some(owner) = nodes.next() else {
            return Vec::new();
        };
        let mut choices =
            name(owner).map_or_else(Vec::new, |name| self.members(&name, byte, K::Event));
        let part = owner
            .children()
            .filter(|node| node.kind() == K::DirectiveAttachment)
            .filter(|directive| {
                child(directive, K::SurfaceKey).is_some_and(|key| spelling(&key).0 == "part")
            })
            .find_map(|directive| child(&child(&directive, K::DirectivePayload)?, K::SurfaceKey));
        if let Some(part) = part {
            let part = spelling(&part).0;
            if let Some(tag) = nodes.filter_map(name).find_map(|owner| {
                self.tag(&owner).filter(|tag| {
                    tag.parts.iter().any(|candidate| {
                        candidate.placement != fret_data::schema::Placement::Root
                            && candidate.id == part
                    })
                })
            }) {
                choices.extend(event_choices(tag, part));
            }
        }
        choices
    }

    fn selector_owner(&self, part: &SyntaxNode) -> Option<String> {
        let selector = part.parent()?;
        if let Some(reference) = child(selector, K::Ref) {
            let handle = identifiers(&reference).next()?;
            let scope = ancestors(selector)
                .find(|node| node.kind() == K::Template)
                .cloned()
                .unwrap_or_else(|| self.document.parse().root());
            let mut owners = scope
                .descendants()
                .filter(|node| node.kind() == K::Node)
                .filter(|node| {
                    child(node, K::Ref)
                        .and_then(|node| identifiers(&node).next())
                        .is_some_and(|token| token.text() == handle.text())
                });
            let owner = name(&owners.next()?)?;
            return owners.next().is_none().then_some(owner);
        }
        let name = selector
            .children()
            .filter(|node| node.kind() == K::SelectorName)
            .map(|node| spelling(&node).0.to_owned())
            .collect::<Vec<_>>()
            .join("::");
        if name.is_empty() {
            self.owner(selector)
        } else {
            Some(name)
        }
    }

    fn facts(&self) -> Vec<SyntaxNode> {
        self.document
            .parse()
            .root()
            .descendants()
            .filter(|node| node.kind() == K::StyleFact)
            .collect()
    }

    pub(crate) fn general_completions(&self, byte: usize, replace: ByteSpan) -> Vec<Candidate> {
        let prefix = &self.document.source()[replace.start..byte];
        if prefix.starts_with('@') {
            return ["@style-facts", "@fact"]
                .map(|name| Candidate::new(name, Item::KEYWORD, "Directive"))
                .into();
        }
        let node = context(self.document, byte);
        if ancestors(&node).any(|node| node.kind() == K::TypeExpr) {
            return self
                .visible(byte, &[K::Enum, K::Struct])
                .into_iter()
                .map(|(name, declaration)| {
                    let kind = if declaration.node.kind() == K::Enum {
                        Item::ENUM
                    } else {
                        Item::STRUCT
                    };
                    Candidate::new(name, kind, signature(&declaration.node))
                })
                .collect();
        }
        self.visible(byte, &[K::Template])
            .into_iter()
            .filter(|(_, declaration)| declaration.document.uri() != self.document.uri())
            .map(|(name, declaration)| {
                Candidate::new(
                    name,
                    Item::CLASS,
                    format!("Template from {}", declaration.document.uri()),
                )
            })
            .collect()
    }

    pub(crate) fn completions(
        &self,
        byte: usize,
        replace: ByteSpan,
    ) -> Option<(ByteSpan, Vec<Candidate>)> {
        let root = context(self.document, byte);
        let ctx = |kind| ancestors(&root).find(|node| node.kind() == kind);
        let text = self.document.source();
        if let Some(query) = ctx(K::Query) {
            let range = argument(query, K::QueryOpen, K::RParen, byte)?;
            return Some((range, self.query_tokens(byte)));
        }
        if let Some(part) = ctx(K::PartTail)
            && let Some(replace) = argument(part, K::LParen, K::RParen, byte)
        {
            let choices = self
                .selector_owner(part)
                .map_or_else(Vec::new, |owner| self.members(&owner, byte, K::ExportPart));
            return Some((replace, choices));
        }
        let fact = ctx(K::DirectiveAttachment)
            .and_then(|directive| {
                (spelling(&child(directive, K::SurfaceKey)?).0 == "fact").then_some(())?;
                let payload = child(directive, K::DirectivePayload)?;
                let start = tokens(directive)
                    .find(|token| token.kind() == K::LParen)?
                    .range()
                    .end as usize;
                let end = tokens(&payload)
                    .find(|token| token.kind() == K::Comma)
                    .map_or(payload.range().end, |token| token.range().start)
                    as usize;
                (start <= byte && byte <= end).then_some(())
            })
            .or_else(|| argument(ctx(K::Attribute)?, K::LBracket, K::Eq, byte).map(|_| ()));
        if fact.is_some() {
            return Some((
                replace,
                self.facts()
                    .into_iter()
                    .filter_map(|node| {
                        Some(Candidate::new(
                            declaration_name(&node)?.0,
                            Item::FIELD,
                            self.detail(self.document, &node),
                        ))
                    })
                    .collect(),
            ));
        }
        if let Some(on) = ctx(K::On)
            && after_head(on, byte, "on")
        {
            return Some((replace, self.events(on, byte)));
        }
        if let Some(slot) = ctx(K::Slot)
            && after_head(slot, byte, "slot")
        {
            let choices = self
                .owner(slot)
                .map_or_else(Vec::new, |owner| self.members(&owner, byte, K::Slot));
            return Some((replace, choices));
        }
        if let Some(actuals) = ctx(K::Actuals)
            && ctx(K::Binding).is_none()
            && let Some(owner) = self.owner(actuals)
        {
            let existing = actuals
                .children()
                .filter_map(|actual| {
                    child(&actual, K::Binding)?;
                    identifiers(&actual).next()
                })
                .collect::<Vec<_>>();
            let candidates = self
                .members(&owner, byte, K::Param)
                .into_iter()
                .filter(|item| {
                    !existing.iter().any(|token| {
                        token.text() == item.label && !hits(bytes(token.range()), replace.start)
                    })
                })
                .collect::<Vec<_>>();
            if !candidates.is_empty() || self.find(byte, &[K::Template], &owner).is_some() {
                return Some((replace, candidates));
            }
        }
        if let Some(record) = ctx(K::RecordExpr)
            && !record
                .children()
                .filter(|node| node.kind() == K::RecordField && contains(node, byte))
                .any(|field| {
                    tokens(&field)
                        .any(|token| token.kind() == K::Colon && token.range().end as usize <= byte)
                })
            && let Some(declaration) = self.record_type(record, byte)
        {
            let choices = declaration
                .node
                .children()
                .filter(|node| node.kind() == K::Field)
                .filter_map(|field| {
                    let (label, _) = declaration_name(&field)?;
                    let exists = record.children().any(|item| {
                        item.kind() == K::RecordField
                            && !contains(&item, byte)
                            && identifiers(&item)
                                .next()
                                .is_some_and(|token| token.text() == label)
                    });
                    if exists {
                        return None;
                    }
                    let mut choice = Candidate::new(
                        label,
                        Item::FIELD,
                        self.detail(declaration.document, &field),
                    );
                    choice.suffix = ": ";
                    Some(choice)
                })
                .collect();
            return Some((replace, choices));
        }
        let qualifier = text[replace.start..byte]
            .rsplit_once("::")
            .map(|(qualifier, _)| qualifier);
        let expected = qualifier.or_else(|| {
            let value = ctx(K::NameExpr)?;
            let owner = value.parent()?;
            let ty = child(owner, K::TypeExpr)?;
            Some(
                self.document.source()[bytes(ty.range()).start..bytes(ty.range()).end]
                    .trim()
                    .trim_end_matches('?'),
            )
        });
        if let Some(expected) = expected
            && let Some(declaration) = self.find(byte, &[K::Enum], expected)
        {
            let candidates = declaration
                .node
                .children()
                .filter(|node| node.kind() == K::EnumCase)
                .filter_map(|case| {
                    let (label, _) = declaration_name(&case)?;
                    let payload = child(&case, K::TypeExpr);
                    let detail = self
                        .nominal_member(&declaration, &label)
                        .map_or_else(|| signature(&case), |ty| format!("{label}({ty})"));
                    let label = qualifier.map_or_else(
                        || label.clone(),
                        |qualifier| format!("{qualifier}::{label}"),
                    );
                    let mut choice = Candidate::new(label, Item::ENUM_MEMBER, detail);
                    if payload.is_some() && !text[replace.end..].starts_with('(') {
                        choice.suffix = "()";
                    }
                    Some(choice)
                })
                .collect();
            return Some((replace, candidates));
        }
        None
    }

    fn query_tokens(&self, byte: usize) -> Vec<Candidate> {
        std::iter::once((None, self.document))
            .chain(self.index.visible_imports(self.uri, byte))
            .flat_map(|(alias, document)| {
                document
                    .parse()
                    .root()
                    .descendants()
                    .filter_map(move |node| {
                        let local = document.uri() == self.document.uri();
                        if !matches!(node.kind(), K::TokenDefinition | K::TokenExport)
                            || (!local && node.kind() != K::TokenExport)
                        {
                            return None;
                        }
                        let block =
                            ancestors(&node).find(|node| node.kind() == K::StandaloneBlock)?;
                        let owner = block.parent()?;
                        if (local && !contains(owner, byte))
                            || (!local && owner.kind() != K::Module && !has_export(owner))
                        {
                            return None;
                        }
                        let (name, _) = declaration_name(&node)?;
                        let label = if let Some(alias) = &alias {
                            format!("{alias}::{name}")
                        } else {
                            name
                        };
                        Some(Candidate::new(label, Item::CONSTANT, signature(&node)))
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn record_type(&self, record: &SyntaxNode, byte: usize) -> Option<Declaration<'_>> {
        let parent = record.parent()?;
        if let Some(ty) = child(parent, K::TypeExpr) {
            return self.find(byte, &[K::Struct], spelling(&ty).0.trim_end_matches('?'));
        }
        if !matches!(parent.kind(), K::CallExpr | K::EmitOp) {
            return None;
        }
        let constructor = name(parent)?;
        if let Some((owner, case)) = constructor.rsplit_once("::")
            && let Some(enumeration) = self.find(byte, &[K::Enum], owner)
        {
            let member = enumeration
                .node
                .children()
                .filter(|node| node.kind() == K::EnumCase)
                .find(|node| declaration_name(node).is_some_and(|(name, _)| name == case))?;
            let payload = child(&member, K::TypeExpr)?;
            let ty = spelling(&payload).0.trim_end_matches('?');
            return self.find(byte, &[K::Struct], ty).or_else(|| {
                let (namespace, _) = owner.rsplit_once("::")?;
                self.find(byte, &[K::Struct], &format!("{namespace}::{ty}"))
            });
        }
        let action = self.find(byte, &[K::Action], &constructor)?;
        let payload = child(&action.node, K::TypeExpr)?;
        self.find(
            byte,
            &[K::Struct],
            spelling(&payload).0.trim_end_matches('?'),
        )
    }

    pub(crate) fn hover(&self, byte: usize) -> Option<(ByteSpan, String)> {
        let node = context(self.document, byte);
        for site in ancestors(&node) {
            if site.kind() == K::SurfaceKey
                && let Some(parent) = site.parent()
            {
                let (key, span) = spelling(site);
                if hits(span, byte) {
                    let is_fact = parent.kind() == K::Attribute
                        || (parent.kind() == K::DirectivePayload
                            && parent
                                .parent()
                                .and_then(|directive| child(directive, K::SurfaceKey))
                                .is_some_and(|key| spelling(&key).0 == "fact"));
                    if is_fact
                        && let Some(fact) = self.facts().into_iter().find(|fact| {
                            declaration_name(fact).is_some_and(|(name, _)| name == key)
                        })
                    {
                        return Some((span, self.detail(self.document, &fact)));
                    }
                    if parent.kind() == K::PartTail
                        && let Some(owner) = self.selector_owner(parent)
                        && let Some(member) = self
                            .members(&owner, byte, K::ExportPart)
                            .into_iter()
                            .find(|part| part.label == key)
                    {
                        return Some((span, member.detail));
                    }
                }
            }
            if site.kind() == K::RecordField
                && let Some(key) = identifiers(site).next()
            {
                let span = bytes(key.range());
                if hits(span, byte)
                    && let Some(record) = site.parent().filter(|node| node.kind() == K::RecordExpr)
                    && let Some(declaration) = self.record_type(record, byte)
                    && let Some(field) = declaration
                        .node
                        .children()
                        .filter(|node| node.kind() == K::Field)
                        .find(|field| {
                            declaration_name(field).is_some_and(|(name, _)| name == key.text())
                        })
                {
                    return Some((span, self.detail(declaration.document, &field)));
                }
            }
            if site.kind() == K::Name
                && let Some(owner) = site.parent().filter(|node| node.kind() == K::Node)
            {
                let (text, span) = spelling(site);
                if hits(span, byte)
                    && let Some(tag) = self.tag(text)
                {
                    return Some((span, descriptor_detail(tag, owner)));
                }
            }
            if site.kind() == K::Name
                && let Some((owner, member)) = spelling(site).0.rsplit_once("::")
                && let Some(declaration) = self.find(byte, &[K::Enum], owner)
                && let Some(case) = declaration
                    .node
                    .children()
                    .filter(|node| node.kind() == K::EnumCase)
                    .find(|node| declaration_name(node).is_some_and(|(name, _)| name == member))
            {
                let (_, span) = spelling(site);
                let mut detail = self.detail(declaration.document, &case);
                if let Some(ty) = self.nominal_member(&declaration, member) {
                    let _ = write!(detail, "\nPayload type: {ty}");
                }
                return Some((span, detail));
            }
            if matches!(site.kind(), K::Property | K::Actual)
                && let Some(owner) = self.owner(site)
            {
                let key = child(site, K::SurfaceKey);
                let (name, range) = if let Some(key) = &key {
                    let (name, range) = spelling(key);
                    (name.to_owned(), range)
                } else if let Some(token) = identifiers(site).next() {
                    (token.text().to_owned(), bytes(token.range()))
                } else {
                    continue;
                };
                if !hits(range, byte) {
                    continue;
                }
                if let Some(tag) = self.tag(&owner)
                    && let Some(property) = canonical_descriptor_property(tag, &name)
                {
                    let mut detail = format!(
                        "{}: {}{}\nBindings: {:?}\nEffects: {:?}",
                        property.key,
                        property.kind,
                        if property.nullable { "?" } else { "" },
                        property.modes,
                        property.effects
                    );
                    if let Some(default) = &property.default
                        && let Ok(value) = serde_json::to_string(default)
                    {
                        let _ = write!(detail, "\nDefault: {value}");
                    }
                    if let Some(port) = tag.ports.iter().find(|port| port.property == property.key)
                    {
                        let _ = write!(
                            detail,
                            "\n{:?} port {} (commit: {:?})",
                            port.phase, port.id, port.commit
                        );
                    }
                    return Some((range, detail));
                }
            }
            if matches!(
                site.kind(),
                K::Enum
                    | K::EnumCase
                    | K::Struct
                    | K::Field
                    | K::StyleFact
                    | K::Param
                    | K::Event
                    | K::Slot
                    | K::Out
                    | K::Let
                    | K::State
                    | K::Computed
                    | K::Extern
                    | K::Action
                    | K::TokenExport
                    | K::TokenDefinition
            ) && let Some((_, span)) = declaration_name(site)
                && hits(span, byte)
            {
                return Some((span, self.detail(self.document, site)));
            }
        }
        let reference = self
            .document
            .references()
            .iter()
            .find(|site| hits(site.span.bytes, byte))?;
        let location = self.index.symbol_at(self.uri, byte)?;
        let target = self.index.semantic(&location.uri)?;
        let node = context(target, location.span.start);
        let declaration = ancestors(&node)
            .find(|node| declaration_name(node).is_some_and(|(_, span)| span == location.span))?;
        (declaration.kind() != K::Template)
            .then(|| (reference.span.bytes, self.detail(target, declaration)))
    }

    fn type_at(&self, document: &DocumentIndex, node: &SyntaxNode) -> Option<(&TypeGraph, TypeId)> {
        let linked = self.linked?;
        let ty = linked.declaration_type(document.uri(), bytes(node.range()))?;
        Some((linked.module.type_graph(), ty))
    }

    fn detail(&self, document: &DocumentIndex, node: &SyntaxNode) -> String {
        let mut detail = declaration_detail(document, node);
        if let Some((graph, id)) = self.type_at(document, node)
            && let Some(ty) = type_label(graph, id)
        {
            let _ = write!(detail, "\nResolved type: {ty}");
        }
        detail
    }

    fn nominal_member(&self, declaration: &Declaration<'_>, member: &str) -> Option<String> {
        let (graph, ty) = self.type_at(declaration.document, &declaration.node)?;
        let (_, members) = graph.nominal_type(ty)?;
        let ty = match members {
            Members::Enum(cases) => cases.iter().find(|(label, _)| label == member)?.1?,
            Members::Struct(fields) => fields.iter().find(|(label, _, _)| label == member)?.1,
            Members::Tagged(_, cases) => cases.iter().find(|(label, _)| label == member)?.1,
        };
        type_label(graph, ty)
    }
}

fn event_choices<'a>(
    tag: &'a TagDescriptor,
    owner: &'a str,
) -> impl Iterator<Item = Candidate> + 'a {
    tag.events
        .iter()
        .filter(move |event| event.owner == owner)
        .map(|event| {
            let ty = match &event.payload {
                PayloadDescriptor::None {} => String::new(),
                PayloadDescriptor::Value { kind, nullable, .. } => {
                    format!("{kind}{}", if *nullable { "?" } else { "" })
                }
                PayloadDescriptor::Fields { fields } => fields
                    .iter()
                    .map(|field| {
                        let nullable = if field.nullable { "?" } else { "" };
                        format!("{}: {}{nullable}", field.name, field.kind)
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            Candidate::new(&event.key, Item::EVENT, format!("{}({ty})", event.key))
        })
}

fn descriptor_detail(tag: &TagDescriptor, node: &SyntaxNode) -> String {
    let mut detail = format!(
        "{}::{} (contract {})\nFocus: {}\nDigest: {}",
        tag.package,
        tag.key,
        tag.contract,
        tag.focus.owner,
        tag.digest()
    );
    let default = match tag.key.as_str() {
        "row" => Some("flex-direction: \"row\""),
        "col" => Some("flex-direction: \"column\""),
        "grid" => Some("display: \"grid\""),
        "spacer" => Some("flex-grow: 1"),
        _ => None,
    };
    if let Some(default) = default {
        let _ = write!(detail, "\nLayout default: {default}");
    }
    if let Some(positional) = &tag.positional
        && child(node, K::Actuals).is_some()
    {
        let _ = write!(detail, "\nPositional property: {positional}");
    }
    detail
}

fn type_label(graph: &TypeGraph, ty: TypeId) -> Option<String> {
    Some(match graph.get_type(ty)? {
        Type::Scalar(name, _) => name.to_string(),
        Type::Value => "Value".into(),
        Type::RowKey => "RowKey".into(),
        Type::NodeRef => "NodeRef".into(),
        Type::Auto => "auto".into(),
        Type::Size => "Size".into(),
        Type::TrackSize => "TrackSize".into(),
        Type::List(inner) => format!("List<{}>", type_label(graph, *inner)?),
        Type::Map(inner) => format!("Map<{}>", type_label(graph, *inner)?),
        Type::Record(fields) | Type::PayloadFields(fields) => fields
            .iter()
            .map(|(name, ty)| Some(format!("{name}: {}", type_label(graph, *ty)?)))
            .collect::<Option<Vec<_>>>()?
            .join(", "),
        Type::Nullable(inner) => format!("{}?", type_label(graph, *inner)?),
        Type::Action(Some(inner)) => format!("Action<{}>", type_label(graph, *inner)?),
        Type::Action(None) => "Action".into(),
        Type::Union(values) => values
            .iter()
            .map(|value| format!("{value:?}"))
            .collect::<Vec<_>>()
            .join(" | "),
        Type::Nominal(_) => graph.nominal_type(ty)?.0.to_owned(),
        Type::Consensus(inner) => format!("Consensus<{}>", type_label(graph, *inner)?),
    })
}

fn signature(node: &SyntaxNode) -> String {
    let text = spelling(node).0.trim_end_matches([';', ',']).trim_end();
    if let Some(body) = tokens(node).find(|token| token.kind() == K::LBrace)
        && matches!(node.kind(), K::Enum | K::Struct | K::Slot | K::Template)
    {
        return node.text()[..(body.range().start - node.range().start) as usize]
            .trim()
            .to_owned();
    }
    text.to_owned()
}

fn declaration_detail(document: &DocumentIndex, node: &SyntaxNode) -> String {
    let kind = format!("{:?}", node.kind());
    let name = declaration_name(node).map_or_else(String::new, |(name, _)| name);
    let mut detail = format!("{kind} {name}\n{}", signature(node));
    let start = spelling(node).1.start;
    let docs = document.source()[..start]
        .trim_end_matches([' ', '\t'])
        .lines()
        .rev()
        .take_while(|line| line.trim_start().starts_with("///"))
        .map(|line| line.trim_start().trim_start_matches("///").trim_start())
        .collect::<Vec<_>>();
    for line in docs.into_iter().rev() {
        let _ = write!(detail, "\n{line}");
    }
    detail
}

fn argument(node: &SyntaxNode, open: K, close: K, byte: usize) -> Option<ByteSpan> {
    let mut tokens = tokens(node);
    let start = tokens.find(|token| token.kind() == open)?.range().end as usize;
    let end = tokens
        .find(|token| token.kind() == close)
        .map_or(node.range().end as usize, |token| {
            token.range().start as usize
        });
    if byte < start || byte > end {
        return None;
    }
    let text = &node.text()[start - node.range().start as usize..end - node.range().start as usize];
    let trimmed_start = start + text.len() - text.trim_start().len();
    let trimmed_end = start + text.trim_end().len();
    Some(ByteSpan {
        start: trimmed_start.min(byte),
        end: trimmed_end.max(byte),
    })
}

fn after_head(node: &SyntaxNode, byte: usize, head: &str) -> bool {
    let mut tokens = tokens(node);
    let Some(first) = tokens.next() else {
        return false;
    };
    first.text() == head
        && (first.range().end as usize) < byte
        && tokens
            .find(|token| matches!(token.kind(), K::LParen | K::LBrace | K::Arrow))
            .is_none_or(|token| byte <= token.range().start as usize)
}

fn hits(span: ByteSpan, byte: usize) -> bool {
    span.start <= byte && byte < span.end
}

pub(crate) fn completion_kind(kind: CompletionKind) -> Item {
    match kind {
        CompletionKind::Tag | CompletionKind::Directive => Item::KEYWORD,
        CompletionKind::Property => Item::PROPERTY,
        CompletionKind::Port | CompletionKind::Part | CompletionKind::Output => Item::FIELD,
        CompletionKind::Event => Item::EVENT,
        CompletionKind::Symbol(SymbolKind::Template) => Item::CLASS,
        CompletionKind::Symbol(_) => Item::VARIABLE,
    }
}
