//! Checks registered part contracts against authored and mounted topology.

use std::collections::BTreeMap;
#[cfg(feature = "source")]
use std::collections::BTreeSet;

use fret_core::semantics::SemanticsRole;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::{
    SourceSpan,
    schema::{
        ControlAttachError, ControlAttachErrorKind, PartPlacement, PartRole, PartSpec, TagSpec,
    },
};

use super::{BundleError, FretBundle, MountedBundle, rom};

pub(super) fn wrapped_controller(
    bundle: &FretBundle,
    owner: &rom::Owner,
    tags: &[TagSpec],
) -> Option<TagSpec> {
    let controller = wrapper_name(bundle, owner)?;
    tags.iter().copied().find(|spec| {
        let tag = if spec.tag == "base_button" {
            "button"
        } else {
            spec.tag
        };
        protocol_name_matches(tag, controller)
    })
}

pub(super) fn wrapper_symbol(owner: &rom::Owner) -> Option<u32> {
    owner
        .children(0)
        .find(|(_, node)| node.tag == rom::WRAPS)
        .map(|(_, wraps)| wraps.symbol)
}

fn wrapper_name<'a>(bundle: &'a FretBundle, owner: &rom::Owner) -> Option<&'a str> {
    let symbol = wrapper_symbol(owner)?;
    bundle
        .string(symbol)?
        .rsplit_once("::")
        .map(|(_, name)| name)
}

fn protocol_name_matches(tag: &str, controller: &str) -> bool {
    let letters = |byte: &u8| !matches!(byte, b'_' | b'-');
    tag.bytes().filter(letters).eq(controller
        .bytes()
        .filter(letters)
        .map(|byte| byte.to_ascii_lowercase()))
}

pub(super) fn projected_part_role(spec: TagSpec, part: &str) -> Option<SemanticsRole> {
    spec.projections()
        .iter()
        .find_map(|projection| (projection.part?.0 == part).then_some(projection.role))
}

impl MountedBundle {
    pub(super) fn standalone_portal_role(&self, index: usize) -> Option<SemanticsRole> {
        let node = &self.nodes[index];
        if node.part_name.as_deref() != Some("content") {
            return None;
        }
        let owner = self
            .rom
            .owners
            .get(&self.instances.get(node.instance)?.owner)?;
        let name = wrapper_name(&self.bundle, owner)?;
        // A bundle can mount its authored anatomy without registering controllers.
        SemanticsRole::AUTHORED_NAMES.iter().find_map(|&role| {
            protocol_name_matches(role, name)
                .then(|| SemanticsRole::from_name(role))
                .flatten()
        })
    }
}

#[derive(Default)]
struct Anatomy<'a> {
    nodes: Vec<Site<'a>>,
    parts: BTreeMap<(usize, &'a str), SmallVec<[usize; 1]>>,
}

enum Attachment<'a> {
    Deferred,
    Admitted(Option<&'a str>),
}

struct Site<'a> {
    parent: Option<usize>,
    boundary: Option<usize>,
    part: Option<&'a str>,
    control: Option<TagSpec>,
    attachment: Option<Attachment<'a>>,
    deferred: bool,
    span: SourceSpan,
}

impl Site<'_> {
    fn projects(&self, part: &PartSpec) -> bool {
        part.role == PartRole::Decorator
            && matches!(
                self.attachment,
                Some(Attachment::Admitted(route))
                    if route.is_none_or(|route| part.routes.contains(&route))
            )
    }

    fn may_gain_projected_part(&self, part: &PartSpec) -> bool {
        part.role == PartRole::Decorator && matches!(self.attachment, Some(Attachment::Deferred))
    }
}

