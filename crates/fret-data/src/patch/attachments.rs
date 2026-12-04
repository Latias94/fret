use fret_core::NodeId;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{CompiledModule, Desired};
use crate::blueprint::{Parsed, SpanCheck, invalid};
use crate::schema::{PartRole, TagDescriptor};
use crate::{BlueprintNode, SourceSpan};

const MAX_DECORATORS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Handle(pub usize, pub SmolStr);

#[derive(Debug, Clone)]
pub(super) struct Attachment {
    pub target: Handle,
    pub route: Option<SmolStr>,
    pub span: SourceSpan,
}

#[derive(Debug, Default)]
pub(super) struct Endpoint {
    pub handles: SmallVec<[Handle; 1]>,
    pub attachment: Option<Attachment>,
}

/// A descriptor-approved secondary relationship. Nodes retain their primary owners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoratorAttachment {
    pub decorator: NodeId,
    pub primary: NodeId,
    pub route: Option<SmolStr>,
}

#[derive(Debug, Default)]
pub(super) struct Topology {
    roots: FxHashMap<SourceSpan, SourceSpan>,
}

type VisibleHandles<'a> = FxHashMap<&'a str, Option<&'a BlueprintNode>>;

impl Topology {
    pub(super) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub(super) fn primary_site(&self, call: SourceSpan) -> Option<SourceSpan> {
        self.roots.get(&call).copied()
    }

    pub(super) fn compile(program: &CompiledModule) -> Parsed<Self> {
        let mut topology = Self::default();
        for template in program.source.declarations("template") {
            topology.check_block(
                program,
                &template.children,
                &FxHashMap::default(),
                &mut FxHashSet::default(),
            )?;
        }
        Ok(topology)
    }

    fn check_block<'a>(
        &mut self,
        program: &'a CompiledModule,
        nodes: &'a [BlueprintNode],
        enclosing: &VisibleHandles<'a>,
        claims: &mut FxHashSet<(SourceSpan, &'a str)>,
    ) -> Parsed<()> {
        let mut declared = VisibleHandles::default();
        for (node, _) in crate::lowering::types::block_handles(nodes) {
            let handle = node.text("@handle").expect("collected handle");
            declared
                .entry(handle)
                .and_modify(|site| *site = None)
                .or_insert(Some(node));
        }
        let mut visible = enclosing.clone();
        visible.extend(declared);
        for node in nodes {
            if let Some(target) = node.text("@attach-target") {
                let owner = visible
                    .get(target)
                    .ok_or_else(|| invalid(node.span, "unknown lexical attachment target"))?
                    .as_ref()
                    .ok_or_else(|| invalid(node.span, "ambiguous lexical attachment target"))?;
                let (site, primary) = root(program, owner, PartRole::Primary)?;
                let (decorator_site, decorator) = root(program, node, PartRole::Decorator)?;
                self.roots.insert(owner.span, site);
                self.roots.insert(node.span, decorator_site);
                node.span.ensure(
                    owner.span != node.span && owner.prop("@attach-target").is_none(),
                    "attachment target must own a primary",
                )?;
                if let Some(route) = node.text("@attach-route") {
                    let admits = |descriptor: &TagDescriptor, role| {
                        descriptor
                            .parts
                            .iter()
                            .any(|part| part.role == role && part.routes.contains(route))
                    };
                    node.span.ensure(
                        admits(&primary, PartRole::Primary)
                            && admits(&decorator, PartRole::Decorator),
                        "attachment route is outside the descriptor grants",
                    )?;
                    if node.prop("when").is_none() {
                        node.span.ensure(
                            claims.insert((owner.span, route)),
                            "conflicting exclusive attachment route",
                        )?;
                    }
                }
            }
        }
        for node in nodes {
            let conditional = node.prop("when").is_some() || super::is_flow(&node.tag);
            if conditional {
                self.check_block(program, &node.children, &visible, &mut claims.clone())?;
            } else {
                self.check_block(program, &node.children, &visible, claims)?;
            }
        }
        Ok(())
    }
}

fn root(
    program: &CompiledModule,
    node: &BlueprintNode,
    role: PartRole,
) -> Parsed<(SourceSpan, TagDescriptor)> {
    let mut pending = Vec::from([(node, 0)]);
    let mut result = None;
    while let Some((candidate, depth)) = pending.pop() {
        node.span
            .ensure(depth < 64, "attachment root exceeds the expansion limit")?;
        if candidate.tag == "use" {
            let name = program.template_name(candidate.span.file_id, candidate.name()?);
            let index = program
                .templates
                .get(&name)
                .and_then(super::Template::index)
                .ok_or_else(|| invalid(candidate.span, "unknown attachment template"))?;
            pending.extend(
                program.source.declarations[index]
                    .children
                    .iter()
                    .map(|node| (node, depth + 1)),
            );
            continue;
        }
        if let Some(descriptor) = program
            .custom_tag(&candidate.tag)
            .and_then(|tag| tag.authoring_descriptor())
        {
            let has_role = match role {
                PartRole::Primary => {
                    !descriptor
                        .parts
                        .iter()
                        .any(|part| part.role == PartRole::Decorator)
                        && descriptor
                            .parts
                            .iter()
                            .any(|part| part.role == PartRole::Primary)
                }
                PartRole::Decorator => descriptor
                    .parts
                    .iter()
                    .any(|part| part.role == PartRole::Decorator),
            };
            if has_role {
                node.span.ensure(
                    result.is_none(),
                    "attachment requires one unambiguous owner",
                )?;
                result = Some((candidate.span, descriptor));
            }
            continue;
        }
        pending.extend(candidate.children.iter().map(|node| (node, depth + 1)));
    }
    result.ok_or_else(|| invalid(node.span, "missing descriptor-approved attachment owner"))
}

pub(super) fn validate_candidate(nodes: &[Desired]) -> Parsed<()> {
    let mut pending = nodes.iter().collect::<Vec<_>>();
    let mut handles = FxHashMap::default();
    let mut attachments = Vec::new();
    let mut owner = 0;
    while let Some(node) = pending.pop() {
        if let Some(endpoint) = &node.attachment_endpoint {
            owner += 1;
            for handle in &endpoint.handles {
                node.node.span.ensure(
                    handles.insert(handle, owner).is_none(),
                    "ambiguous mounted attachment handle",
                )?;
            }
            attachments.extend(endpoint.attachment.as_ref());
        }
        pending.extend(&node.children);
    }
    let mut counts = FxHashMap::default();
    let mut claims = FxHashSet::default();
    for attachment in attachments {
        let Some(&owner) = handles.get(&attachment.target) else {
            continue;
        };
        let count = counts.entry(owner).or_insert(0);
        *count += 1;
        attachment
            .span
            .ensure(*count <= MAX_DECORATORS, "attachment limit exceeded")?;
        attachment.span.ensure(
            attachment
                .route
                .as_ref()
                .is_none_or(|route| claims.insert((owner, route))),
            "conflicting exclusive attachment route",
        )?;
    }
    Ok(())
}
