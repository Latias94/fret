use std::{error::Error, fmt, sync::Arc};

use fret_base::{
    BaseRuntime, ControlId, ControlKind, EditKey, PartId, ValuePort, WriteOutcome, WriteRejection,
};
use fret_core::{
    ActionId, ChangeSource, DispatchOptions, EventKind, InputEvent, InputResponse, NodeId, PathId,
    SeatId, SelectionCore, SurfaceOrigin, UiAction, UiTree,
    behaviors::Interaction,
    input::{DragPayload, DropTarget, DropZone},
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, PathOrigin, UiValue, ValueKind,
    patch::{CustomPropSpec, CustomTagSpec, EventRoute, MountedBlueprint, VirtualAdapterError},
    reflect::SmolStr,
    schema::{ControlPortSpec, PartSpec, PortKind},
    store::StoreId,
};
use fret_render::Rect;

use super::browser::Browser;
use super::{
    ASSET_DRAG, AssetAssignment, AssetCatalog, AssetId, AssetReference, accepts_type, asset_kind,
};

/// Default action name for a pick carrying the selected asset ID.
pub const ASSET_PICK_ACTION: &str = "fret.asset.pick";
/// Default action name for clearing the assignment.
pub const ASSET_CLEAR_ACTION: &str = "fret.asset.clear";

const MODEL: &str = "model";
const SEARCH: &str = "search";
const RESULTS: &str = "results";
const CLEAR: &str = "clear";
const DROP_TARGET: &str = "drop_target";
const CONTENT: PartId = PartId("content");

/// The authored part and projection contract shared by the compiler and picker attachment.
///
/// - `model` reads from a dedicated writable local or host path. Bind presentation to that path's
///   `reference`, `label`, `status` (`empty`, `resolved`, `missing`, or `incompatible`),
///   `can_clear`, `result_extent`, and `options`. Options expose `id`, `name`, `asset_type`, `reference`, and
///   `label` (a search label containing name, type, and reference).
/// - `search` is a base `combobox` with `value=""` and a change handler that emits the
///   configured pick action with the selected ID. Its `content` can render keyed `option`
///   parts from `model.options`, using `id` as `item_key` and `label` as their semantic label.
/// - `results` is a vertical `scroll_view` containing one `result_rows` part sized to
///   `model.result_extent`. Render its rows with `@virtual` over the configured adapter.
///   Its records expose `id: u64`, `label: String`, `offset: Length`, and `height: Length`.
///   Give each row `item_key: f"{row.id}"` and `as part item`, and place it at `offset_y: row.offset`.
///   Click selects, Shift extends, and Control or Command toggles. Drag from blank space
///   to select a range. Enter or an accessibility activation proposes one assignment.
/// - Optional `clear` is a button with a click handler that emits the configured clear action.
///   Optional `drop_target` receives compatible asset links. Authored IDs, labels, style and
///   layout are owned by the skin.
pub const ASSET_PICKER_TAG: CustomTagSpec = CustomTagSpec::new(
    "asset_picker",
    &[CustomPropSpec {
        name: MODEL,
        kind: ValueKind::Object,
        required: true,
    }],
)
.with_parts(&[
    PartSpec::required(SEARCH).with_max_count(1),
    PartSpec::required(RESULTS).with_max_count(1),
    PartSpec::optional(CLEAR).with_max_count(1),
    PartSpec::optional(DROP_TARGET).with_max_count(1),
])
.with_control_metadata(
    &[ControlPortSpec {
        phase: fret_data::schema::PortPhase::Value,
        name: MODEL,
        kind: PortKind::Value,
        default_prop: None,
        request_action: None,
    }],
    &[],
);

/// Action names and quick-pick limits for an attached asset picker.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct AssetPickerConfig {
    /// Action emitted by quick picks and browser selections.
    pub pick_action: SmolStr,
    /// Action emitted when clearing the current reference.
    pub clear_action: SmolStr,
    /// Maximum number of authored quick-pick options. The virtual browser shows every match.
    pub suggestion_limit: usize,
    /// Name of the `extern readonly` virtual row adapter in the skin.
    pub browser_adapter: SmolStr,
    /// Height of one browser row in logical layout pixels.
    pub browser_row_height: f32,
}

impl Default for AssetPickerConfig {
    fn default() -> Self {
        Self {
            pick_action: ASSET_PICK_ACTION.into(),
            clear_action: ASSET_CLEAR_ACTION.into(),
            suggestion_limit: 8,
            browser_adapter: "asset_picker_rows".into(),
            browser_row_height: 24.0,
        }
    }
}

