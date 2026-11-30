//! Hostless retained primitives over Fret's input, focus, layers, and action queue.

mod controls;
mod menu;
mod number;
mod theme;
mod tree_view;

pub use menu::Dropdown;
pub use number::{DragNumber, NumberRange};
pub use theme::WidgetThemePaths;
pub use tree_view::{TreeItem, TreeRowParts, TreeView};

use std::collections::HashMap;

use fret_core::behaviors::{FocusScope, KeepLifecycle, NavNeighbors, NavTarget, RovingFocus};
use fret_core::input::{CursorIcon, Modifiers};
use fret_core::layout::{Display, FlexDirection};
use fret_core::semantics::{
    SemanticsActions as SemanticAction, SemanticsFlags, SemanticsNode, SemanticsRole,
};
use fret_core::{
    ActionId, ChangeSource, EditMode, EditPhase, NodeId, NodeKind, NodeStyle, PathId,
    PointerEvents, RemovalCursor, TreeError, UiAction, UiTree, WriteBinding,
};
use fret_render::{NineSliceInsets, TextureId, UvRect};
use smol_str::SmolStr;

use self::menu::Menu;
use self::number::{NumberDraft, NumberMode};
use self::tree_view::{Branch, Outline};

/// The 12 canonical orthogonal widget primitives supported by Fret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    Box,
    Text,
    Sprite,
    Button,
    TextInput,
    ScrollView,
    DragNumber,
    Toggle,
    Dropdown,
    TreeView,
    Tabs,
    Viewport,
}

impl WidgetKind {
    pub const ALL: [Self; 12] = [
        Self::Box,
        Self::Text,
        Self::Sprite,
        Self::Button,
        Self::TextInput,
        Self::ScrollView,
        Self::DragNumber,
        Self::Toggle,
        Self::Dropdown,
        Self::TreeView,
        Self::Tabs,
        Self::Viewport,
    ];
}

/// Data used to mount a primitive. Apply visual styles through `NodeStyle` and tokens.
#[derive(Debug)]
pub enum Primitive {
    Box,
    Text(SmolStr),
    Sprite {
        texture: TextureId,
        uv: UvRect,
        nine_slice: Option<NineSliceInsets>,
    },
    Button {
        label: SmolStr,
        action: Option<ActionId>,
    },
    TextInput {
        value: SmolStr,
        binding: Option<WriteBinding>,
    },
    ScrollView,
    DragNumber(DragNumber),
    Toggle(Toggle),
    Dropdown(Dropdown),
    TreeView(TreeView),
    Tabs(Tabs),
    Viewport {
        texture: TextureId,
        uv: UvRect,
        interactive: bool,
        content_size: Option<[f32; 2]>,
    },
}

#[derive(Debug)]
pub struct Toggle {
    pub checked: bool,
    pub path: Option<PathId>,
    indicators: [SmolStr; 2],
}

impl Toggle {
    pub fn new(checked: bool, path: Option<PathId>) -> Self {
        Self {
            checked,
            path,
            indicators: ["□".into(), "✓".into()],
        }
    }

    #[must_use]
    pub fn with_indicators(
        mut self,
        checked: impl Into<SmolStr>,
        unchecked: impl Into<SmolStr>,
    ) -> Self {
        self.indicators = [unchecked.into(), checked.into()];
        self
    }
}

#[derive(Debug)]
pub struct Tab {
    pub label: SmolStr,
    pub lifecycle: KeepLifecycle,
}

#[derive(Debug)]
pub struct Tabs {
    pub items: Vec<Tab>,
    pub selected: usize,
    pub path: Option<PathId>,
}

#[derive(Debug)]
struct TabPage {
    header: NodeId,
    panel: Option<NodeId>,
    lifecycle: KeepLifecycle,
    display: Display,
}

#[derive(Debug)]
struct TabSet {
    pages: Vec<TabPage>,
    selected: Option<usize>,
    parking: NodeId,
    path: Option<PathId>,
}

#[derive(Debug)]
enum Control {
    Number(DragNumber),
    Toggle(Toggle),
    Menu(Menu),
    Outline(Outline),
    Tabs(TabSet),
}

#[derive(Debug, Clone, Copy)]
enum Target {
    Option(NodeId, usize),
    Tab(NodeId, usize),
    Row(Branch),
    Fold(NodeId),
}

