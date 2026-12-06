use std::collections::BTreeSet;

use fret_core::{NodeId, UiTree};
use rustc_hash::FxHashMap;
use smol_str::SmolStr;

use super::{CompiledModule, MountedBlueprint};
use crate::blueprint::{Parsed, SourceSpan, SpanCheck, fail, invalid};
use crate::motion::Effect;
use crate::schema::TagDescriptor;
use crate::{BlueprintEntry, BlueprintNode, UiBlueprint};

impl MountedBlueprint {
    /// Checks membership through the live authored subtree, stopping at attachment boundaries.
    pub fn owns_live_node(&self, tree: &UiTree, node: NodeId) -> bool {
        if self.tree_id() != tree.id() || tree.kind(node).is_none() {
            return false;
        }
        let mut current = node;
        while current != self.root() {
            if !self.is_live_node(current) {
                return false;
            }
            let Some(parent) = tree.parent(current) else {
                return false;
            };
            if self.tag(parent) == Some("host_slot") {
                return false;
            }
            current = parent;
        }
        true
    }

    /// Traverses only this mount's live authored parts and bindings.
    pub fn owned_subtree<'a>(
        &'a self,
        tree: &'a UiTree,
        root: NodeId,
    ) -> impl Iterator<Item = NodeId> + 'a {
        let mut pending = smallvec::SmallVec::<[NodeId; 8]>::new();
        if self.owns_live_node(tree, root) {
            pending.push(root);
        }
        std::iter::from_fn(move || {
            let node = pending.pop()?;
            if self.tag(node) != Some("host_slot") {
                pending.extend(
                    tree.children(node)
                        .iter()
                        .rev()
                        .copied()
                        .filter(|&child| self.is_live_node(child)),
                );
            }
            Some(node)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub component: SmolStr,
    pub name: SmolStr,
    pub scope_file: u32,
    pub invocation_scope: usize,
}

#[derive(Debug)]
pub(super) struct Forward<'a> {
    pub target: &'a str,
    pub endpoint: Endpoint,
}

#[derive(Debug, Default)]
pub(super) struct PublicParts {
    names: FxHashMap<SmolStr, FxHashMap<SmolStr, PublicPart>>,
}

#[derive(Debug, Clone)]
struct PublicPart {
    optional: bool,
    grants: BTreeSet<String>,
    tag: SmolStr,
}

struct Declaration {
    optional: bool,
    target: SmolStr,
    callee: Option<SmolStr>,
    grants: BTreeSet<String>,
    explicit_grants: Option<BTreeSet<String>>,
    tag: SmolStr,
    span: SourceSpan,
}

pub(super) fn exports(node: &BlueprintNode) -> impl Iterator<Item = (&str, &str, &BlueprintEntry)> {
    node.entries.iter().filter_map(|entry| {
        Some((
            entry.field().strip_prefix("@export-part:")?,
            entry.as_str()?,
            entry,
        ))
    })
}

impl PublicParts {
    pub(super) fn compile(program: &CompiledModule) -> Parsed<Self> {
        let mut declarations = FxHashMap::<(SmolStr, SmolStr), Declaration>::default();
        let mut descriptors = FxHashMap::<SmolStr, Option<TagDescriptor>>::default();
        for template in program.source.declarations("template") {
            let component = program.template_name(template.span.file_id, template.name()?);
            let mut pending: Vec<_> = template
                .children
                .iter()
                .map(|node| (node, false, false, None))
                .collect();
            while let Some((node, conditional, repeated, owner)) = pending.pop() {
                let tag = program.custom_tag(&node.tag);
                let descriptor = descriptors
                    .entry(node.tag.clone())
                    .or_insert_with(|| tag.and_then(|tag| tag.authoring_descriptor()));
                let child_owner =
                    if descriptor.is_some() || tag.is_some_and(|tag| tag.is_part_boundary()) {
                        Some(node.tag.as_str())
                    } else {
                        owner
                    };
                let conditional = conditional
                    || matches!(
                        node.tag.as_str(),
                        "if" | "else-if" | "else" | "match" | "slot"
                    )
                    || node.prop("when").is_some();
                for (name, target, entry) in exports(node) {
                    entry
                        .span
                        .ensure(!repeated, "public endpoint cannot prove its cardinality")?;
                    let callee = if node.tag == "use" {
                        Some(program.template_name(node.span.file_id, node.name()?))
                    } else {
                        entry.span.ensure(
                            name == target,
                            "direct public endpoint cannot forward a different name",
                        )?;
                        None
                    };
                    let mut grants: BTreeSet<_> = ["paint", "typography", "motion"]
                        .into_iter()
                        .map(String::from)
                        .collect();
                    if let Some(owner) = owner {
                        let attachment = if callee.is_some() {
                            target
                        } else {
                            node.text("part").unwrap_or("root")
                        };
                        let permitted = descriptors.get(owner).and_then(Option::as_ref).and_then(
                            |descriptor| {
                                style_grants(descriptor, name, attachment, callee.is_some())
                            },
                        );
                        if let Some(permitted) = permitted {
                            grants.retain(|group| permitted.contains(group));
                        }
                    }
                    let explicit_grants = entry
                        .annotation
                        .as_deref()
                        .filter(|value| *value != "auto")
                        .map(|value| {
                            value
                                .split(',')
                                .filter(|group| !group.is_empty())
                                .map(String::from)
                                .collect()
                        });
                    let declaration = Declaration {
                        optional: conditional,
                        target: target.into(),
                        callee,
                        grants,
                        explicit_grants,
                        tag: node.tag.clone(),
                        span: entry.span,
                    };
                    entry.span.ensure(
                        declarations
                            .insert((component.clone(), name.into()), declaration)
                            .is_none(),
                        "duplicate public endpoint",
                    )?;
                }
                let repeated = repeated || matches!(node.tag.as_str(), "for" | "virtual-for");
                pending.extend(
                    node.children
                        .iter()
                        .map(|child| (child, conditional, repeated, child_owner)),
                );
            }
        }
        let mut result = Self::default();
        for key in declarations.keys() {
            let mut pending = Vec::new();
            let mut seen = rustc_hash::FxHashSet::default();
            let mut next = key.clone();
            let mut resolved = loop {
                if let Some(part) = result.get(&next.0, &next.1) {
                    break part.clone();
                }
                let declaration = declarations.get(&next).ok_or_else(|| {
                    invalid(
                        declarations[key].span,
                        "forwarded part is not public on this callee",
                    )
                })?;
                declaration.span.ensure(
                    seen.insert(next.clone()),
                    "public endpoint forwarding cycle",
                )?;
                if let Some(callee) = &declaration.callee {
                    pending.push(next);
                    next = (callee.clone(), declaration.target.clone());
                } else {
                    let mut terminal = PublicPart {
                        optional: declaration.optional,
                        grants: declaration.grants.clone(),
                        tag: declaration.tag.clone(),
                    };
                    narrow_grants(&mut terminal.grants, declaration)?;
                    result
                        .names
                        .entry(next.0)
                        .or_default()
                        .insert(next.1, terminal.clone());
                    break terminal;
                }
            };
            for key in pending.into_iter().rev() {
                let declaration = &declarations[&key];
                narrow_grants(&mut resolved.grants, declaration)?;
                resolved.optional |= declaration.optional;
                result
                    .names
                    .entry(key.0)
                    .or_default()
                    .insert(key.1, resolved.clone());
            }
        }
        Ok(result)
    }