/// The live authored parts of an attached picker skin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetPickerParts {
    /// Combobox for search and quick picks.
    pub search: NodeId,
    /// Scroll viewport that hosts the virtual result rows.
    pub results: NodeId,
    /// Optional button for clearing the reference.
    pub clear: Option<NodeId>,
    /// Optional target for dropping project asset links.
    pub drop_target: Option<NodeId>,
}

impl AssetPickerParts {
    fn read(
        tree: &UiTree,
        mount: &MountedBlueprint,
        root: NodeId,
    ) -> Result<Self, AssetPickerError> {
        let mut pending = tree.children(root).to_vec();
        let (mut search, mut results, mut clear, mut drop_target) = (None, None, None, None);
        while let Some(node) = pending.pop() {
            if !mount.is_live_node(node) {
                continue;
            }
            let part = match mount.part(node) {
                Some(SEARCH) => Some((SEARCH, &mut search)),
                Some(RESULTS) => Some((RESULTS, &mut results)),
                Some(CLEAR) => Some((CLEAR, &mut clear)),
                Some(DROP_TARGET) => Some((DROP_TARGET, &mut drop_target)),
                _ => None,
            };
            if let Some((part, slot)) = part
                && slot.replace(node).is_some()
            {
                return Err(AssetPickerError::Part {
                    part,
                    requirement: "must be unique",
                });
            }
            let nested = mount
                .module()
                .custom_tags()
                .iter()
                .any(|spec| spec.is_part_boundary() && mount.tag(node) == Some(spec.tag));
            if !nested {
                pending.extend_from_slice(tree.children(node));
            }
        }
        Ok(Self {
            search: search.ok_or(AssetPickerError::Part {
                part: SEARCH,
                requirement: "is required",
            })?,
            results: results.ok_or(AssetPickerError::Part {
                part: RESULTS,
                requirement: "is required",
            })?,
            clear,
            drop_target,
        })
    }
}

/// Failure to attach or update the asset picker and its authored skin.
#[derive(Debug)]
#[non_exhaustive]
pub enum AssetPickerError {
    /// The picker or one of its retained controls is no longer live.
    Detached,
    /// The supplied field does not describe an asset reference.
    InvalidField,
    /// Pick and clear actions must be distinct, nonempty names.
    InvalidActions,
    /// The model projection requires a dedicated writable object path.
    ModelPath,
    /// A required part is absent or does not meet the skin contract.
    Part {
        /// Authored name of the part that failed validation.
        part: &'static str,
        /// Attachment requirement for that part.
        requirement: &'static str,
    },
    /// The blueprint could not provide a required mount or binding.
    Blueprint(BlueprintError),
    /// The virtual result browser reported an error.
    Browser(VirtualAdapterError),
}

impl fmt::Display for AssetPickerError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Detached => output.write_str("The asset picker attachment is unavailable"),
            Self::InvalidField => {
                output.write_str("The asset picker requires a reflected asset field")
            }
            Self::InvalidActions => {
                output.write_str("Asset picker action names must be nonempty and distinct")
            }
            Self::ModelPath => {
                output.write_str("The asset picker model requires a dedicated writable object path")
            }
            Self::Part { part, requirement } => {
                write!(output, "Asset picker part `{part}` {requirement}")
            }
            Self::Blueprint(error) => error.fmt(output),
            Self::Browser(error) => error.fmt(output),
        }
    }
}

impl Error for AssetPickerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Blueprint(error) => Some(error),
            Self::Browser(error) => Some(error),
            _ => None,
        }
    }
}

impl From<VirtualAdapterError> for AssetPickerError {
    fn from(error: VirtualAdapterError) -> Self {
        Self::Browser(error)
    }
}

/// The document edit requested by a pick, clear, or drop. It can be validated with the catalog
/// immediately before application. A quick pick carries the pending base receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct AssetPickerRequest {
    /// The proposed asset assignment, to be checked against the live catalog.
    pub assignment: AssetAssignment,
    /// The draft to acknowledge when applying a quick-pick request.
    pub edit_key: Option<EditKey>,
}

