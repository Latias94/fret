use std::collections::{BTreeSet, HashMap};

use fret_core::behaviors::{Interaction, Layer, LayerKind, SelectionMode};
use fret_core::input::{ControlKeys, CursorIcon, DragKindId};
use fret_core::layout::Overflow;
use fret_core::semantics::{Orientation, SemanticsActions, SemanticsRole};
use fret_core::{
    ChangeSource, EditMode, EditPhase, EventKind, NodeId, NodeKind, PathId, PseudoState, SeatId,
    TreeError, UiTree, UiValue, WriteBinding,
};
use fret_data::{
    DataStore, SandboxTags, ValueKind,
    patch::{CustomTagSpec, MountDelta, MountedBlueprint},
    schema::{PartPlacement, PartSpec, PropSpec, PropType},
};
use smol_str::SmolStr;

use super::{
    Control, DragNumber, NumberFormat, NumberRange, Primitive, RangeControl, ScrollBar,
    ScrollBarParts, ScrollSource, Slider, SliderParts, SplitPane, SplitPaneParts, TabActivation,
    Tabs, Target, Toggle, TreeModel, TreeRowParts, TreeRowStyle, TreeView, TreeVirtualOptions,
    WidgetKind, Widgets, emit,
    number::{NUMBER_KEYS, set_scrub_cursor},
    tabs::AuthoredTab,
    tree_view::AuthoredTreeRow,
};
use super::{range::ScrollBarVisibility, store::ValueSlot};

use PropType::{Bool, Enum, Scalar, Text, Value};

const ORIENTATION: PropSpec = PropSpec::new("orientation", Enum(&["horizontal", "vertical"]));
const NUMERIC_VALUE: PropSpec = PropSpec::new("value", Scalar);
const NUMERIC_MIN: PropSpec = PropSpec::new("min", Scalar);
const NUMERIC_MAX: PropSpec = PropSpec::new("max", Scalar);
const NUMERIC_STEP: PropSpec = PropSpec::new("step", Scalar);

const MENU_PROPS: &[PropSpec] = &[
    PropSpec::new("value", Text),
    PropSpec::new("menu-group", Text),
];
const MENU_PARTS: &[PartSpec] = &[
    PartSpec::optional("trigger"),
    PartSpec::required("popup"),
    PartSpec::optional("label"),
    PartSpec::optional("option"),
    PartSpec::optional("check"),
    PartSpec::optional("separator"),
    PartSpec::optional("submenu"),
];

macro_rules! authored_tags {
    ($($tag:literal => $kind:ident $(.$option:ident($($arg:expr),*))*, $capability:ident, $props:expr, $parts:expr;)+) => {
        /// Opt-in tags for headless control attachment to authored `.fret` parts.
        pub const WIDGET_TAGS: &[CustomTagSpec] = &[
            $(CustomTagSpec::new($tag, &[])
                .with_sandbox_tag(SandboxTags::$capability)
                .with_properties($props)
                .with_parts($parts)
                $(.$option($($arg),*))*,)+
            CustomTagSpec::new("modal", &[]).with_sandbox_tag(SandboxTags::BOX).with_parts(&[
                PartSpec::optional("trigger"),
                PartSpec::required_with("popup", "trigger"),
                PartSpec::optional("close"),
            ]),
        ];

        fn kind(tag: &str) -> Option<WidgetKind> {
            Some(match tag { $($tag => WidgetKind::$kind,)+ _ => return None })
        }
    };
}

