//! The host-neutral semantics shared by accessibility, inspection, and headless tests.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use bitflags::bitflags;
use rustc_hash::FxHashSet;
use slotmap::Key;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ChangeSource, DirtyFlags, EditMode, EditPhase, EventKind, NodeId, NodeKind, PseudoState,
    SeatId, UiTree, UiValue,
    behaviors::Interaction,
    layout::RevealAlignment,
    observe::InvalidationCause,
    state::SEMANTIC_STATES,
    text::TextEditState,
    tree::{accessors, records},
};

use self::{SemanticsActions as A, SemanticsFlags as F, SemanticsRole as R};

mod access_ids;
mod announcements;
mod cursor;
mod projection;

pub use announcements::{A11yAnnouncementCursor, LiveAnnouncement};
pub(crate) use cursor::A11yChanges;
pub use cursor::{A11yCursor, A11yLagged};
pub use projection::SemanticsProjection;

#[derive(Debug, PartialEq)]
pub(crate) struct SemanticFeedback {
    labels: SmallVec<[NodeId; 4]>,
    descriptions: SmallVec<[NodeId; 4]>,
    description: Option<SmolStr>,
    properties: Option<Arc<SemanticsProperties>>,
    invalid: bool,
}

records! {
    #[derive(Clone, Copy, Eq, PartialEq)]
    /// Describes the minimum publication required to update a previously resolved node.
    pub enum A11yChange {
        /// Local bounds, transform, or scroll geometry changed.
        Transform,
        /// Semantic properties or topology changed.
        Full,
        /// The retained node was removed.
        Removed,
    }
    #[derive(Clone, Copy, Default, Eq, PartialEq, Hash)]
    #[non_exhaustive]
    /// Host-neutral role used when publishing a node to accessibility clients.
    pub enum SemanticsRole {
        /// Infers the role from the node kind and its behavior.
        #[default]
        Auto,
        /// Generic container without a specialized role.
        Box,
        /// Static text content.
        Text,
        /// Single-line text editor.
        TextInput,
        /// Control that invokes an action when activated.
        Button,
        /// Image or icon with an accessible text alternative when one is supplied.
        Image,
        /// View onto caller-rendered content.
        Viewport,
        /// Caller-defined primitive without a more specific standard role.
        Custom,
        /// Container with a scrollable viewport.
        ScrollView,
        /// Toggle with checked, unchecked, or mixed state.
        CheckBox,
        /// Collection from which options can be selected.
        ListBox,
        /// Selectable item of a list box.
        Option,
        /// Navigable hierarchy of items.
        Tree,
        /// Item in a tree, optionally with descendants.
        TreeItem,
        /// Container grouping the tabs of a tabbed view.
        Tabs,
        /// Selector associated with a tab panel.
        Tab,
        /// Content displayed for a selected tab.
        TabPanel,
        /// Numeric editor with discrete increment and decrement operations.
        SpinButton,
        /// Secondary window or panel with dialog semantics.
        Dialog,
        /// Field or selector that exposes a popup of choices.
        ComboBox,
        /// Text editor that accepts line breaks.
        MultilineTextInput,
        /// Binary on or off control.
        Switch,
        /// Adjustable value within a range.
        Slider,
        /// Mutually exclusive choice in a group.
        RadioButton,
        /// Tabular content organized into rows and cells.
        Table,
        /// Row within a table or grid.
        Row,
        /// Cell in a data table.
        Cell,
        /// Urgent status or error message.
        Alert,
        /// Advisory status message.
        Status,
        /// Collection of menu items.
        Menu,
        /// Command in a menu.
        MenuItem,
        /// Menu command whose state can be checked or unchecked.
        MenuItemCheckBox,
        /// Structural divider between adjacent items.
        Separator,
        /// Adjustable divider between adjacent panes.
        Splitter,
        /// Control that represents and adjusts the position of a scroll viewport.
        ScrollBar,
        /// Group of mutually exclusive choices.
        RadioGroup,
        /// Dialog presenting an urgent message or requiring a response.
        AlertDialog,
        /// Read-only indication of task completion.
        ProgressIndicator,
        /// Header identifying the contents or sort order of a table column.
        ColumnHeader,
        /// Logical grouping of related items.
        Group,
        /// Group of fields for collecting and submitting values.
        Form,
        /// Persistent strip of menu entry points.
        MenuBar,
        /// Mutually exclusive choice in a menu.
        MenuItemRadio,
        /// Group of frequently used controls or actions.
        Toolbar,
        /// Contextual description associated with another element.
        Tooltip,
        /// Read-only measurement within a known range.
        Meter,
        /// Title or section heading.
        Heading,
        /// Activatable reference to a destination.
        Link,
        /// Collection of list items.
        List,
        /// Item in a list.
        ListItem,
        /// Navigable table-like control.
        Grid,
        /// Cell in an interactive grid.
        GridCell,
        /// Landmark grouping navigation links or related controls.
        Navigation,
        /// Landmark identifying the primary content.
        Main,
        /// Landmark identifying a distinct section of content.
        Region,
    }
    #[derive(Clone, Copy, Eq, PartialEq, Hash)]
    /// Priority hint for announcing changes in a live region.
    pub enum LiveRegion {
        /// Announce at the next suitable pause in speech.
        Polite,
        /// Announce urgently, potentially interrupting speech.
        Assertive,
    }
    #[derive(Clone, Copy, Eq, PartialEq, Hash)]
    /// Axis along which a control operates or arranges its items.
    pub enum Orientation {
        /// Operates along the horizontal axis.
        Horizontal,
        /// Operates along the vertical axis.
        Vertical,
    }
    #[derive(Clone, Copy, Eq, PartialEq, Hash)]
    /// Accessible role of the popup a control can open.
    pub enum HasPopup {
        /// Opens a menu of commands or choices.
        Menu,
        /// Opens a list box of options.
        ListBox,
        /// Opens a tree of hierarchical choices.
        Tree,
        /// Opens an interactive grid.
        Grid,
        /// Opens a dialog.
        Dialog,
    }
    #[derive(Clone, Copy, Eq, PartialEq, Hash)]
    /// Sort order announced for a table or grid header.
    pub enum SortDirection {
        /// No sort is applied to this header.
        None,
        /// Values are ordered from smallest to largest.
        Ascending,
        /// Values are ordered from largest to smallest.
        Descending,
        /// The ordering follows another rule.
        Other,
    }
    #[derive(Clone, Copy, Eq, PartialEq, Hash)]
    /// Identifies the current item in a related set, independently of selection.
    pub enum AriaCurrent {
        /// Explicitly marks an item as non-current.
        False,
        /// Marks the item current without specifying a category.
        True,
        /// Current page in a set of pages.
        Page,
        /// Current step in a process.
        Step,
        /// Current location in an environment or navigation hierarchy.
        Location,
        /// Current date in a collection of dates.
        Date,
        /// Current time in a collection of times.
        Time,
    }
    #[derive(Clone, Default, Eq, PartialEq, Hash)]
    #[non_exhaustive]
    /// Sparse accessible properties contributed by authors and controllers.
    pub struct SemanticsProperties {
        /// Human-readable alternative to a range control's numeric value.
        pub valuetext: Option<SmolStr>,
        /// The node containing the validation message for this control.
        pub error_message: Option<NodeId>,
        /// Whether the user must supply a value to satisfy the form.
        pub required: Option<bool>,
        /// Whether this element is undergoing updates.
        pub busy: Option<bool>,
        /// Announced sort state for a header.
        pub sort_direction: Option<SortDirection>,
        /// Shortcut description exposed to assistive technology.
        pub keyshortcuts: Option<SmolStr>,
        /// Localized description of the element's role.
        pub role_description: Option<SmolStr>,
        /// Whether and in which sense this item is current in its set.
        pub current: Option<AriaCurrent>,
        /// Total columns of a table or grid, including unrealized columns.
        pub column_count: Option<usize>,
    }
    #[derive(Clone, Copy, Default, Eq, PartialEq, Hash)]
    /// A byte range in one source document.
    pub struct SourceSpan {
        /// Document identifier assigned by the source owner.
        pub file_id: u32,
        /// Zero-based byte offset of the range.
        pub start: usize,
        /// Length of the range in bytes.
        pub len: usize,
    }
    #[derive(Clone, Copy, PartialEq)]
    /// Current value and bounds of a numeric control's accessibility projection.
    pub struct SemanticsNumeric {
        /// Value reported by the control.
        pub value: f64,
        /// Inclusive lower bound used to resolve numeric requests.
        pub min: f64,
        /// Inclusive upper bound used to resolve numeric requests.
        pub max: f64,
        /// Positive step required for increment and decrement requests.
        pub step: f64,
    }
    #[derive(Clone, Copy, PartialEq)]
    /// A host-neutral request for an advertised action on a retained node.
    pub struct SemanticActionRequest {
        /// Node on which the host will attempt the request.
        pub target: NodeId,
        /// Advertised action selected by the accessibility client.
        pub action: SemanticsActions,
        /// The external identity of `target` when the request was validated.
        pub semantics_id: u64,
        /// Proposed absolute result of a numeric action, resolved at request time.
        pub numeric: Option<f64>,
    }
    #[derive(Clone, Default, PartialEq)]
    #[non_exhaustive]
    /// A node's host-neutral semantics as authored or after runtime projection.
    /// Use [`UiTree::semantic_node`] for the effective state, including controller contributions.
    pub struct SemanticsNode {
        /// Role describing the node's purpose to assistive technology.
        pub role: SemanticsRole,
        /// Accessible name supplied directly on the node.
        pub label: Option<SmolStr>,
        /// Textual value exposed by the semantic projection, subject to privacy.
        pub value: Option<SmolStr>,
        /// Supplemental accessible description supplied directly on the node.
        pub description: Option<SmolStr>,
        /// Stable selector for automation and headless tests.
        pub test_id: Option<SmolStr>,
        /// State and exposure flags for the node.
        pub flags: SemanticsFlags,
        /// Capabilities advertised by the node's semantic projection.
        pub actions: SemanticsActions,
        /// Optional value and bounds for a range control.
        pub numeric: Option<SemanticsNumeric>,
        /// Current pressed state for a toggle button.
        pub pressed: Option<bool>,
        /// First label target, also exposed for singular consumers.
        pub labelled_by: Option<NodeId>,
        /// First description target, also exposed for singular consumers.
        pub described_by: Option<NodeId>,
        pub(crate) additional_labels: SmallVec<[NodeId; 4]>,
        pub(crate) additional_descriptions: SmallVec<[NodeId; 4]>,
        /// Optional authored source location for inspection.
        pub source_span: Option<SourceSpan>,
        /// Announcement priority for changes to this region.
        pub live: Option<LiveRegion>,
        /// Item presented as active while focus remains on this owner.
        pub active_descendant: Option<NodeId>,
        /// Zero-based hierarchy depth, independent of retained ancestry.
        pub level: Option<usize>,
        /// One-based position within the full collection, including unrealized items.
        pub position_in_set: Option<usize>,
        /// Total size of the logical collection, including unrealized items.
        pub size_of_set: Option<usize>,
        /// Hint text available when the editor has no value.
        pub placeholder: Option<SmolStr>,
        /// Operating or arrangement axis, when relevant to the role.
        pub orientation: Option<Orientation>,
        /// Semantics of the popup this node can open.
        pub has_popup: Option<HasPopup>,
        /// Nodes whose presentation or value this control manages.
        pub controls: Vec<NodeId>,
        /// Semantic children whose retained parent can differ from this owner.
        pub owns: Vec<NodeId>,
        /// The collection supports selecting multiple items at once.
        pub multiselectable: bool,
        /// Additional ARIA properties, allocated only when used.
        pub properties: Option<Arc<SemanticsProperties>>,
    }
    #[derive(Clone, Default, PartialEq)]
    /// Controller-owned fields layered over authored labels, descriptions and links.
    pub struct ControlSemantics {
        /// Role contributed by the controller.
        pub role: SemanticsRole,
        /// Actions for which the controller can receive semantic requests.
        pub actions: SemanticsActions,
        /// Pseudo-state bits for which the controller is authoritative.
        pub owned: PseudoState,
        /// Desired values of the pseudo-state bits listed in `owned`.
        pub state: PseudoState,
        /// Numeric value and range projected from the controller's current model.
        pub numeric: Option<SemanticsNumeric>,
        /// Controller-defined operating axis.
        pub orientation: Option<Orientation>,
        /// Current pressed state for a toggle button.
        pub pressed: Option<bool>,
        /// Retained targets managed by the controller.
        pub controls: Vec<NodeId>,
        /// Current item exposed while the controller's owner retains focus.
        pub active_descendant: Option<NodeId>,
        /// Role of the popup made available by the controller.
        pub has_popup: Option<HasPopup>,
        /// Role-specific level, such as zero-based tree depth or one-based heading rank.
        pub level: Option<usize>,
        /// One-based position in the full logical collection.
        pub position_in_set: Option<usize>,
        /// Full collection size, including entries outside the realized window.
        pub size_of_set: Option<usize>,
        /// First label relationship contributed by the controller.
        pub labelled_by: Option<NodeId>,
        /// First description relationship contributed by the controller.
        pub described_by: Option<NodeId>,
        /// Appends distinct label targets after the authored links.
        pub additional_labels: SmallVec<[NodeId; 4]>,
        /// Appends distinct description targets after the authored links.
        pub additional_descriptions: SmallVec<[NodeId; 4]>,
        /// Accessible name supplied by the controller.
        pub label: Option<SmolStr>,
        /// Supplemental accessible description supplied by the controller.
        pub description: Option<SmolStr>,
        /// Priority for announcing changes to the controller's live region.
        pub live: Option<LiveRegion>,
        /// Explicitly suppresses inherited live-region announcements for this subtree.
        pub live_off: bool,
        /// Advertises support for selecting more than one item.
        pub multiselectable: bool,
        /// Reports disabled semantics without removing a discoverable item from roving focus.
        pub aria_disabled: bool,
        /// Retains focus eligibility for a disabled item while activation stays blocked.
        pub focus_when_disabled: bool,
        /// Keeps the subtree painted for an exit transition while retiring interaction.
        pub inert: bool,
        /// Overrides individual authored properties when set.
        pub properties: Option<Arc<SemanticsProperties>>,
    }
}

