use std::time::Duration;

use fret_core::{
    ChangeSource, FocusMode, NodeId, PseudoState as P, SeatId, UiTree,
    input::ControlKeys,
    semantics::{Orientation, SemanticsActions as A, SemanticsRole as R},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    schema::{PropSpec, PropType},
};
use rustc_hash::FxHashMap;

use super::{BaseRuntime, RoutedInput, next_roving, orientation, within};
use crate::{
    ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec, ControlPortSpec,
    ControlProjector, ControlSpec, ControlState, EditKey, PartCardinality as Count, PortKind,
    controls::Behavior,
    projector::{Projection, activation},
    registry::{CONTENT, TRIGGER, project, schema_parts, value_ports},
};

const OPEN: ControlPortSpec = ControlPortSpec {
    name: "open",
    default_prop: Some("default-open"),
    request_action: Some("open-change"),
    kind: PortKind::Bool,
};
const VALUES: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const ATTRS: &[&str] = &["data-state", "data-orientation"];
const PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(TRIGGER.0, Count::One),
    ControlPartSpec::new(CONTENT.0, Count::One),
];
const REPEATED: [ControlPartSpec; 2] = [
    ControlPartSpec::new(TRIGGER.0, Count::OneOrMore),
    ControlPartSpec::new(CONTENT.0, Count::OneOrMore),
];
const AXIS: PropSpec = PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"]));
const REVEAL: PropSpec = PropSpec::new("reveal-duration", PropType::Scalar);
const PROJECTIONS: &[crate::ProjectionSpec] = &[
    project(None, R::Group, P::INVALID, ATTRS),
    project(Some(TRIGGER), R::Button, P::OPEN.union(P::INVALID), ATTRS),
    project(Some(CONTENT), R::Group, P::OPEN, ATTRS),
];

pub(crate) const COLLAPSIBLE: ControlSpec = ControlSpec {
    tag: "collapsible",
    kind: ControlKind::Collapsible,
    sandbox_tag: SandboxTags::BOX,
    parts: &PARTS,
    schema_parts: &schema_parts(PARTS),
    ports: &value_ports(OPEN),
    properties: &[
        OPEN.value_properties()[0],
        OPEN.value_properties()[1],
        AXIS,
        REVEAL,
    ],
    projections: PROJECTIONS,
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: ATTRS,
    parked_input_keepalive: false,
};
pub(crate) const ACCORDION: ControlSpec = ControlSpec {
    tag: "accordion",
    kind: ControlKind::Accordion,
    sandbox_tag: SandboxTags::BOX,
    parts: &REPEATED,
    schema_parts: &[
        REPEATED[0].to_part_spec().with_paired_key(CONTENT.0),
        REPEATED[1].to_part_spec().with_paired_key(TRIGGER.0),
    ],
    ports: &value_ports(VALUES),
    properties: &[
        VALUES.value_properties()[0],
        VALUES.value_properties()[1],
        AXIS,
        REVEAL,
        PropSpec::new("multiple", PropType::Bool),
    ],
    projections: PROJECTIONS,
    keyed_parts: &[TRIGGER, CONTENT],
    ..COLLAPSIBLE
};

#[derive(Debug)]
pub(crate) struct Disclosure {
    accordion: bool,
    multiple: bool,
    orientation: Orientation,
    duration: Duration,
    panels: FxHashMap<NodeId, Reveal>,
}

#[derive(Debug)]
struct Reveal {
    progress: f32,
    open: bool,
}

impl Disclosure {
    pub(crate) fn new(kind: ControlKind) -> Self {
        Self {
            accordion: kind == ControlKind::Accordion,
            multiple: false,
            orientation: Orientation::Vertical,
            duration: Duration::from_millis(160),
            panels: FxHashMap::default(),
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.orientation = orientation(&prop("orientation"), Orientation::Vertical);
        self.multiple = prop("multiple") == UiValue::Bool(true);
        self.duration = super::duration_prop(&prop("reveal-duration"), 160);
    }

    pub(crate) fn default_value(&self) -> UiValue {
        if self.accordion {
            if self.multiple {
                UiValue::List(Default::default())
            } else {
                UiValue::Null
            }
        } else {
            UiValue::Bool(false)
        }
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        if !self.accordion {
            return matches!(value, UiValue::Bool(_));
        }
        if self.multiple {
            value
                .as_list()
                .is_some_and(|items| items.iter().all(|item| item.as_str().is_some()))
        } else {
            matches!(value, UiValue::Str(_) | UiValue::Null)
        }
    }

    fn open(&self, value: &UiValue, key: Option<&str>) -> bool {
        if !self.accordion {
            return *value == UiValue::Bool(true);
        }
        key.is_some_and(|key| {
            value.as_str() == Some(key)
                || value
                    .as_list()
                    .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(key)))
        })
    }

    fn proposal(&self, control: &ControlState, trigger: NodeId) -> Option<UiValue> {
        let value = control.displayed_value();
        if !self.accordion {
            return Some(UiValue::Bool(!self.open(value, None)));
        }
        let key = control.part_key(trigger)?;
        if self.multiple {
            let mut values = value.as_list().unwrap_or_default().to_vec();
            if self.open(value, Some(key)) {
                values.retain(|item| item.as_str() != Some(key));
            } else {
                values.push(UiValue::from(key));
            }
            Some(UiValue::List(values.into()))
        } else if self.open(value, Some(key)) {
            Some(UiValue::Null)
        } else {
            Some(UiValue::from(key))
        }
    }

    fn counterpart(
        &self,
        control: &ControlState,
        node: NodeId,
        key: crate::PartId,
    ) -> Option<NodeId> {
        if !self.accordion {
            return control.part(key);
        }
        let item = control.part_key(node)?;
        control
            .parts
            .iter()
            .find(|part| part.owner.part == key && control.part_key(part.node) == Some(item))
            .map(|part| part.node)
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        projector.project(
            tree,
            control.spec,
            control.root,
            None,
            Projection {
                pseudo: control.projected_state(),
                ..Default::default()
            },
        );
        for binding in &control.parts {
            let node = binding.node;
            let open = self.open(&control.accepted, control.part_key(node));
            let mut projection = Projection {
                pseudo: control.projected_state(),
                state: Some(if open { "open" } else { "closed" }),
                ..Default::default()
            };
            projection.pseudo.set(P::OPEN, open);
            projection.semantics.orientation = Some(self.orientation);
            if binding.owner.part == TRIGGER {
                activation(
                    tree,
                    node,
                    FocusMode::All,
                    if self.accordion {
                        super::roving_keys(self.orientation)
                    } else {
                        ControlKeys::empty()
                    },
                );
                projection
                    .semantics
                    .controls
                    .extend(self.counterpart(control, node, CONTENT));
                if control.writable() {
                    projection.semantics.actions =
                        A::ACTIVATE | if open { A::COLLAPSE } else { A::EXPAND };
                }
            } else if let Some(reveal) = self.panels.get(&node) {
                tree.set_control_hidden(node, !open && reveal.progress == 0.0);
                projection.semantics.inert = !open;
                if let Ok(mut slot) = tree.node_mut(node) {
                    let eased = reveal.progress * reveal.progress * (3.0 - 2.0 * reveal.progress);
                    let property = if self.orientation == Orientation::Vertical {
                        "reveal-height"
                    } else {
                        "reveal-width"
                    };
                    let other = if self.orientation == Orientation::Vertical {
                        "reveal-width"
                    } else {
                        "reveal-height"
                    };
                    let _ = slot.apply_property(other, &UiValue::F64(1.0));
                    let _ = slot.apply_property(property, &UiValue::F64(f64::from(eased)));
                }
            }
            projector.project(
                tree,
                control.spec,
                node,
                Some(binding.owner.part),
                projection,
            );
        }
    }
}