authored_tags! {
    "button" => Button, TEXT, &[], &[];
    "text_input" => TextInput, TEXT, &[], &[];
    "text_area" => TextInput, TEXT, &[], &[];
    "scroll_view" => ScrollView.with_default_overflow(Overflow::Visible, Overflow::Scroll), BOX, &[], &[];
    "scroll-view" => ScrollView.with_default_overflow(Overflow::Visible, Overflow::Scroll), BOX, &[], &[];
    "drag_number" => DragNumber.with_default_focusable(true), BOX, &[
        NUMERIC_VALUE, NUMERIC_MIN, NUMERIC_MAX, NUMERIC_STEP,
        PropSpec::new("integer", Bool),
        PropSpec::new("hide-scrub-cursor", Bool),
        PropSpec::new("drag-speed", Scalar),
        PropSpec::new("precision", Value(ValueKind::I64)),
        PropSpec::new("unit", Text),
    ], &[
        PartSpec::optional("input"), PartSpec::optional("handle"), PartSpec::optional("decrease"),
        PartSpec::optional("increase"), PartSpec::optional("feedback"), PartSpec::optional("fill"),
    ];
    "toggle" => Toggle.with_default_focusable(true).with_checked_scope(), BOX, &[PropSpec::new("value", Bool)], &[];
    "dropdown" => Dropdown.with_default_focusable(true), BOX, MENU_PROPS, MENU_PARTS;
    "menu" => Dropdown, BOX, MENU_PROPS, MENU_PARTS;
    "tabs" => Tabs, BOX, &[ORIENTATION, PropSpec::new("activation", Enum(&["automatic", "manual"]))], &[
        PartSpec::optional("strip"), PartSpec::optional("tab"), PartSpec::optional("panel"),
        PartSpec::optional("close"),
    ];
    "tree_view" => TreeView, BOX, &[
        PropSpec::new("selection-mode", Enum(&["single", "multiple"])),
        PropSpec::new("selection", Value(ValueKind::List)),
        PropSpec::new("expanded", Value(ValueKind::List)),
        PropSpec::new("model", Value(ValueKind::List)),
        PropSpec::new("row-height", Scalar),
        PropSpec::new("indentation", Scalar),
        PropSpec::new("overscan", Value(ValueKind::I64)),
        PropSpec::new("drag-kind", Value(ValueKind::I64)),
        PropSpec::new("activate-on-click", Bool),
    ], &[
        PartSpec::optional("row"), PartSpec::optional("row-group"), PartSpec::optional("children"),
        PartSpec::optional("fold"), PartSpec::optional("label"),
        PartSpec::optional("glyph"), PartSpec::optional("selected-row"), PartSpec::optional("focus-ring"),
        PartSpec::optional("hover-row"), PartSpec::optional("selected-hover-row"),
        PartSpec::optional("style-prototype").with_live_bindings(),
    ];
    "viewport" => Viewport, VIEWPORT, &[], &[];
    "slider" => Slider, BOX, &[NUMERIC_VALUE, NUMERIC_MIN, NUMERIC_MAX, NUMERIC_STEP, ORIENTATION], &[
        PartSpec::required("track").with_placement(PartPlacement::DirectChild),
        PartSpec::required("thumb").with_placement(PartPlacement::DirectChildOrChildOf("track")),
        PartSpec::optional("fill").with_placement(PartPlacement::DirectChildOrChildOf("track")),
    ];
    "split_pane" => SplitPane, BOX, &[
        NUMERIC_VALUE, NUMERIC_STEP, ORIENTATION,
        PropSpec::new("ratio", Scalar), PropSpec::new("reset-ratio", Scalar),
        PropSpec::new("min-first", Scalar), PropSpec::new("min-second", Scalar),
        PropSpec::new("max-first", Scalar), PropSpec::new("max-second", Scalar),
    ], &[
        PartSpec::at_least("pane", 2).with_placement(PartPlacement::DirectChild),
        PartSpec::required("divider").with_placement(PartPlacement::DirectChild),
    ];
    "scroll_bar" => ScrollBar, BOX, &[
        NUMERIC_VALUE, NUMERIC_STEP, ORIENTATION,
        PropSpec::new("content-size", Scalar), PropSpec::new("viewport-size", Scalar),
        PropSpec::new("min-thumb-length", Scalar),
        PropSpec::new("visibility", Enum(&["scrolling", "hover", "always"])),
    ], &[
        PartSpec::required("track").with_placement(PartPlacement::DirectChild),
        PartSpec::required("thumb").with_placement(PartPlacement::DirectChildOrChildOf("track")),
        PartSpec::optional("viewport").with_placement(PartPlacement::DirectChild),
    ];
}

fn is_widget_descriptor(spec: &CustomTagSpec) -> bool {
    WIDGET_TAGS.iter().any(|widget| {
        widget.tag == spec.tag
            && widget.is_part_boundary() == spec.is_part_boundary()
            && widget.parts() == spec.parts()
            && widget.properties().eq(spec.properties())
    })
}

fn registered(mount: &MountedBlueprint, tag: &str) -> bool {
    mount
        .module()
        .custom_tags()
        .iter()
        .any(|spec| spec.tag == tag && is_widget_descriptor(spec))
}

fn part_boundary(mount: &MountedBlueprint, tag: &str) -> bool {
    mount
        .module()
        .custom_tags()
        .iter()
        .find(|spec| spec.tag == tag)
        .is_some_and(CustomTagSpec::is_part_boundary)
}

#[derive(Debug, Default)]
pub(super) struct AuthoredWidgets {
    attached: HashMap<NodeId, Attachment>,
    owners: HashMap<NodeId, NodeId>,
    deferred_ranges: HashMap<NodeId, BTreeSet<NodeId>>,
    pub(super) controlled_toggles: BTreeSet<NodeId>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Attachment {
    controller: NodeId,
    pub(super) parts: Vec<(SmolStr, NodeId)>,
}

#[derive(Debug)]
pub(super) struct Modal {
    popup: NodeId,
    trigger: Option<NodeId>,
    path: Option<WriteBinding>,
    dismiss_escape: bool,
    dismiss_backdrop: bool,
}

impl Modal {
    fn present(&self, tree: &mut UiTree, owner: NodeId, open: bool) -> bool {
        let popup = self.popup;
        let result = if open && !tree.layers().contains(popup) {
            let surface = tree.interaction_root(if popup == owner {
                tree.parent(owner).unwrap_or(owner)
            } else {
                owner
            });
            tree.open_layer(
                surface,
                Layer::new(popup, LayerKind::Modal).with(|layer| {
                    layer.anchor = self.trigger;
                    layer.dismiss_on_escape = self.dismiss_escape;
                    layer.dismiss_on_backdrop = self.dismiss_backdrop;
                }),
            )
            .is_ok()
        } else if !open {
            tree.park_layer(popup).is_ok()
        } else {
            true
        };
        tree.set_pseudo_state(owner, PseudoState::OPEN, tree.layers().contains(popup));
        result
    }
}

impl Attachment {
    fn read(tree: &UiTree, mount: &MountedBlueprint, root: NodeId) -> Self {
        let mut parts = Vec::new();
        let mut pending: Vec<_> = tree.children(root).iter().rev().copied().collect();
        while let Some(node) = pending.pop() {
            let Some(tag) = mount.tag(node) else { continue };
            if let Some(part) = mount.part(node) {
                parts.push((part.into(), node));
            }
            if !part_boundary(mount, tag) {
                pending.extend(tree.children(node).iter().rev().copied());
            }
        }
        Self {
            controller: root,
            parts,
        }
    }