impl SemanticActionRequest {
    /// Captures the current identity for a request issued directly by an embedding host.
    pub fn new(
        tree: &UiTree,
        target: NodeId,
        action: SemanticsActions,
        numeric: Option<f64>,
    ) -> Self {
        Self {
            target,
            semantics_id: tree.semantics_id(target),
            action,
            numeric,
        }
    }
}

bitflags! {
    /// Flags carried by a semantic node's effective state and exposure policy.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
    pub struct SemanticsFlags: u16 {
        /// The node may receive focus through an admitted route.
        const FOCUSABLE = 1 << 0;
        /// Interaction is disabled.
        const DISABLED = 1 << 1;
        /// The user can inspect the value but cannot edit it.
        const READ_ONLY = 1 << 2;
        /// A binary or three-state control is checked.
        const CHECKED = 1 << 3;
        /// A three-state control represents a mixed value.
        const MIXED = 1 << 4;
        /// A disclosure or hierarchy item is expanded.
        const EXPANDED = 1 << 5;
        /// Item is selected in its logical collection.
        const SELECTED = 1 << 6;
        /// Scope presents a modal interaction boundary.
        const MODAL = 1 << 7;
        /// The node is excluded from public semantic projection.
        const HIDDEN = 1 << 8;
        /// Public projections redact the node's sensitive value.
        const SECRET = 1 << 9;
        /// Public snapshots omit this node from agent inspection.
        const AGENT_HIDDEN = 1 << 10;
        /// The operation is marked as requiring confirmation.
        const CONFIRM_REQUIRED = 1 << 11;
        /// The presenter marks this node as inspection UI, excluded from public accessibility.
        const DEBUG_OVERLAY = 1 << 12;
        /// The current value fails the control's validation.
        const INVALID = 1 << 13;
        /// An explicitly collapsed disclosure, even when it has no expand action.
        const COLLAPSED = 1 << 14;
        /// Explicitly suppresses inherited live-region announcements for this subtree.
        const LIVE_OFF = 1 << 15;
    }
    /// Capabilities that may be advertised by a semantic node and requested by a host.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
    pub struct SemanticsActions: u32 {
        /// Invoke the node's primary action.
        const ACTIVATE = 1 << 0;
        /// Move accessibility focus to the node.
        const FOCUS = 1 << 1;
        /// Replace editable text through the editor route.
        const EDIT_TEXT = 1 << 2;
        /// Set a numeric control to a requested value.
        const SET_VALUE = 1 << 3;
        /// Increase the current value by the control's step.
        const INCREMENT = 1 << 4;
        /// Decrease the current value by the control's step.
        const DECREMENT = 1 << 5;
        /// Open an expandable item or control.
        const EXPAND = 1 << 6;
        /// Close an expanded item or control.
        const COLLAPSE = 1 << 7;
        /// Reveal a target inside its scrolling ancestors.
        const SCROLL_INTO_VIEW = 1 << 8;
        /// Move a scroll view to an explicit logical offset.
        const SET_SCROLL_OFFSET = 1 << 9;
        /// Scroll toward the top of the scroll view.
        const SCROLL_UP = 1 << 10;
        /// Scroll toward the bottom of the scroll view.
        const SCROLL_DOWN = 1 << 11;
        /// Scroll toward the left edge.
        const SCROLL_LEFT = 1 << 12;
        /// Scroll toward the right edge.
        const SCROLL_RIGHT = 1 << 13;
        /// Open contextual actions for the target.
        const SHOW_CONTEXT_MENU = 1 << 14;
        /// Clear the current focus.
        const BLUR = 1 << 15;
        /// Present contextual help for the target.
        const SHOW_TOOLTIP = 1 << 16;
        /// Dismiss contextual help for the target.
        const HIDE_TOOLTIP = 1 << 17;
    }
}

