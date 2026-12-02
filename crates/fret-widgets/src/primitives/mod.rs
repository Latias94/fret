//! Hostless retained primitives over Fret's input, focus, layers, and action queue.

mod authored;
mod controls;
mod menu;
mod number;
mod range;
mod store;
mod tabs;
mod theme;
mod tree_view;
mod typeahead;

pub use authored::WIDGET_TAGS;
pub use menu::{Dropdown, MenuItem};
pub use number::{DragNumber, NumberFeedback, NumberFormat, NumberRange};
pub use range::{
    ScrollBar, ScrollBarParts, ScrollSource, Slider, SliderParts, SplitPane, SplitPaneParts,
};
pub use tabs::{Tab, TabActivation, TabParts, Tabs, TabsParts};
pub use theme::WidgetThemePaths;
pub use tree_view::{
    TreeDrop, TreeItem, TreeModel, TreeModelError, TreeReparent, TreeRow, TreeRowParts,
    TreeRowStyle, TreeView, TreeVirtualOptions,
};

use std::collections::{HashMap, HashSet};

use fret_core::behaviors::FocusScope;
use fret_core::input::CursorIcon;
use fret_core::layout::{Display, FlexDirection};
use fret_core::semantics::{SemanticsActions as SemanticAction, SemanticsNode, SemanticsRole};
use fret_core::{
    ActionId, ChangeSource, EditMode, EditPhase, NodeId, NodeKind, NodeStyle, PathId,
    PointerFilter, RemovalCursor, TreeError, UiTree, WriteBinding,
};
use fret_render::{TextureId, UvRect};
use smol_str::SmolStr;

use self::menu::Menu;
use self::number::{NumberDraft, NumberInteraction, NumberMode};
use self::range::RangeControl;
use self::tabs::TabSet;
use self::tree_view::{Branch, Outline};
use self::typeahead::Typeahead;

/// The 12 canonical orthogonal widget primitives supported by Fret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    Button,
    TextInput,
    ScrollView,
    DragNumber,
    Toggle,
    Dropdown,
    TreeView,
    Tabs,
    Viewport,
    Slider,
    SplitPane,
    ScrollBar,
}
impl WidgetKind {
    pub const ALL: [Self; 12] = [
        Self::Button,
        Self::TextInput,
        Self::ScrollView,
        Self::DragNumber,
        Self::Toggle,
        Self::Dropdown,
        Self::TreeView,
        Self::Tabs,
        Self::Viewport,
        Self::Slider,
        Self::SplitPane,
        Self::ScrollBar,
    ];
}

/// Data used to mount a primitive. Apply visual styles through `NodeStyle` and tokens.
#[derive(Debug)]
pub enum Primitive {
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
        texture: Option<TextureId>,
        uv: UvRect,
        interactive: bool,
        content_size: Option<[f32; 2]>,
    },
    Slider(Box<Slider>),
    SplitPane(Box<SplitPane>),
    ScrollBar(Box<ScrollBar>),
}

#[derive(Debug)]
pub struct Toggle {
    pub checked: bool,
    pub path: Option<PathId>,
    indicators: Option<[SmolStr; 2]>,
}

impl Toggle {
    pub fn new(checked: bool, path: Option<PathId>) -> Self {
        Self {
            checked,
            path,
            indicators: Some(["□".into(), "✓".into()]),
        }
    }

    #[must_use]
    pub fn with_indicators(
        mut self,
        checked: impl Into<SmolStr>,
        unchecked: impl Into<SmolStr>,
    ) -> Self {
        self.indicators = Some([unchecked.into(), checked.into()]);
        self
    }
}

#[derive(Debug)]
enum Control {
    Number(DragNumber, NumberInteraction),
    Toggle(Toggle),
    Menu(Menu),
    Modal(authored::Modal),
    Outline(Outline),
    Tabs(TabSet),
    Range(RangeControl),
}

#[derive(Debug, Clone, Copy)]
enum Target {
    NumberHandle(NodeId),
    NumberStep(NodeId, i32),
    MenuTrigger(NodeId),
    Option(NodeId, usize),
    Tab(NodeId, usize),
    TabClose(NodeId, usize),
    ModalOpen(NodeId),
    ModalClose(NodeId),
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
    ranges: HashSet<NodeId>,
    range_drags: HashSet<NodeId>,
    virtual_trees: HashSet<NodeId>,
    drag_has_external_drop_policy: bool,
    deferred_menu_scope: Option<NodeId>,
    targets: HashMap<NodeId, Target>,
    number: Option<(NodeId, NumberMode)>,
    number_drafts: HashMap<NodeId, NumberDraft>,
    number_feedback: HashMap<NodeId, NodeId>,
    store_values: HashMap<(NodeId, store::ValueSlot), store::StoreValue>,
    authored: authored::AuthoredWidgets,
    next_drag_handle: u64,
}

impl Widgets {
    pub(crate) fn owns_tree(&self, tree: &UiTree) -> bool {
        self.tree_id.is_none_or(|id| id == tree.id())
    }
}

fn roving(tree: &mut UiTree, root: NodeId, order: &[NodeId], active: Option<NodeId>) {
    tree.set_focus_scope(
        root,
        Some(FocusScope {
            tab_order: order.to_vec(),
            roving: true,
            last_focused: active,
            ..Default::default()
        }),
    );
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
        tree.emit_path_edit(source, path, mode, phase, source_kind);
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
            style.pointer_filter = PointerFilter::IgnoreTree;
        }),
    )
}

fn focus_label(tree: &mut UiTree, parent: NodeId, label: SmolStr) -> Result<NodeId, TreeError> {
    let node = spawn(
        tree,
        Some(parent),
        NodeKind::Text(label),
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    )?;
    tree.set_control_activation(node, true);
    tree.node_mut(node)
        .and_then(|mut node| node.set_cursor(Some(CursorIcon::Pointer)))
        .unwrap_or_default();
    Ok(node)
}

fn column() -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.flex_direction = FlexDirection::Column;
    })
}

fn set_display(tree: &mut UiTree, id: NodeId, display: Display) {
    if let Some(mut style) = tree.style(id) {
        style.display = display;
        let _ = tree.node_mut(id).and_then(|mut node| node.set_style(style));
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
    tree.node_mut(id)
        .and_then(|mut node| {
            node.set_semantics(Some(SemanticsNode::new(role).with(|node| {
                node.label = label;
                node.actions = actions;
            })))
        })
        .unwrap_or_default();
}
