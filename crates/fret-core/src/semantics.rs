//! The host-neutral semantics shared by accessibility, inspection, and headless tests.

use std::{
    hash::{Hash, Hasher},
    iter::successors,
};

use bitflags::bitflags;
use slotmap::{Key, KeyData};
use smol_str::SmolStr;

use crate::{
    ChangeSource, DirtyFlags, EditPhase, NodeId, NodeKind, PseudoState, UiTree, UiValue,
    behaviors::{LayerKind, accepts_focus},
    layout::{Display, Overflow},
    observe::InvalidationCause,
    text::TextEditState,
    tree::{accessors, records},
};

use self::{SemanticsActions as A, SemanticsFlags as F, SemanticsRole as R};

records! {
    #[derive(Clone, Copy, Default, Eq, PartialEq, Hash)]
    pub enum SemanticsRole {
        #[default] Auto, Box, Text, TextInput, Button, Image, Viewport, Custom, ScrollView,
        CheckBox, ListBox, Option, Tree, TreeItem, Tabs, Tab, TabPanel, SpinButton, Dialog,
    }
    #[derive(Clone, Copy, Default, Eq, PartialEq, Hash)]
    /// A byte range in one source document.
    pub struct SourceSpan { pub file_id: u32, pub start: usize, pub len: usize }
    #[derive(Clone, Copy, PartialEq)]
    pub struct SemanticsNumeric { pub value: f64, pub min: f64, pub max: f64, pub step: f64 }
    #[derive(Clone, Copy, PartialEq)]
    /// A host-neutral request for an advertised action on a retained node.
    pub struct SemanticActionRequest { pub target: NodeId, pub action: SemanticsActions, pub numeric: Option<f64> }
    #[derive(Clone, Default, PartialEq)]
    pub struct SemanticsNode {
        pub role: SemanticsRole, pub label: Option<SmolStr>, pub value: Option<SmolStr>,
        pub description: Option<SmolStr>, pub test_id: Option<SmolStr>, pub flags: SemanticsFlags,
        pub actions: SemanticsActions, pub numeric: Option<SemanticsNumeric>,
        pub labelled_by: Option<NodeId>, pub source_span: Option<SourceSpan>,
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
    pub struct SemanticsFlags: u16 {
        const FOCUSABLE = 1 << 0;
        const DISABLED = 1 << 1;
        const READ_ONLY = 1 << 2;
        const CHECKED = 1 << 3;
        const MIXED = 1 << 4;
        const EXPANDED = 1 << 5;
        const SELECTED = 1 << 6;
        const MODAL = 1 << 7;
        const HIDDEN = 1 << 8;
        const SECRET = 1 << 9;
        const AGENT_HIDDEN = 1 << 10;
        const CONFIRM_REQUIRED = 1 << 11;
        const DEBUG_OVERLAY = 1 << 12;
    }
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
    pub struct SemanticsActions: u8 {
        const ACTIVATE = 1 << 0;
        const FOCUS = 1 << 1;
        const EDIT_TEXT = 1 << 2;
        const SET_VALUE = 1 << 3;
        const INCREMENT = 1 << 4;
        const DECREMENT = 1 << 5;
        const EXPAND = 1 << 6;
        const COLLAPSE = 1 << 7;
    }
}

impl SemanticsNode {
    accessors! {
        pub(crate) fn hash(&self, hash: &mut impl Hasher) -> () = (
            (self.role, self.flags, self.actions, self.labelled_by, self.source_span),
            (&self.label, &self.value, &self.description, &self.test_id),
            self.numeric.map(|n| [n.value, n.min, n.max, n.step].map(f64::to_bits)),
        ).hash(hash);
    }
}

impl NodeId {
    accessors! {
        /// Accessibility's low 63 bits hold real node IDs. The top bit is for synthetic text runs.
        pub fn semantics_id(self) -> u64 = self.data().as_ffi() & (u64::MAX >> 1);
    }
}

impl UiTree {
    pub fn node_for_semantics_id(&self, raw: u64) -> Option<NodeId> {
        (raw >> 63 == 0).then_some(())?;
        [raw, raw | (1 << 63)]
            .into_iter()
            .map(|id| NodeId::from(KeyData::from_ffi(id)))
            .find(|&id| id.semantics_id() == raw && self.kind(id).is_some())
    }

    accessors! {
        pub fn authored_semantics(&self, id: NodeId) -> Option<&SemanticsNode> = self.semantics.get(id);
        pub fn semantic_action_allowed(&self, id: NodeId, action: SemanticsActions) -> bool =
            (self.focus_allowed(id) || action == A::ACTIVATE && self.layers().top_overlay()
                .is_some_and(|layer| layer.kind == LayerKind::Menu && layer.anchor == Some(id)))
                && self.semantic_node(id).is_some_and(|node| node.actions.contains(action));
        pub fn activate_semantic(&mut self, id: NodeId) -> bool = self.semantic_action_allowed(id, A::ACTIVATE)
            && self.trigger(id, "click", ChangeSource::Programmatic);
        pub fn set_semantics(&mut self, id: NodeId, semantics: Option<SemanticsNode>) -> () = {
            let current = self.authored_semantics(id);
            if self.kind(id).is_none() || current == semantics.as_ref() { return; }
            let overlay = |node: Option<&SemanticsNode>| node.is_some_and(|n| n.flags.contains(F::DEBUG_OVERLAY));
            let overlay_changed = overlay(current) != overlay(semantics.as_ref());
            match semantics {
                Some(node) => self.semantics.insert(id, node),
                None => self.semantics.remove(id),
            };
            self.invalidate(id, DirtyFlags::A11Y, InvalidationCause::Semantics);
            if overlay_changed && let Some(parent) = self.parent(id) { self.a11y_dirty.insert(parent); }
        };
        pub fn semantic_flags(&self, id: NodeId) -> SemanticsFlags = {
            let inherited = F::DISABLED | F::SECRET | F::AGENT_HIDDEN | F::DEBUG_OVERLAY | F::HIDDEN;
            successors(self.parent(id), |&id| self.parent(id)).fold(self.own_semantic_flags(id), |flags, parent| {
                flags | self.own_semantic_flags(parent).intersection(inherited)
            })
        };
        pub fn edit_semantic_value(&mut self, id: NodeId, action: SemanticsActions, value: UiValue) -> bool = {
            if !matches!(action, A::SET_VALUE | A::INCREMENT | A::DECREMENT)
                || !self.semantic_action_allowed(id, action) || self.text_edit(id).is_some_and(TextEditState::composing) {
                return false;
            }
            self.write_binding(id, "value").is_some_and(|binding| {
                self.emit_action(binding.action(id, value, EditPhase::Commit, ChangeSource::Programmatic));
                true
            })
        };
    }

    fn own_semantic_flags(&self, id: NodeId) -> SemanticsFlags {
        let Some(style) = self.style(id) else {
            return F::HIDDEN;
        };
        let mut flags = self.semantics.get(id).map_or(F::empty(), |node| node.flags);
        let state = self.pseudo_state(id);
        let modal = self
            .layers()
            .top_overlay()
            .is_some_and(|l| l.root == id && l.kind == LayerKind::Modal);
        for (enabled, flag) in [
            (state.contains(PseudoState::DISABLED), F::DISABLED),
            (state.contains(PseudoState::CHECKED), F::CHECKED),
            (state.contains(PseudoState::SELECTED), F::SELECTED),
            (accepts_focus(style), F::FOCUSABLE),
            (
                style.display == Display::None || self.layers().is_closed(id),
                F::HIDDEN,
            ),
            (modal, F::MODAL),
        ] {
            if enabled {
                flags.insert(flag);
            }
        }
        flags
    }

    /// Resolves native semantics and redacts private content before it leaves the retained tree.
    pub fn semantic_node(&self, id: NodeId) -> Option<SemanticsNode> {
        let kind = self.kind(id)?;
        let mut node = self.authored_semantics(id).cloned().unwrap_or_default();
        node.flags = self.semantic_flags(id);
        let click = self.event_action(id, "click").is_some();
        let input = self.is_text_input(id);
        if node.role == R::Auto {
            node.role = match kind {
                _ if click => R::Button,
                NodeKind::Box if self.style(id)?.overflow == Overflow::Scroll => R::ScrollView,
                NodeKind::Box => R::Box,
                NodeKind::Text(_) if input => R::TextInput,
                NodeKind::Text(_) | NodeKind::RichText(_) => R::Text,
                NodeKind::Sprite { .. } => R::Image,
                NodeKind::Viewport { .. } => R::Viewport,
                NodeKind::Custom { .. } => R::Custom,
            };
        }
        let defaults = [
            click.then_some(A::ACTIVATE),
            node.flags.contains(F::FOCUSABLE).then_some(A::FOCUS),
            input.then_some(A::EDIT_TEXT | A::SET_VALUE),
        ];
        node.actions.extend(defaults.into_iter().flatten());
        if node.flags.intersects(F::DISABLED | F::HIDDEN) {
            node.actions = A::empty();
        }
        if node.flags.intersects(F::READ_ONLY | F::SECRET) {
            node.actions
                .remove(A::EDIT_TEXT | A::SET_VALUE | A::INCREMENT | A::DECREMENT);
        }
        if node.flags.contains(F::SECRET) {
            return Some(SemanticsNode {
                actions: node.actions,
                role: node.role,
                flags: node.flags,
                source_span: node.source_span,
                ..Default::default()
            });
        }
        if let Some(text) = kind.text_content() {
            let text = || match text {
                crate::text::TextContent::Plain(text) => SmolStr::new(text),
                crate::text::TextContent::Rich(rich) => rich.text.clone(),
            };
            if input {
                node.value = Some(text());
            } else {
                node.label.get_or_insert_with(text);
            }
        }
        Some(node)
    }
}