const SCROLL_X: A = A::SCROLL_LEFT.union(A::SCROLL_RIGHT);
const SCROLL_Y: A = A::SCROLL_UP.union(A::SCROLL_DOWN);
const NUMERIC_ACTIONS: A = A::SET_VALUE.union(A::INCREMENT).union(A::DECREMENT);
const TOOLTIP_ACTIONS: A = A::SHOW_TOOLTIP.union(A::HIDE_TOOLTIP);
const NAVIGATION_ACTIONS: A = A::SCROLL_INTO_VIEW
    .union(A::SET_SCROLL_OFFSET)
    .union(SCROLL_X)
    .union(SCROLL_Y)
    .union(A::SHOW_CONTEXT_MENU)
    .union(A::BLUR)
    .union(TOOLTIP_ACTIONS);

/// Additional input for absolute or directional semantic scrolling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SemanticScroll {
    /// Absolute x and y scroll offsets in logical pixels.
    Offset([f32; 2]),
    /// Directional scroll by one item-sized increment instead of one viewport.
    Item,
}

impl SemanticsNumeric {
    /// Checks that the values are finite and the minimum is no greater than the maximum.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.min <= self.max
            && [self.min, self.max, self.step, self.value]
                .into_iter()
                .all(f64::is_finite)
    }

    /// Validates a SetValue payload before the control applies its numeric domain policy.
    pub fn set_value_input(self, value: f64) -> Option<f64> {
        (self.is_valid() && value.is_finite()).then_some(value)
    }

    /// Resolves a numeric action to its proposed absolute value within the range.
    pub fn action_value(self, action: SemanticsActions, absolute: Option<f64>) -> Option<f64> {
        if !self.is_valid() {
            return None;
        }
        let value = match (action, absolute) {
            (A::SET_VALUE, Some(value)) if value.is_finite() => value,
            (A::INCREMENT, None) if self.step > 0.0 => self.value + self.step,
            (A::DECREMENT, None) if self.step > 0.0 => self.value - self.step,
            _ => return None,
        };
        Some(value.clamp(self.min, self.max))
    }
}

macro_rules! authored_roles {
    ($($name:literal => $role:ident),+ $(,)?) => {
        impl SemanticsRole {
            /// Role names accepted by the authored UI grammar.
            pub const AUTHORED_NAMES: &'static [&'static str] = &[$($name),+];

            /// Resolves a role name as used by authored UI.
            pub fn from_name(name: &str) -> Option<Self> {
                Some(match name {
                    $($name => Self::$role,)+
                    _ => return None,
                })
            }
        }
    };
}

authored_roles! {
    "auto" => Auto,
    "box" => Box,
    "text" => Text,
    "textbox" => TextInput,
    "textarea" => MultilineTextInput,
    "button" => Button,
    "img" => Image,
    "viewport" => Viewport,
    "custom" => Custom,
    "scroll-view" => ScrollView,
    "checkbox" => CheckBox,
    "combobox" => ComboBox,
    "switch" => Switch,
    "slider" => Slider,
    "separator" => Separator,
    "splitter" => Splitter,
    "scrollbar" => ScrollBar,
    "radio" => RadioButton,
    "radiogroup" => RadioGroup,
    "listbox" => ListBox,
    "option" => Option,
    "menu" => Menu,
    "menubar" => MenuBar,
    "menuitem" => MenuItem,
    "menuitemcheckbox" => MenuItemCheckBox,
    "menuitemradio" => MenuItemRadio,
    "toolbar" => Toolbar,
    "tooltip" => Tooltip,
    "meter" => Meter,
    "form" => Form,
    "heading" => Heading,
    "link" => Link,
    "list" => List,
    "listitem" => ListItem,
    "grid" => Grid,
    "gridcell" => GridCell,
    "navigation" => Navigation,
    "main" => Main,
    "region" => Region,
    "group" => Group,
    "tree" => Tree,
    "treeitem" => TreeItem,
    "tablist" => Tabs,
    "tab" => Tab,
    "tabpanel" => TabPanel,
    "spinbutton" => SpinButton,
    "dialog" => Dialog,
    "alertdialog" => AlertDialog,
    "progressbar" => ProgressIndicator,
    "table" => Table,
    "row" => Row,
    "cell" => Cell,
    "columnheader" => ColumnHeader,
    "alert" => Alert,
    "status" => Status,
}

