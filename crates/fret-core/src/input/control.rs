use bitflags::bitflags;

use super::{
    InputPath, KeyCode, KeyStroke, NavDirection, RoutingReason, ScrollDecision, ShortcutPlatform,
};
use crate::{NodeId, UiTree, layout::OverscrollBehavior};

bitflags! {
    /// Keys claimed by a focused controller after capture, normally after editing and keymaps.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct ControlKeys: u32 {
        /// Claims the left and right arrows.
        const HORIZONTAL = 1 << 0;
        /// Claims the up and down arrows.
        const VERTICAL = 1 << 1;
        /// Claims Home and End.
        const EDGES = 1 << 2;
        /// Claims Page Up and Page Down.
        const PAGE = 1 << 3;
        /// Claims printable character input for typeahead.
        const TYPEAHEAD = 1 << 4;
        /// Claims the platform's primary-modifier A shortcut.
        const SELECT_ALL = 1 << 5;
        /// Claims the literal asterisk separately from other character input.
        const ASTERISK = 1 << 6;
        /// Claims Alt plus Down.
        const ALT_DOWN = 1 << 7;
        /// Claims Alt plus Up.
        const ALT_UP = 1 << 8;
        /// Claims Delete without Shift.
        const DELETE = 1 << 9;
        /// Applies this declaration to key strokes only, leaving gamepad directions spatial.
        const KEYBOARD_ONLY = 1 << 10;
        /// Claims Space.
        const SPACE = 1 << 11;
        /// Claims Space with the platform's primary modifier.
        const PRIMARY_SPACE = 1 << 12;
        /// Claims F2 without Shift.
        const F2 = 1 << 13;
        /// Claims Enter and numpad Enter.
        const ENTER = 1 << 14;
        /// Gives matching keys priority over text editing and lets an owning managed
        /// overlay receive Escape before the text draft is canceled.
        const EDITING = 1 << 15;
        /// Leaves Shift-modified navigation and submission keys to the focused text editor.
        const PRESERVE_SHIFT = 1 << 16;
        /// Claims Ctrl plus Up or Down without other shortcut modifiers or Shift.
        const CTRL_VERTICAL = 1 << 17;
    }
}