    pub(super) fn part(&self, name: &str) -> Option<NodeId> {
        self.parts
            .iter()
            .find_map(|(part, node)| (part == name).then_some(*node))
    }

    fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.parts
            .iter()
            .filter_map(move |(part, node)| (part == name).then_some(*node))
    }

    fn same_number_controls(&self, other: &Self) -> bool {
        self.controller == other.controller
            && self
                .parts
                .iter()
                .filter(|(name, _)| name != "fill")
                .eq(other.parts.iter().filter(|(name, _)| name != "fill"))
    }
}

impl AuthoredWidgets {
    pub(super) fn forget(&mut self, node: NodeId) {
        self.deferred_ranges.remove(&node);
        self.controlled_toggles.remove(&node);
        if let Some(attachment) = self.attached.remove(&node) {
            for (_, part) in attachment.parts {
                if self.owners.get(&part) == Some(&node) {
                    self.owners.remove(&part);
                }
            }
        }
        self.owners.remove(&node);
    }

    pub(super) fn reconcile_removals(&mut self, tree: &UiTree) {
        self.attached.retain(|&root, _| tree.kind(root).is_some());
        self.controlled_toggles
            .retain(|&root| tree.kind(root).is_some());
        self.owners
            .retain(|&part, owner| tree.kind(part).is_some() && tree.kind(*owner).is_some());
        self.deferred_ranges.retain(|&mount, ranges| {
            ranges.retain(|&node| tree.kind(node).is_some());
            tree.kind(mount).is_some() && !ranges.is_empty()
        });
    }
}

impl Widgets {
    pub(crate) fn attaches_mount(mount: &MountedBlueprint) -> bool {
        mount
            .module()
            .custom_tags()
            .iter()
            .any(is_widget_descriptor)
    }

    /// Attaches controllers to changed authored nodes. The mount must opt into change tracking.
    pub fn sync_mount(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        delta: &MountDelta,
    ) {
        if !self.owns_tree(tree) || tree.id() != mount.tree_id() || !Self::attaches_mount(mount) {
            return;
        }
        let mut changed = self
            .authored
            .deferred_ranges
            .remove(&mount.root())
            .unwrap_or_default();
        for &node in &delta.removed {
            if let Some(owner) = self.authored.owners.remove(&node) {
                changed.insert(owner);
            }
            self.detach_authored(tree, node);
        }
        for &node in delta
            .spawned
            .iter()
            .chain(&delta.props_changed)
            .chain(&delta.sessions_reset)
        {
            if let Some(&owner) = self.authored.owners.get(&node) {
                changed.insert(owner);
            }
            let mut next = Some(node);
            while let Some(candidate) = next {
                let Some(tag) = mount.tag(candidate) else {
                    break;
                };
                if registered(mount, tag) {
                    changed.insert(candidate);
                    if mount.part(candidate).is_none() {
                        break;
                    }
                }
                next = tree.parent(candidate);
            }
            if self.authored.attached.contains_key(&node)
                && !mount.tag(node).is_some_and(|tag| registered(mount, tag))
            {
                self.detach_authored(tree, node);
            }
        }
        for root in changed {
            if let Some(tag) = mount.tag(root).filter(|tag| registered(mount, tag)) {
                self.sync_authored(
                    tree,
                    store,
                    mount,
                    root,
                    kind(tag),
                    delta.sessions_reset.binary_search(&root).is_ok(),
                );
            }
        }
    }

    fn detach_authored(&mut self, tree: &mut UiTree, root: NodeId) {
        let Some(old) = self.authored.attached.remove(&root) else {
            return;
        };
        self.authored.controlled_toggles.remove(&root);
        let controller = old.controller;
        self.cancel_number(tree, controller, ChangeSource::Programmatic);
        match self.controls.remove(&controller) {
            Some(Control::Modal(modal)) => tree.unregister_layer(modal.popup),
            Some(Control::Menu(menu)) => menu.unregister_layers(tree),
            Some(Control::Outline(mut outline)) => {
                self.remove_virtual_tree(tree, controller, &mut outline);
            }
            Some(Control::Range(mut range)) => {
                let focus = range.focus_target(root);
                tree.suspend_input(focus);
                range.cancel_edit(tree, root);
                tree.cancel_path_edits(root);
                range.detach_parts(tree);
            }
            _ => {}
        }
        self.kinds.remove(&controller);
        self.kinds.remove(&root);
        self.ranges.remove(&root);
        self.range_drags.remove(&root);
        self.forget_store_values(controller);
        self.number_feedback.remove(&controller);
        for (_, part) in old.parts {
            if self.authored.owners.get(&part) == Some(&root) {
                self.authored.owners.remove(&part);
            }
            self.targets.remove(&part);
            self.forget_store_values(part);
        }
    }