impl SemanticsNode {
    /// Sets the explicitly authored role for a node.
    pub fn new(role: SemanticsRole) -> Self {
        Self {
            role,
            ..Self::default()
        }
    }

    /// Applies a builder-style edit to the semantic node before publishing it.
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    /// Edits optional properties without changing previously resolved copies.
    pub fn properties_mut(&mut self) -> &mut SemanticsProperties {
        Arc::make_mut(self.properties.get_or_insert_default())
    }

    /// Label targets in naming order.
    pub fn labelled_by_targets(&self) -> impl Iterator<Item = NodeId> + '_ {
        relation_targets(self.labelled_by, &self.additional_labels)
    }

    /// Description targets in announcement order.
    pub fn described_by_targets(&self) -> impl Iterator<Item = NodeId> + '_ {
        relation_targets(self.described_by, &self.additional_descriptions)
    }

    /// Replaces the ordered label targets, keeping only the first occurrence of each target.
    pub fn set_labelled_by_targets(&mut self, targets: impl IntoIterator<Item = NodeId>) -> bool {
        set_relation(&mut self.labelled_by, &mut self.additional_labels, targets)
    }

    /// Replaces the ordered description targets, keeping only the first occurrence of each target.
    pub fn set_described_by_targets(&mut self, targets: impl IntoIterator<Item = NodeId>) -> bool {
        set_relation(
            &mut self.described_by,
            &mut self.additional_descriptions,
            targets,
        )
    }

    pub(crate) fn retain_relation_targets(&mut self, valid: impl Fn(NodeId) -> bool) {
        for (first, rest) in [
            (&mut self.labelled_by, &mut self.additional_labels),
            (&mut self.described_by, &mut self.additional_descriptions),
        ] {
            rest.retain(|target| valid(*target));
            *first = first.filter(|&target| valid(target));
            if first.is_none() && !rest.is_empty() {
                *first = Some(rest.remove(0));
            }
        }
    }

    accessors! {
        pub(crate) fn hash(&self, hash: &mut impl Hasher) -> () = (
            (self.role, self.flags, self.actions, self.pressed, self.labelled_by, self.described_by, self.source_span),
            (&self.label, &self.value, &self.description, &self.test_id, &self.placeholder),
            self.numeric.map(|n| [n.value, n.min, n.max, n.step].map(f64::to_bits)),
            (
                self.live, self.active_descendant, self.level, self.position_in_set, self.size_of_set,
                self.orientation, self.has_popup, self.multiselectable,
            ),
            (&self.controls, &self.owns, &self.properties, &self.additional_labels, &self.additional_descriptions),
        ).hash(hash);
    }
}

fn relation_targets(first: Option<NodeId>, rest: &[NodeId]) -> impl Iterator<Item = NodeId> + '_ {
    first.into_iter().chain(
        rest.iter()
            .copied()
            .filter(move |&target| Some(target) != first),
    )
}

fn set_relation(
    first: &mut Option<NodeId>,
    rest: &mut SmallVec<[NodeId; 4]>,
    targets: impl IntoIterator<Item = NodeId>,
) -> bool {
    let mut new_first = None;
    let mut new_rest = SmallVec::new();
    append_relation(&mut new_first, &mut new_rest, targets);
    let changed = (*first, rest.as_slice()) != (new_first, new_rest.as_slice());
    if changed {
        *first = new_first;
        *rest = new_rest;
    }
    changed
}

fn append_relation(
    first: &mut Option<NodeId>,
    rest: &mut SmallVec<[NodeId; 4]>,
    targets: impl IntoIterator<Item = NodeId>,
) {
    let mut seen = None;
    for target in targets {
        if first.is_none() {
            *first = Some(target);
            continue;
        }
        if seen.is_none() && rest.len() >= rest.inline_size() {
            seen = Some(
                first
                    .iter()
                    .copied()
                    .chain(rest.iter().copied())
                    .collect::<FxHashSet<_>>(),
            );
        }
        if seen.as_mut().map_or_else(
            || Some(target) != *first && !rest.contains(&target),
            |seen| seen.insert(target),
        ) {
            rest.push(target);
        }
    }
}

fn overlay_relation(
    first: &mut Option<NodeId>,
    rest: &mut SmallVec<[NodeId; 4]>,
    preferred: Option<NodeId>,
    additional: &[NodeId],
) {
    if let Some(preferred) = preferred.filter(|target| Some(*target) != *first) {
        rest.retain(|&mut target| target != preferred);
        if let Some(previous) = first.replace(preferred) {
            rest.insert(0, previous);
        }
    }
    append_relation(first, rest, additional.iter().copied());
}

#[cfg(test)]
#[test]
fn long_relations_preserve_the_first_occurrence_for_authored_and_overlay_targets() {
    let mut nodes = slotmap::SlotMap::<NodeId, ()>::with_key();
    let ids: Vec<_> = (0..512).map(|_| nodes.insert(())).collect();
    let mut semantic = SemanticsNode::new(R::Button);
    let duplicates = || ids.iter().rev().copied().chain(ids.iter().copied());
    assert!(semantic.set_labelled_by_targets(duplicates()));
    assert!(semantic.set_described_by_targets(duplicates()));
    assert!(!semantic.set_labelled_by_targets(duplicates()));
    assert!(
        semantic
            .described_by_targets()
            .eq(ids.iter().rev().copied())
    );

    let extra = nodes.insert(());
    let preferred = ids[17];
    overlay_relation(
        &mut semantic.labelled_by,
        &mut semantic.additional_labels,
        Some(preferred),
        &[ids[0], extra, ids[256], extra],
    );
    assert!(
        semantic.labelled_by_targets().eq(std::iter::once(preferred)
            .chain(ids.iter().rev().copied().filter(|&id| id != preferred))
            .chain(std::iter::once(extra)))
    );
}

impl ControlSemantics {
    /// Edits the properties this controller can override.
    pub fn properties_mut(&mut self) -> &mut SemanticsProperties {
        Arc::make_mut(self.properties.get_or_insert_default())
    }
}

impl SemanticsProperties {
    fn apply_overlay(&mut self, control: &Self) {
        if let Some(valuetext) = &control.valuetext {
            self.valuetext = Some(valuetext.clone());
        }
        self.error_message = control.error_message.or(self.error_message);
        self.required = control.required.or(self.required);
        self.busy = control.busy.or(self.busy);
        self.sort_direction = control.sort_direction.or(self.sort_direction);
        if let Some(keyshortcuts) = &control.keyshortcuts {
            self.keyshortcuts = Some(keyshortcuts.clone());
        }
        if let Some(role_description) = &control.role_description {
            self.role_description = Some(role_description.clone());
        }
        self.current = control.current.or(self.current);
        self.column_count = control.column_count.or(self.column_count);
    }
}