/// Widget state for one `UiTree`. Dispatch through this registry for interactive primitives.
#[derive(Debug, Default)]
pub struct Widgets {
    tree_id: Option<fret_core::TreeId>,
    removals: Option<RemovalCursor>,
    kinds: HashMap<NodeId, WidgetKind>,
    controls: HashMap<NodeId, Control>,
    targets: HashMap<NodeId, Target>,
    number: Option<(NodeId, NumberMode)>,
    number_drafts: HashMap<NodeId, NumberDraft>,
    number_feedback: HashMap<NodeId, NodeId>,
    modifiers: Modifiers,
    next_drag_handle: u64,
}

impl Widgets {
    fn owns_tree(&self, tree: &UiTree) -> bool {
        self.tree_id.is_none_or(|id| id == tree.id())
    }
}

fn roving(tree: &mut UiTree, root: NodeId, order: &[NodeId], vertical: bool) {
    tree.set_focus_scope(
        root,
        Some(FocusScope {
            tab_order: order.to_vec(),
            remember_last: true,
            ..Default::default()
        }),
    );
    for (index, &id) in order.iter().enumerate() {
        let target = |backwards| {
            RovingFocus::step_index(
                order.len(),
                Some(index),
                fret_core::behaviors::FocusStep {
                    direction: if backwards {
                        fret_core::behaviors::FocusDirection::Backward
                    } else {
                        fret_core::behaviors::FocusDirection::Forward
                    },
                    wrap: true,
                },
            )
            .filter(|&neighbor| neighbor != index)
            .map_or(NavTarget::Block, |neighbor| {
                NavTarget::Node(order[neighbor])
            })
        };
        let (before, after) = (target(true), target(false));
        let links = if vertical {
            NavNeighbors {
                up: before,
                down: after,
                ..Default::default()
            }
        } else {
            NavNeighbors {
                left: before,
                right: after,
                ..Default::default()
            }
        };
        tree.set_nav_neighbors(id, Some(links));
    }
}

fn emit(
    tree: &mut UiTree,
    source: NodeId,
    path: Option<PathId>,
    mode: EditMode,
    phase: EditPhase,
    source_kind: ChangeSource,
) {
    if let Some(path) = path {
        tree.emit_action(UiAction::SetPath {
            source,
            path,
            mode,
            phase,
            source_kind,
        });
    }
}

fn spawn(
    tree: &mut UiTree,
    parent: Option<NodeId>,
    kind: NodeKind,
    style: NodeStyle,
) -> Result<NodeId, TreeError> {
    if parent.is_some_and(|id| tree.kind(id).is_none()) {
        return Err(TreeError::MissingNode);
    }
    let id = tree.spawn(kind, style);
    if let Some(parent) = parent {
        tree.append_child(parent, id)?;
    }
    Ok(id)
}

fn text_child(tree: &mut UiTree, parent: NodeId, label: SmolStr) -> Result<NodeId, TreeError> {
    spawn(
        tree,
        Some(parent),
        NodeKind::Text(label),
        NodeStyle::default().with(|style| {
            style.pointer_events = PointerEvents::None;
        }),
    )
}

fn focus_label(tree: &mut UiTree, parent: NodeId, label: SmolStr) -> Result<NodeId, TreeError> {
    let node = spawn(
        tree,
        Some(parent),
        NodeKind::Text(label),
        NodeStyle::default().with(|style| {
            style.focusable = true;
        }),
    )?;
    tree.set_control_activation(node, true);
    tree.set_cursor(node, Some(CursorIcon::Pointer));
    Ok(node)
}

fn column() -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.flex_direction = FlexDirection::Column;
    })
}

fn set_display(tree: &mut UiTree, id: NodeId, display: Display) {
    if let Some(mut style) = tree.style(id).cloned() {
        style.display = display;
        let _ = tree.set_style(id, style);
    }
}

fn set_semantics(tree: &mut UiTree, id: NodeId, role: SemanticsRole, label: Option<SmolStr>) {
    let actions = match role {
        SemanticsRole::Button
        | SemanticsRole::CheckBox
        | SemanticsRole::TreeItem
        | SemanticsRole::Tab
        | SemanticsRole::Option => SemanticAction::ACTIVATE,
        _ => SemanticAction::empty(),
    };
    tree.set_semantics(
        id,
        Some(SemanticsNode::new(role).with(|node| {
            node.label = label;
            node.actions = actions;
        })),
    );
}

fn set_expanded(tree: &mut UiTree, id: NodeId, expanded: bool) {
    if let Some(mut node) = tree.authored_semantics(id).cloned() {
        node.flags.set(SemanticsFlags::EXPANDED, expanded);
        node.actions.set(SemanticAction::EXPAND, !expanded);
        node.actions.set(SemanticAction::COLLAPSE, expanded);
        tree.set_semantics(id, Some(node));
    }
}