impl BaseRuntime {
    pub(super) fn sync_disclosure(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::Disclosure(disclosure) = &mut control.behavior else {
            return;
        };
        let mut recoveries = smallvec::SmallVec::<[_; 2]>::new();
        disclosure
            .panels
            .retain(|node, _| control.parts.iter().any(|part| part.node == *node));
        for part in control
            .parts
            .iter()
            .filter(|part| part.owner.part == CONTENT)
        {
            let node = part.node;
            let key = control.keys.get(&node).map(smol_str::SmolStr::as_str);
            let open = disclosure.open(&control.value_state.accepted, key);
            let reveal = disclosure.panels.entry(node).or_insert(Reveal {
                progress: f32::from(open),
                open,
            });
            if reveal.open && !open {
                recoveries.extend(
                    tree.focused_seats()
                        .filter(|(_, focused)| within(tree, *focused, node))
                        .map(|(seat, _)| (seat, node)),
                );
            }
            reveal.open = open;
            if disclosure.duration.is_zero() {
                reveal.progress = f32::from(open);
            }
        }
        let moving = disclosure
            .panels
            .values()
            .any(|reveal| reveal.progress != f32::from(reveal.open));
        for (seat, node) in recoveries {
            let Behavior::Disclosure(disclosure) = &control.behavior else {
                break;
            };
            if let Some(trigger) = disclosure.counterpart(control, node, TRIGGER) {
                let surface = super::presenting_root(tree, control.root);
                let _ = tree.set_focus_for_seat(surface, seat, trigger);
            }
        }
        if moving {
            self.timed.insert(id);
            tree.request_anim_frame(control.root);
        } else {
            self.timed.remove(&id);
        }
    }

    pub(super) fn advance_disclosure(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        elapsed: Duration,
    ) {
        let Behavior::Disclosure(disclosure) = &mut self.controls[id].behavior else {
            return;
        };
        let travel = (elapsed.as_secs_f32() / disclosure.duration.as_secs_f32()).clamp(0.0, 1.0);
        for reveal in disclosure.panels.values_mut() {
            reveal.progress = if reveal.open {
                (reveal.progress + travel).min(1.0)
            } else {
                (reveal.progress - travel).max(0.0)
            };
        }
        self.project(tree, id);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_disclosure(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = &self.controls[id];
        let Behavior::Disclosure(disclosure) = &control.behavior else {
            return None;
        };
        if self.part_owner(target)?.part != TRIGGER {
            return None;
        }
        let value = disclosure.proposal(control, target)?;
        self.handle_with_reason(
            tree,
            store,
            surface,
            ControlInput {
                target,
                seat,
                source,
                event: ControlEvent::Commit(value),
            },
            fret_core::ChangeReason::TriggerToggle,
        )
    }

    pub(super) fn route_disclosure(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let Some(target) = input.tree.input_control_key() else {
            return false;
        };
        let Some(owner) = self
            .part_owner(target)
            .filter(|owner| owner.part == TRIGGER)
        else {
            return false;
        };
        let control = &self.controls[owner.control];
        let Behavior::Disclosure(disclosure) = &control.behavior else {
            return false;
        };
        let Some(key) = input.key() else {
            return false;
        };
        let seat = input.event.seat();
        let triggers = control
            .parts
            .iter()
            .filter(|part| part.owner.part == TRIGGER)
            .map(|part| part.node);
        next_roving(
            input.tree,
            input.surface,
            seat,
            triggers,
            Some(target),
            &key,
            disclosure.orientation,
        )
        .is_some_and(|node| input.tree.set_focus_for_seat(input.surface, seat, node))
    }
}