impl NodeId {
    accessors! {
        /// The default semantic ID before this node is rebound. Use [`UiTree::semantics_id`]
        /// for the current ID of a live node.
        pub fn semantics_id(self) -> u64 = self.data().as_ffi() & (u64::MAX >> 1);
    }
}

impl UiTree {
    pub(crate) fn clear_semantic_announcement_for_exit(&mut self, id: NodeId) {
        self.a11y_changes.announcements.clear(id);
    }

    /// Associates a controller-owned description (such as a tooltip) with its anchor.
    /// Changing or removing this edge leaves authored and primary-controller links intact.
    pub fn set_control_description_anchor(&mut self, description: NodeId, anchor: Option<NodeId>) {
        let anchor = anchor.filter(|&anchor| {
            anchor != description && self.kind(anchor).is_some() && self.kind(description).is_some()
        });
        let links = &mut self.a11y_changes;
        if links.description_anchors.get(&description).copied() == anchor {
            return;
        }
        if let Some(previous) = links.description_anchors.remove(&description) {
            if let Some(descriptions) = links.descriptions.get_mut(&previous) {
                descriptions.retain(|&mut target| target != description);
                if descriptions.is_empty() {
                    links.descriptions.remove(&previous);
                }
            }
            links.record(previous, A11yChange::Full);
        }
        if let Some(anchor) = anchor {
            links.description_anchors.insert(description, anchor);
            links
                .descriptions
                .entry(anchor)
                .or_default()
                .push(description);
            links.record(anchor, A11yChange::Full);
        }
    }

    pub(crate) fn retire_control_descriptions(&mut self, id: NodeId) {
        self.set_control_description_anchor(id, None);
        let links = &mut self.a11y_changes;
        if let Some(descriptions) = links.descriptions.remove(&id) {
            for description in descriptions {
                links.description_anchors.remove(&description);
            }
        }
    }

    /// Adds validation feedback from a controller surrounding the interactive owner.
    /// Only validation state, properties, descriptions and label relations are applied.
    pub fn set_control_semantic_feedback(&mut self, id: NodeId, next: Option<ControlSemantics>) {
        let next = next.map(|feedback| SemanticFeedback {
            labels: feedback.additional_labels,
            descriptions: feedback.additional_descriptions,
            description: feedback.description,
            properties: feedback.properties,
            invalid: feedback.state.contains(PseudoState::INVALID),
        });
        if self.kind(id).is_some() && self.control_semantic_feedback.get(id) != next.as_ref() {
            if let Some(next) = next {
                self.control_semantic_feedback.insert(id, next);
            } else {
                self.control_semantic_feedback.remove(id);
            }
            self.mark_semantics(id);
        }
    }

    /// Publishes semantic fields and selector bits using the same controller state.
    pub fn set_control_semantics(&mut self, id: NodeId, next: Option<ControlSemantics>) {
        if self.kind(id).is_none() || self.control_semantics.get(id) == next.as_ref() {
            return;
        }
        let previous = self
            .control_semantics
            .get(id)
            .and_then(|node| node.active_descendant);
        let authored = self
            .authored_semantics(id)
            .and_then(|node| node.active_descendant);
        let was_inert = self.control_inert(id);
        self.update_active_descendant(
            id,
            previous,
            next.as_ref().and_then(|node| node.active_descendant),
            authored,
        );
        if let Some(next) = next {
            self.control_semantics.insert(id, next);
        } else {
            self.control_semantics.remove(id);
        }
        let changed = self.refresh_pseudo_sources(id);
        self.mark_semantics(id);
        let inert = self.control_inert(id);
        if inert && !was_inert {
            self.on_lifecycle_transition(crate::lifecycle::Transition::NodeHidden(id));
        }
        if self.retire_pseudo_input(id, changed) || inert != was_inert {
            self.invalidate_pointer_geometry();
        }
    }

    pub(crate) fn control_inert(&self, id: NodeId) -> bool {
        self.control_semantics
            .get(id)
            .is_some_and(|node| node.inert)
    }

    pub(crate) fn control_focus_when_disabled(&self, id: NodeId) -> bool {
        self.control_semantics
            .get(id)
            .is_some_and(|node| node.focus_when_disabled)
    }

    fn forget_active_descendant(&mut self, owner: NodeId, target: NodeId) {
        let links = &mut self.a11y_changes.active_descendants;
        if let Some(owners) = links.get_mut(&target) {
            owners.retain(|node| *node != owner);
            if owners.is_empty() {
                links.remove(&target);
            }
        }
    }

    fn update_active_descendant(
        &mut self,
        owner: NodeId,
        previous: Option<NodeId>,
        next: Option<NodeId>,
        other: Option<NodeId>,
    ) {
        if previous == next {
            return;
        }
        if let Some(target) = previous.filter(|_| previous != other) {
            self.forget_active_descendant(owner, target);
        }
        if let Some(target) = next.filter(|_| next != other) {
            self.a11y_changes
                .active_descendants
                .entry(target)
                .or_default()
                .push(owner);
        }
    }

    pub(crate) fn retire_active_descendant(&mut self, id: NodeId) {
        let authored = self
            .semantics
            .get_mut(id)
            .and_then(|node| node.active_descendant.take());
        let managed = self
            .control_semantics
            .get_mut(id)
            .and_then(|node| node.active_descendant.take());
        for target in authored.into_iter().chain(managed) {
            self.forget_active_descendant(id, target);
        }
        if authored.is_some() || managed.is_some() {
            self.mark_semantics(id);
        }
        if let Some(owners) = self.a11y_changes.active_descendants.remove(&id) {
            for owner in owners {
                if let Some(node) = self.semantics.get_mut(owner)
                    && node.active_descendant == Some(id)
                {
                    node.active_descendant = None;
                }
                if let Some(node) = self.control_semantics.get_mut(owner)
                    && node.active_descendant == Some(id)
                {
                    node.active_descendant = None;
                }
                self.mark_semantics(owner);
            }
        }
    }

    /// Sets the authored `aria-hidden` state independently of [`SemanticsNode::flags`].
    /// Returns whether the authored state changed.
    pub fn set_aria_hidden(&mut self, id: NodeId, hidden: bool) -> bool {
        let Some(style) = self.styles.flags.get_mut(id) else {
            return false;
        };
        if !style.set_aria_hidden(hidden) {
            return false;
        }
        self.mark_semantics(id);
        if let Some(parent) = self.parent(id) {
            self.mark_semantics(parent);
        }
        if hidden {
            self.recover_focus(id);
        }
        true
    }

    fn semantic_visibility_changed(&mut self, id: NodeId, hidden: bool) {
        self.invalidate_paint_order();
        self.invalidate(
            id,
            DirtyFlags::A11Y | DirtyFlags::PAINT | DirtyFlags::HIT,
            InvalidationCause::Semantics,
        );
        if hidden {
            self.on_lifecycle_transition(crate::lifecycle::Transition::NodeHidden(id));
        }
        self.invalidate_pointer_geometry();
        if let Some(parent) = self.parent(id) {
            self.mark_semantics(parent);
        }
    }

