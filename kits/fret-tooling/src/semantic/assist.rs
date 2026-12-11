use std::collections::BTreeMap;

use fret_data::schema::{DescriptorCatalog, OutputVisibility, TagDescriptor};
use fret_syntax::{BuiltinDirective, SyntaxKind as K, SyntaxNode, ast::AstNode as _};

use super::index::{ancestor, child, direct_tokens, identifier, key, name, trimmed};
use super::*;
use crate::catalog::{TagScope, canonical_descriptor_property, general_descriptor_properties};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CompletionKind {
    Tag,
    Property,
    Port,
    Part,
    Event,
    Output,
    Directive,
    Symbol(SymbolKind),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub kind: CompletionKind,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hover {
    pub span: Span,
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

fn parent_tag(node: &SyntaxNode) -> Option<String> {
    ancestor(node, K::Node).and_then(crate::parts::control_name)
}

fn directive_owner(node: &SyntaxNode) -> Option<&'static str> {
    let mut parent = node.parent()?;
    if parent.kind() == K::Directive {
        parent = parent.parent()?;
    }
    match parent.kind() {
        K::Module => Some("module"),
        K::Node | K::NodeBody => Some("node"),
        K::SkinBody | K::SkinLeafBody | K::WhenBlock | K::ModPartBody => Some("skin"),
        K::Component => Some("component"),
        K::Theme => Some("theme"),
        K::Param | K::SkinParam => Some("param"),
        K::Extern => Some("extern"),
        K::State => Some("state"),
        K::Action => Some("action"),
        K::Consume => Some("consume"),
        K::Slot => Some("slot"),
        K::NodeArm | K::IfNode | K::MatchNode => Some("arm"),
        K::ForNode => Some("for"),
        K::ForSource => Some("virtual_for"),
        K::Keyframes => Some("keyframes"),
        K::Keymap => Some("keymap"),
        _ => None,
    }
}

fn handle_owner(reference: &SyntaxNode) -> Option<String> {
    let token = identifier(reference, 0)?;
    let component = ancestor(reference, K::Component)?;
    let mut candidates = component.descendants().filter(|node| {
        node.kind() == K::Node
            && child(node, K::Ref)
                .and_then(|handle| identifier(&handle, 0))
                .is_some_and(|handle| handle.text() == token.text())
    });
    let owner = crate::parts::control_name(&candidates.next()?)?;
    candidates.next().is_none().then_some(owner)
}

impl DocumentIndex {
    pub(crate) fn descriptor_sites(
        &self,
        catalog: &DescriptorCatalog,
        scope: &TagScope,
    ) -> Vec<DescriptorSite> {
        use DescriptorSiteKind as D;
        let mut sites = Vec::new();
        for node in self.parse.root().descendants() {
            if ancestor(&node, K::ErrorNode).is_some() {
                continue;
            }
            let context = bytes(node.range());
            let container = ancestor(&node, K::Node).map(|node| bytes(node.range()));
            let binding_write = child(&node, K::Binding).is_some_and(|binding| {
                direct_tokens(&binding)
                    .any(|token| matches!(token.kind(), K::Bind | K::BindForward))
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
                K::Actual | K::Property => {
                    if let (Some(key), Some(owner)) = (key(&node), parent_tag(&node)) {
                        push_key(key, D::Property, owner, context);
                    }
                }
                K::On => {
                    if let (Some(event), Some(owner)) =
                        (child(&node, K::EventKey), parent_tag(&node))
                    {
                        push_key(event, D::Event, owner, context);
                    }
                }
                K::PartSpec | K::ExportPart | K::OverridePart | K::ModPart => {
                    let mut keys = node
                        .children()
                        .filter(|child| child.kind() == K::SurfaceKey);
                    let Some(part) = keys.next() else { continue };
                    let part = match node.kind() {
                        K::PartSpec | K::ExportPart => match keys.next() {
                            Some(forwarded) => forwarded,
                            None => {
                                if fret_syntax::ast::PartSpec::cast(node.clone())
                                    .is_some_and(|part| part.is_exported())
                                {
                                    continue;
                                }
                                if let Some(owner) = node
                                    .parent()
                                    .and_then(|parent| {
                                        crate::parts::part_control(parent, catalog, scope)
                                    })
                                    .and_then(|(owner, _)| crate::parts::control_name(&owner))
                                {
                                    push_key(part, D::Part, owner, context);
                                }
                                continue;
                            }
                        },
                        _ => part,
                    };
                    let owner = ancestor(&node, K::ModOverride)
                        .and_then(name)
                        .or_else(|| ancestor(&node, K::Node).and_then(name));
                    if let Some(owner) = owner {
                        push_key(part, D::PublicPart, owner, context);
                    }
                }
                K::DirectiveAttachment | K::DeclSuffix => {
                    let Some(head) = key(&node) else { continue };
                    push_key(
                        head,
                        D::Directive,
                        parent_tag(&node).unwrap_or_default(),
                        context,
                    );
                }
                K::PostfixField => {
                    if let Some(owner) = child(&node, K::Ref).and_then(|node| handle_owner(&node))
                        && let Some(member) = identifier(&node, 0)
                    {
                        sites.push(DescriptorSite {
                            kind: D::Output,
                            name: member.text().to_owned(),
                            owner,
                            range: member.range(),
                            context,
                            container,
                            binding_write: false,
                            directive_owner: None,
                        });
                    }
                }
                _ => {}
            }
        }
        sites
    }
}

fn complete_tag_members(
    result: &mut Vec<Completion>,
    tag: &TagDescriptor,
    site: Option<DescriptorSiteKind>,
) {
    use CompletionKind as C;
    use DescriptorSiteKind as D;
    let mut add = |label: &str, kind, detail: String| {
        result.push(Completion {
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
        for part in tag
            .parts
            .iter()
            .filter(|part| !crate::parts::is_implicit_root_part(part))
        {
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
        for directive in tag
            .directives
            .iter()
            .filter(|directive| BuiltinDirective::from_name(&directive.key).is_some())
        {
            add(
                &directive.key,
                C::Directive,
                format!("{}; owners: {:?}", directive.payload, directive.owners),
            );
        }
    }
}

fn nearest_context(index: &DocumentIndex, offset: usize) -> Option<SyntaxNode> {
    index
        .parse
        .root()
        .descendants()
        .filter(|node| covers(bytes(node.range()), offset))
        .last()
}

/// CST-context completion at a UTF-16 position. Recovered and missing nodes
/// contribute context but are never interpreted as newly authored declarations.
pub fn complete(
    index: &DocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    position: Position,
) -> Vec<Completion> {
    let Some(offset) = index.byte_offset(position) else {
        return Vec::new();
    };
    use CompletionKind as C;
    use DescriptorSiteKind as D;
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
            result.push(Completion {
                label: tag.key.clone(),
                kind: C::Tag,
                detail: format!("{} (contract {})", tag.package, tag.contract),
            });
        }
        for (alias, package) in &scope.aliases {
            if package == &tag.package {
                result.push(Completion {
                    label: format!("{alias}::{}", tag.key),
                    kind: C::Tag,
                    detail: format!("{} (contract {})", tag.package, tag.contract),
                });
            }
        }
    }
    for directive in BuiltinDirective::ALL {
        result.push(Completion {
            label: directive.name().to_owned(),
            kind: C::Directive,
            detail: "Fret directive".to_owned(),
        });
    }
    for symbol in index
        .symbols
        .iter()
        .filter(|symbol| covers(symbol.scope, offset))
    {
        result.push(Completion {
            label: symbol.name.clone(),
            kind: C::Symbol(symbol.kind),
            detail: format!("{:?}", symbol.kind),
        });
    }
    if context
        .as_ref()
        .is_some_and(|node| node.kind() == K::WhenBlock || ancestor(node, K::WhenBlock).is_some())
    {
        for pseudo in [
            "hover",
            "pressed",
            "focused",
            "focus_visible",
            "disabled",
            "readonly",
            "rtl",
            "selected",
            "checked",
            "indeterminate",
            "open",
            "active",
            "dragging",
            "drop_target",
            "invalid",
        ] {
            result.push(Completion {
                label: format!(".{pseudo}"),
                kind: C::Property,
                detail: "Visual pseudo-state".into(),
            });
        }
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
pub fn hover(
    index: &DocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    position: Position,
) -> Option<Hover> {
    hover_projection(
        &Projection {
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
pub fn hover_projection(
    projection: &Projection<'_>,
    documents: &[Projection<'_>],
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    position: Position,
) -> Option<Hover> {
    let index = projection.index;
    let offset = index.byte_offset(position)?;
    if let Some(symbol) = index
        .symbols
        .iter()
        .find(|symbol| hits(symbol.span.bytes, offset))
    {
        if symbol.kind == SymbolKind::SelectiveAlias
            && let Some(item) = index.imported_item(symbol.span.bytes, |from, path| {
                super::projection::imported_document(projection, documents, from, path)
            })
        {
            return Some(Hover {
                span: symbol.span,
                contents: symbol_detail(item.declaration.symbol()),
            });
        }
        return Some(Hover {
            span: symbol.span,
            contents: if symbol.kind == SymbolKind::Template {
                resolve_projected_tag(projection, documents, catalog, scope, &symbol.name, offset)
                    .err()
                    .map_or_else(|| symbol_detail(symbol), |error| error.message)
            } else {
                symbol_detail(symbol)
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
                    Some(symbol_detail(&index.symbols()[symbol]))
                }
                Err(error) if site.kind == DescriptorSiteKind::Tag => Some(error.message),
                _ => None,
            };
        if let Some(contents) = contents {
            return Some(Hover {
                span: index.span(site.range)?,
                contents,
            });
        }
        if site.kind == DescriptorSiteKind::Directive
            && BuiltinDirective::from_name(&site.name).is_some()
        {
            return Some(Hover {
                span: index.span(site.range)?,
                contents: format!("Fret directive @{}", site.name),
            });
        }
    }
    for reference in index
        .references
        .iter()
        .filter(|reference| hits(reference.span.bytes, offset))
    {
        if let Ok(Some((site, _))) = index.resolve_reference(reference, |from, path| {
            super::projection::imported_document(projection, documents, from, path)
        }) {
            return Some(Hover {
                span: reference.span,
                contents: symbol_detail(site.symbol()),
            });
        }
    }
    None
}

fn symbol_detail(symbol: &Symbol) -> String {
    let mut text = format!("{:?} {}", symbol.kind, symbol.name);
    if let Some(deprecation) = &symbol.deprecation {
        text.push_str("\n\n");
        text.push_str(&deprecation.markdown());
    }
    if let Some(docs) = &symbol.documentation {
        text.push_str("\n\n");
        text.push_str(docs);
    }
    text
}