    fn sync_authored(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
        widget: Option<WidgetKind>,
        reset: bool,
    ) {
        if tree.kind(root).is_none() {
            return;
        }
        if widget == Some(WidgetKind::Button) {
            let cursor = tree
                .style(root)
                .filter(|style| style.cursor.is_none())
                .map(|_| CursorIcon::Pointer);
            let _ = tree
                .node_mut(root)
                .and_then(|mut node| node.set_cursor(cursor));
            if mount.part(root).is_some() {
                return;
            }
        }
        let mut anatomy = Attachment::read(tree, mount, root);
        if widget == Some(WidgetKind::DragNumber) {
            anatomy.controller = anatomy.part("input").unwrap_or(root);
        }
        let compatible_parts = match widget {
            Some(WidgetKind::Tabs | WidgetKind::TreeView) => true,
            Some(WidgetKind::DragNumber) => self
                .authored
                .attached
                .get(&root)
                .is_some_and(|previous| previous.same_number_controls(&anatomy)),
            _ => self.authored.attached.get(&root) == Some(&anatomy),
        };
        if reset || !compatible_parts || self.kind(root) != widget {
            self.detach_authored(tree, root);
        }
        let id = anatomy.controller;
        let prop = |name: &str| {
            mount
                .active_prop(store, root, name)
                .unwrap_or(UiValue::Null)
        };
        let binding = |name| mount.write_binding(root, name).map(|binding| binding.path);
        let value = prop("value");
        let path = binding("value");
        let numeric = |name, default| scalar(&prop(name)).unwrap_or(default);
        match widget.unwrap_or(WidgetKind::Button) {
            WidgetKind::DragNumber => {
                let range =
                    if prop("integer") == UiValue::Bool(true) || matches!(value, UiValue::I64(_)) {
                        NumberRange::integer(integer(&prop("min")), integer(&prop("max")))
                    } else {
                        NumberRange::float(scalar(&prop("min")), scalar(&prop("max")))
                    };
                let range = range.normalized();
                let speed = numeric("drag-speed", 1.0) as f32;
                let fill = anatomy.part("fill");
                let hide_scrub_cursor = prop("hide-scrub-cursor") == UiValue::Bool(true);
                let format = NumberFormat {
                    precision: match prop("precision") {
                        UiValue::I64(value) => u8::try_from(value).ok(),
                        _ => None,
                    },
                    unit: prop("unit").as_str().map(SmolStr::new),
                    step: scalar(&prop("step")).filter(|step| *step > 0.0),
                };
                if let Some(Control::Number(config, interaction)) = self.controls.get_mut(&id) {
                    if !matches!(tree.kind(id), Some(NodeKind::Text(_))) {
                        let _ = tree
                            .node_mut(id)
                            .and_then(|mut node| node.set_kind(NodeKind::Text(SmolStr::default())));
                    }
                    if config.format != format || config.speed != speed || config.path != path {
                        interaction.fine_step = None;
                    }
                    config.format = format;
                    config.speed = speed;
                    (config.path, config.range) = (path, range);
                    attach_focusable(tree, id, NUMBER_KEYS);
                    if !tree.is_text_editing(id) {
                        set_scrub_cursor(tree, id);
                        config.show(tree, id, fill);
                    }
                } else {
                    let _ = tree.node_mut(id).and_then(|mut node| {
                        node.set_kind(NodeKind::Text(SmolStr::default()))?;
                        node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
                    });
                    tree.set_text_input(id, None);
                    if self
                        .configure(
                            tree,
                            id,
                            Primitive::DragNumber(DragNumber {
                                value: value.clone(),
                                range,
                                speed,
                                path,
                                format,
                            }),
                        )
                        .is_err()
                    {
                        return;
                    }
                    set_role(tree, id, SemanticsRole::SpinButton);
                }
                if let Some(Control::Number(_, interaction)) = self.controls.get_mut(&id) {
                    interaction.fill = fill;
                    interaction.hide_scrub_cursor = hide_scrub_cursor;
                }
                let _ = tree.node_mut(id).and_then(|mut node| {
                    node.edit_style(|style| style.overflow_x = Overflow::Clip)
                });
                self.kinds.insert(id, WidgetKind::DragNumber);
                if let Some(handle) = anatomy.part("handle").filter(|&handle| handle != id) {
                    tree.set_control_activation(handle, true);
                    tree.set_touch_drag(handle, true);
                    set_scrub_cursor(tree, handle);
                    self.targets.insert(handle, Target::NumberHandle(id));
                }
                if id == root && path.is_some() {
                    // Keep the text editor from publishing a raw string for this numeric binding.
                    tree.set_write_bindings(id, &[]);
                }
                for (name, direction) in [("decrease", -1), ("increase", 1)] {
                    if let Some(stepping) = anatomy.part(name) {
                        attach_focusable(tree, stepping, ControlKeys::empty());
                        set_role(tree, stepping, SemanticsRole::Button);
                        self.targets
                            .insert(stepping, Target::NumberStep(id, direction));
                    }
                }
                if let Some(feedback) = anatomy.part("feedback")
                    && self.number_feedback.get(&id) != Some(&feedback)
                {
                    let _ = self.set_number_feedback_label(tree, id, feedback);
                }
                self.track_value(id, path);
                if path.is_none() {
                    let _ = self.set_number_value(tree, id, value);
                }
                self.update_number_semantics(tree, id);
            }
            WidgetKind::Toggle => {
                attach_focusable(tree, root, ControlKeys::empty());
                let checked = mount.active_prop(store, root, "checked");
                let path = binding(if checked.is_some() {
                    "checked"
                } else {
                    "value"
                });
                let value = checked.or_else(|| mount.active_prop(store, root, "value"));
                let value = if value.is_some() {
                    self.authored.controlled_toggles.insert(root);
                    value
                } else {
                    self.authored
                        .controlled_toggles
                        .remove(&root)
                        .then_some(UiValue::Bool(false))
                };
                if let Some(Control::Toggle(toggle)) = self.controls.get_mut(&root) {
                    toggle.path = path;
                } else {
                    let config = Toggle {
                        checked: value == Some(UiValue::Bool(true)),
                        path,
                        indicators: None,
                    };
                    let _ = self.configure(tree, root, Primitive::Toggle(config));
                }
                set_role(tree, root, SemanticsRole::CheckBox);
                self.track_value(root, path);
                if let Some(value) = value
                    && path.is_none()
                {
                    let _ = self.set_value(tree, root, value);
                }
            }
            WidgetKind::TextInput => {
                self.track_value(root, path);
                if let Ok(mut node) = tree.node_mut(root) {
                    let _ = node.set_cursor(Some(CursorIcon::Text));
                }
                if path.is_none() {
                    tree.set_pseudo_state(
                        root,
                        PseudoState::INDETERMINATE,
                        value == UiValue::Null && mount.active_prop(store, root, "value").is_some(),
                    );
                }
            }
            WidgetKind::Dropdown => {
                let authored = self.attach_menu(tree, store, mount, root, &anatomy);
                let Some(mut menu) = authored else {
                    return;
                };
                if let Some(Control::Menu(previous)) = self.controls.remove(&root) {
                    menu.inherit_runtime(tree, root, previous);
                }
                self.track_value(root, path);
                menu.set_path(path);
                self.controls.insert(root, Control::Menu(menu));
                if mount.active_prop(store, root, "value").is_some() {
                    let _ = self.set_value(tree, root, value);
                }
            }
            WidgetKind::Tabs => {
                if self
                    .attach_authored_tabs(tree, store, mount, root, &anatomy)
                    .is_err()
                {
                    return;
                }
                self.track_value(root, path);
                if mount.active_prop(store, root, "value").is_some() {
                    let _ = self.set_tabs_value(tree, root, &value);
                }
            }
            WidgetKind::TreeView => {
                if self
                    .attach_authored_tree(tree, store, mount, root, &anatomy)
                    .is_err()
                {
                    return;
                }
            }
            WidgetKind::Slider | WidgetKind::SplitPane | WidgetKind::ScrollBar => {
                let widget = widget.expect("range widget kind");
                if self.controls.get(&root).is_some_and(
                    |control| matches!(control, Control::Range(range) if range.is_dragging()),
                ) {
                    self.authored
                        .deferred_ranges
                        .entry(mount.root())
                        .or_default()
                        .insert(root);
                } else {
                    let Some(mut range) = attach_range(tree, &anatomy, widget, &prop, path) else {
                        return;
                    };
                    if let Some(Control::Range(previous)) = self.controls.get(&root) {
                        range.inherit_scroll_activity(previous);
                    }
                    if widget == WidgetKind::ScrollBar {
                        range.sync_layout(tree, root);
                    }
                    self.ranges.insert(root);
                    self.track_value(root, range.path());
                    self.controls.insert(root, Control::Range(range));
                    if value == UiValue::Null && mount.active_prop(store, root, "value").is_some() {
                        let _ = self.set_value(tree, root, value);
                    }
                }
            }
            WidgetKind::Button if widget.is_none() => {
                let modal = Modal {
                    popup: anatomy.part("popup").unwrap_or(root),
                    trigger: anatomy.part("trigger"),
                    path: mount.write_binding(root, "open"),
                    dismiss_escape: prop("dismiss-on-escape") != UiValue::Bool(false),
                    dismiss_backdrop: prop("dismiss-on-backdrop") != UiValue::Bool(false),
                };
                if modal.popup == root && modal.trigger.is_some() {
                    return;
                }
                set_role(tree, modal.popup, SemanticsRole::Dialog);
                for (node, target) in [
                    (modal.trigger, Target::ModalOpen(root)),
                    (anatomy.part("close"), Target::ModalClose(root)),
                ] {
                    if let Some(node) = node {
                        attach_focusable(tree, node, ControlKeys::empty());
                        set_role(tree, node, SemanticsRole::Button);
                        self.targets.insert(node, target);
                    }
                }
                if modal.popup != root {
                    let write = modal.path.map(|binding| ("open".into(), binding));
                    tree.set_write_bindings(modal.popup, write.as_slice());
                }
                let open = match mount.active_prop(store, root, "open") {
                    Some(value) => value == UiValue::Bool(true),
                    None => tree.layers().contains(modal.popup),
                };
                let _ = modal.present(tree, root, open);
                self.track_slot(
                    root,
                    ValueSlot::Open,
                    modal.path.map(|binding| binding.path),
                );
                self.controls.insert(root, Control::Modal(modal));
            }
            WidgetKind::ScrollView => {
                let pinned_viewport = mount.part(root) == Some("viewport")
                    && tree.parent(root).and_then(|parent| mount.tag(parent)) == Some("scroll_bar");
                if !pinned_viewport && mount.active_prop(store, root, "focusable").is_none() {
                    let _ = tree.node_mut(root).and_then(|mut node| {
                        node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
                    });
                }
            }
            WidgetKind::Button | WidgetKind::Viewport => {}
        }
        self.tree_id = Some(tree.id());
        self.removals.get_or_insert_with(|| tree.removal_cursor());
        if let Some(widget) = widget {
            self.kinds.insert(root, widget);
        }
        if let Some(previous) = self.authored.attached.remove(&root) {
            for (_, part) in previous.parts {
                if self.authored.owners.get(&part) == Some(&root) {
                    self.authored.owners.remove(&part);
                }
            }
        }
        for &(_, part) in &anatomy.parts {
            self.authored.owners.insert(part, root);
        }
        self.authored.attached.insert(root, anatomy);
    }