    accessors! {
        /// Borrows the node's authored semantics before controller contributions are applied.
        pub fn authored_semantics(&self, id: NodeId) -> Option<&SemanticsNode> = self.semantics.get(id);
        /// Borrows the primary control projection before authored fields and feedback are merged.
        pub fn control_semantics(&self, id: NodeId) -> Option<&ControlSemantics> = self.control_semantics.get(id);
        /// Reports whether the mounted controller declares the requested semantic capability.
        pub fn has_control_semantic_action(&self, id: NodeId, action: SemanticsActions) -> bool =
            self.control_semantics.get(id).is_some_and(|control| control.actions.contains(action));
        /// Checks that a capability is currently advertised and admitted on the presenting root.
        pub fn semantic_action_allowed(&self, root: NodeId, id: NodeId, action: SemanticsActions) -> bool = {
            if action == A::SHOW_CONTEXT_MENU && self.has_control_semantic_action(id, action) {
                return (self.can_interact_in(root, id, Interaction::Activate)
                    || self.can_interact_in(root, id, Interaction::Restore))
                    && self.semantic_node(id).is_some_and(|node| node.actions.contains(action));
            }
            if action.intersects(NAVIGATION_ACTIONS) {
                return self.semantic_navigation_target(root, id, action).is_some();
            }
            let intent = if matches!(action, A::ACTIVATE | A::COLLAPSE) { Interaction::Activate } else if action.intersects(A::EDIT_TEXT | A::SET_VALUE | A::INCREMENT | A::DECREMENT) {
                Interaction::Edit
            } else { Interaction::Focus };
            self.can_interact_in(root, id, intent) && self.semantic_node(id).is_some_and(|node| node.actions.contains(action))
        };
        /// Activates an eligible node through its core click route.
        #[must_use]
        pub fn activate_semantic(&mut self, root: NodeId, id: NodeId) -> bool = {
            if !self.semantic_action_allowed(root, id, A::ACTIVATE) { return false; }
            self.dismiss_tooltip_on_activation(root, id);
            self.trigger(id, &EventKind::Click, ChangeSource::Programmatic)
        };
        pub(crate) fn set_semantics(&mut self, id: NodeId, semantics: Option<SemanticsNode>) -> () = {
            let current = self.authored_semantics(id);
            if self.kind(id).is_none() || current == semantics.as_ref() { return; }
            let flags = |node: Option<&SemanticsNode>| node.map_or(F::empty(), |n| n.flags);
            let next = flags(semantics.as_ref());
            let changed = flags(current) ^ next;
            let dirty = DirtyFlags::A11Y | self.text_semantics_dirty(id, current, semantics.as_ref());
            let previous_descendant = current.and_then(|node| node.active_descendant);
            let next_descendant = semantics.as_ref().and_then(|node| node.active_descendant);
            let managed = self.control_semantics.get(id).and_then(|node| node.active_descendant);
            self.update_active_descendant(id, previous_descendant, next_descendant, managed);
            match semantics {
                Some(node) => self.semantics.insert(id, node),
                None => self.semantics.remove(id),
            };
            self.invalidate(id, dirty, InvalidationCause::Semantics);
            let hidden_changed = changed.contains(F::HIDDEN) && !self.styles.flags[id].aria_hidden();
            let hidden = next.contains(F::HIDDEN);
            let pseudo = if changed.is_empty() { PseudoState::empty() } else { self.refresh_pseudo_sources(id) };
            if hidden_changed {
                self.refresh_motion_visibility(id);
                self.semantic_visibility_changed(id, hidden);
            } else {
                if changed.contains(F::HIDDEN) {
                    self.invalidate_paint_order();
                    self.mark_subtree_paint(id);
                }
                if changed.contains(F::DEBUG_OVERLAY) && let Some(parent) = self.parent(id) {
                    self.mark_semantics(parent);
                }
            }
            if !(hidden_changed && hidden) && self.retire_pseudo_input(id, pseudo) {
                self.invalidate_pointer_geometry();
            }
            if changed.contains(F::SECRET) { self.invalidate_text_presentation(id); }
        };
        /// Resolves semantic state with inherited presentation and authored privacy flags.
        pub fn semantic_flags(&self, id: NodeId) -> SemanticsFlags = {
            let mut flags = self.surface_ancestors(id).skip(1).fold(self.own_semantic_flags(id), |flags, parent| {
                flags | self.eligibility(parent).semantic_flags().intersection(projection::PRESENTATION_FLAGS)
            });
            // A layer changes routing ancestry while retaining its owner's privacy.
            if std::iter::successors(self.parent(id), |&node| self.parent(node))
                .any(|node| self.authored_semantics(node).is_some_and(|sem| sem.flags.contains(F::SECRET))) { flags.insert(F::SECRET); }
            flags
        };
        pub(crate) fn has_presentation_flag(&self, id: NodeId, flags: SemanticsFlags) -> bool =
            self.surface_ancestors(id).any(|node| self.eligibility(node).presentation_flags().intersects(flags));
        fn own_semantic_flags(&self, id: NodeId) -> SemanticsFlags = {
            let state = self.pseudo_state(id);
            let mut flags = self.eligibility(id).semantic_flags();
            let owned = self.control_semantics.get(id).map_or(PseudoState::empty(), |control| control.owned);
            for (pseudo, flag) in SEMANTIC_STATES {
                if state.contains(pseudo) || owned.contains(pseudo) { flags.set(flag, state.contains(pseudo)); }
            }
            if owned.contains(PseudoState::OPEN) { flags.set(F::COLLAPSED, !state.contains(PseudoState::OPEN)); }
            if flags.contains(F::COLLAPSED) { flags.remove(F::EXPANDED); }
            if self.control_semantics.get(id).is_some_and(|control| control.aria_disabled) { flags.insert(F::DISABLED); }
            if self.control_semantics.get(id).is_some_and(|control| control.live_off && control.live.is_none())
                && self.authored_semantics(id).is_none_or(|sem| sem.live.is_none())
            {
                flags.insert(F::LIVE_OFF);
            }
            if self.control_semantic_feedback.get(id).is_some_and(|feedback| feedback.invalid) { flags.insert(F::INVALID); }
            let modal = self.layers().surface(id).and_then(|root| self.active_modal_for(root, id))
                .is_some_and(|layer| layer.root == id);
            flags.set(F::FOCUSABLE, self.accepts_accessibility_focus(id));
            if modal { flags.insert(F::MODAL); }
            flags
        };
        /// Sends an admitted numeric accessibility edit through the node's value binding.
        /// Provide the absolute result for set, increment, and decrement actions.
        #[must_use]
        pub fn edit_semantic_value(&mut self, root: NodeId, id: NodeId, action: SemanticsActions, value: UiValue) -> bool = {
            if !matches!(action, A::SET_VALUE | A::INCREMENT | A::DECREMENT)
                || !self.semantic_action_allowed(root, id, action) || self.text_edit(id).is_some_and(TextEditState::composing) {
                return false;
            }
            self.write_binding(id, "value").is_some_and(|binding| {
                self.with_input_origin(root, SeatId::PRIMARY, |tree| {
                    tree.emit_path_edit(id, binding.path, EditMode::Absolute(value), EditPhase::Commit, ChangeSource::Programmatic);
                });
                true
            })
        };
    }

