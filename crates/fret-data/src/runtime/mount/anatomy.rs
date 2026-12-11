//! Checks registered part contracts against authored and mounted topology.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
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
    let (_, wraps) = owner.children(0).find(|(_, node)| node.tag == rom::WRAPS)?;
    let controller = bundle.string(wraps.symbol)?.strip_prefix("headless::")?;
    tags.iter().copied().find(|spec| {
        let tag = if spec.tag == "base_button" {
            "button"
        } else {
            spec.tag
        };
        tag.bytes().filter(|&byte| byte != b'_').eq(controller
            .bytes()
            .filter(|&byte| byte != b'_')
            .map(|byte| byte.to_ascii_lowercase()))
    })
}

/// Presentation defaults for the semantic modal content endpoint of a wrapper.
pub(super) struct ModalPart {
    pub(super) always_modal: bool,
    pub(super) focus_part: Option<&'static str>,
}

pub(super) fn modal_portal_part(
    bundle: &FretBundle,
    owner: &rom::Owner,
    tags: &[TagSpec],
    part: Option<&str>,
) -> Option<ModalPart> {
    use fret_core::semantics::SemanticsRole;

    let part = part?;
    if let Some(spec) = wrapped_controller(bundle, owner, tags) {
        let role = spec
            .projections()
            .iter()
            .find_map(|projection| (projection.part?.0 == part).then_some(projection.role))?;
        if !matches!(role, SemanticsRole::Dialog | SemanticsRole::AlertDialog) {
            return None;
        }
        return Some(ModalPart {
            always_modal: role == SemanticsRole::AlertDialog,
            focus_part: spec
                .control_metadata()
                .focus_owner
                .map(|part| part.0)
                .filter(|&focus| focus != part),
        });
    }
    // Hostless mounts can present the built-in dialog contract without an
    // attached controller registry.
    let (_, wraps) = owner.children(0).find(|(_, node)| node.tag == rom::WRAPS)?;
    let always_modal = match (bundle.string(wraps.symbol)?, part) {
        ("headless::Dialog", "content") => false,
        ("headless::AlertDialog", "content") => true,
        _ => return None,
    };
    Some(ModalPart {
        always_modal,
        focus_part: Some("safe_action"),
    })
}

#[derive(Default)]
struct Anatomy<'a> {
    nodes: Vec<Site<'a>>,
    parts: BTreeMap<(usize, &'a str), SmallVec<[usize; 1]>>,
}

enum Attachment<'a> {
    #[cfg(feature = "source")]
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

    fn may_gain_projected_part(&self, _part: &PartSpec) -> bool {
        #[cfg(feature = "source")]
        {
            _part.role == PartRole::Decorator
                && matches!(self.attachment, Some(Attachment::Deferred))
        }
        #[cfg(not(feature = "source"))]
        {
            false
        }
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
}

impl MountedBundle {
    pub(super) fn validate_parts(
        &self,
        tree: &super::UiTree,
        store: &super::DataStore,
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
        for node in &self.nodes {
            anatomy.node(
                node.parent,
                node.part_name.as_deref(),
                node.self_part.as_deref(),
                crate::schema::registered_tag(&self.tags, &node.tag).copied(),
                attached.get(&node.node).copied().map(Attachment::Admitted),
                SourceSpan::default(),
            );
        }
        anatomy.validate().map_err(BundleError::ControlPart)?;
        let key = |index: usize| {
            let node = self.nodes[index].node;
            self.active_property(store, node, "item-key")
                .or_else(|| self.active_property(store, node, "key"))
                .filter(|value| **value != crate::UiValue::Null)
                .and_then(|value| crate::ValueKey::try_from(value).ok())
                .or_else(|| {
                    tree.key(node)
                        .filter(|key| !key.is_empty())
                        .map(|key| crate::ValueKey::Str(key.into()))
                })
        };
        for (root, owner) in anatomy.nodes.iter().enumerate() {
            let Some(spec) = owner.control else { continue };
            for part in spec.parts() {
                let Some(other) = part.paired_key else {
                    continue;
                };
                let other_keys: SmallVec<[_; 4]> = anatomy
                    .parts
                    .get(&(root, other))
                    .into_iter()
                    .flatten()
                    .filter_map(|&index| key(index))
                    .collect();
                if anatomy
                    .parts
                    .get(&(root, part.name))
                    .into_iter()
                    .flatten()
                    .any(|&index| key(index).is_none_or(|key| !other_keys.contains(&key)))
                {
                    return Err(BundleError::ControlPart(ControlAttachError {
                        tag: spec.tag,
                        part: other,
                        span: owner.span,
                        kind: ControlAttachErrorKind::UnmatchedKey { part: part.name },
                    }));
                }
            }
        }
        Ok(())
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
            let controller = wrapped_controller(self, owner, tags);
            let mut pending = vec![(0, None, controller)];
            while let Some((index, parent, wraps)) = pending.pop() {
                let record = &owner.records[index];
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
                pending.extend(
                    owner
                        .children(index)
                        .map(|(child, _)| (child, parent, wraps)),
                );
                pending[start..].reverse();
            }
            anatomy.validate().map_err(BundleError::ControlPart)?;
        }
        Ok(())
    }
}
