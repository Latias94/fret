use std::collections::BTreeMap;

use fret_data::schema::{DescriptorCatalog, OutputVisibility, TagDescriptor};
use fret_syntax::{SyntaxKind as K, SyntaxNode};

use super::index::{ancestor, child, identifier, key, name, selector_name, trimmed};
use super::*;
use crate::native::catalog::{
    TagScope, canonical_descriptor_property, general_descriptor_properties,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NativeCompletionKind {
    Tag,
    Property,
    Port,
    Part,
    Event,
    Output,
    Directive,
    Symbol(NativeSymbolKind),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeCompletion {
    pub label: String,
    pub kind: NativeCompletionKind,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeHover {
    pub span: NativeSpan,
    pub contents: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DescriptorSiteKind {
    Tag,
    Property,
    Event,
    Part,
    PublicPart,
    Output,
    Directive,
}

#[derive(Clone, Debug)]
pub(crate) struct DescriptorSite {
    pub kind: DescriptorSiteKind,
    pub name: String,
    pub owner: String,
    pub range: fret_syntax::TextRange,
    pub context: ByteSpan,
    pub container: Option<ByteSpan>,
    pub binding_write: bool,
    pub directive_owner: Option<&'static str>,
}

pub(super) const DIRECTIVES: &[&str] = &[
    "anchor",
    "branch",
    "host-path",
    "host-action",
    "read-only",
    "secret",
    "codec",
    "inout",
    "forward",
    "part",
    "export-part",
    "visual-from",
    "class",
    "a11y",
    "focus",
    "shortcut",
    "anchor-to",
    "theme",
    "tokens",
    "when",
    "transition",
    "cue",
    "animation",
    "virtual",
    "container",
    "input-seat",
    "material",
    "story",
];

fn parent_tag(node: &SyntaxNode) -> Option<String> {
    for parent in std::iter::successors(node.parent(), |parent| parent.parent()) {
        match parent.kind() {
            K::Node => return name(parent),
            K::SharedStyle | K::InlineStyle => {
                let mut selectors = parent
                    .children()
                    .filter(|child| child.kind() == K::Selector);
                if let Some(selector) = selectors.next() {
                    if selectors.next().is_none() {
                        return selector_name(&selector);
                    }
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

fn directive_owner(node: &SyntaxNode) -> Option<&'static str> {
    let mut parent = node.parent()?;
    if parent.kind() == K::Block {
        parent = parent.parent()?;
    }
    match parent.kind() {
        K::Module => Some("module"),
        K::Node => Some("node"),
        K::SharedStyle | K::InlineStyle => Some("style"),
        K::Template => Some("template"),
        K::Theme => Some("theme"),
        K::Param => Some("param"),
        K::Extern => Some("extern"),
        K::State => Some("state"),
        K::Action => Some("action"),
        K::Consume => Some("consume"),
        K::Slot => Some("slot"),
        K::Pack => Some("pack"),
        K::NodeArm | K::IfNode => Some("arm"),
        K::ForNode if super::index::direct_tokens(parent).any(|token| token.text() == "in") => {
            Some("for")
        }
        K::ForNode => Some("virtual_for"),
        K::Recipe => Some("recipe"),
        K::RecipeCase => Some("case"),
        K::Keyframes => Some("keyframes"),
        K::Keymap => Some("keymap"),
        _ => None,
    }
}

fn handle_owner(index: &NativeDocumentIndex, reference: &SyntaxNode) -> Option<String> {
    let token = identifier(reference, 0)?;
    let scope = ancestor(reference, K::Template).map(|node| bytes(node.range()));
    let root = index.parse.root();
    let mut candidates = root
        .descendants()
        .filter(|node| node.kind() == K::Node)
        .filter(|node| ancestor(node, K::Template).map(|node| bytes(node.range())) == scope)
        .filter(|node| {
            child(node, K::Ref)
                .and_then(|node| identifier(&node, 0))
                .is_some_and(|handle| handle.text() == token.text())
        });
    let owner = name(&candidates.next()?)?;
    candidates.next().is_none().then_some(owner)
}

fn part_owner(node: &SyntaxNode, catalog: &DescriptorCatalog, scope: &TagScope) -> Option<String> {
    // A part is attached to a placement scope, often a primitive child of a
    // control. The nearest registered control with a part table supplies it.
    std::iter::successors(node.parent(), |parent| parent.parent())
        .filter(|parent| parent.kind() == K::Node)
        .filter_map(name)
        .find(|name| {
            scope
                .resolve(catalog, name)
                .ok()
                .flatten()
                .is_some_and(|tag| !tag.parts.is_empty())
        })
}

impl NativeDocumentIndex {
    pub(crate) fn descriptor_sites(
        &self,
        catalog: &DescriptorCatalog,
        scope: &TagScope,
    ) -> Vec<DescriptorSite> {
        use DescriptorSiteKind as D;
        let mut sites = Vec::new();
        for node in self.parse.root().descendants() {
            if ancestor(&node, K::ErrorNode).is_some() || ancestor(&node, K::OpaqueTree).is_some() {
                continue;
            }
            let context = bytes(node.range());
            let container = node.parent().map(|node| bytes(node.range()));
            let binding_write = matches!(node.kind(), K::Property | K::Actual)
                && child(&node, K::Binding).is_some_and(|binding| {
                    super::index::direct_tokens(&binding).any(|token| token.kind() == K::Bind)
                });
            let mut push_key = |key: SyntaxNode, kind, owner: String, context| {
                let (text, range) = trimmed(&key);
                sites.push(DescriptorSite {
                    kind,
                    name: text.to_owned(),
                    owner,
                    range,
                    context,
                    container,
                    binding_write,
                    directive_owner: if kind == D::Directive {
                        directive_owner(&node)
                    } else {
                        None
                    },
                });
            };
            match node.kind() {
                K::Node => {
                    if let (Some(head), Some(owner)) = (child(&node, K::Name), name(&node)) {
                        push_key(head, D::Tag, owner, context);
                    }
                }
                K::Selector | K::FlatSelector => {
                    if let Some(owner) = selector_name(&node) {
                        let mut names = node
                            .children()
                            .filter(|child| child.kind() == K::SelectorName);
                        if let Some(first) = names.next() {
                            let start = trimmed(&first).1.start;
                            let end = names
                                .last()
                                .map_or_else(|| trimmed(&first).1.end, |last| trimmed(&last).1.end);
                            sites.push(DescriptorSite {
                                kind: D::Tag,
                                name: owner.clone(),
                                owner,
                                range: fret_syntax::TextRange::new(start, end),
                                context,
                                container,
                                binding_write: false,
                                directive_owner: None,
                            });
                        }
                    }
                }
                K::Property | K::On => {
                    if let (Some(key), Some(owner)) = (key(&node), parent_tag(&node)) {
                        push_key(
                            key,
                            if node.kind() == K::On {
                                D::Event
                            } else {
                                D::Property
                            },
                            owner,
                            context,
                        );
                    }
                }
                K::Actual => {
                    if child(&node, K::Binding).is_some()
                        && let (Some(token), Some(owner)) =
                            (identifier(&node, 0), parent_tag(&node))
                    {
                        sites.push(DescriptorSite {
                            kind: D::Property,
                            name: token.text().to_owned(),
                            owner,
                            range: token.range(),
                            context,
                            container,
                            binding_write,
                            directive_owner: None,
                        });
                    }
                }
                K::PartTail => {
                    if let (Some(key), Some(owner)) =
                        (key(&node), node.parent().and_then(selector_name))
                    {
                        push_key(key, D::PublicPart, owner, context);
                    }
                }
                K::DirectiveAttachment | K::StandaloneBlock | K::StandaloneLeaf => {
                    let Some(head) = key(&node) else {
                        continue;
                    };
                    let directive = trimmed(&head).0;
                    push_key(
                        head.clone(),
                        D::Directive,
                        parent_tag(&node).unwrap_or_default(),
                        context,
                    );
                    let Some(payload) = child(&node, K::DirectivePayload) else {
                        continue;
                    };
                    match directive {
                        "part" => {
                            if let (Some(key), Some(owner)) =
                                (key(&payload), part_owner(&node, catalog, scope))
                            {
                                push_key(key, D::Part, owner, bytes(payload.range()));
                            }
                        }
                        "visual-from" => {
                            if let Some(owner) = child(&payload, K::Ref)
                                .and_then(|reference| handle_owner(self, &reference))
                            {
                                for key in payload
                                    .children()
                                    .filter(|child| child.kind() == K::SurfaceKey)
                                {
                                    push_key(key, D::Output, owner.clone(), bytes(payload.range()));
                                }
                                // Even with no output key yet, retain the source's output context.
                                if !payload
                                    .children()
                                    .any(|child| child.kind() == K::SurfaceKey)
                                {
                                    sites.push(DescriptorSite {
                                        kind: D::Output,
                                        name: String::new(),
                                        owner,
                                        range: fret_syntax::TextRange::new(
                                            payload.range().end,
                                            payload.range().end,
                                        ),
                                        context: bytes(payload.range()),
                                        container,
                                        binding_write: false,
                                        directive_owner: None,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        sites
    }
}

fn complete_tag_members(
    result: &mut Vec<NativeCompletion>,
    tag: &TagDescriptor,
    site: Option<DescriptorSiteKind>,
) {
    use DescriptorSiteKind as D;
    use NativeCompletionKind as C;
    let mut add = |label: &str, kind, detail: String| {
        result.push(NativeCompletion {
            label: label.to_owned(),
            kind,
            detail,
        })
    };
    if site.is_none() || site == Some(D::Property) {
        for property in tag.properties.iter().chain(general_descriptor_properties()) {
            add(
                &property.key,
                C::Property,
                format!("{} ({:?})", property.kind, property.modes),
            );
        }
        for port in &tag.ports {
            add(
                &port.id,
                C::Port,
                format!(
                    "{:?} port: {} ({:?})",
                    port.phase, port.property, port.commit
                ),
            );
        }
    }
    if site.is_none() || site == Some(D::Part) {
        for part in &tag.parts {
            add(
                &part.id,
                C::Part,
                format!("{:?}; min {}, max {:?}", part.placement, part.min, part.max),
            );
        }
    }
    if site.is_none() || site == Some(D::PublicPart) {
        for part in &tag.public_parts {
            add(
                &part.key,
                C::Part,
                format!("Public part {} ({:?})", part.part, part.cardinality),
            );
        }
    }
    if site.is_none() || site == Some(D::Event) {
        for event in &tag.events {
            add(&event.key, C::Event, format!("{:?}", event.payload));
        }
    }
    if site.is_none() || site == Some(D::Output) {
        for output in &tag.outputs {
            if output.visibility == OutputVisibility::Public {
                add(
                    &output.key,
                    C::Output,
                    format!(
                        "{} from {} ({:?})",
                        output.kind, output.source, output.usage
                    ),
                );
            }
        }
    }
    if site.is_none() || site == Some(D::Directive) {
        for directive in &tag.directives {
            add(
                &directive.key,
                C::Directive,
                format!("{}; owners: {:?}", directive.payload, directive.owners),
            );
        }
    }
}

fn nearest_context(index: &NativeDocumentIndex, offset: usize) -> Option<SyntaxNode> {
    index
        .parse
        .root()
        .descendants()
        .filter(|node| covers(bytes(node.range()), offset))
        .last()
}

/// CST-context completion at a UTF-16 position. Recovered and missing nodes
/// contribute context but are never interpreted as newly authored declarations.
pub fn complete_native(
    index: &NativeDocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    position: Position,
) -> Vec<NativeCompletion> {
    let Some(offset) = index.byte_offset(position) else {
        return Vec::new();
    };
    use DescriptorSiteKind as D;
    use NativeCompletionKind as C;
    let mut result = Vec::new();
    let sites = index.descriptor_sites(catalog, scope);
    let site = sites
        .iter()
        .filter(|site| site.kind != D::Tag && covers(site.context, offset))
        .min_by_key(|site| {
            (
                site.context.end - site.context.start,
                usize::from(!covers(bytes(site.range), offset)),
            )
        });
    let context = nearest_context(index, offset);
    let owner = site
        .map(|site| site.owner.clone())
        .filter(|owner| !owner.is_empty())
        .or_else(|| {
            context.as_ref().and_then(|node| {
                if node.kind() == K::Node {
                    name(node).or_else(|| parent_tag(node))
                } else {
                    parent_tag(node)
                }
            })
        });
    if let Some(owner) = owner.as_deref()
        && let Ok(Some(tag)) = scope.resolve(catalog, owner)
    {
        complete_tag_members(&mut result, tag, site.map(|site| site.kind));
    }
    // A partially typed property may be parsed as a node head, and a missing
    // directive argument may have no SurfaceKey yet. Offer the enclosing control
    // table as well, taking context exclusively from the recovering tree.
    if let Some(node) = &context {
        for parent in std::iter::successors(Some(node), |node| node.parent())
            .filter(|node| node.kind() == K::Node)
        {
            if let Some(owner) = name(parent)
                && let Ok(Some(tag)) = scope.resolve(catalog, &owner)
            {
                complete_tag_members(&mut result, tag, None);
            }
        }
    }
    for tag in catalog.iter() {
        if scope
            .resolve(catalog, &tag.key)
            .ok()
            .flatten()
            .is_some_and(|resolved| resolved.package == tag.package)
        {
            result.push(NativeCompletion {
                label: tag.key.clone(),
                kind: C::Tag,
                detail: format!("{} (contract {})", tag.package, tag.contract),
            });
        }
        for (alias, package) in &scope.aliases {
            if package == &tag.package {
                result.push(NativeCompletion {
                    label: format!("{alias}::{}", tag.key),
                    kind: C::Tag,
                    detail: format!("{} (contract {})", tag.package, tag.contract),
                });
            }
        }
    }
    for directive in DIRECTIVES {
        result.push(NativeCompletion {
            label: (*directive).to_owned(),
            kind: C::Directive,
            detail: "Native directive".to_owned(),
        });
    }
    for symbol in index
        .symbols
        .iter()
        .filter(|symbol| covers(symbol.scope, offset))
    {
        result.push(NativeCompletion {
            label: symbol.name.clone(),
            kind: C::Symbol(symbol.kind),
            detail: format!("{:?}", symbol.kind),
        });
    }
    let mut unique = BTreeMap::new();
    for completion in result {
        unique
            .entry((completion.label.clone(), completion.kind))
            .or_insert(completion);
    }
    unique.into_values().collect()
}

pub(crate) fn member_detail(tag: &TagDescriptor, site: &DescriptorSite) -> Option<String> {
    use DescriptorSiteKind as D;
    match site.kind {
        D::Tag => Some(format!(
            "{}::{} (contract {})\nFocus: {}\nDigest: {}",
            tag.package,
            tag.key,
            tag.contract,
            tag.focus.owner,
            tag.digest()
        )),
        D::Property => canonical_descriptor_property(tag, &site.name).map(|prop| {
            let mut text = format!(
                "{}: {}{}\nBindings: {:?}",
                prop.key,
                prop.kind,
                if prop.nullable { "?" } else { "" },
                prop.modes
            );
            if let Some(port) = tag.ports.iter().find(|port| port.property == prop.key) {
                text.push_str(&format!(
                    "\n{:?} port {} (commit: {:?})",
                    port.phase, port.id, port.commit
                ));
            }
            text
        }),
        D::Part => tag
            .parts
            .iter()
            .find(|part| part.id == site.name)
            .map(|part| {
                format!(
                    "Part {} ({:?}; min {}, max {:?})",
                    part.id, part.placement, part.min, part.max
                )
            }),
        D::PublicPart => tag
            .public_parts
            .iter()
            .find(|part| part.key == site.name)
            .map(|part| {
                format!(
                    "Public part {} → {} ({:?})",
                    part.key, part.part, part.cardinality
                )
            }),
        D::Event => tag
            .events
            .iter()
            .find(|event| event.key == site.name)
            .map(|event| {
                format!(
                    "Event {} from {}: {:?}",
                    event.key, event.owner, event.payload
                )
            }),
        D::Output => tag
            .outputs
            .iter()
            .find(|output| output.key == site.name && output.visibility == OutputVisibility::Public)
            .map(|output| {
                format!(
                    "Output {}: {} from {} ({:?})",
                    output.key, output.kind, output.source, output.usage
                )
            }),
        D::Directive => tag
            .directives
            .iter()
            .find(|directive| directive.key == site.name)
            .map(|directive| {
                format!(
                    "@{}({})\nOwners: {:?}",
                    directive.key, directive.payload, directive.owners
                )
            }),
    }
}

/// Hover over an authored CST token or descriptor member, including in a damaged document.
pub fn hover_native(
    index: &NativeDocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    position: Position,
) -> Option<NativeHover> {
    hover_native_projection(
        &NativeProjection {
            index,
            imports: Default::default(),
        },
        &[],
        catalog,
        scope,
        position,
    )
}

/// Hover with the same visible template and descriptor projection used by diagnostics.
pub fn hover_native_projection(
    projection: &NativeProjection<'_>,
    documents: &[NativeProjection<'_>],
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    position: Position,
) -> Option<NativeHover> {
    let index = projection.index;
    let offset = index.byte_offset(position)?;
    if let Some(symbol) = index
        .symbols
        .iter()
        .find(|symbol| hits(symbol.span.bytes, offset))
    {
        return Some(NativeHover {
            span: symbol.span,
            contents: if symbol.kind == NativeSymbolKind::Template {
                resolve_projected_tag(projection, documents, catalog, scope, &symbol.name, offset)
                    .err()
                    .map_or_else(
                        || format!("Template {}", symbol.name),
                        |error| error.message,
                    )
            } else {
                format!("{:?} {}", symbol.kind, symbol.name)
            },
        });
    }
    for site in index
        .descriptor_sites(catalog, scope)
        .iter()
        .filter(|site| hits(bytes(site.range), offset))
    {
        let contents =
            match resolve_projected_tag(projection, documents, catalog, scope, &site.owner, offset)
            {
                Ok(Some(ProjectedTag::Descriptor(tag))) => member_detail(tag, site),
                Ok(Some(ProjectedTag::Template { index, symbol }))
                    if site.kind == DescriptorSiteKind::Tag =>
                {
                    Some(format!("Template {}", index.symbols()[symbol].name))
                }
                Err(error) if site.kind == DescriptorSiteKind::Tag => Some(error.message),
                _ => None,
            };
        if let Some(contents) = contents {
            return Some(NativeHover {
                span: index.span(site.range)?,
                contents,
            });
        }
        if site.kind == DescriptorSiteKind::Directive && DIRECTIVES.contains(&site.name.as_str()) {
            return Some(NativeHover {
                span: index.span(site.range)?,
                contents: format!("Native directive @{}", site.name),
            });
        }
    }
    for reference in index
        .references
        .iter()
        .filter(|reference| hits(reference.span.bytes, offset))
    {
        if reference.qualifier.is_none() {
            let mut declarations: Vec<_> = index
                .symbols
                .iter()
                .filter(|symbol| symbol.name == reference.name && covers(symbol.scope, offset))
                .collect();
            declarations.sort_by_key(|symbol| symbol.scope.end - symbol.scope.start);
            if let Some(symbol) = declarations.first() {
                return Some(NativeHover {
                    span: reference.span,
                    contents: format!("{:?} {}", symbol.kind, symbol.name),
                });
            }
        }
    }
    None
}
