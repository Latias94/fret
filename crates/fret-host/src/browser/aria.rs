use std::{cell::Cell, rc::Rc};

use fret_core::{
    NodeId, OccupantId, TreeId, UiTree,
    semantics::{SemanticsFlags, SemanticsNode},
};
use fret_data::patch::VirtualItemKey;
use fret_render::Rect;

use super::BrowserCoordinates;

/// The stable key for a shadow element. A recycled slot takes the new item's key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AriaId {
    Node {
        tree: TreeId,
        semantics_id: u64,
    },
    VirtualItem {
        container: OccupantId,
        key: VirtualItemKey,
    },
    ImeProxy,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AriaNode {
    pub id: AriaId,
    pub parent: Option<AriaId>,
    pub target: OccupantId,
    pub semantics: SemanticsNode,
    pub rect_css: Rect,
}

impl AriaNode {
    pub const POINTER_EVENTS: &str = "none";

    pub fn css_transform(&self) -> String {
        format!(
            "translate3d({}px, {}px, 0)",
            self.rect_css.x, self.rect_css.y
        )
    }
}

/// Reconcile nodes by ID inside the shadow root. Apply `ime_proxy` to the existing textarea.
#[derive(Debug, Default)]
pub struct AriaProjection {
    pub nodes: Vec<AriaNode>,
    pub ime_proxy: Option<AriaNode>,
    pub focus: Option<AriaId>,
}

#[derive(Debug, Default)]
pub struct AriaProjector {
    active: bool,
    is_reconciling_focus: Rc<Cell<bool>>,
}

impl AriaProjector {
    /// Call on Tab or when the browser reports focus on the assistive entry point.
    pub fn activate(&mut self) {
        self.active = true;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_reconciling_focus(&self) -> bool {
        self.is_reconciling_focus.get()
    }

    /// Give this check to the DOM `focusin` listener so it can reject echoed focus before
    /// borrowing the application state that owns this projector.
    pub fn focus_reconciliation(&self) -> impl Fn() -> bool + 'static {
        let flag = Rc::clone(&self.is_reconciling_focus);
        move || flag.get()
    }

    /// No tree traversal or DOM output occurs before activation.
    /// Resolve virtual identity from the published mount's `virtual_item_key` and its container.
    pub fn project(
        &self,
        tree: &UiTree,
        root: NodeId,
        coordinates: BrowserCoordinates,
        editor: Option<OccupantId>,
        mut virtual_item: impl FnMut(NodeId) -> Option<(NodeId, VirtualItemKey)>,
    ) -> AriaProjection {
        if !self.active {
            return AriaProjection::default();
        }
        let mut projection = AriaProjection::default();
        let mut pending = vec![(root, None)];
        let mut semantics = tree.semantics_projection();
        let focused = tree.focused();
        while let Some((node, parent)) = pending.pop() {
            let Some(target) = tree.occupant_id(node) else {
                continue;
            };
            let Some(semantic) = semantics.node(node) else {
                continue;
            };
            if semantic
                .flags
                .intersects(SemanticsFlags::HIDDEN | SemanticsFlags::DEBUG_OVERLAY)
            {
                continue;
            }
            let proxy = editor == Some(target) && focused == Some(node);
            let id = if proxy {
                AriaId::ImeProxy
            } else if let Some((container, key)) = virtual_item(node)
                && let Some(container) = tree.occupant_id(container)
            {
                AriaId::VirtualItem { container, key }
            } else {
                AriaId::Node {
                    tree: tree.id(),
                    semantics_id: tree.semantics_id(node),
                }
            };
            if focused == Some(node) {
                projection.focus = Some(id.clone());
            }
            let child_parent = if proxy {
                parent.clone()
            } else {
                Some(id.clone())
            };
            pending.extend(
                tree.children(node)
                    .iter()
                    .rev()
                    .map(|&child| (child, child_parent.clone())),
            );
            let aria_node = AriaNode {
                id,
                parent,
                target,
                semantics: semantic,
                rect_css: coordinates.css_rect(tree.visual_bounds(node).unwrap_or_default()),
            };
            if proxy {
                projection.ime_proxy = Some(aria_node);
            } else {
                projection.nodes.push(aria_node);
            }
        }
        projection
    }

    /// Wrap the synchronous DOM focus call so its `focusin` cannot echo back to Fret.
    pub fn reconcile_focus<T>(&self, focus: impl FnOnce() -> T) -> Option<T> {
        if self.is_reconciling_focus.replace(true) {
            return None;
        }
        struct Reset<'a>(&'a Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _reset = Reset(&self.is_reconciling_focus);
        Some(focus())
    }

    /// Forwards assistive focus using the identity attached to the current DOM element.
    pub fn focus_from_dom(&self, tree: &mut UiTree, root: NodeId, target: OccupantId) -> bool {
        self.active
            && !self.is_reconciling_focus()
            && target.is_live_in(tree)
            && tree.set_accessibility_focus(root, target.node)
    }
}