    /// Returns the current numeric value and range for a scrollbar's linked viewport.
    pub fn scroll_numeric(
        &self,
        viewport: NodeId,
        orientation: Orientation,
        step: f64,
    ) -> SemanticsNumeric {
        let axis = usize::from(orientation == Orientation::Vertical);
        let limit = f64::from(self.scroll_limit(viewport)[axis]);
        let (min, max) = (limit.min(0.0), limit.max(0.0));
        SemanticsNumeric {
            value: f64::from(self.scroll_offset(viewport)[axis]).clamp(min, max),
            min,
            max,
            step,
        }
    }

    /// Applies a navigation action within the given surface. Directional actions default to
    /// one viewport in physical coordinates. An absolute offset is in layout pixels.
    #[must_use]
    pub fn run_semantic_navigation(
        &mut self,
        root: NodeId,
        id: NodeId,
        action: SemanticsActions,
        scroll: Option<SemanticScroll>,
    ) -> bool {
        let Some(target) = self.semantic_navigation_target(root, id, action) else {
            return false;
        };
        match action {
            A::SCROLL_INTO_VIEW => self.scroll_into_view(root, id),
            A::SET_SCROLL_OFFSET => match scroll {
                Some(SemanticScroll::Offset(offset)) if offset.iter().all(|v| v.is_finite()) => {
                    self.set_scroll_offset(id, offset)
                }
                _ => false,
            },
            A::SCROLL_UP => self.step_semantic_scroll(id, [0.0, -1.0], scroll),
            A::SCROLL_DOWN => self.step_semantic_scroll(id, [0.0, 1.0], scroll),
            A::SCROLL_LEFT => self.step_semantic_scroll(id, [-1.0, 0.0], scroll),
            A::SCROLL_RIGHT => self.step_semantic_scroll(id, [1.0, 0.0], scroll),
            A::SHOW_CONTEXT_MENU => self.with_input_origin(root, SeatId::PRIMARY, |tree| {
                tree.trigger_context_menu_for_target(target, id, ChangeSource::Programmatic, None)
            }),
            A::BLUR => {
                self.clear_focus_for_seat(SeatId::PRIMARY);
                true
            }
            A::SHOW_TOOLTIP => self.show_semantic_tooltip(root, id),
            A::HIDE_TOOLTIP => self.hide_semantic_tooltip(root, id),
            _ => false,
        }
    }

    /// Handles a semantic reveal with the requested physical x and y alignment.
    #[must_use]
    pub fn run_semantic_reveal(
        &mut self,
        root: NodeId,
        id: NodeId,
        alignment: [RevealAlignment; 2],
    ) -> bool {
        self.semantic_action_allowed(root, id, A::SCROLL_INTO_VIEW)
            && self.scroll_into_view_aligned(root, id, alignment)
    }

    fn step_semantic_scroll(
        &mut self,
        id: NodeId,
        [dx, dy]: [f32; 2],
        scroll: Option<SemanticScroll>,
    ) -> bool {
        let Some(bounds) = self.scroll_viewport_rect(id) else {
            return false;
        };
        let [width, height] = match scroll {
            Some(SemanticScroll::Item) => [bounds.width.min(24.0), bounds.height.min(24.0)],
            Some(SemanticScroll::Offset(_)) => return false,
            None => [bounds.width, bounds.height],
        };
        let [x, y] = self.scroll_offset(id);
        self.set_scroll_offset(id, [x + dx * width, y + dy * height])
    }

    fn semantic_navigation_target(
        &self,
        root: NodeId,
        id: NodeId,
        action: SemanticsActions,
    ) -> Option<NodeId> {
        let allowed = |node| self.can_interact_in(root, node, Interaction::Focus);
        if !allowed(id) {
            return None;
        }
        let supported = match action {
            A::SCROLL_INTO_VIEW => self.has_scroll_ancestor(id, Some(root)),
            A::SET_SCROLL_OFFSET
            | A::SCROLL_UP
            | A::SCROLL_DOWN
            | A::SCROLL_LEFT
            | A::SCROLL_RIGHT => self.semantic_scroll_actions(id).contains(action),
            A::SHOW_CONTEXT_MENU => {
                return self
                    .semantic_context_menu_owner(id, Some(root))
                    .filter(|&owner| owner == id || allowed(owner));
            }
            A::BLUR => self.focused() == Some(id),
            A::SHOW_TOOLTIP | A::HIDE_TOOLTIP => self.has_tooltip(id),
            _ => false,
        };
        supported.then_some(id)
    }

    fn semantic_scroll_actions(&self, id: NodeId) -> A {
        let [x, y] = self
            .styles
            .flags
            .get(id)
            .map_or([false; 2], |flags| flags.scroll_axes());
        let mut actions = A::empty();
        actions.set(A::SET_SCROLL_OFFSET, x || y);
        actions.set(SCROLL_X, x);
        actions.set(SCROLL_Y, y);
        actions
    }

    fn has_scroll_ancestor(&self, id: NodeId, root: Option<NodeId>) -> bool {
        if root == Some(id) {
            return false;
        }
        for parent in self.ancestors(id).skip(1) {
            if self
                .styles
                .flags
                .get(parent)
                .is_some_and(|flags| flags.scrolls())
            {
                return true;
            }
            if root == Some(parent) {
                break;
            }
        }
        false
    }

    fn semantic_context_menu_owner(&self, id: NodeId, root: Option<NodeId>) -> Option<NodeId> {
        for node in self.ancestors(id) {
            if self.has_node_event(node, &EventKind::ContextMenu) {
                return Some(node);
            }
            if root == Some(node)
                || self
                    .styles
                    .flags
                    .get(node)
                    .is_some_and(|style| style.stop_propagation())
            {
                break;
            }
        }
        None
    }

    /// Returns the merged error-message target for retained dependency tracking, before
    /// privacy and visibility filtering. Resolve exported relations through [`Self::semantic_node`].
    pub fn semantic_error_message_target(&self, id: NodeId) -> Option<NodeId> {
        let feedback = self
            .control_semantic_feedback
            .get(id)
            .and_then(|node| node.properties.as_deref());
        let control = self
            .control_semantics
            .get(id)
            .and_then(|node| node.properties.as_deref());
        let authored = self
            .authored_semantics(id)
            .and_then(|node| node.properties.as_deref());
        // Feedback overlays primary control semantics, which overlay authored properties.
        [feedback, control, authored]
            .into_iter()
            .flatten()
            .find_map(|properties| properties.error_message)
    }

    /// Resolves native semantics and redacts private content before it leaves the retained tree.
    pub fn semantic_node(&self, id: NodeId) -> Option<SemanticsNode> {
        self.resolve_semantic_node(id, self.semantic_flags(id), || {
            let mut actions = A::empty();
            actions.set(A::SCROLL_INTO_VIEW, self.has_scroll_ancestor(id, None));
            actions.set(
                A::SHOW_CONTEXT_MENU,
                self.semantic_context_menu_owner(id, None).is_some(),
            );
            actions
        })
    }