impl<'a> Anatomy<'a> {
    fn node(
        &mut self,
        parent: Option<usize>,
        part: Option<&'a str>,
        self_part: Option<&'a str>,
        control: Option<TagSpec>,
        attachment: Option<Attachment<'a>>,
        span: SourceSpan,
    ) -> usize {
        let index = self.nodes.len();
        let boundary = parent.and_then(|parent| self.nodes[parent].boundary);
        if let Some(key) = boundary.zip(part) {
            self.parts.entry(key).or_default().push(index);
        }
        let control = control.filter(TagSpec::is_part_boundary);
        if let Some(name) = self_part.filter(|_| control.is_some()) {
            self.parts.entry((index, name)).or_default().push(index);
        }
        self.nodes.push(Site {
            parent,
            boundary: control.map(|_| index).or(boundary),
            part,
            control,
            attachment,
            deferred: false,
            span,
        });
        index
    }

    #[cfg(feature = "source")]
    fn defer(&mut self, parent: Option<usize>) {
        if let Some(root) = parent.and_then(|parent| self.nodes[parent].boundary) {
            self.nodes[root].deferred = true;
        }
    }

    fn validate(&self) -> Result<(), ControlAttachError> {
        for (root, owner) in self.nodes.iter().enumerate() {
            let Some(spec) = owner.control else { continue };
            for part in spec.parts() {
                let sites = self
                    .parts
                    .get(&(root, part.name))
                    .map_or(&[][..], SmallVec::as_slice);
                let error = |kind, span| ControlAttachError {
                    tag: spec.tag,
                    part: part.name,
                    kind,
                    span,
                };
                let projected = owner.projects(part);
                let count = sites.len() + usize::from(projected);
                let required = part.required_when.is_none_or(|name| {
                    self.parts.contains_key(&(root, name))
                        || spec
                            .parts()
                            .iter()
                            .any(|companion| companion.name == name && owner.projects(companion))
                });
                if !owner.deferred
                    && required
                    && count + usize::from(owner.may_gain_projected_part(part)) < part.min_count
                {
                    return Err(error(
                        ControlAttachErrorKind::Missing {
                            minimum: part.min_count,
                            actual: count,
                        },
                        owner.span,
                    ));
                }
                if let Some(maximum) = part.max_count
                    && count > maximum
                {
                    return Err(error(
                        ControlAttachErrorKind::Duplicate {
                            maximum,
                            actual: count,
                        },
                        sites
                            .get(maximum.saturating_sub(usize::from(projected)))
                            .map_or(owner.span, |&site| self.nodes[site].span),
                    ));
                }
                if projected && matches!(part.placement, PartPlacement::DescendantOf(_)) {
                    return Err(error(
                        ControlAttachErrorKind::Misplaced(part.placement),
                        owner.span,
                    ));
                }
                for &index in sites {
                    let site = &self.nodes[index];
                    if index == root {
                        if matches!(part.placement, PartPlacement::DescendantOf(_)) {
                            return Err(error(
                                ControlAttachErrorKind::Misplaced(part.placement),
                                site.span,
                            ));
                        }
                        continue;
                    }
                    if let Some(controller) =
                        site.control.filter(|spec| !spec.projections().is_empty())
                        && spec.projections().iter().any(|projection| {
                            projection.part.is_some_and(|name| name.0 == part.name)
                                && projection.role != fret_core::semantics::SemanticsRole::Auto
                        })
                    {
                        return Err(error(
                            ControlAttachErrorKind::ProjectionConflict {
                                controller: controller.tag,
                            },
                            site.span,
                        ));
                    }
                    let Some(parent) = site.parent else {
                        return Err(error(
                            ControlAttachErrorKind::Misplaced(part.placement),
                            site.span,
                        ));
                    };
                    let placed = match part.placement {
                        PartPlacement::Descendant => true,
                        PartPlacement::DirectChild => parent == root,
                        PartPlacement::DirectChildOrChildOf(name) => {
                            parent == root
                                || (self.nodes[parent].parent == Some(root)
                                    && self.nodes[parent].part == Some(name))
                        }
                        PartPlacement::DescendantOf(name) => {
                            std::iter::successors(Some(parent), |&index| self.nodes[index].parent)
                                .take_while(|&index| index != root)
                                .any(|index| self.nodes[index].part == Some(name))
                        }
                    };
                    if !placed {
                        return Err(error(
                            ControlAttachErrorKind::Misplaced(part.placement),
                            site.span,
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_keys(
        &self,
        key: impl Fn(usize) -> Option<crate::ValueKey>,
        mounted: bool,
    ) -> Result<(), ControlAttachError> {
        for (root, owner) in self.nodes.iter().enumerate() {
            let Some(spec) = owner.control else { continue };
            let mut keys = BTreeMap::new();
            for part in spec.parts().iter().filter(|part| {
                part.paired_key.is_some()
                    || spec
                        .parts()
                        .iter()
                        .any(|other| other.paired_key == Some(part.name))
            }) {
                let mut values = FxHashSet::default();
                let mut known = true;
                for &site in self.parts.get(&(root, part.name)).into_iter().flatten() {
                    if let Some(key) = key(site) {
                        if !values.insert(key) {
                            return Err(ControlAttachError {
                                tag: spec.tag,
                                part: part.name,
                                span: self.nodes[site].span,
                                kind: ControlAttachErrorKind::DuplicateKey,
                            });
                        }
                    } else if mounted {
                        return Err(ControlAttachError {
                            tag: spec.tag,
                            part: part.name,
                            span: self.nodes[site].span,
                            kind: ControlAttachErrorKind::UnmatchedKey {
                                part: part.paired_key.unwrap_or(part.name),
                            },
                        });
                    } else {
                        known = false;
                    }
                }
                keys.insert(part.name, (values, known));
            }
            for part in spec.parts() {
                let Some(other) = part.paired_key else {
                    continue;
                };
                let (values, _) = &keys[part.name];
                let Some((other_keys, other_known)) = keys.get(other) else {
                    continue;
                };
                if !owner.deferred && *other_known && !values.is_subset(other_keys) {
                    return Err(ControlAttachError {
                        tag: spec.tag,
                        part: other,
                        span: owner.span,
                        kind: ControlAttachErrorKind::UnmatchedKey { part: part.name },
                    });
                }
            }
        }
        Ok(())
    }
}

impl MountedBundle {
    /// Validates instantiated part cardinality and pairing against external catalog
    /// descriptors whose runtime behavior is not compiled into `self.tags`.
    pub fn validate_descriptor_parts(
        &self,
        descriptors: &crate::schema::DescriptorCatalog,
    ) -> Result<(), String> {
        let descriptor_for = |index: usize| {
            let node = &self.nodes[index];
            if crate::schema::registered_tag(&self.tags, &node.tag).is_some() {
                return None;
            }
            let wrapped = node
                .wrapped_symbol
                .and_then(|sym| self.bundle.string(sym))
                .map(|qualified| qualified.rsplit_once("::").map_or(qualified, |(_, n)| n));
            descriptors.iter().find(|descriptor| {
                descriptor.package != "fret-data"
                    && !descriptor.parts.is_empty()
                    && (wrapped.is_some_and(|name| protocol_name_matches(&descriptor.key, name))
                        || protocol_name_matches(&descriptor.key, &node.tag))
            })
        };
        let mut boundaries: Vec<Option<usize>> = vec![None; self.nodes.len()];
        let mut owners: Vec<(usize, &crate::schema::TagDescriptor)> = Vec::new();
        let mut parts: BTreeMap<(usize, String), u32> = BTreeMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if !node.visible || node.exiting {
                continue;
            }
            let parent_boundary = node.parent.and_then(|parent| boundaries[parent]);
            if let (Some(owner), Some(part)) = (parent_boundary, node.part_name.as_deref()) {
                *parts.entry((owner, part.replace('-', "_"))).or_insert(0) += 1;
            }
            if let Some(descriptor) = descriptor_for(index) {
                boundaries[index] = Some(index);
                owners.push((index, descriptor));
                if let Some(part) = node.self_part.as_deref() {
                    *parts.entry((index, part.replace('-', "_"))).or_insert(0) += 1;
                }
            } else if crate::schema::registered_tag(&self.tags, &node.tag)
                .is_some_and(TagSpec::is_part_boundary)
            {
                boundaries[index] = None;
            } else {
                boundaries[index] = parent_boundary;
            }
        }
        for (owner, descriptor) in owners {
            let count = |id: &str| {
                parts
                    .get(&(owner, id.replace('-', "_")))
                    .copied()
                    .unwrap_or(0)
            };
            for part in &descriptor.parts {
                if part.placement == crate::schema::Placement::Root {
                    continue;
                }
                let actual = count(&part.id);
                let required = part
                    .required_when
                    .as_deref()
                    .is_none_or(|dep| dep == "root" || count(dep) > 0);
                if required && actual < part.min {
                    return Err(format!("`{}` requires part `{}`", descriptor.key, part.id));
                }
                if part.max.is_some_and(|max| actual > max) {
                    return Err(format!(
                        "`{}` has too many `{}` parts",
                        descriptor.key, part.id
                    ));
                }
                if let Some(pair) = part.pair.as_deref()
                    && actual != count(pair)
                {
                    return Err(format!(
                        "`{}` part `{}` requires matching `{}` parts",
                        descriptor.key, part.id, pair
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn validate_parts(
        &self,
        tree: &super::UiTree,
        store: &super::DataStore,
        previous: Option<&Self>,
    ) -> Result<(), BundleError> {
        if self.tags.iter().all(|spec| spec.parts().is_empty()) {
            return Ok(());
        }
        let attached: FxHashMap<_, _> = self
            .decorators
            .iter()
            .map(|edge| (edge.decorator, edge.route.as_deref()))
            .collect();
        let mut anatomy = Anatomy::default();
        for (index, node) in self.nodes.iter().enumerate() {
            let attachment = attached
                .get(&node.node)
                .copied()
                .map(Attachment::Admitted)
                .or_else(|| {
                    self.decorator_sites
                        .binary_search(&index)
                        .is_ok()
                        .then_some(Attachment::Deferred)
                });
            anatomy.node(
                node.parent,
                node.part_name.as_deref(),
                node.self_part.as_deref(),
                crate::schema::registered_tag(&self.tags, &node.tag).copied(),
                attachment,
                SourceSpan::default(),
            );
        }
        anatomy.validate().map_err(BundleError::ControlPart)?;
        let key = |index: usize| {
            let node = self.nodes[index].node;
            let property = |name| {
                if self.event_scope.is_some() {
                    self.active_property(store, node, name)
                } else {
                    self.candidate_property(previous, store, node, name)
                }
            };
            property("item-key")
                .or_else(|| property("key"))
                .filter(|value| **value != crate::UiValue::Null)
                .and_then(|value| crate::ValueKey::try_from(value).ok())
                .or_else(|| {
                    tree.key(node)
                        .filter(|key| !key.is_empty())
                        .map(|key| crate::ValueKey::Str(key.into()))
                })
        };
        for node in &self.nodes {
            if node.structural_branch
                && let Some(parent) = node.parent
                && let Some(root) = anatomy.nodes[parent].boundary
            {
                anatomy.nodes[root].deferred = true;
            }
        }
        anatomy
            .validate_keys(key, true)
            .map_err(BundleError::ControlPart)
    }
}

#[cfg(feature = "source")]
impl FretBundle {
    pub(crate) fn validate_control_anatomy(
        &self,
        tags: &[TagSpec],
        span: impl Fn((u16, u32)) -> Option<SourceSpan>,
    ) -> Result<(), super::BundleError> {
        if tags.iter().all(|spec| spec.parts().is_empty()) {
            return Ok(());
        }
        // Check definite topology here. Slots, repeated parts and conditional
        // cardinality are resolved against the candidate projection at mount.
        let templates = rom::Templates::read(self)?;
        for owner in templates
            .owners
            .values()
            .filter(|owner| owner.records[0].tag == rom::COMPONENT)
        {
            let mut anatomy = Anatomy::default();
            let mut key_sites = Vec::new();
            let mut claims = BTreeSet::new();
            let controller = wrapped_controller(self, owner, tags);
            let mut pending = vec![(0, None, controller, false)];
            while let Some((index, parent, wraps, conditional)) = pending.pop() {
                let record = &owner.records[index];
                if record.tag == rom::NODE && !conditional {
                    use crate::runtime::bundle::ConstantValue;
                    for (directive, _) in owner.children(index).filter(|(_, item)| {
                        item.tag == rom::DIRECTIVE_ATTACHMENT
                            && self.string(item.symbol) == Some("attach_to")
                    }) {
                        let literal = |name| {
                            let binding = owner
                                .directive_bindings(directive)
                                .find(|binding| self.string(binding.name) == Some(name))?;
                            match rom::literal(self, binding.dag)?.value {
                                ConstantValue::Bits(value) => Some(value),
                                _ => None,
                            }
                        };
                        if let Some(target) =
                            literal("@attach_to:").or_else(|| literal("@attach_to:target"))
                            && let Some(route) = literal("@attach_to:route")
                            && !claims.insert((target, route))
                        {
                            return Err(super::mount_error(
                                "E205",
                                "conflicting exclusive attachment route",
                            ));
                        }
                    }
                }
                let (parent, wraps) = match record.tag {
                    rom::NODE if record.flags & rom::NODE_COMPONENT != 0 => {
                        anatomy.defer(parent);
                        continue;
                    }
                    rom::NODE => {
                        let authored_part = owner
                            .children(index)
                            .find(|(_, item)| item.tag == rom::PART)
                            .and_then(|(_, item)| self.string(item.symbol));
                        let part = wraps.is_none().then_some(authored_part).flatten();
                        let tag = self.string(record.symbol).ok_or(rom::INVALID)?;
                        let spec =
                            wraps.or_else(|| crate::schema::registered_tag(tags, tag).copied());
                        let self_part = wraps
                            .zip(authored_part)
                            .filter(|(spec, name)| {
                                spec.parts().iter().any(|part| part.name == *name)
                            })
                            .map(|(_, name)| name);
                        let may_attach = parent.is_none()
                            || owner.children(index).any(|(_, item)| {
                                item.tag == rom::DIRECTIVE_ATTACHMENT
                                    && self.string(item.symbol) == Some("attach_to")
                            });
                        let node = anatomy.node(
                            parent,
                            part,
                            self_part,
                            spec,
                            may_attach.then_some(Attachment::Deferred),
                            span((owner.id, index as u32)).unwrap_or_default(),
                        );
                        key_sites.push(index);
                        (Some(node), None)
                    }
                    rom::IF | rom::MATCH | rom::FOR | rom::SLOT => {
                        anatomy.defer(parent);
                        (None, None)
                    }
                    rom::COMPONENT
                    | rom::COMPONENT_BODY
                    | rom::NODE_BODY
                    | rom::BODY
                    | rom::ELSE
                    | rom::ARM
                    | rom::WHEN => (parent, wraps),
                    _ => continue,
                };
                let start = pending.len();
                let conditional = conditional
                    || matches!(
                        record.tag,
                        rom::IF | rom::MATCH | rom::FOR | rom::SLOT | rom::WHEN
                    );
                pending.extend(
                    owner
                        .children(index)
                        .map(|(child, _)| (child, parent, wraps, conditional)),
                );
                pending[start..].reverse();
            }
            anatomy.validate().map_err(BundleError::ControlPart)?;
            anatomy
                .validate_keys(
                    |site| {
                        let bindings = || {
                            owner
                                .children(key_sites[site])
                                .filter(|(_, item)| item.tag == rom::ACTUALS)
                                .flat_map(|(actuals, _)| owner.children(actuals))
                                .filter(|(_, item)| item.tag == rom::ACTUAL)
                                .flat_map(|(_, item)| owner.refs(item))
                        };
                        let binding = bindings()
                            .find(|binding| self.string(binding.name) == Some("item_key"))
                            .or_else(|| {
                                bindings().find(|binding| self.string(binding.name) == Some("key"))
                            })?;
                        rom::literal_text(self, binding.dag)
                            .map(|value| crate::ValueKey::Str(value.into()))
                    },
                    false,
                )
                .map_err(BundleError::ControlPart)?;
        }
        Ok(())
    }
}