impl AssetPickerRequest {
    /// On success, supply the document revision. On rejection, the combobox keeps its query,
    /// focus, popup, and draft. Clear, drop, and browser requests leave feedback to the host.
    pub fn acknowledge(
        self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        result: Result<u64, WriteRejection>,
    ) -> bool {
        self.edit_key.is_some_and(|key| {
            let outcome = match result {
                Ok(revision) => WriteOutcome::Accepted {
                    canonical: UiValue::Null,
                    revision,
                },
                Err(rejection) => WriteOutcome::Rejected(rejection),
            };
            runtime.acknowledge_write(tree, store, key, outcome)
        })
    }
}

#[derive(Debug)]
struct Binding {
    field: FieldKind,
    reference: SmolStr,
    query: SmolStr,
}

/// Controller that binds one asset reference and its live inventory to an authored picker.
#[derive(Debug)]
pub struct AssetPicker {
    root: NodeId,
    surface: SurfaceOrigin,
    store: StoreId,
    parts: AssetPickerParts,
    model: PathId,
    search: ControlId,
    popup: NodeId,
    browser: Browser,
    browser_adapter: SmolStr,
    pick: ActionId,
    clear: ActionId,
    suggestion_limit: usize,
    binding: Option<Binding>,
}

impl AssetPicker {
    /// Attaches this instance after [`BaseRuntime::attach`]. Reattach after replacing any of its
    /// parts or bindings. The skin sets capacity on the authored `@virtual` loop.
    pub fn attach(
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        mount: &MountedBlueprint,
        root: NodeId,
        config: AssetPickerConfig,
    ) -> Result<Self, AssetPickerError> {
        if mount.tree_id() != tree.id()
            || mount.tag(root) != Some(ASSET_PICKER_TAG.tag)
            || !mount.is_live_node(root)
            || !mount.tracks_changes(store)
        {
            return Err(AssetPickerError::Detached);
        }
        if config.pick_action.trim().is_empty()
            || config.clear_action.trim().is_empty()
            || config.pick_action == config.clear_action
        {
            return Err(AssetPickerError::InvalidActions);
        }
        let parts = AssetPickerParts::read(tree, mount, root)?;
        let model = model_path(mount, store, root).ok_or(AssetPickerError::ModelPath)?;
        let search = runtime
            .control(parts.search)
            .filter(|&id| {
                runtime.state(id).is_some_and(|state| {
                    state.spec().kind == ControlKind::Combobox
                        && matches!(state.port(), ValuePort::AuthoredControlled { request: "change", .. })
                })
            })
            .ok_or(AssetPickerError::Part {
                part: SEARCH,
                requirement: "must be a combobox with a controlled value and the configured pick action",
            })?;
        let popup = runtime
            .state(search)
            .and_then(|state| state.part(CONTENT))
            .ok_or(AssetPickerError::Part {
                part: SEARCH,
                requirement: "must have a content part",
            })?;
        if let Some(clear) = parts.clear
            && !matches!(
                mount.event_route(tree, clear, &EventKind::Click),
                Some(EventRoute::Authored(_))
            )
        {
            return Err(AssetPickerError::Part {
                part: CLEAR,
                requirement: "must emit the configured clear action on click",
            });
        }
        let browser = Browser::attach(tree, mount, parts.results, config.browser_row_height)?;
        browser.project(tree);
        if let Some(target) = parts.drop_target {
            tree.set_drop_target(
                target,
                Some(DropTarget {
                    accepts: [ASSET_DRAG].into_iter().collect(),
                    ..Default::default()
                }),
            );
        }
        let store_id = store.id();
        let actions = store.action_interner_mut();
        Ok(Self {
            root,
            surface: tree.surface_origin(mount.presenting_surface()),
            store: store_id,
            parts,
            model,
            search,
            popup,
            browser,
            browser_adapter: config.browser_adapter,
            pick: actions.intern(&config.pick_action),
            clear: actions.intern(&config.clear_action),
            suggestion_limit: config.suggestion_limit,
            binding: None,
        })
    }

    /// Identities of the attached search and browser parts.
    pub fn parts(&self) -> AssetPickerParts {
        self.parts
    }

    /// Current selection in the asset browser, separate from the committed reference.
    pub fn selection(&self) -> &SelectionCore<AssetId> {
        &self.browser.selection
    }

    /// Number of matching assets, including rows outside the viewport.
    pub fn result_count(&self) -> usize {
        self.browser.count()
    }

    /// Resolves a matching asset to its live row when the viewport has realized it.
    pub fn result_row(&self, tree: &UiTree, asset: AssetId) -> Option<NodeId> {
        (self.surface.tree == tree.id()).then_some(())?;
        self.browser.row(tree, asset)
    }

