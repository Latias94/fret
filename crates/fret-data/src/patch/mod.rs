//! Compiles declarative UI and reconciles edits against the live tree.
//!
//! Style blocks accept `transition bg "180ms" ease-out` and `animation pulse "1s" linear`.
//! Timeline blocks use `keyframes pulse { at 0.0 { opacity 0; }; }`. Cues can be declared in
//! styles or inline with `cue-click="audio/click.ogg" haptic=light`. `#null` clears a cue or animation.

mod configuration;
mod expand;
mod reconcile;
mod semantics;
mod style;

pub use crate::schema::canonical_property;
pub(crate) use crate::schema::is_text_tag;
pub(crate) use reconcile::{MountChanges, mount_internal, patch_draft};
pub use reconcile::{
    MountedBlueprint, mount_blueprint, mount_blueprint_with_tags, patch_blueprint,
};

use std::sync::Arc;

use fret_core::layout::ViewportMetrics;
use fret_core::text::TextEditConfig;
use fret_core::{ActionId, EventKind, NodeId, PseudoState, WriteBinding};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use self::{configuration::EventConfig, style::Theme};
use crate::blueprint::{BlueprintEntry as Entry, SourceSpan as Span, UiBlueprint};
use crate::expr::CompiledExpr as Expr;
use crate::macros::{accessors, data_records};
use crate::motion::{Effect, Effects};
use crate::sandbox::Sandbox;
use crate::store::{BindingExpr, DataStore, Extern};
use crate::value::{PathInterner, PathOrigin, UiValue, ValueKind};
use UiValue::{F64, Str};

type ThemeStack = SmallVec<[SmolStr; 4]>;

data_records! {
    /// Validated, store-independent declarations and expressions shared by mounted trees.
    [Default] pub struct CompiledModule {
        source: Arc<UiBlueprint>, sandbox: Option<Sandbox>, symbols: PathInterner,
        templates: FxHashMap<SmolStr, Template>, base: Theme, themes: FxHashMap<SmolStr, Theme>,
        local: FxHashSet<SmolStr>, definitions: Vec<(SmolStr, Entry, bool)>,
        externs: FxHashMap<SmolStr, (Extern, Span)>, actions: FxHashSet<SmolStr>, custom_tags: Vec<CustomTagSpec>,
        expressions: FxHashMap<(ExprMode, SmolStr), Expr>, selector_attrs: Arc<FxHashSet<SmolStr>>, rtl_rules: bool,
    }
    [] enum Template { Source(usize), Checking, Compiled(usize) }
    [Clone, Copy, PartialEq, Eq, Hash] enum ExprMode { Code, Target, Text, Localize }
}

data_records! {
    [] enum PropertyValue { Literal(UiValue), Bound(BindingExpr), Declaration(Arc<[Entry]>, Effect), }
    [PartialEq, Eq, Hash, Clone] struct Identity { group: SmolStr, key: SmolStr, ordinal: Option<usize>, }
    /// Source-level contract for an opt-in third-party tag.
    #[non_exhaustive]
    [Clone, Copy] pub struct CustomTagSpec { pub tag: &'static str, pub props: &'static [CustomPropSpec], }
    /// Required properties are validated on the element. Reactive consumers still check the runtime kind.
    [Clone, Copy] pub struct CustomPropSpec { pub name: &'static str, pub kind: ValueKind, pub required: bool, }
    /// Coalesced changes since the last delta drain, in node ID order.
    [Default, PartialEq, Eq] pub struct MountDelta {
        pub spawned: Vec<NodeId>, pub props_changed: Vec<NodeId>, pub removed: Vec<NodeId>,
        /// Reused nodes whose controller-owned interaction should be cancelled.
        pub sessions_reset: Vec<NodeId>,
    }
    /// A Rust child attached directly to a blueprint container without a host slot.
    [Clone, Copy, PartialEq, Eq] pub struct MountOwnership { pub parent: NodeId, pub child: NodeId }
    [] struct Desired {
        node: MountedNode, seeds: Vec<Option<UiValue>>, children: Vec<Self>, positional: bool,
        link_scope: usize, explicit_id: bool, has_links: bool,
    }
    [] struct MountedNode {
        identity: Identity, tag: SmolStr, span: Span, props: Vec<Property>, rules: Vec<Property>,
        style: NodeStyleState, forced: Option<PseudoState>, active: Vec<Property>, effects: Option<Box<Effects>>,
        text_edit: Option<TextEditConfig>, text_selectable: bool, max_string_bytes: Option<usize>, writes: WriteBindings, host_container: bool,
        event: EventConfig, button_container: bool,
    }
    [Clone, Default, PartialEq] struct NodeStyleState {
        pseudo: PseudoState, classes: SmallVec<[SmolStr; 2]>, class_bits: u64, attrs: SmallVec<[(SmolStr, UiValue); 2]>, rtl: bool,
        theme: Option<SmolStr>, selector_id: Option<SmolStr>, part: Option<SmolStr>,
    }
    /// Configures instance-local state without mutating the compiled module.
    [Default] pub struct MountOptions { pub namespace: Option<crate::MountId>, pub track_changes: bool }
}

impl CustomTagSpec {
    pub const fn new(tag: &'static str, props: &'static [CustomPropSpec]) -> Self {
        Self { tag, props }
    }
}
#[derive(Debug)]
struct Property(SmolStr, PropertyValue, PseudoState, Option<Span>);
impl PartialEq for Property {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 && self.1 == other.1 && self.2 == other.2
    }
}
impl PartialEq for PropertyValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Literal(left), Self::Literal(right)) => left == right,
            (Self::Bound(left), Self::Bound(right)) => left == right,
            (Self::Declaration(_, left), Self::Declaration(_, right)) => left == right,
            _ => false,
        }
    }
}
type EventActions = SmallVec<[(EventKind, ActionId); 2]>;
type WriteBindings = SmallVec<[(SmolStr, WriteBinding); 1]>;

/// Publishes the host's viewport and breakpoint. Reduced motion is mirrored from the tree.
pub fn set_environment(store: &mut DataStore, view: ViewportMetrics, breakpoint: &str) {
    let number = |value: f32| F64(value.into());
    for (name, value) in [
        ("$env.vw", number(view.size[0])),
        ("$env.vh", number(view.size[1])),
        ("$env.safe-top", number(view.safe_area.top)),
        ("$env.safe-right", number(view.safe_area.right)),
        ("$env.safe-bottom", number(view.safe_area.bottom)),
        ("$env.safe-left", number(view.safe_area.left)),
        ("$env.bp", Str(breakpoint.into())),
    ] {
        let path = store.path_with_origin(name, PathOrigin::Token);
        let _ = store.set(path, value);
    }
}

accessors! {
    pub(crate) fn is_flow(tag: &str) -> bool = matches!(tag, "if" | "else-if" | "else" | "for" | "slot" | "use");
}
