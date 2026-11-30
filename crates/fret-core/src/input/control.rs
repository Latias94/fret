use bitflags::bitflags;

use super::{InputPath, KeyCode, KeyStroke, NavDirection};
use crate::{NodeId, UiTree, layout::OverscrollBehavior};

bitflags! {
    /// Keys claimed by a focused controller after capture, editing and keymaps.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct ControlKeys: u16 {
        const HORIZONTAL = 1 << 0;
        const VERTICAL = 1 << 1;
        const EDGES = 1 << 2;
        const PAGE = 1 << 3;
        const TYPEAHEAD = 1 << 4;
        const SELECT_ALL = 1 << 5;
        const ASTERISK = 1 << 6;
        const ALT_DOWN = 1 << 7;
        const ALT_UP = 1 << 8;
        const DELETE = 1 << 9;
        /// Applies this declaration to key strokes only, leaving gamepad directions spatial.
        const KEYBOARD_ONLY = 1 << 10;
    }
}

impl ControlKeys {
    fn matches(self, stroke: &KeyStroke) -> bool {
        use KeyCode::{Arrow, Character, Delete, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};
        let modifiers = stroke.modifiers;
        if modifiers.shortcut() {
            if modifiers.alt && !modifiers.ctrl && !modifiers.meta && !modifiers.shift {
                return match stroke.key {
                    Arrow(Down) => self.contains(Self::ALT_DOWN),
                    Arrow(Up) => self.contains(Self::ALT_UP),
                    _ => false,
                };
            }
            return self.contains(Self::SELECT_ALL) && stroke.primary_letter(b'a');
        }
        let flag = match &stroke.key {
            Arrow(Left | Right) => Self::HORIZONTAL,
            Arrow(Up | Down) => Self::VERTICAL,
            Home | End => Self::EDGES,
            PageUp | PageDown => Self::PAGE,
            Character(text) if text == "*" && self.contains(Self::ASTERISK) => Self::ASTERISK,
            Character(text) if !text.is_empty() && text.chars().all(|ch| !ch.is_control()) => {
                Self::TYPEAHEAD
            }
            Delete if !modifiers.shift => Self::DELETE,
            _ => return false,
        };
        self.contains(flag)
    }
}

impl UiTree {
    /// Gives a retained controller first claim over the specified keys within this subtree.
    pub fn set_control_keys(&mut self, id: NodeId, keys: ControlKeys) {
        if let Some(node) = self.input_node(id, !keys.is_empty()) {
            node.control_keys = keys;
        }
        if keys.is_empty() {
            self.prune_input_node(id);
        }
    }

    pub(super) fn has_control_keys(&self, id: NodeId) -> bool {
        self.input
            .nodes
            .get(id)
            .is_some_and(|node| !node.control_keys.is_empty())
    }

    pub(super) fn claim_control_key(
        &mut self,
        path: &InputPath,
        stroke: &KeyStroke,
        keyboard: bool,
    ) -> bool {
        self.input.control_key = path
            .iter()
            .copied()
            .take_while(|&id| !self.interactive_viewport(id))
            .find(|&id| {
                self.input.nodes.get(id).is_some_and(|node| {
                    (keyboard || !node.control_keys.contains(ControlKeys::KEYBOARD_ONLY))
                        && node.control_keys.matches(stroke)
                })
            });
        self.input.control_key.is_some()
    }

    pub(super) fn scroll_key(&mut self, path: &InputPath, stroke: &KeyStroke) -> bool {
        use KeyCode::{End, Home, PageDown, PageUp};
        if !matches!(stroke.key, Home | End | PageDown | PageUp) || stroke.modifiers.shortcut() {
            return false;
        }
        for &id in path {
            let limit = self.scroll_limit(id);
            let [scrolls_x, scrolls_y] = self
                .styles
                .flags
                .get(id)
                .copied()
                .map_or([false; 2], crate::tree::style::NodeFlags::scroll_axes);
            let axis = usize::from(
                !stroke.modifiers.shift && (scrolls_y && (limit[1] != 0.0 || !scrolls_x)),
            );
            let contains = [scrolls_x, scrolls_y][axis]
                && self.styles.flags[id].overscroll_behavior == OverscrollBehavior::Contain;
            if limit[axis] == 0.0 {
                if contains {
                    return true;
                }
                continue;
            }
            let Some(bounds) = self.bounds(id) else {
                continue;
            };
            let mut offset = self.scroll_offset(id);
            let page = [bounds.width, bounds.height][axis] * limit[axis].signum();
            offset[axis] = match stroke.key {
                Home => 0.0,
                End => limit[axis],
                PageUp => offset[axis] - page,
                _ => offset[axis] + page,
            };
            if self.set_scroll_offset(id, offset) || contains {
                return true;
            }
        }
        false
    }
}