    fn attach_authored_tabs(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
        parts: &Attachment,
    ) -> Result<(), TreeError> {
        let strip = parts.part("strip").unwrap_or(root);
        let mut panels: HashMap<_, _> = parts
            .named("panel")
            .filter_map(|node| Some((part_key(tree, store, mount, node)?, node)))
            .collect();
        let mut closes: HashMap<_, _> = parts
            .named("close")
            .filter_map(|node| Some((part_key(tree, store, mount, node)?, node)))
            .collect();
        let mut tabs = Vec::new();
        for header in parts.named("tab") {
            let key = part_key(tree, store, mount, header).ok_or(TreeError::InvalidChildOrder)?;
            let close = closes.remove(&key).or_else(|| {
                tree.children(header)
                    .iter()
                    .copied()
                    .find(|&node| mount.part(node) == Some("close"))
            });
            tabs.push(AuthoredTab {
                panel: panels.remove(&key),
                closable: mount.active_prop(store, header, "closable") == Some(UiValue::Bool(true)),
                key,
                header,
                close,
            });
        }
        let prop = |name| mount.active_prop(store, root, name).unwrap_or_default();
        self.attach_tabs(
            tree,
            root,
            strip,
            tabs,
            Tabs {
                path: mount
                    .write_binding(root, "value")
                    .map(|binding| binding.path),
                selected: prop("value").as_str().map(SmolStr::new),
                orientation: orientation(prop("orientation"), Orientation::Horizontal),
                activation: if prop("activation").as_str() == Some("manual") {
                    TabActivation::Manual
                } else {
                    TabActivation::Automatic
                },
                on_close: mount.event_action(root, &EventKind::named("close")),
                ..Default::default()
            },
        )
    }