    fn resolve_semantic_node(
        &self,
        id: NodeId,
        flags: F,
        navigation: impl FnOnce() -> A,
    ) -> Option<SemanticsNode> {
        let kind = self.kind(id)?;
        let mut node = self.authored_semantics(id).cloned().unwrap_or_default();
        node.flags = flags;
        if let Some(control) = self.control_semantics.get(id) {
            node.role = control.role;
            node.actions = control.actions;
            node.numeric = control.numeric;
            node.pressed = control.pressed.or(node.pressed);
            node.orientation = control.orientation;
            node.controls.clone_from(&control.controls);
            node.active_descendant = control.active_descendant.or(node.active_descendant);
            node.has_popup = control.has_popup.or(node.has_popup);
            node.level = control.level.or(node.level);
            node.position_in_set = control.position_in_set.or(node.position_in_set);
            node.size_of_set = control.size_of_set.or(node.size_of_set);
            overlay_relation(
                &mut node.labelled_by,
                &mut node.additional_labels,
                control.labelled_by,
                &control.additional_labels,
            );
            overlay_relation(
                &mut node.described_by,
                &mut node.additional_descriptions,
                control.described_by,
                &control.additional_descriptions,
            );
            node.label = control.label.clone().or(node.label);
            node.description = control.description.clone().or(node.description);
            node.live = control.live.or(node.live);
            node.multiselectable |= control.multiselectable;
            if let Some(properties) = &control.properties {
                if node.properties.is_some() {
                    node.properties_mut().apply_overlay(properties);
                } else {
                    node.properties = Some(Arc::clone(properties));
                }
            }
        }
        if let Some(feedback) = self.control_semantic_feedback.get(id) {
            append_relation(
                &mut node.labelled_by,
                &mut node.additional_labels,
                feedback.labels.iter().copied(),
            );
            append_relation(
                &mut node.described_by,
                &mut node.additional_descriptions,
                feedback.descriptions.iter().copied(),
            );
            if node.description.is_none() {
                node.description.clone_from(&feedback.description);
            }
            if let Some(properties) = &feedback.properties {
                if node.properties.is_some() {
                    node.properties_mut().apply_overlay(properties);
                } else {
                    node.properties = Some(Arc::clone(properties));
                }
            }
        }
        if let Some(descriptions) = self.a11y_changes.descriptions.get(&id) {
            append_relation(
                &mut node.described_by,
                &mut node.additional_descriptions,
                descriptions.iter().copied(),
            );
        }
        let click = self.has_node_event(id, &EventKind::Click);
        let config = self.text_edit(id).and_then(TextEditState::config);
        let input = config.is_some();
        if config.is_some_and(|config| config.multiline)
            && matches!(node.role, R::Auto | R::TextInput)
        {
            node.role = R::MultilineTextInput;
        } else if node.role == R::Auto {
            node.role = match kind {
                _ if click => R::Button,
                NodeKind::Box if self.styles.flags.get(id)?.scrolls() => R::ScrollView,
                NodeKind::Box => R::Box,
                NodeKind::Text(_) if input => R::TextInput,
                NodeKind::Text(_) | NodeKind::RichText(_) => R::Text,
                NodeKind::Icon(_) => {
                    if node.labelled_by.is_some()
                        || node
                            .label
                            .as_deref()
                            .is_some_and(|label| !label.trim().is_empty())
                    {
                        R::Image
                    } else {
                        R::Box
                    }
                }
                NodeKind::Sprite { .. } => R::Image,
                NodeKind::Viewport { .. } | NodeKind::RenderSlot { .. } => R::Viewport,
                NodeKind::Custom { .. } => R::Custom,
            };
        }
        let defaults = [
            click.then_some(A::ACTIVATE),
            node.flags.contains(F::FOCUSABLE).then_some(A::FOCUS),
            input.then_some(A::EDIT_TEXT | A::SET_VALUE),
        ];
        node.actions.extend(defaults.into_iter().flatten());
        node.actions
            .remove(NAVIGATION_ACTIONS - A::SHOW_CONTEXT_MENU);
        if node.flags.intersects(F::DISABLED | F::HIDDEN) {
            node.actions = A::empty();
            if !node.flags.contains(F::HIDDEN) && self.control_focus_when_disabled(id) {
                node.actions = A::FOCUS;
            }
        } else {
            node.actions
                .insert(self.semantic_scroll_actions(id) | navigation());
            node.actions.set(
                A::BLUR,
                node.actions.contains(A::FOCUS)
                    || self.pseudo_state(id).contains(PseudoState::FOCUSED),
            );
            node.actions.set(TOOLTIP_ACTIONS, self.has_tooltip(id));
        }
        if node.flags.intersects(F::READ_ONLY | F::SECRET) {
            node.actions.remove(A::EDIT_TEXT | NUMERIC_ACTIONS);
        }
        if node.flags.contains(F::SECRET) {
            let public_target = |target| {
                if target == id || self.kind(target).is_none() {
                    return false;
                }
                let flags = self.semantic_flags(target);
                crate::NodeEligibility::projects_semantics(flags)
                    && !flags.intersects(F::SECRET | F::AGENT_HIDDEN)
            };
            node.retain_relation_targets(public_target);
            let properties = node
                .properties
                .map(|properties| SemanticsProperties {
                    required: properties.required,
                    error_message: properties
                        .error_message
                        .filter(|target| public_target(*target)),
                    ..Default::default()
                })
                .filter(|properties| *properties != SemanticsProperties::default())
                .map(Arc::new);
            return Some(SemanticsNode {
                actions: node.actions,
                role: node.role,
                flags: node.flags,
                source_span: node.source_span,
                labelled_by: node.labelled_by,
                described_by: node.described_by,
                additional_labels: node.additional_labels,
                additional_descriptions: node.additional_descriptions,
                properties,
                ..Default::default()
            });
        }
        if node.role == R::ScrollBar
            && let (Some(orientation), Some(numeric)) = (node.orientation, &mut node.numeric)
        {
            let axis = usize::from(orientation == Orientation::Vertical);
            if let Some(viewport) = node.controls.iter().copied().find(|&viewport| {
                viewport != id
                    && self
                        .styles
                        .flags
                        .get(viewport)
                        .is_some_and(|flags| flags.scroll_axes()[axis])
                    && self.interaction_root(viewport) == self.interaction_root(id)
            }) {
                *numeric = self.scroll_numeric(viewport, orientation, numeric.step);
                if numeric.min == numeric.max {
                    node.actions.remove(NUMERIC_ACTIONS);
                }
            }
        }
        if let Some(text) = self.text_content(id) {
            let rich_text = matches!(text, crate::text::TextContent::Rich(_));
            let text = || match text {
                crate::text::TextContent::Plain(text) => SmolStr::new(text),
                crate::text::TextContent::Rich(rich) => {
                    self.inline_text_alt.get(id).cloned().unwrap_or_else(|| {
                        if rich.text.contains('\u{fffc}') {
                            rich.text.replace('\u{fffc}', "").into()
                        } else {
                            rich.text.clone()
                        }
                    })
                }
            };
            if input {
                node.value = Some(text());
            } else {
                node.label.get_or_insert_with(text);
                if rich_text
                    && let Some(label) = &mut node.label
                    && label.contains('\u{fffc}')
                {
                    *label = label.replace('\u{fffc}', "").into();
                }
            }
        }
        Some(node)
    }
}