    /// Counts the currently mounted browser rows on the attached tree.
    pub fn mounted_result_count(&self, tree: &UiTree) -> usize {
        if self.surface.tree != tree.id() {
            return 0;
        }
        self.browser.rows(tree).count()
    }

    /// Surface-space marquee geometry for a caller-supplied overlay, while dragging.
    pub fn marquee(&self) -> Option<Rect> {
        self.browser.marquee()
    }

    /// Publishes the host's current reference and live inventory. An unresolved reference is
    /// projected with its original spelling and stays available to clear or replace.
    #[allow(clippy::too_many_arguments)]
    pub fn refresh(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
        catalog: &AssetCatalog,
        field: &FieldKind,
        reference: &str,
    ) -> Result<(), AssetPickerError> {
        self.check_mount(tree, store, runtime, mount)?;
        let field = asset_kind(field).ok_or(AssetPickerError::InvalidField)?;
        let query = self.query(runtime)?;
        let model = PickerModel::new(
            catalog,
            field,
            reference,
            &query,
            self.suggestion_limit,
            self.browser.row_height(),
        );
        self.publish(tree, store, runtime, mount, model, |id| {
            catalog
                .get(id)
                .is_some_and(|info| field.accepts_asset_type(&info.asset_type))
        })?;
        self.binding = Some(Binding {
            field: field.clone(),
            reference: reference.into(),
            query,
        });
        self.browser.project(tree);
        Ok(())
    }

    /// Reconciles the virtual browser after layout, resize, or programmatic scroll.
    pub fn refresh_layout(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
    ) -> Result<(), AssetPickerError> {
        self.check_mount(tree, store, runtime, mount)?;
        self.refresh_window(tree, store, runtime, mount, false)?;
        self.browser.project(tree);
        Ok(())
    }