impl ControlKeys {
    fn matches(self, stroke: &KeyStroke, platform: ShortcutPlatform) -> bool {
        use KeyCode::{
            Arrow, Character, Delete, End, Enter, Function, Home, NumpadEnter, PageDown, PageUp,
            Space,
        };
        use NavDirection::{Down, Left, Right, Up};
        let modifiers = stroke.modifiers;
        if modifiers.shortcut() {
            if modifiers.ctrl
                && !modifiers.alt
                && !modifiers.meta
                && !modifiers.shift
                && matches!(stroke.key, Arrow(Up | Down))
            {
                return self.contains(Self::CTRL_VERTICAL);
            }
            if modifiers.alt && !modifiers.ctrl && !modifiers.meta && !modifiers.shift {
                return match stroke.key {
                    Arrow(Down) => self.contains(Self::ALT_DOWN),
                    Arrow(Up) => self.contains(Self::ALT_UP),
                    _ => false,
                };
            }
            if stroke.key == Space && platform.is_primary(modifiers) && !modifiers.alt {
                return self.contains(Self::PRIMARY_SPACE);
            }
            return self.contains(Self::SELECT_ALL) && stroke.primary_letter_for(platform, b'a');
        }
        let flag = match &stroke.key {
            Arrow(Left | Right) => Self::HORIZONTAL,
            Arrow(Up | Down) => Self::VERTICAL,
            Enter | NumpadEnter => Self::ENTER,
            Home | End => Self::EDGES,
            PageUp | PageDown => Self::PAGE,
            Space => Self::SPACE,
            Function(2) if !modifiers.shift => Self::F2,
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

impl KeyCode {
    /// Resolves logical paging and edge keys against an offset and its signed far edge.
    pub fn scroll_page_offset(
        &self,
        offset: f64,
        limit: f64,
        extent: f64,
        backwards_space: bool,
    ) -> Option<f64> {
        let page = extent * limit.signum();
        let next = match self {
            Self::Home => 0.0,
            Self::End => limit,
            Self::PageUp => offset - page,
            Self::Space if backwards_space => offset - page,
            Self::PageDown | Self::Space => offset + page,
            _ => return None,
        };
        Some(next.clamp(limit.min(0.0), limit.max(0.0)))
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

    /// Toggles whether a typeahead controller also claims Space as part of its query.
    pub fn set_control_typeahead_space(&mut self, id: NodeId, active: bool) {
        if let Some(node) = self.input.nodes.get_mut(id)
            && node.control_keys.contains(ControlKeys::TYPEAHEAD)
        {
            node.control_keys.set(ControlKeys::SPACE, active);
        }
    }

    pub(super) fn has_control_keys(&self, id: NodeId) -> bool {
        self.input
            .nodes
            .get(id)
            .is_some_and(|node| !node.control_keys.is_empty())
    }

    pub(super) fn has_edit_control_keys(&self, id: NodeId) -> bool {
        self.input
            .nodes
            .get(id)
            .is_some_and(|node| node.control_keys.contains(ControlKeys::EDITING))
    }

    pub(super) fn claim_control_key(
        &mut self,
        path: &InputPath,
        stroke: &KeyStroke,
        keyboard: bool,
        editing: bool,
    ) -> bool {
        let platform = self.shortcut_platform();
        self.input.control_key = None;
        for &id in path {
            if self.input.nodes.get(id).is_some_and(|node| {
                (keyboard || !node.control_keys.contains(ControlKeys::KEYBOARD_ONLY))
                    && (!editing || node.control_keys.contains(ControlKeys::EDITING))
                    && !(stroke.modifiers.shift
                        && node.control_keys.contains(ControlKeys::PRESERVE_SHIFT))
                    && node.control_keys.matches(stroke, platform)
            }) {
                self.input.control_key = Some(id);
                return true;
            }
            if self.interactive_viewport(id) {
                break;
            }
        }
        false
    }

    pub(super) fn scroll_key<const TRACE: bool>(
        &mut self,
        path: &InputPath,
        stroke: &KeyStroke,
    ) -> bool {
        use KeyCode::{Arrow, End, Home, PageDown, PageUp, Space};
        use NavDirection::{Down, Left, Right, Up};
        if !matches!(
            stroke.key,
            Home | End | PageDown | PageUp | Space | Arrow(_)
        ) || stroke.modifiers.shortcut()
        {
            return false;
        }
        for &id in path {
            let limit = self.scroll_limit(id);
            let [scrolls_x, scrolls_y] = self.scroll_axes(id);
            let axis = match stroke.key {
                Arrow(Left | Right) => 0,
                Arrow(Up | Down) => 1,
                _ => usize::from(
                    (stroke.key == Space || !stroke.modifiers.shift)
                        && (scrolls_y && (limit[1] != 0.0 || !scrolls_x)),
                ),
            };
            if ![scrolls_x, scrolls_y][axis] {
                continue;
            }
            let trace_axis =
                |decision| std::array::from_fn(|index| (index == axis).then_some(decision));
            if limit[axis] == 0.0 {
                if TRACE {
                    self.trace_scroll_candidate(id, id, trace_axis(ScrollDecision::Chained));
                }
                continue;
            }
            let contains = self.styles.flags[id].overscroll_behavior == OverscrollBehavior::Contain;
            let Some(bounds) = self.scroll_viewport_rect(id) else {
                continue;
            };
            let mut offset = self.scroll_offset(id);
            let extent = [bounds.width, bounds.height][axis];
            let next = match stroke.key {
                Arrow(direction) => {
                    // Arrow keys move by one small logical-pixel step along the physical axis.
                    let delta = if matches!(direction, Left | Up) {
                        -40.0
                    } else {
                        40.0
                    };
                    (offset[axis] + delta).clamp(limit[axis].min(0.0), limit[axis].max(0.0))
                }
                _ => {
                    let Some(next) = stroke.key.scroll_page_offset(
                        f64::from(offset[axis]),
                        f64::from(limit[axis]),
                        f64::from(extent),
                        stroke.modifiers.shift,
                    ) else {
                        continue;
                    };
                    next as f32
                }
            };
            offset[axis] = next;
            let moved = self.set_scroll_offset(id, offset);
            if TRACE {
                let decision = if moved {
                    self.trace_decision(RoutingReason::Scrolled, None, Some(id));
                    ScrollDecision::Scrolled
                } else if contains {
                    self.trace_decision(RoutingReason::Contained, Some(id), Some(id));
                    ScrollDecision::Contained
                } else {
                    ScrollDecision::Chained
                };
                self.trace_scroll_candidate(id, id, trace_axis(decision));
            }
            if moved || contains {
                return true;
            }
        }
        false
    }
}
