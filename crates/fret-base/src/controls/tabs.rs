use fret_core::{
    FocusMode, NodeId, PseudoState, SeatId, UiTree,
    behaviors::Interaction,
    input::{ControlKeys, KeyCode, NavDirection},
    semantics::Orientation,
};
use fret_data::UiValue;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ControlProjector, ControlState, PartBinding,
    projector::{Projection, activatable, activation},
    registry::{PANEL, STRIP, TAB},
};

#[derive(Debug)]
pub(crate) struct Tabs {
    pub tabs: SmallVec<[Tab; 4]>,
    pub orientation: Orientation,
    pub automatic: bool,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            tabs: SmallVec::new(),
            orientation: Orientation::Horizontal,
            automatic: true,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Tab {
    pub key: SmolStr,
    pub header: NodeId,
    pub panel: Option<NodeId>,
}

impl Tabs {
    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.orientation = if prop("orientation").as_str() == Some("vertical") {
            Orientation::Vertical
        } else {
            Orientation::Horizontal
        };
        self.automatic = prop("activation").as_str() != Some("manual");
    }

    pub fn sync_parts(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        parts: &[PartBinding],
        keys: &FxHashMap<NodeId, SmolStr>,
    ) {
        let panels: FxHashMap<_, _> = parts
            .iter()
            .filter(|part| part.owner.part == PANEL)
            .filter_map(|part| Some((keys.get(&part.node)?, part.node)))
            .collect();
        self.tabs.clear();
        self.tabs.extend(
            parts
                .iter()
                .filter(|part| part.owner.part == TAB)
                .filter_map(|part| {
                    let key = keys.get(&part.node)?;
                    Some(Tab {
                        key: key.clone(),
                        header: part.node,
                        panel: panels.get(key).copied(),
                    })
                }),
        );
        self.tabs.sort_by_cached_key(|tab| {
            let mut path = SmallVec::<[usize; 4]>::new();
            let mut node = tab.header;
            while node != root {
                let Some(parent) = tree.parent(node) else {
                    break;
                };
                path.push(
                    tree.children(parent)
                        .iter()
                        .position(|&child| child == node)
                        .unwrap_or_default(),
                );
                node = parent;
            }
            path.reverse();
            path
        });
    }

    fn control_keys(&self) -> ControlKeys {
        ControlKeys::EDGES
            | match self.orientation {
                Orientation::Horizontal => ControlKeys::HORIZONTAL,
                Orientation::Vertical => ControlKeys::VERTICAL,
            }
    }

    pub fn navigate(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        target: NodeId,
        key: &KeyCode,
    ) -> Option<NodeId> {
        let current = self.tabs.iter().position(|tab| tab.header == target)?;
        let len = self.tabs.len();
        let indices = (0..len).map(|offset| match key {
            KeyCode::Home => offset,
            KeyCode::End => len - 1 - offset,
            KeyCode::Arrow(NavDirection::Right | NavDirection::Down) => {
                (current + 1 + offset) % len
            }
            _ => (current + len - 1 - offset) % len,
        });
        indices
            .map(|index| self.tabs[index].header)
            .find(|&node| tree.can_interact_for_seat(surface, seat, node, Interaction::Focus))
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let strip = control.part(STRIP);
        for (node, part) in
            std::iter::once((control.root, None)).chain(strip.map(|node| (node, Some(STRIP))))
        {
            let mut projection = Projection {
                pseudo: control.projected_state(),
                ..Default::default()
            };
            projection.semantics.orientation = Some(self.orientation);
            projector.project(tree, control.spec, node, part, projection);
        }

        let accepted = control.accepted.as_str();
        let displayed = control.displayed_value().as_str();
        let selected = self
            .tabs
            .iter()
            .find(|tab| Some(tab.key.as_str()) == accepted);
        let tab_stop = selected
            .filter(|tab| {
                !tree
                    .pseudo_state(tab.header)
                    .contains(PseudoState::DISABLED)
            })
            .or_else(|| {
                self.tabs.iter().find(|tab| {
                    !tree
                        .pseudo_state(tab.header)
                        .contains(PseudoState::DISABLED)
                })
            });
        for tab in &self.tabs {
            let active = Some(tab.key.as_str()) == accepted;
            let preview = Some(tab.key.as_str()) == displayed;
            let mut projection = Projection {
                pseudo: control.projected_state(),
                active,
                state: Some(if active {
                    "selected"
                } else if preview {
                    "pending"
                } else {
                    "idle"
                }),
                ..Default::default()
            };
            projection.pseudo.set(PseudoState::SELECTED, active);
            projection.semantics.controls.extend(tab.panel);
            projection.semantics.actions = activatable(control.port.writable());
            let focus = if tab_stop.is_some_and(|entry| entry.header == tab.header) {
                FocusMode::All
            } else {
                FocusMode::Click
            };
            activation(tree, tab.header, focus, self.control_keys());
            projector.project(tree, control.spec, tab.header, Some(TAB), projection);
        }
        let panel = selected.and_then(|tab| tab.panel);
        for part in control.parts.iter().filter(|part| part.owner.part == PANEL) {
            let active = Some(part.node) == panel;
            let projection = Projection {
                active,
                state: Some(if active { "active" } else { "inactive" }),
                ..Default::default()
            };
            projector.project(tree, control.spec, part.node, Some(PANEL), projection);
            tree.set_control_hidden(part.node, !active);
        }
    }
}