    /// Uses the normal base input route, then handles browser selection and filters the inventory
    /// using the combobox's committed search query. Picks remain in the normal action queue.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
        catalog: &AssetCatalog,
        event: InputEvent,
        options: DispatchOptions<'_>,
    ) -> Result<InputResponse, AssetPickerError> {
        self.check_mount(tree, store, runtime, mount)?;
        let captured = self.browser.has_capture(tree);
        let drop_allowed = |tree: &UiTree, source, target, payload: &DragPayload, zone| {
            (self.parts.drop_target != Some(target)
                || self.allows_drop(tree, catalog, target, payload, zone))
                && options
                    .drop_allowed
                    .is_none_or(|allow| allow(tree, source, target, payload, zone))
        };
        let mut response = runtime.dispatch(
            tree,
            store,
            self.surface.root,
            event.clone(),
            DispatchOptions {
                drop_allowed: Some(&drop_allowed),
                ..options
            },
        );
        if !response.suppressed {
            let target = response.target;
            response.consumed |=
                self.browser
                    .route_marquee(tree, self.surface.root, &event, target, captured);
            if let Some(id) = self
                .browser
                .route(tree, self.surface.root, &event, &mut response)
                && self.accepts(catalog, id)
            {
                let seat = response.seat;
                self.emit_pick(
                    tree,
                    id,
                    tree.active_input_device_for_seat(seat).source(),
                    seat,
                );
            }
        }
        for attempt in tree.take_matching_dismiss_attempts(|attempt| attempt.root == self.popup) {
            response.consumed |= runtime.resolve_collection_dismissal(tree, store, attempt, true);
        }
        self.refresh_query(tree, store, runtime, mount, catalog)?;
        self.refresh_layout(tree, store, runtime, mount)?;
        Ok(response)
    }

    /// Routes a host-neutral accessibility request, with the same assignment path as keyboard
    /// activation. The request identity is checked by the retained tree and base runtime.
    pub fn dispatch_semantic(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        catalog: &AssetCatalog,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> bool {
        if !self.owns(tree, store) || request.semantics_id != tree.semantics_id(request.target) {
            return false;
        }
        if request.action == SemanticsActions::ACTIVATE && self.parts.clear == Some(request.target)
        {
            return tree.semantic_action_allowed(self.surface.root, request.target, request.action)
                && tree.trigger_for_seat(
                    request.target,
                    &EventKind::Click,
                    ChangeSource::Programmatic,
                    seat,
                );
        }
        if request.action == SemanticsActions::ACTIVATE
            && tree.semantic_action_allowed(self.surface.root, request.target, request.action)
            && let Some(id) = self
                .browser
                .activate(tree, self.surface.root, seat, request.target)
            && self.accepts(catalog, id)
        {
            self.emit_pick(tree, id, ChangeSource::Programmatic, seat);
            self.browser.project(tree);
            return true;
        }
        runtime
            .dispatch_semantic_detailed(tree, store, self.surface.root, seat, request)
            .handled
    }

    /// Checks whether a live asset drop may enter this instance's drop target.
    pub fn allows_drop(
        &self,
        tree: &UiTree,
        catalog: &AssetCatalog,
        target: NodeId,
        payload: &DragPayload,
        zone: DropZone,
    ) -> bool {
        self.surface.tree == tree.id()
            && self.parts.drop_target == Some(target)
            && zone == DropZone::Inside
            && tree.can_interact_in(self.surface.root, target, Interaction::Edit)
            && AssetId::from_drag_payload(payload).is_some_and(|id| self.accepts(catalog, id))
    }

    /// Decodes only intents from this picker and its presenting surface. Recheck the returned ID
    /// against the current catalog and the actual reflected destination when applying the edit.
    pub fn request(
        &self,
        tree: &UiTree,
        runtime: &BaseRuntime,
        action: &UiAction,
    ) -> Option<AssetPickerRequest> {
        if self.surface.tree != tree.id()
            || tree.kind(self.root).is_none()
            || self.binding.is_none()
        {
            return None;
        }
        let (source, assignment, edit_key) = match action {
            UiAction::Trigger {
                source,
                action: id,
                payload,
                surface,
                ..
            } if *surface == self.surface && *id == self.pick => {
                let asset = AssetId::from_key(payload.as_ref()?.as_str()?)?;
                let key = if *source == self.parts.search {
                    Some(
                        runtime
                            .edit_key_for_action(action)
                            .filter(|key| key.control == self.search)?,
                    )
                } else if *source == self.parts.results {
                    None
                } else {
                    return None;
                };
                (*source, AssetAssignment::Set(asset), key)
            }
            UiAction::Trigger {
                source,
                action: id,
                payload: None,
                surface,
                ..
            } if *surface == self.surface
                && *id == self.clear
                && self.parts.clear == Some(*source) =>
            {
                (*source, AssetAssignment::Clear, None)
            }
            UiAction::DragDrop {
                target,
                payload,
                zone: DropZone::Inside,
                surface,
                ..
            } if *surface == self.surface && self.parts.drop_target == Some(*target) => (
                *target,
                AssetAssignment::Set(AssetId::from_drag_payload(payload)?),
                None,
            ),
            _ => return None,
        };
        tree.can_interact_in(self.surface.root, source, Interaction::Edit)
            .then_some(AssetPickerRequest {
                assignment,
                edit_key,
            })
    }

    fn emit_pick(&self, tree: &mut UiTree, id: AssetId, source: ChangeSource, seat: SeatId) {
        tree.emit_trigger(
            self.parts.results,
            self.pick,
            Some(id.0.to_string().into()),
            source,
            seat,
        );
    }

    fn accepts(&self, catalog: &AssetCatalog, id: AssetId) -> bool {
        self.binding
            .as_ref()
            .zip(catalog.get(id))
            .is_some_and(|(binding, info)| accepts_type(&binding.field, &info.asset_type))
    }

    fn owns(&self, tree: &UiTree, store: &DataStore) -> bool {
        self.surface.tree == tree.id() && self.store == store.id() && tree.kind(self.root).is_some()
    }

    fn check_mount(
        &self,
        tree: &UiTree,
        store: &DataStore,
        runtime: &BaseRuntime,
        mount: &MountedBlueprint,
    ) -> Result<(), AssetPickerError> {
        if self.owns(tree, store)
            && mount.tree_id() == tree.id()
            && mount.presenting_surface() == self.surface.root
            && mount.is_live_node(self.root)
            && mount.part(self.parts.search) == Some(SEARCH)
            && mount.part(self.parts.results) == Some(RESULTS)
            && runtime
                .state(self.search)
                .and_then(|state| state.part(CONTENT))
                == Some(self.popup)
            && self.browser.is_live(tree, mount)
            && self
                .parts
                .clear
                .is_none_or(|node| mount.part(node) == Some(CLEAR))
            && self
                .parts
                .drop_target
                .is_none_or(|node| mount.part(node) == Some(DROP_TARGET))
            && model_path(mount, store, self.root) == Some(self.model)
        {
            Ok(())
        } else {
            Err(AssetPickerError::Detached)
        }
    }

    fn query(&self, runtime: &BaseRuntime) -> Result<SmolStr, AssetPickerError> {
        runtime
            .collection(self.search)
            .map(|collection| collection.filter_query().into())
            .ok_or(AssetPickerError::Detached)
    }

    fn refresh_query(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
        catalog: &AssetCatalog,
    ) -> Result<(), AssetPickerError> {
        let query = self.query(runtime)?;
        if let Some(binding) = self
            .binding
            .as_ref()
            .filter(|binding| binding.query != query)
        {
            let model = PickerModel::new(
                catalog,
                &binding.field,
                &binding.reference,
                &query,
                self.suggestion_limit,
                self.browser.row_height(),
            );
            let field = binding.field.clone();
            self.publish(tree, store, runtime, mount, model, |id| {
                catalog
                    .get(id)
                    .is_some_and(|info| field.accepts_asset_type(&info.asset_type))
            })?;
            if let Some(binding) = &mut self.binding {
                binding.query = query;
            }
        }
        Ok(())
    }

    fn publish(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
        model: PickerModel,
        exists: impl Fn(AssetId) -> bool,
    ) -> Result<(), AssetPickerError> {
        let changed = store.public_value(self.model) != Some(&model.value);
        if changed && !store.set(self.model, model.value) {
            return Err(AssetPickerError::ModelPath);
        }
        self.browser.update_inventory(tree, model.rows, exists);
        self.refresh_window(tree, store, runtime, mount, changed)
    }

    fn refresh_window(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        runtime: &mut BaseRuntime,
        mount: &mut MountedBlueprint,
        model_changed: bool,
    ) -> Result<(), AssetPickerError> {
        let window = self
            .browser
            .stage_window(tree, mount, &self.browser_adapter)?;
        if model_changed || window.is_some() {
            runtime
                .flush(tree, store, mount)
                .map_err(AssetPickerError::Blueprint)?;
            if let Some(window) = window {
                self.browser.retain_window(tree, store, mount, window)?;
            }
        }
        Ok(())
    }
}