    pub(super) fn contains(&self, component: &str, name: &str) -> bool {
        self.get(component, name).is_some()
    }

    fn get(&self, component: &str, name: &str) -> Option<&PublicPart> {
        self.names.get(component)?.get(name)
    }

    pub(super) fn validate_style(
        &self,
        source: &UiBlueprint,
        component: &str,
        name: &str,
        node: &BlueprintNode,
        effect: Option<&Effect>,
    ) -> Parsed<()> {
        let part = &self.names[component][name];
        let allows = |property| {
            let property = super::canonical_property(&part.tag, property);
            part.grants.contains(super::style::property_group(property))
        };
        let allowed = match effect {
            None => allows(&node.tag),
            Some(Effect::Transition(..)) => part.grants.contains("motion") && allows(node.name()?),
            Some(Effect::Cue(..)) => part.grants.contains("cue"),
            Some(Effect::Layout(..)) => {
                part.grants.contains("motion") && part.grants.contains("layout")
            }
            Some(Effect::Animation(_, None) | Effect::Exit(None)) => part.grants.contains("motion"),
            Some(Effect::Animation(_, Some(_)) | Effect::Exit(Some(_))) => {
                let frames = node.require_arg(0)?;
                let reference = frames.require_text("expected keyframe name")?;
                let name = source.canonical_name(frames.span.file_id, reference);
                part.grants.contains("motion")
                    && source.declarations("keyframes").any(|definition| {
                        definition.name().is_ok_and(|declared| {
                            source.canonical_name(definition.span.file_id, declared) == name
                        }) && definition
                            .children
                            .iter()
                            .flat_map(|frame| &frame.children)
                            .all(|track| match track.tag.as_str() {
                                "cue" => part.grants.contains("cue"),
                                "emit" => part.grants.contains("action"),
                                property => allows(property),
                            })
                    })
            }
        };
        if !allowed {
            return fail(
                node.span,
                format!(
                    "public endpoint `{component}::part({name})` does not grant style property group for `{}`",
                    node.tag,
                ),
            );
        }
        Ok(())
    }
}

fn narrow_grants(grants: &mut BTreeSet<String>, declaration: &Declaration) -> Parsed<()> {
    grants.retain(|group| declaration.grants.contains(group));
    if let Some(explicit) = &declaration.explicit_grants {
        declaration.span.ensure(
            explicit.is_subset(grants),
            "public endpoint style groups exceed the available grants",
        )?;
        grants.retain(|group| explicit.contains(group));
    }
    Ok(())
}

fn style_grants(
    descriptor: &TagDescriptor,
    name: &str,
    target: &str,
    forwarding: bool,
) -> Option<BTreeSet<String>> {
    if let Some(exact) = descriptor
        .public_parts
        .iter()
        .find(|part| part.key == name && (forwarding || part.part == target))
    {
        return Some(exact.style_groups.clone());
    }
    let mut aliases = descriptor
        .public_parts
        .iter()
        .filter(|part| part.part == target);
    let first = aliases.next()?;
    Some(
        aliases.fold(first.style_groups.clone(), |mut grants, part| {
            grants.retain(|group| part.style_groups.contains(group));
            grants
        }),
    )
}