    fn attach_authored_tree(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
        parts: &Attachment,
    ) -> Result<(), TreeError> {
        let prop = |name| mount.active_prop(store, root, name);
        let mode = if prop("selection-mode").as_ref().and_then(UiValue::as_str) == Some("multiple")
        {
            SelectionMode::Multiple
        } else {
            SelectionMode::Single
        };
        let model = prop("model");
        let mut config = if model.is_some() {
            let mut options = TreeVirtualOptions::default();
            options.row_height = prop("row-height")
                .as_ref()
                .and_then(scalar)
                .map_or(options.row_height, |value| value as f32);
            options.indentation = prop("indentation")
                .as_ref()
                .and_then(scalar)
                .map_or(options.indentation, |value| value as f32);
            options.overscan = prop("overscan")
                .and_then(|value| usize::try_from(value.as_i64()?).ok())
                .unwrap_or(options.overscan);
            if tree
                .style(root)
                .is_some_and(|style| style.overflow_y != Overflow::Scroll)
            {
                options.viewport = tree.parent(root).filter(|&parent| {
                    tree.style(parent)
                        .is_some_and(|style| style.overflow_y == Overflow::Scroll)
                });
            }
            TreeView::virtualized(TreeModel::default(), mode)
                .with_virtual_options(options)
                .with_row_style(virtual_row_style(tree, parts))
        } else {
            TreeView::new(Vec::new(), mode)
        };
        config.drag_kind = prop("drag-kind")
            .and_then(|value| u32::try_from(value.as_i64()?).ok())
            .map(DragKindId);
        config.selection_path = mount
            .write_binding(root, "selection")
            .map(|binding| binding.path);
        config.expanded_path = mount
            .write_binding(root, "expanded")
            .map(|binding| binding.path);
        config.on_select = mount.event_action(root, &EventKind::named("select"));
        config.on_expand = mount.event_action(root, &EventKind::Expand);
        config.on_activate = mount.event_action(root, &EventKind::named("activate"));
        config.on_rename = mount.event_action(root, &EventKind::named("rename"));
        config.on_delete = mount.event_action(root, &EventKind::named("delete"));
        config.on_drop = mount.event_action(root, &EventKind::Drop);
        let (selection, expanded) = (config.selection_path, config.expanded_path);
        if let Some(model) = model {
            let activate_on_click = prop("activate-on-click") == Some(UiValue::Bool(true));
            self.attach_virtual_tree(tree, root, config, model, activate_on_click)?;
        } else {
            let rows = authored_tree_rows(tree, store, mount, root, parts)?;
            self.attach_tree_view(tree, root, rows, config)?;
        }
        self.track_slot(root, ValueSlot::Selection, selection);
        self.track_slot(root, ValueSlot::Expanded, expanded);
        if let Some(value) = prop("selection") {
            let _ = self.set_tree_selection_value(tree, root, &value);
        }
        if let Some(value) = prop("expanded") {
            let _ = self.set_tree_expanded_value(tree, root, &value);
        }
        Ok(())
    }

