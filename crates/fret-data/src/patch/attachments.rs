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
    /// Node owning the decorator behavior.
    pub decorator: NodeId,
    /// Node owning the primary interaction.
    pub primary: NodeId,
    /// Exclusive secondary route claimed by the decorator, when applicable.
    pub route: Option<SmolStr>,
}

#[derive(Debug, Default)]
pub(super) struct Topology {
    roots: FxHashMap<SourceSpan, SmallVec<[SourceSpan; 2]>>,
}

type VisibleHandles<'a> = FxHashMap<&'a str, Option<&'a BlueprintNode>>;

impl Topology {
    pub(super) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub(super) fn owner_sites(&self, call: SourceSpan) -> &[SourceSpan] {
        self.roots.get(&call).map_or(&[], SmallVec::as_slice)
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
                let primary = roots(program, owner, PartRole::Primary)?;
                let decorator = roots(program, node, PartRole::Decorator)?;
                self.roots
                    .insert(owner.span, primary.iter().map(|site| site.span).collect());
                self.roots
                    .insert(node.span, decorator.iter().map(|site| site.span).collect());
                node.span.ensure(
                    owner.span != node.span,
                    "attachment target must own a primary",
                )?;
                let mut chain = FxHashSet::default();
                chain.insert(node.span);
                let mut ancestor = Some(*owner);
                while let Some(target) = ancestor {
                    node.span
                        .ensure(chain.insert(target.span), "cyclic decorator attachment")?;
                    ancestor = target
                        .text("@attach-target")
                        .and_then(|name| visible.get(name).copied().flatten());
                }
                if let Some(route) = node.text("@attach-route") {
                    let admits = |descriptor: &TagDescriptor, role| {
                        descriptor
                            .parts
                            .iter()
                            .any(|part| part.role == role && part.routes.contains(route))
                    };
                    node.span.ensure(
                        primary
                            .iter()
                            .all(|site| admits(&site.descriptor, PartRole::Primary))
                            && decorator
                                .iter()
                                .all(|site| admits(&site.descriptor, PartRole::Decorator)),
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

type Branches = SmallVec<[(u32, usize); 2]>;

struct OwnerSite {
    span: SourceSpan,
    descriptor: TagDescriptor,
    branches: Branches,
}

fn roots(program: &CompiledModule, node: &BlueprintNode, role: PartRole) -> Parsed<Vec<OwnerSite>> {
    let mut pending = vec![(node, 0, Branches::new())];
    let mut result: Vec<OwnerSite> = Vec::new();
    let mut next_chain: u32 = 0;
    while let Some((candidate, depth, branches)) = pending.pop() {
        node.span
            .ensure(depth < 64, "attachment root exceeds the expansion limit")?;
        let children = if candidate.tag == "use" {
            let name = program.template_name(candidate.span.file_id, candidate.name()?);
            let index = program
                .templates
                .get(&name)
                .and_then(super::Template::index)
                .ok_or_else(|| invalid(candidate.span, "unknown attachment template"))?;
            &program.source.declarations[index].children
        } else {
            let custom = program.custom_tag(&candidate.tag);
            if let Some(tag) =
                custom.or_else(|| crate::schema::builtin_tag(&candidate.tag).copied())
            {
                let descriptor = tag
                    .authoring_descriptor()
                    .unwrap_or_else(|| tag.descriptor("fret-data", 1, tag.tag));
                if descriptor.parts.iter().any(|part| part.role == role) {
                    node.span.ensure(
                        result.iter().all(|site| {
                            branches.iter().any(|&(chain, arm)| {
                                site.branches.iter().any(|&(other_chain, other_arm)| {
                                    chain == other_chain && arm != other_arm
                                })
                            })
                        }),
                        "attachment requires one unambiguous owner",
                    )?;
                    result.push(OwnerSite {
                        span: candidate.span,
                        descriptor,
                        branches,
                    });
                    continue;
                }
                if custom.is_some() {
                    continue;
                }
            }
            &candidate.children
        };
        if candidate.tag == "match" {
            let chain = next_chain;
            next_chain += 1;
            for (arm_index, child) in children.iter().enumerate() {
                let mut branches = branches.clone();
                if child.tag == "match-arm" {
                    branches.push((chain, arm_index));
                }
                pending.push((child, depth + 1, branches));
            }
            continue;
        }
        let mut chain = None;
        for (arm_index, child) in children.iter().enumerate() {
            let mut branches = branches.clone();
            match child.tag.as_str() {
                "if" => {
                    chain = Some(next_chain);
                    next_chain += 1;
                }
                "else-if" | "else" => {}
                _ => chain = None,
            }
            if let Some(chain) = chain {
                branches.push((chain, arm_index));
            }
            pending.push((child, depth + 1, branches));
        }
    }
    node.span.ensure(
        !result.is_empty(),
        "missing descriptor-approved attachment owner",
    )?;
    Ok(result)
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
            attachments.extend(
                endpoint
                    .attachment
                    .as_ref()
                    .map(|attachment| (owner, attachment)),
            );
        }
        pending.extend(&node.children);
    }
    let mut counts = FxHashMap::default();
    let mut claims = FxHashSet::default();
    let mut parents = FxHashMap::default();
    for (decorator, attachment) in attachments {
        let Some(&owner) = handles.get(&attachment.target) else {
            continue;
        };
        parents.insert(decorator, (owner, attachment.span));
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
    for &decorator in parents.keys() {
        let mut seen = FxHashSet::default();
        let mut current = decorator;
        while let Some(&(primary, span)) = parents.get(&current) {
            span.ensure(seen.insert(current), "cyclic decorator attachment")?;
            current = primary;
        }
    }
    Ok(())
}
