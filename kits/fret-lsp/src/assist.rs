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
    semantic::{CompletionKind, DocumentIndex, SymbolKind, SymbolSite, deprecation, documentation},
};
use tower_lsp_server::ls_types::CompletionItemKind as Item;

use crate::{
    actions::{Emission, Payload, Signature, field_key},
    index::Index,
    project::LinkedDocument,
    syntax::{
        ancestors, bytes, child, contains, context, declaration_name, identifiers, name, spelling,
        tokens,
    },
};

pub(crate) struct Candidate {
    pub(crate) label: String,
    pub(crate) detail: String,
    pub(crate) kind: Item,
    pub(crate) suffix: &'static str,
    pub(crate) documentation: Option<String>,
    pub(crate) deprecated: bool,
}

impl Candidate {
    pub(crate) fn new(label: impl Into<String>, kind: Item, detail: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            kind,
            suffix: "",
            documentation: None,
            deprecated: false,
        }
    }

    fn symbol(
        label: String,
        site: SymbolSite<'_>,
        index: &Index,
        linked: Option<&LinkedDocument>,
    ) -> Option<Self> {
        let node = site.syntax()?;
        let kind = completion_kind(CompletionKind::Symbol(site.symbol().kind));
        let mut item = Self::new(label, kind, signature(&node)).with_metadata(&node);
        if let Some(action) = Signature::read(site.index, &node) {
            let docs = item.documentation.get_or_insert_with(String::new);
            if !docs.is_empty() {
                docs.push_str("\n\n");
            }
            docs.push_str(&action.wire_documentation(index, linked));
        }
        Some(item)
    }

    fn with_metadata(mut self, node: &SyntaxNode) -> Self {
        self.documentation = documentation(node);
        if let Some(deprecation) = deprecation(node) {
            self.deprecated = true;
            let note = deprecation.markdown();
            self.documentation = Some(
                self.documentation
                    .map_or_else(|| note.clone(), |docs| format!("{note}\n\n{docs}")),
            );
        }
        self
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
    fn symbols(
        &self,
        byte: usize,
        kinds: impl Fn(SymbolKind) -> bool,
    ) -> Vec<(String, SymbolSite<'_>)> {
        let mut local = self
            .document
            .symbols()
            .iter()
            .enumerate()
            .filter(|(_, symbol)| {
                kinds(symbol.kind) && symbol.scope.start <= byte && byte <= symbol.scope.end
            })
            .map(|(id, symbol)| {
                (
                    symbol.name.clone(),
                    SymbolSite {
                        index: self.document,
                        id,
                    },
                )
            })
            .collect::<Vec<_>>();
        local.sort_by_key(|(_, site)| site.symbol().scope.end - site.symbol().scope.start);
        local.extend(
            self.index
                .imported_symbols(self.uri, byte)
                .into_iter()
                .filter(|item| kinds(item.declaration.symbol().kind))
                .map(|item| (item.spelling, item.declaration)),
        );
        local
    }

    fn choices(&self, byte: usize, kinds: impl Fn(SymbolKind) -> bool) -> Vec<Candidate> {
        self.symbols(byte, kinds)
            .into_iter()
            .filter_map(|(label, site)| Candidate::symbol(label, site, self.index, self.linked))
            .collect()
    }

    fn visible(&self, byte: usize, kinds: &[K]) -> Vec<(String, Declaration<'_>)> {
        self.symbols(byte, |kind| match kind {
            SymbolKind::Template => kinds.contains(&K::Template),
            SymbolKind::Enum => kinds.contains(&K::Enum),
            SymbolKind::Record => kinds.contains(&K::Struct),
            SymbolKind::Action => kinds.contains(&K::Action),
            _ => false,
        })
        .into_iter()
        .filter_map(|(name, site)| {
            Some((
                name,
                Declaration {
                    document: site.index,
                    node: site.syntax()?,
                },
            ))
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
                    let mut choice =
                        Candidate::new(label, kind, signature(node)).with_metadata(node);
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
        self.symbols(byte, |kind| kind != SymbolKind::SelectiveAlias)
            .into_iter()
            .filter(|(label, _)| label.starts_with(prefix))
            .filter_map(|(label, site)| Candidate::symbol(label, site, self.index, self.linked))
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
        if let Some(list) = ctx(K::ImportList) {
            let choices = list
                .parent()
                .and_then(|import| {
                    tokens(import).find(|token| matches!(token.kind(), K::String | K::Raw))
                })
                .into_iter()
                .flat_map(|path| self.index.import_candidates(self.uri, bytes(path.range())))
                .filter_map(|item| {
                    Candidate::symbol(item.spelling, item.declaration, self.index, self.linked)
                })
                .collect();
            return Some((replace, choices));
        }
        if let Some(emit) = ctx(K::EmitOp)
            && let Some(call) = Emission::read(emit)
            && let Some(choices) = self.action_completions(emit, &call, byte, replace)
        {
            return Some((replace, choices));
        }
        if ctx(K::TypeExpr).is_some() {
            return Some((replace, self.choices(byte, SymbolKind::is_type)));
        }
        if let Some(site) = ctx(K::Provide).or_else(|| ctx(K::Consume)) {
            let in_context_name = !tokens(site).any(|token| {
                token.range().end as usize <= replace.start
                    && (token.text() == "as" || matches!(token.kind(), K::Colon | K::Bind))
            });
            if in_context_name {
                return Some((
                    replace,
                    self.choices(byte, |kind| kind == SymbolKind::Context),
                ));
            }
        }
        if let Some(track) = ctx(K::Track)
            && tokens(track)
                .next()
                .is_some_and(|token| token.text() == "play")
            && !track
                .children()
                .any(|node| node.kind() == K::TrackField && node.range().start as usize <= byte)
        {
            return Some((
                replace,
                self.choices(byte, |kind| kind == SymbolKind::Keyframes),
            ));
        }
        if let Some(directive) = ctx(K::DirectiveAttachment).or_else(|| ctx(K::StandaloneLeaf))
            && let Some(key) = child(directive, K::SurfaceKey)
        {
            let field = ctx(K::DirectiveField).and_then(|node| child(node, K::SurfaceKey));
            let kind = match (spelling(&key).0, field.as_ref().map(|key| spelling(key).0)) {
                ("animation" | "exit", Some("frames") | None) => Some(SymbolKind::Keyframes),
                ("theme", Some("apply")) => Some(SymbolKind::Theme),
                _ => None,
            };
            if let Some(kind) = kind.filter(|_| byte >= key.range().end as usize) {
                return Some((replace, self.choices(byte, |symbol| symbol == kind)));
            }
        }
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
                    )
                    .with_metadata(&field);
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
                    let mut choice =
                        Candidate::new(label, Item::ENUM_MEMBER, detail).with_metadata(&case);
                    if payload.is_some() && !text[replace.end..].starts_with('(') {
                        choice.suffix = "()";
                    }
                    Some(choice)
                })
                .collect();
            return Some((replace, candidates));
        }
        if ctx(K::NameExpr).is_some() || ctx(K::CallExpr).is_some() {
            return Some((
                replace,
                self.choices(byte, |kind| kind.is_value() || kind == SymbolKind::Function),
            ));
        }
        None
    }

    fn query_tokens(&self, byte: usize) -> Vec<Candidate> {
        self.choices(byte, |kind| kind == SymbolKind::Token)
    }

    fn action_completions(
        &self,
        emit: &SyntaxNode,
        call: &Emission<'_>,
        byte: usize,
        replace: ByteSpan,
    ) -> Option<Vec<Candidate>> {
        let prefix = &self.document.source()[replace.start..byte];
        if after_head(emit, byte, "emit") && !prefix.starts_with("self::") {
            return Some(
                self.symbols(byte, |kind| kind == SymbolKind::Action || kind.is_value())
                    .into_iter()
                    .filter(|(label, _)| label.starts_with(prefix))
                    .filter_map(|(label, site)| {
                        Candidate::symbol(label, site, self.index, self.linked)
                    })
                    .collect(),
            );
        }
        let has_colon = call.argument_key_position(replace, byte)?;
        let site = call.target_at(self.index, self.document)?;
        let declaration = site.syntax()?;
        let action = Signature::read(site.index, &declaration)?;
        match &action.payload {
            Payload::Absent => Some(Vec::new()),
            Payload::Value(ty)
                if "null".starts_with(prefix)
                    && action.value_permits_null(self.index, self.linked, ty) =>
            {
                let mut candidates =
                    self.choices(byte, |kind| kind.is_value() || kind == SymbolKind::Function);
                let mut null = Candidate::new(
                    "null",
                    Item::VALUE,
                    format!("Explicit null · {}", spelling(ty).0),
                );
                null.documentation = Some(action.wire_documentation(self.index, self.linked));
                candidates.push(null);
                Some(candidates)
            }
            Payload::Value(_) => None,
            Payload::Fields(fields) => {
                let supplied = call
                    .supplied_keys()
                    .filter(|key| bytes(key.range()) != replace)
                    .collect::<Vec<_>>();
                Some(
                    fields
                        .iter()
                        .filter(|field| {
                            field.name.starts_with(prefix)
                                && !supplied.iter().any(|key| key.text() == field.name)
                        })
                        .map(|field| {
                            let mut item =
                                Candidate::new(&field.name, Item::FIELD, spelling(&field.ty).0);
                            item.suffix = if has_colon { "" } else { ": " };
                            item.documentation =
                                Some(action.field_documentation(self.index, self.linked, field));
                            item
                        })
                        .collect(),
                )
            }
        }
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
            if site.kind() == K::EmitOp
                && let Some(call) = Emission::read(site)
                && let span = spelling(&call.target).1
                && hits(span, byte)
                && let Some(target) = call.target_at(self.index, self.document)
                && let Some(declaration) = target.syntax()
            {
                return Some((span, self.detail(target.index, &declaration)));
            }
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
            if let Some(key) = field_key(site)
                && let span = bytes(key.range())
                && hits(span, byte)
                && let Some(emit) = site.parent().filter(|node| node.kind() == K::EmitOp)
                && let Some(call) = Emission::read(emit)
                && let Some(target) = call.target_at(self.index, self.document)
                && let Some(declaration) = target.syntax()
                && let Some(action) = Signature::read(target.index, &declaration)
                && let Payload::Fields(fields) = &action.payload
                && let Some(field) = fields.iter().find(|field| field.name == key.text())
            {
                let detail = format!(
                    "`{}: {}`\n\n{}",
                    field.name,
                    spelling(&field.ty).0,
                    action.wire_documentation(self.index, self.linked),
                );
                return Some((span, detail));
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
                && let Some(member) = identifiers(site).last()
                && hits(bytes(member.range()), byte)
                && let Some((owner, _)) = spelling(site).0.rsplit_once("::")
                && let Some(declaration) = self.find(byte, &[K::Enum], owner)
                && let Some(case) = declaration
                    .node
                    .children()
                    .filter(|node| node.kind() == K::EnumCase)
                    .find(|node| {
                        declaration_name(node).is_some_and(|(name, _)| name == member.text())
                    })
            {
                let mut detail = self.detail(declaration.document, &case);
                if let Some(ty) = self.nominal_member(&declaration, member.text()) {
                    let _ = write!(detail, "\nPayload type: {ty}");
                }
                return Some((bytes(member.range()), detail));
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
        }
        let (_, span) = self.index.site(self.uri, byte)?;
        let location = self.index.symbol_at(self.uri, byte)?;
        let target = self.index.semantic(&location.uri)?;
        let (id, symbol) = target
            .symbols()
            .iter()
            .enumerate()
            .find(|(_, symbol)| symbol.span.bytes == location.span)?;
        let site = SymbolSite { index: target, id };
        let node = site.syntax()?;
        Some((
            span,
            if symbol.kind == SymbolKind::TypeParameter {
                format!("Type parameter `{}`", symbol.name)
            } else {
                self.detail(target, &node)
            },
        ))
    }

    fn type_at(&self, document: &DocumentIndex, node: &SyntaxNode) -> Option<(&TypeGraph, TypeId)> {
        let linked = self.linked?;
        let ty = linked.declaration_type(document.uri(), bytes(node.range()))?;
        Some((linked.module.type_graph(), ty))
    }

    fn detail(&self, document: &DocumentIndex, node: &SyntaxNode) -> String {
        let mut detail = declaration_detail(node);
        if let Some((graph, id)) = self.type_at(document, node)
            && let Some(ty) = type_label(graph, id)
        {
            let _ = write!(detail, "\nResolved type: {ty}");
        }
        if let Some(action) = Signature::read(document, node) {
            let _ = write!(
                detail,
                "\n\n{}",
                action.wire_documentation(self.index, self.linked)
            );
        }
        if let Some(deprecation) = deprecation(node) {
            let _ = write!(detail, "\n\n{}", deprecation.markdown());
        }
        if let Some(docs) = documentation(node) {
            let _ = write!(detail, "\n\n{docs}");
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
        && matches!(
            node.kind(),
            K::Enum | K::Struct | K::Slot | K::Template | K::Theme | K::Keyframes
        )
    {
        return node.text()[..(body.range().start - node.range().start) as usize]
            .trim()
            .to_owned();
    }
    text.to_owned()
}

fn declaration_detail(node: &SyntaxNode) -> String {
    let kind = match node.kind() {
        K::ContextDecl => "Context".into(),
        K::FnDecl => "Function".into(),
        K::ConstDecl => "Constant".into(),
        K::TypeAlias => "Type alias".into(),
        kind => format!("{kind:?}"),
    };
    let name = declaration_name(node).map_or_else(String::new, |(name, _)| name);
    format!("{kind} {name}\n\n```fret\n{}\n```", signature(node))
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
        CompletionKind::Symbol(kind) => match kind {
            SymbolKind::Template => Item::CLASS,
            SymbolKind::Function | SymbolKind::Action => Item::FUNCTION,
            SymbolKind::Enum => Item::ENUM,
            SymbolKind::EnumCase => Item::ENUM_MEMBER,
            SymbolKind::Record => Item::STRUCT,
            SymbolKind::TypeParameter => Item::TYPE_PARAMETER,
            SymbolKind::TypeAlias => Item::CLASS,
            SymbolKind::Constant | SymbolKind::Token => Item::CONSTANT,
            SymbolKind::Theme | SymbolKind::Keyframes => Item::REFERENCE,
            _ => Item::VARIABLE,
        },
    }
}