    /// Finds a named authored widget part without searching its children at input time.
    pub fn part(&self, root: NodeId, name: &str) -> Option<NodeId> {
        self.authored.attached.get(&root)?.part(name)
    }

    pub(super) fn toggle_modal(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        owner: NodeId,
        from: NodeId,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let Some(Control::Modal(modal)) = self.controls.get(&owner) else {
            return false;
        };
        let open = matches!(self.targets.get(&from), Some(Target::ModalOpen(_)));
        if !tree.can_interact_for_seat(surface, seat, from, Interaction::Activate)
            || !modal.present(tree, owner, open)
        {
            return false;
        }
        emit(
            tree,
            owner,
            modal.path.map(|binding| binding.path),
            EditMode::Absolute(UiValue::Bool(open)),
            EditPhase::Commit,
            source,
        );
        if !open {
            let _ = tree.trigger(modal.popup, &EventKind::Dismiss, source);
        }
        true
    }

    pub(super) fn sync_modal_semantics(&self, tree: &mut UiTree) {
        let changed: Vec<_> = tree
            .dirty_nodes()
            .iter()
            .filter_map(|node| {
                let owner = self.authored.owners.get(node).copied().unwrap_or(*node);
                let Some(Control::Modal(modal)) = self.controls.get(&owner) else {
                    return None;
                };
                (modal.popup == *node).then_some((owner, tree.layers().contains(modal.popup)))
            })
            .collect();
        for (owner, open) in changed {
            tree.set_pseudo_state(owner, PseudoState::OPEN, open);
        }
    }

    pub(super) fn apply_modal_value(&self, tree: &mut UiTree, root: NodeId, open: bool) -> bool {
        matches!(self.controls.get(&root), Some(Control::Modal(modal)) if modal.present(tree, root, open))
    }
}

fn virtual_row_style(tree: &UiTree, parts: &Attachment) -> TreeRowStyle {
    let style = |name| parts.part(name).and_then(|id| tree.style(id));
    let mut resolved = TreeRowStyle::default();
    resolved.row = style("row").unwrap_or(resolved.row);
    resolved.selected = style("selected-row");
    resolved.hovered = style("hover-row");
    resolved.selected_hovered = style("selected-hover-row");
    resolved.focus_ring = style("focus-ring").and_then(|style| style.decoration);
    resolved.fold = style("fold").unwrap_or(resolved.fold);
    resolved.label = style("label").unwrap_or(resolved.label);
    resolved.label_text = parts
        .part("label")
        .and_then(|id| tree.text_style(id))
        .cloned();
    let glyph = parts.part("glyph").or_else(|| {
        tree.children(parts.part("fold")?)
            .iter()
            .copied()
            .find(|&node| matches!(tree.kind(node), Some(NodeKind::Icon(_))))
    });
    resolved.glyph = glyph
        .and_then(|id| tree.style(id))
        .unwrap_or(resolved.glyph);
    resolved.chevron = glyph.and_then(|id| match tree.kind(id)? {
        NodeKind::Icon(icon) => Some(icon.clone()),
        _ => None,
    });
    resolved
}

fn authored_tree_rows(
    tree: &UiTree,
    store: &DataStore,
    mount: &MountedBlueprint,
    root: NodeId,
    parts: &Attachment,
) -> Result<Vec<AuthoredTreeRow>, TreeError> {
    let mut rows = Vec::new();
    let mut owners = HashMap::new();
    for row in parts.named("row") {
        let key = part_key(tree, store, mount, row).ok_or(TreeError::InvalidChildOrder)?;
        let group = tree
            .parent(row)
            .filter(|&parent| mount.part(parent) == Some("row-group"))
            .unwrap_or(row);
        owners.insert(row, rows.len());
        owners.insert(group, rows.len());
        rows.push(AuthoredTreeRow {
            key,
            row,
            parts: TreeRowParts {
                group,
                children: None,
                fold: None,
                label: None,
            },
            expanded: mount.active_prop(store, row, "expanded") == Some(UiValue::Bool(true)),
        });
    }
    for (name, node) in &parts.parts {
        if !matches!(name.as_str(), "children" | "fold" | "label") {
            continue;
        }
        if let Some(index) =
            std::iter::successors(tree.parent(*node), |&parent| tree.parent(parent))
                .take_while(|&parent| parent != root)
                .find_map(|parent| owners.get(&parent))
                .copied()
        {
            let parts = &mut rows[index].parts;
            match name.as_str() {
                "children" => parts.children = Some(*node),
                "fold" => parts.fold = Some(*node),
                "label" => parts.label = Some(*node),
                _ => {}
            }
        }
    }
    Ok(rows)
}