fn model_path(mount: &MountedBlueprint, store: &DataStore, root: NodeId) -> Option<PathId> {
    let path = mount.binding_path(root, MODEL)?;
    (matches!(
        store.origin(path),
        Some(PathOrigin::Host | PathOrigin::Local)
    ) && store.public_value(path).is_some())
    .then_some(path)
}

struct PickerModel {
    rows: Vec<(AssetId, SmolStr)>,
    value: UiValue,
}

impl PickerModel {
    fn new(
        catalog: &AssetCatalog,
        field: &FieldKind,
        reference: &str,
        query: &str,
        limit: usize,
        row_height: f32,
    ) -> Self {
        let (mut rows, mut options) = (Vec::new(), Vec::new());
        for entry in catalog.matches(field, query) {
            let info = &entry.info;
            rows.push((info.id, info.name.clone()));
            if options.len() < limit {
                options.push(UiValue::Object(Arc::new(
                    [
                        ("id".into(), entry.key.as_str().into()),
                        ("name".into(), info.name.as_str().into()),
                        ("asset_type".into(), info.asset_type.as_str().into()),
                        ("reference".into(), info.reference.as_str().into()),
                        (
                            "label".into(),
                            format!("{} - {} - {}", info.name, info.asset_type, info.reference)
                                .into(),
                        ),
                    ]
                    .into(),
                )));
            }
        }
        let (status, label) = match catalog.reference_state(field, reference) {
            AssetReference::Empty => ("empty", ""),
            AssetReference::Resolved(info) => ("resolved", info.name.as_str()),
            AssetReference::Missing(reference) => ("missing", reference),
            AssetReference::Incompatible(info) => ("incompatible", info.reference.as_str()),
        };
        let value = UiValue::Object(Arc::new(
            [
                ("reference".into(), reference.into()),
                ("label".into(), label.into()),
                ("status".into(), status.into()),
                ("can_clear".into(), UiValue::Bool(!reference.is_empty())),
                ("options".into(), UiValue::List(options.into())),
                (
                    "result_extent".into(),
                    UiValue::Length(Length::Px(rows.len() as f32 * row_height)),
                ),
            ]
            .into(),
        ));
        Self { rows, value }
    }
}