fn part_key(
    tree: &UiTree,
    store: &DataStore,
    mount: &MountedBlueprint,
    node: NodeId,
) -> Option<SmolStr> {
    mount
        .active_prop(store, node, "item-key")
        .and_then(|value| value.as_str().map(SmolStr::new))
        .or_else(|| tree.key(node).map(SmolStr::new))
        .or_else(|| {
            mount
                .active_prop(store, node, "value")
                .and_then(|value| value.as_str().map(SmolStr::new))
        })
}

fn orientation(value: UiValue, default: Orientation) -> Orientation {
    match value.as_str() {
        Some("horizontal") => Orientation::Horizontal,
        Some("vertical") => Orientation::Vertical,
        _ => default,
    }
}

pub(super) fn scalar(value: &UiValue) -> Option<f64> {
    value
        .as_f64()
        .filter(|value| value.is_finite())
        .or_else(|| value.as_i64().map(|value| value as f64))
}

fn integer(value: &UiValue) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| scalar(value).map(|value| value.round() as i64))
}

fn attach_range(
    tree: &mut UiTree,
    anatomy: &Attachment,
    widget: WidgetKind,
    prop: &impl Fn(&str) -> UiValue,
    path: Option<PathId>,
) -> Option<RangeControl> {
    let root = anatomy.controller;
    let value = |name, default| scalar(&prop(name)).unwrap_or(default);
    let direction = |default| orientation(prop("orientation"), default);
    match widget {
        WidgetKind::Slider => {
            let parts = SliderParts {
                track: anatomy.part("track")?,
                fill: anatomy.part("fill"),
                thumb: anatomy.part("thumb")?,
            };
            let min = value("min", 0.0);
            let mut config = Slider::new(value("value", min), min, value("max", 1.0));
            config.step = value("step", 0.0);
            config.orientation = direction(Orientation::Horizontal);
            config.path = path;
            RangeControl::attach_slider(tree, root, parts, config).ok()
        }
        WidgetKind::SplitPane => {
            let mut panes = anatomy.named("pane");
            let parts = SplitPaneParts {
                panes: [panes.next()?, panes.next()?],
                divider: anatomy.part("divider")?,
            };
            let mut config = SplitPane::new(value("value", value("ratio", 0.5)));
            config.reset_ratio = value("reset-ratio", config.ratio);
            config.min_sizes = [
                value("min-first", 0.0) as f32,
                value("min-second", 0.0) as f32,
            ];
            config.max_sizes = [
                value("max-first", f64::INFINITY) as f32,
                value("max-second", f64::INFINITY) as f32,
            ];
            config.step = value("step", config.step);
            config.orientation = direction(Orientation::Horizontal);
            config.path = path;
            RangeControl::attach_split_pane(tree, root, parts, config).ok()
        }
        WidgetKind::ScrollBar => {
            let parts = ScrollBarParts {
                track: anatomy.part("track")?,
                thumb: anatomy.part("thumb")?,
            };
            let viewport = anatomy.part("viewport");
            let source = if let Some(node) = viewport {
                ScrollSource::Node(node)
            } else {
                ScrollSource::Virtual {
                    content_size: value("content-size", 0.0),
                    viewport_size: value("viewport-size", 0.0),
                    offset: value("value", 0.0),
                    path,
                }
            };
            let mut config = ScrollBar::new(source, direction(Orientation::Vertical));
            config.step = value("step", config.step);
            config.min_thumb_length =
                value("min-thumb-length", f64::from(config.min_thumb_length)) as f32;
            let visibility = viewport.map(|_| match prop("visibility").as_str() {
                Some("hover") => ScrollBarVisibility::Hover,
                Some("always") => ScrollBarVisibility::Always,
                _ => ScrollBarVisibility::Scrolling,
            });
            RangeControl::attach_scroll_bar(tree, root, parts, config, visibility).ok()
        }
        _ => None,
    }
}

pub(super) fn attach_focusable(tree: &mut UiTree, id: NodeId, keys: ControlKeys) {
    let _ = tree
        .node_mut(id)
        .and_then(|mut node| node.edit_style(|style| style.focus_mode = fret_core::FocusMode::All));
    tree.set_control_activation(id, true);
    tree.set_control_keys(id, keys);
}

pub(super) fn set_role(tree: &mut UiTree, id: NodeId, role: SemanticsRole) {
    let mut semantic = tree.authored_semantics(id).cloned().unwrap_or_default();
    if semantic.role == SemanticsRole::Auto {
        semantic.role = role;
    }
    if matches!(role, SemanticsRole::Button | SemanticsRole::CheckBox) {
        semantic.actions.insert(SemanticsActions::ACTIVATE);
    }
    let _ = tree
        .node_mut(id)
        .and_then(|mut node| node.set_semantics(Some(semantic)));
}
