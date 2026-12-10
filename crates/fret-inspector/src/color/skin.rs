use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    iter::successors,
};

use fret_core::{
    ChangeReason, ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, FocusMode,
    InputDeviceId, InputEvent, InputResponse, InputRoutingVerdict, KeyCode, NavDirection, NodeId,
    OccupantId, PointerButton, PointerId, PseudoState, SeatId, SeatStamp, SurfaceOrigin,
    TransactionId, TreeId, UiAction, UiTree, ValueEdit, WriterAuthority,
    behaviors::Interaction,
    input::{AuthoredActionStamp, AuthoredEventInput, ControlKeys, PointerCapture},
    layout::Length,
    semantics::{
        ControlSemantics, Orientation, SemanticActionRequest, SemanticsActions as A,
        SemanticsFlags, SemanticsNumeric, SemanticsRole,
    },
};
use fret_data::{
    DataStore, PathId, PathOrigin, UiValue, ValueKind,
    frame::{AuthoredEdit, SettlementOutcome},
    patch::{CustomPropSpec, CustomTagSpec, EventRoute, MountDelta, MountedBlueprint},
    schema::{ControlPortSpec, PartSpec, PortKind, PortPhase, PropSpec, PropType},
    store::StoreId,
};
use fret_render::Color;

use super::{
    ColorNumber, ColorPicker, ColorPlane, ColorReadout, ColorValueError, EV_SOFT_RANGE, EV_STEP,
    HexChannels, WorkingColor, validate_color,
};

const VIEW: &str = "picker-view";
const SWATCHES: &str = "picker-swatches";
const LAYER_PROPS: &[PropSpec] = &[
    PropSpec::new("open", PropType::Bool),
    PropSpec::new("readonly", PropType::Bool),
];
const PROPS: &[CustomPropSpec] = &[
    CustomPropSpec {
        name: VIEW,
        kind: ValueKind::Object,
        required: true,
    },
    CustomPropSpec {
        name: SWATCHES,
        kind: ValueKind::Object,
        required: false,
    },
];
const PORTS: &[ControlPortSpec] = &[
    ControlPortSpec {
        phase: PortPhase::Value,
        name: VIEW,
        kind: PortKind::Value,
        default_prop: None,
        request_action: None,
    },
    ControlPortSpec {
        phase: PortPhase::Value,
        name: SWATCHES,
        kind: PortKind::Value,
        default_prop: None,
        request_action: None,
    },
    ControlPortSpec {
        phase: PortPhase::Presence,
        name: "open",
        kind: PortKind::Bool,
        default_prop: None,
        request_action: None,
    },
];

const fn one(name: &'static str) -> PartSpec {
    PartSpec::required(name).with_max_count(1)
}
const fn optional(name: &'static str) -> PartSpec {
    PartSpec::optional(name).with_max_count(1)
}

/// Authored anatomy of one mounted color picker.
///
/// Register [`Self::tag`] under a caller-chosen custom tag. Give each picker its own writable
/// local record through `picker_view: local_view`. Its members are `open`, `linear` (color),
/// `base_rgba` (linear RGB at exposure zero, with unscaled alpha), `hue` (degrees), `saturation`,
/// `tone`, `alpha`, `ev`, `ev_min`, `ev_max`, `ev_step`, `plane_x`/`plane_y`, `hue_x`, `alpha_x`,
/// `ev_x` (percent lengths), `plane_mode` (0 for SV or 1 for OKHSL), `readout` (`linear`, `srgb`,
/// or `hex`), `hex`, `hex_sdr_preview`, `invalid_part` (empty when valid), and `sampling`.
/// A caller can bind `plane_mode`, `hue`, and `base_rgba` to a reflected `@material` record. The alpha
/// track can use the same RGB payload and the caller's checkerboard colors.
///
/// `plane`, `hue_track`, `alpha_track`, and optional `exposure_track` use the part's border box.
/// Keep these parts focusable for arrow, Home, and End input, and let decorative children pass
/// pointer hits through. The plane's vertical axis grows upward. Other tracks grow left to right.
/// Place the non-painting `plane_saturation` and `plane_tone` parts inside `plane`,
/// with distinct bounds and `hit: .none`, to expose its two numeric axes.
/// Text parts use `text_input(value <=> local_text using .enter)` with distinct local strings.
/// Button parts use click handlers with a caller-selected action ID. The optional
/// `picker_swatches` local record contains `saved` and `recent` lists of
/// `{ id, color, display, label }`. Emit the raw linear `color` as the action payload
/// and use `display` for painting. A Base `popover` can use the same
/// parts with mount-local `picker_view` and `picker_swatches` states instead of custom props.
#[derive(Debug)]
pub struct ColorPickerParts {
    tree: TreeId,
    store: StoreId,
    root: NodeId,
    studio: bool,
    view: PathId,
    swatches: Option<PathId>,
    tracks: Vec<(Track, NodeId)>,
    plane_axes: [Option<NodeId>; 2],
    editors: Vec<TextPort>,
    read_only: Option<bool>,
    mode_buttons: Vec<(Command, NodeId)>,
}

impl ColorPickerParts {
    /// Register this tag for Studio components declaring `wraps headless::ColorPicker`.
    pub const STUDIO_TAG: CustomTagSpec = Self::tag("color_picker");

    pub const SPECS: &'static [PartSpec] = &[
        one("plane"),
        optional("plane_saturation"),
        optional("plane_tone"),
        one("hue_track"),
        one("alpha_track"),
        optional("exposure_track"),
        optional("hue_number"),
        optional("saturation_number"),
        optional("tone_number"),
        optional("red_number"),
        optional("green_number"),
        optional("blue_number"),
        optional("alpha_number"),
        optional("exposure_number"),
        optional("hex"),
        optional("sv_tab"),
        optional("okhsl_tab"),
        optional("linear_tab"),
        optional("srgb_tab"),
        optional("hex_tab"),
        optional("save_swatch"),
        PartSpec::optional("saved_swatch"),
        PartSpec::optional("recent_swatch"),
        optional("eyedropper"),
        optional("cancel_eyedropper"),
        optional("close"),
    ];

    pub const fn tag(tag: &'static str) -> CustomTagSpec {
        CustomTagSpec::new(tag, PROPS)
            .with_properties(LAYER_PROPS)
            .with_parts(Self::SPECS)
            .with_control_metadata(PORTS, &[])
    }

    fn resolve(
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
    ) -> Result<Self, ColorSkinError> {
        if mount.tree_id() != tree.id()
            || !mount.is_live_node(root)
            || !picker_tag(mount, root)
            || tree.kind(root).is_none()
        {
            return Err(ColorSkinError::Attachment);
        }
        let port = |name| {
            picker_port(mount, root, name)
                .filter(|&path| local_record(store, path))
                .ok_or(ColorSkinError::Port(name))
        };
        let (view, swatches) = if mount.tag(root) == Some("popover") {
            let local = |name| {
                mount
                    .state_path(Some(root), name)
                    .filter(|&path| local_record(store, path))
            };
            (
                local("picker_view").ok_or(ColorSkinError::Port(VIEW))?,
                local("picker_swatches"),
            )
        } else {
            let swatches = (mount.write_binding(root, SWATCHES).is_some()
                || mount.property_source(root, SWATCHES).is_some())
            .then(|| port(SWATCHES))
            .transpose()?;
            (port(VIEW)?, swatches)
        };
        if swatches == Some(view) {
            return Err(ColorSkinError::Port(SWATCHES));
        }
        let mut tracks = Vec::new();
        let mut plane_axes = [None; 2];
        let mut editors: Vec<TextPort> = Vec::new();
        let mut counts = [0; Self::SPECS.len()];
        let mut mode_buttons = Vec::new();
        let mut pending = tree.children(root).to_vec();
        while let Some(node) = pending.pop() {
            if !mount.is_live_node(node) || part_boundary(mount, node) {
                continue;
            }
            pending.extend_from_slice(tree.children(node));
            let Some(part) = mount.part(node) else {
                continue;
            };
            if let Some((index, spec)) = Self::SPECS
                .iter()
                .enumerate()
                .find(|(_, spec)| spec.name == part)
            {
                let count = &mut counts[index];
                *count += 1;
                if spec.max_count.is_some_and(|max| *count > max) {
                    return Err(ColorSkinError::DuplicatePart(spec.name));
                }
            }
            if let Some(track) = Track::named(part) {
                tracks.push((track, node));
            }
            if let Some(command) = Command::mode_button(part) {
                mode_buttons.push((command, node));
            }
            if let Some(axis) = PlaneAxis::named(part)
                && plane_axes[axis as usize].replace(node).is_some()
            {
                return Err(ColorSkinError::Attachment);
            }
            if let Some(editor) = TextField::named(part) {
                let write = mount
                    .write_binding(node, "value")
                    .filter(|write| {
                        write.commit == CommitPolicy::Enter
                            && local_source(store, write.path)
                            && store
                                .public_value(write.path)
                                .and_then(UiValue::as_str)
                                .is_some()
                            && view != write.path
                            && swatches != Some(write.path)
                            && editors.iter().all(|port| port.path != write.path)
                            && tree
                                .text_edit(node)
                                .and_then(|edit| edit.config())
                                .is_some()
                    })
                    .ok_or(ColorSkinError::TextPort(editor.part()))?;
                editors.push(TextPort {
                    field: editor,
                    node,
                    path: write.path,
                });
            }
        }
        for (spec, count) in Self::SPECS.iter().zip(counts) {
            if count < spec.min_count {
                return Err(ColorSkinError::MissingPart(spec.name));
            }
        }
        let plane = tracks
            .iter()
            .find_map(|&(track, node)| (track == Track::Plane).then_some(node))
            .ok_or(ColorSkinError::MissingPart(Track::Plane.part()))?;
        if plane_axes.into_iter().flatten().any(|node| {
            !successors(tree.parent(node), |&ancestor| tree.parent(ancestor))
                .any(|ancestor| ancestor == plane)
                || !tree.children(node).is_empty()
        }) {
            return Err(ColorSkinError::Attachment);
        }
        Ok(Self {
            tree: tree.id(),
            store: store.id(),
            root,
            studio: mount.tag(root) == Some(Self::STUDIO_TAG.tag),
            view,
            swatches,
            tracks,
            plane_axes,
            editors,
            read_only: None,
            mode_buttons,
        })
    }

    pub fn root(&self) -> NodeId {
        self.root
    }

    fn axes(&self) -> impl Iterator<Item = (PlaneAxis, NodeId)> + '_ {
        PlaneAxis::ALL
            .into_iter()
            .zip(self.plane_axes)
            .filter_map(|(axis, node)| Some((axis, node?)))
    }

    fn live(&self, tree: &UiTree, store: &DataStore) -> bool {
        self.tree == tree.id()
            && self.store == store.id()
            && tree.kind(self.root).is_some()
            && store.public_value(self.view).is_some()
    }

    fn owns(&self, tree: &UiTree, mount: &MountedBlueprint, source: NodeId) -> bool {
        mount.tree_id() == self.tree
            && mount.is_live_node(source)
            && mount.is_live_node(self.root)
            && picker_tag(mount, self.root)
            && successors(Some(source), |&node| tree.parent(node))
                .take_while(|&node| node == self.root || !part_boundary(mount, node))
                .any(|node| node == self.root)
    }

    fn keys(&self, tree: &mut UiTree, enabled: bool) {
        for &(track, node) in &self.tracks {
            let keys = if enabled {
                let mut keys =
                    ControlKeys::HORIZONTAL | ControlKeys::EDGES | ControlKeys::KEYBOARD_ONLY;
                if track == Track::Plane {
                    keys |= ControlKeys::VERTICAL;
                }
                keys
            } else {
                ControlKeys::empty()
            };
            tree.set_control_keys(node, keys);
            tree.set_control_focus_mode(node, enabled.then_some(FocusMode::All));
        }
    }

    fn sync_read_only(&mut self, tree: &mut UiTree, store: &DataStore, mount: &MountedBlueprint) {
        if mount.tree_id() != self.tree
            || store.id() != self.store
            || !mount.is_live_node(self.root)
        {
            return;
        }
        let read_only = mount
            .active_prop(store, self.root, "readonly")
            .as_ref()
            .and_then(UiValue::as_bool);
        if read_only != self.read_only {
            self.read_only = read_only;
            tree.set_pseudo_state(self.root, PseudoState::READ_ONLY, read_only == Some(true));
        }
    }
}

fn picker_tag(mount: &MountedBlueprint, node: NodeId) -> bool {
    mount.tag(node) == Some("popover")
        || mount.module().custom_tags().iter().any(|spec| {
            mount.tag(node) == Some(spec.tag) && spec.parts() == ColorPickerParts::SPECS
        })
}

fn part_boundary(mount: &MountedBlueprint, node: NodeId) -> bool {
    mount
        .module()
        .custom_tags()
        .iter()
        .any(|spec| mount.tag(node) == Some(spec.tag) && spec.is_part_boundary())
}

fn local_source(store: &DataStore, path: PathId) -> bool {
    store.origin(path) == Some(PathOrigin::Local) && store.public_value(path).is_some()
}

fn local_record(store: &DataStore, path: PathId) -> bool {
    store.origin(path) == Some(PathOrigin::Local)
        && store.writer_authority(path) == WriterAuthority::MountedLocalPath(path)
        && matches!(
            store.public_value(path),
            Some(UiValue::Object(_) | UiValue::List(_))
        )
}

fn picker_port(mount: &MountedBlueprint, root: NodeId, name: &str) -> Option<PathId> {
    mount
        .write_binding(root, name)
        .map(|binding| binding.path)
        .or_else(|| mount.binding_path(root, name))
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ColorSkinError {
    #[error("the color picker requires a live attachment in this tree and store")]
    Attachment,
    #[error("the color picker is missing part `{0}`")]
    MissingPart(&'static str),
    #[error("the color picker has more than one `{0}` part")]
    DuplicatePart(&'static str),
    #[error("the color picker requires a writable mount-local record for `{0}`")]
    Port(&'static str),
    #[error("color picker part `{0}` requires its own mount-local string with `using .enter`")]
    TextPort(&'static str),
    #[error(transparent)]
    Color(#[from] ColorValueError),
}

/// A picker edit the application can preview or route to its document transaction sink.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorEdit {
    pub tx: TransactionId,
    pub phase: EditPhase,
    pub kind: ColorEditKind,
    pub before: Color,
    pub after: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorEditKind {
    Session,
    Eyedropper,
    OneShot,
    /// Sets RGB in a single commit while preserving each target's alpha.
    RgbOnly,
    /// Sets only alpha. `session` is true for a continuous track edit.
    Alpha {
        session: bool,
    },
    /// Adjusts each target by the cumulative number of EV stops from the edit baseline.
    Exposure {
        session: bool,
        stops: f64,
    },
}

/// Return this same request when completing host pixel sampling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct EyedropperRequest {
    /// Identifies this request across sampling and cancellation events.
    pub id: TransactionId,
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum ColorPickerEvent {
    Edit(ColorEdit),
    EyedropperRequested(EyedropperRequest),
    EyedropperCancelled(EyedropperRequest),
    Closed,
}

#[derive(Debug)]
pub struct ColorPickerController {
    parts: ColorPickerParts,
    picker: ColorPicker,
    open: bool,
    action_floor: u64,
    sample: Option<SamplingSession>,
    gesture: Option<Gesture>,
    invalid: Option<TextPort>,
    pending_text_commits: Vec<PendingTextCommit>,
    pending_commit: Option<(TransactionId, OccupantId)>,
    events: Vec<ColorPickerEvent>,
}

#[derive(Debug, Clone, Copy)]
struct SamplingSession {
    request: EyedropperRequest,
    seat: SeatStamp,
    mount: OccupantId,
    picker: OccupantId,
    surface: OccupantId,
    plane: OccupantId,
    opening: Option<(NodeId, u64)>,
}

impl SamplingSession {
    fn eligible(self, tree: &UiTree) -> bool {
        self.mount.is_live_in(tree)
            && self.picker.is_live_in(tree)
            && self.surface.is_live_in(tree)
            && self.plane.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat)
            && self.opening.is_none_or(|(layer, generation)| {
                tree.layer_open_generation(layer) == Some(generation)
            })
            && !tree
                .semantic_flags(self.picker.node)
                .intersects(SemanticsFlags::READ_ONLY | SemanticsFlags::DISABLED)
            && tree.can_interact_for_seat(
                self.surface.node,
                self.seat.seat,
                self.plane.node,
                Interaction::Edit,
            )
    }
}

#[derive(Debug, Clone, Copy)]
struct Gesture {
    device: InputDeviceId,
    seat: fret_core::SeatStamp,
    occupant: OccupantId,
    pointer: PointerId,
    surface: NodeId,
    node: NodeId,
    track: Track,
    tx: TransactionId,
    before: WorkingColor,
}

impl Gesture {
    fn eligible(self, tree: &UiTree, root: NodeId) -> bool {
        self.occupant.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat)
            && !tree
                .semantic_flags(root)
                .intersects(SemanticsFlags::READ_ONLY | SemanticsFlags::DISABLED)
            && tree.can_interact_for_seat(
                self.surface,
                self.seat.seat,
                self.node,
                Interaction::Edit,
            )
    }

    fn edit_kind(self, picker: &ColorPicker) -> ColorEditKind {
        self.track
            .edit_kind(true, picker.exposure().ev() - self.before.exposure.ev())
    }
}

impl ColorPickerController {
    /// Attaches to a compiled skin. Flush the mount after attachment or after routing input.
    pub fn attach(
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
        picker: ColorPicker,
    ) -> Result<Self, ColorSkinError> {
        let mut parts = ColorPickerParts::resolve(tree, store, mount, root)?;
        parts.sync_read_only(tree, store, mount);
        let controller = Self {
            parts,
            picker,
            open: true,
            action_floor: TransactionId::allocate().0,
            sample: None,
            gesture: None,
            invalid: None,
            pending_text_commits: Vec::new(),
            pending_commit: None,
            events: Vec::new(),
        };
        controller.publish(tree, store)?;
        controller.publish_swatches(store)?;
        controller.parts.keys(tree, true);
        Ok(controller)
    }

    pub fn parts(&self) -> &ColorPickerParts {
        &self.parts
    }
    pub fn picker(&self) -> &ColorPicker {
        &self.picker
    }

    /// Keeps the palette and readout preferences when the host retires an attachment.
    pub fn into_picker(self) -> ColorPicker {
        self.picker
    }

    /// Retires captured input even when the authored picker has already unmounted.
    pub fn detach(mut self, tree: &mut UiTree) -> ColorPicker {
        self.retire_input(tree);
        self.parts.keys(tree, false);
        self.clear_semantics(tree, true);
        self.picker
    }

    pub fn drain_events(&mut self) -> impl Iterator<Item = ColorPickerEvent> + '_ {
        self.events.drain(..)
    }

    /// Publishes a controller edit through Studio's authored `preview`, `commit` and `cancel`
    /// handlers. Call before frame publication when forwarding a drained Studio picker edit.
    pub fn dispatch_authored_edit(
        &self,
        tree: &mut UiTree,
        mount: &MountedBlueprint,
        edit: ColorEdit,
        source_kind: ChangeSource,
        seat: SeatId,
    ) -> bool {
        let root = self.parts.root;
        if mount.tag(root) != Some(ColorPickerParts::STUDIO_TAG.tag)
            || !self.parts.owns(tree, mount, root)
        {
            return false;
        }
        let surface = tree.surface_origin(tree.interaction_root(root));
        let kind = EventKind::named(if edit.phase == EditPhase::Commit {
            "commit"
        } else {
            "preview"
        });
        let Some(route) = mount.event_route(tree, root, &kind) else {
            return false;
        };
        let session = match edit.kind {
            ColorEditKind::Session | ColorEditKind::Eyedropper => true,
            ColorEditKind::Alpha { session } | ColorEditKind::Exposure { session, .. } => session,
            _ => false,
        };
        let mode = match edit.kind {
            ColorEditKind::Alpha { .. } => EditMode::Absolute(UiValue::F64(edit.after.a.into())),
            ColorEditKind::Exposure { stops, .. } => EditMode::RelativeDelta(stops),
            ColorEditKind::RgbOnly | ColorEditKind::Eyedropper => {
                EditMode::Absolute(UiValue::Vec3([edit.after.r, edit.after.g, edit.after.b]))
            }
            _ => EditMode::Absolute(edit.after.into()),
        };
        let input = AuthoredEventInput {
            source_kind,
            seat,
            surface,
            tx: edit.tx,
            point: None,
            command_context: None,
            payload: Some(edit.after.into()),
        };
        let delivered = route.dispatch_edit(
            tree,
            root,
            root,
            &kind,
            input,
            AuthoredEdit {
                tx: edit.tx,
                phase: edit.phase,
                mode,
                reason: if session {
                    ChangeReason::Drag
                } else {
                    ChangeReason::Programmatic
                },
            },
        );
        if edit.phase == EditPhase::Cancel {
            let cancel = EventKind::named("cancel");
            if let Some(route) = mount.event_route(tree, root, &cancel) {
                route.dispatch(
                    tree,
                    root,
                    root,
                    &cancel,
                    AuthoredEventInput {
                        source_kind,
                        seat,
                        surface,
                        tx: edit.tx,
                        point: None,
                        command_context: None,
                        payload: None,
                    },
                );
            }
        }
        delivered
    }

    /// Call on the current mount's delta after a patch or structural changes. Reused parts whose
    /// sessions were reset are retired before accepting their new actions.
    pub fn reconcile(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        delta: &MountDelta,
    ) -> Result<(), ColorSkinError> {
        self.parts.sync_read_only(tree, store, mount);
        self.cancel_ineligible_sample(tree, store)?;
        let relevant = |node| {
            node == self.parts.root()
                || self.parts.tracks.iter().any(|&(_, part)| part == node)
                || self.parts.plane_axes.contains(&Some(node))
                || self.parts.editors.iter().any(|part| part.node == node)
                || self
                    .parts
                    .mode_buttons
                    .iter()
                    .any(|&(_, part)| part == node)
        };
        let changed = delta
            .sessions_reset
            .iter()
            .chain(&delta.removed)
            .chain(&delta.parts_changed)
            .copied()
            .any(relevant)
            || delta.props_changed.contains(&self.parts.root())
                && mount.tag(self.parts.root()) != Some("popover")
                && picker_port(mount, self.parts.root(), VIEW) != Some(self.parts.view)
            || delta
                .spawned
                .iter()
                .chain(&delta.parts_changed)
                .copied()
                .any(|node| {
                    mount.part(node).is_some_and(|part| {
                        Track::named(part).is_some()
                            || PlaneAxis::named(part).is_some()
                            || TextField::named(part).is_some()
                            || Command::mode_button(part).is_some()
                    }) && self.parts.owns(tree, mount, node)
                });
        if changed {
            self.rebind(tree, store, mount, self.parts.root())?;
        } else if self
            .gesture
            .is_some_and(|gesture| !gesture.eligible(tree, self.parts.root))
        {
            self.cancel_gesture(tree);
            self.publish(tree, store)?;
        } else {
            self.sync_semantics(tree);
        }
        Ok(())
    }

    /// Keeps the color and UI preferences while adopting a replacement authored root.
    pub fn rebind(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
    ) -> Result<(), ColorSkinError> {
        if self.parts.tree != tree.id() || self.parts.store != store.id() {
            return Err(ColorSkinError::Attachment);
        }
        let mut parts = ColorPickerParts::resolve(tree, store, mount, root)?;
        if root == self.parts.root {
            parts.read_only = self.parts.read_only;
        }
        parts.sync_read_only(tree, store, mount);
        self.retire_input(tree);
        self.parts.keys(tree, false);
        self.clear_semantics(tree, true);
        self.parts = parts;
        self.publish(tree, store)?;
        self.publish_swatches(store)?;
        self.parts.keys(tree, self.open);
        Ok(())
    }

    /// Imports an authoritative color after a rejection, reselection, or external Undo.
    /// Retires any pending color commit.
    pub fn replace_color(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        color: Color,
    ) -> Result<(), ColorSkinError> {
        self.require_live(tree, store)?;
        validate_color(color)?;
        self.retire_input(tree);
        self.picker.replace_color(color)?;
        self.publish(tree, store)
    }

    /// Finalizes the latest pending Commit with the color accepted by the document sink.
    /// Pass the authoritative readback for a no-op or a sink that canonicalizes its output.
    /// Duplicate, superseded, and retired transactions return `false`.
    pub fn accept_edit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        tx: TransactionId,
        canonical: Color,
    ) -> Result<bool, ColorSkinError> {
        if !self.parts.live(tree, store)
            || !self
                .pending_commit
                .is_some_and(|(pending, occupant)| tx == pending && occupant.is_live_in(tree))
        {
            return Ok(false);
        }
        validate_color(canonical)?;
        if self.gesture.is_none() && self.picker.linear() != canonical {
            self.picker.replace_color(canonical)?;
            self.publish(tree, store)?;
        }
        self.picker.remember(canonical);
        self.publish_swatches(store)?;
        self.pending_commit = None;
        Ok(true)
    }

    /// Replaces the caller's palette while the skin is mounted.
    pub fn set_saved_swatches(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        colors: impl IntoIterator<Item = Color>,
    ) -> Result<(), ColorSkinError> {
        self.require_live(tree, store)?;
        self.picker.set_saved_swatches(colors)?;
        self.publish_swatches(store)
    }

    pub fn open(&mut self, tree: &mut UiTree, store: &mut DataStore) -> Result<(), ColorSkinError> {
        self.require_live(tree, store)?;
        if !self.open {
            self.action_floor = TransactionId::allocate().0;
            self.open = true;
            self.parts.keys(tree, true);
            self.publish(tree, store)?;
        }
        Ok(())
    }

    /// Call before hiding or unmounting the picker. Pending pixel sampling is canceled.
    pub fn close(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), ColorSkinError> {
        self.require_live(tree, store)?;
        if self.open {
            self.retire_input(tree);
            self.open = false;
            self.parts.keys(tree, false);
            self.clear_semantics(tree, true);
            self.events.push(ColorPickerEvent::Closed);
            self.publish(tree, store)?;
        }
        Ok(())
    }

    /// Consumes a pending host reply once. A successful sample replaces RGB and keeps opacity.
    /// A `None` sample reports cancellation. Stale replies leave the current request intact.
    /// Sync the track semantics with [`Self::sync_semantics`] before publishing accessibility
    /// if the host does not run [`Self::reconcile`] after flushing the mount.
    pub fn resolve_eyedropper(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        request: EyedropperRequest,
        color: Option<Color>,
    ) -> Result<bool, ColorSkinError> {
        if !self.sample.is_some_and(|sample| sample.request == request)
            || tree.id() != self.parts.tree
            || store.id() != self.parts.store
            || self.cancel_ineligible_sample(tree, store)?
        {
            return Ok(false);
        }
        if let Some(color) = color {
            let before = self.picker.linear();
            self.picker.replace_color(Color {
                a: before.a,
                ..color
            })?;
            self.sample = None;
            self.commit(tree, ColorEditKind::Eyedropper, request.id, before);
        } else {
            self.cancel_sample();
        }
        self.publish_view(store)?;
        Ok(true)
    }

    /// Routes a numeric accessibility request to a slider track or one axis of the plane.
    pub fn dispatch_semantic(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        request: SemanticActionRequest,
    ) -> Result<bool, ColorSkinError> {
        if !self.open
            || !self.parts.live(tree, store)
            || self.gesture.is_some()
            || surface != tree.interaction_root(self.parts.root)
            || request.semantics_id != tree.semantics_id(request.target)
            || !matches!(request.action, A::INCREMENT | A::DECREMENT | A::SET_VALUE)
        {
            return Ok(false);
        }
        let target = request.target;
        let track = self
            .parts
            .tracks
            .iter()
            .find(|&&(_, node)| node == target)
            .and_then(|&(track, _)| track.slider_numeric(&self.picker));
        let Some((field, numeric)) = track.or_else(|| {
            let (axis, _) = self.parts.axes().find(|&(_, node)| node == target)?;
            Some((axis.field(), axis.numeric(&self.picker)))
        }) else {
            return Ok(false);
        };
        if !tree.semantic_action_allowed(surface, request.target, request.action) {
            return Ok(false);
        }
        let action = if request.numeric.is_some() {
            A::SET_VALUE
        } else {
            request.action
        };
        let Some(value) = numeric.action_value(action, request.numeric) else {
            return Ok(false);
        };
        let before = self.picker.working;
        self.picker.set_number(field, value)?;
        self.finish_track_edit(tree, store, before, Track::for_number(field))?;
        Ok(true)
    }

    /// Refreshes numeric axes and mode button states from the current picker.
    pub fn sync_semantics(&self, tree: &mut UiTree) {
        if self.parts.tree != tree.id() {
            return;
        }
        if !self.open {
            self.clear_semantics(tree, false);
            return;
        }
        for &(track, node) in &self.parts.tracks {
            if let Some((_, numeric)) = track.slider_numeric(&self.picker) {
                tree.set_control_semantics(
                    node,
                    Some(ControlSemantics {
                        role: SemanticsRole::Slider,
                        actions: A::INCREMENT | A::DECREMENT | A::SET_VALUE,
                        orientation: Some(Orientation::Horizontal),
                        numeric: Some(numeric),
                        ..Default::default()
                    }),
                );
            }
        }
        for (axis, node) in self.parts.axes() {
            tree.set_control_focus_mode(node, Some(FocusMode::Accessibility));
            tree.set_control_semantics(
                node,
                Some(ControlSemantics {
                    role: SemanticsRole::SpinButton,
                    actions: A::INCREMENT | A::DECREMENT | A::SET_VALUE,
                    numeric: Some(axis.numeric(&self.picker)),
                    label: Some(axis.label(self.picker.plane()).into()),
                    ..Default::default()
                }),
            );
        }
        for &(command, node) in &self.parts.mode_buttons {
            let pressed = match command {
                Command::Plane(plane) => plane == self.picker.plane(),
                Command::Readout(readout) => readout == self.picker.readout(),
                _ => continue,
            };
            tree.set_control_semantics(
                node,
                Some(ControlSemantics {
                    role: SemanticsRole::Button,
                    pressed: Some(pressed),
                    ..Default::default()
                }),
            );
        }
    }

    fn clear_semantics(&self, tree: &mut UiTree, retire_axes: bool) {
        if self.parts.tree != tree.id() {
            return;
        }
        for &(track, node) in &self.parts.tracks {
            if track != Track::Plane {
                tree.set_control_semantics(node, None);
            }
        }
        for (_, node) in self.parts.axes() {
            tree.set_control_semantics(node, None);
            tree.set_control_focus_mode(node, None);
            if retire_axes {
                let _ = tree.retire_occupant(node);
            }
        }
        for &(_, node) in &self.parts.mode_buttons {
            tree.set_control_semantics(node, None);
        }
    }

    /// Captures the editor, binding, and input origin before frame publication consumes the write.
    pub fn capture_text_commits(&mut self, tree: &UiTree, store: &DataStore) {
        if !self.open || !self.parts.live(tree, store) {
            return;
        }
        let mut stamps = tree.queued_authored_input().1.iter().peekable();
        for (offset, action) in tree.pending_actions().iter().enumerate() {
            let stamp = stamps.next_if(|stamp| stamp.offset == offset);
            let UiAction::SetPath {
                source,
                path,
                mode: EditMode::Absolute(UiValue::Str(_)),
                phase: EditPhase::Commit,
                channel: None,
                seat,
                surface,
                tx,
                ..
            } = *action
            else {
                continue;
            };
            if tx.0 <= self.action_floor
                || surface.tree != tree.id()
                || self
                    .pending_text_commits
                    .iter()
                    .any(|pending| pending.port.node == source && pending.tx == tx)
            {
                continue;
            }
            let (editor, surface_occupant) = if let Some(stamp) = stamp {
                if stamp.node != source || stamp.tx != Some(tx) {
                    continue;
                }
                (stamp.occupant, stamp.surface_occupant)
            } else {
                (tree.occupant_id(source), tree.occupant_id(surface.root))
            };
            let (Some(port), Some(editor), Some(surface_occupant)) =
                (self.text_port(source, path), editor, surface_occupant)
            else {
                continue;
            };
            let writer = stamp
                .and_then(|stamp| stamp.edit.as_ref())
                .and_then(|proposal| proposal.writer)
                .unwrap_or_else(|| store.writer_authority(path));
            if editor.node != source
                || surface_occupant.node != surface.root
                || writer != WriterAuthority::MountedLocalPath(path)
            {
                continue;
            }
            self.pending_text_commits.push(PendingTextCommit {
                port,
                editor,
                surface: surface_occupant,
                seat,
                seat_generation: tree.input_seat_generation(seat),
                tx,
                writer,
                stamp: stamp.cloned(),
            });
        }
    }

    /// Applies the canonical values of captured text commits after atomic publication.
    /// Returns whether the picker projected any of those values.
    pub fn settle_text_commits(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
    ) -> Result<bool, ColorSkinError> {
        let pending = std::mem::take(&mut self.pending_text_commits);
        if pending.is_empty() || !self.open || !self.parts.live(tree, store) {
            return Ok(false);
        }
        let mut handled = false;
        for commit in pending {
            let port = commit.port;
            let Some(receipt) = store.take_edit_settlement_for(commit.editor, commit.tx) else {
                // A rejected Phase A leaves the original write queued for retry.
                if commit.is_queued(tree) {
                    self.pending_text_commits.push(commit);
                }
                continue;
            };
            let SettlementOutcome::Applied { revision } = receipt.outcome else {
                continue;
            };
            if self.gesture.is_some()
                || !commit.editor.is_live_in(tree)
                || !commit.surface.is_live_in(tree)
                || commit
                    .stamp
                    .as_ref()
                    .is_some_and(|stamp| !stamp.occupants_are_current(tree))
                || tree.input_seat_generation(commit.seat) != commit.seat_generation
                || !self.parts.owns(tree, mount, port.node)
                || mount.part(port.node) != Some(port.field.part())
                || !port.matches_binding(mount)
                || store.writer_authority(port.path) != commit.writer
                || store.revision(port.path) != Some(revision)
                || !tree.can_interact_for_seat(
                    commit.surface.node,
                    commit.seat,
                    port.node,
                    Interaction::Edit,
                )
            {
                continue;
            }
            let Some(text) = store.public_value(port.path).and_then(UiValue::as_str) else {
                continue;
            };
            self.commit_text_value(tree, port, commit.seat, text, commit.tx);
            handled = true;
        }
        if handled {
            self.publish(tree, store)?;
        }
        Ok(handled)
    }

    fn text_port(&self, source: NodeId, path: PathId) -> Option<TextPort> {
        self.parts
            .editors
            .iter()
            .find(|port| port.node == source && port.path == path)
            .copied()
    }

    fn commit_text_value(
        &mut self,
        tree: &mut UiTree,
        port: TextPort,
        seat: SeatId,
        text: &str,
        tx: TransactionId,
    ) {
        let before = self.picker.working;
        let Ok(kind) = port.field.apply(&mut self.picker, text) else {
            self.invalid = Some(port);
            if tree.focused_for_seat(seat) == Some(port.node) {
                tree.set_text_editing(port.node, true);
            }
            return;
        };
        self.invalid = None;
        self.cancel_sample();
        // An explicit channel edit may change other selected targets even when the
        // representative color already has the requested value.
        if matches!(
            kind,
            ColorEditKind::RgbOnly | ColorEditKind::Alpha { session: false }
        ) || self.color_changed(before, kind)
        {
            self.commit(tree, kind, tx, before.linear);
        }
    }

    /// Routes part actions delivered by [`DataStore::publish_frame`]. Returns whether this
    /// picker owns the action. Call [`Self::capture_text_commits`] before publication and
    /// [`Self::settle_text_commits`] afterwards for native text commits.
    pub fn handle_action(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        action: &UiAction,
    ) -> Result<bool, ColorSkinError> {
        let surface = action.surface();
        if surface.tree != self.parts.tree || !self.parts.live(tree, store) {
            return Ok(false);
        }
        match action {
            UiAction::SetPath {
                source,
                path,
                mode,
                phase,
                channel: None,
                tx,
                seat,
                ..
            } => {
                let Some(port) = self.text_port(*source, *path) else {
                    return Ok(false);
                };
                if self.open && tx.0 > self.action_floor && self.parts.owns(tree, mount, *source) {
                    if *phase == EditPhase::Cancel {
                        if self.invalid == Some(port) {
                            self.invalid = None;
                            self.publish(tree, store)?;
                        }
                    } else if *phase == EditPhase::Commit
                        && self.gesture.is_none()
                        && port.matches_binding(mount)
                        && tree.can_interact_for_seat(
                            surface.root,
                            *seat,
                            *source,
                            Interaction::Edit,
                        )
                        && let EditMode::Absolute(value) = mode
                        && let Some(text) = value.as_str()
                    {
                        self.commit_text_value(tree, port, *seat, text, *tx);
                        self.publish(tree, store)?;
                    }
                }
            }
            UiAction::Trigger {
                source,
                payload,
                tx,
                seat,
                ..
            } => {
                let Some(command) = mount.part(*source).and_then(Command::named) else {
                    return Ok(false);
                };
                let click = match mount.event_route(tree, *source, &EventKind::Click) {
                    Some(EventRoute::Authored(_)) => true,
                    None => false,
                };
                if !click || !self.parts.owns(tree, mount, *source) {
                    return Ok(false);
                }
                if self.open
                    && tx.0 > self.action_floor
                    && tree.can_interact_for_seat(
                        surface.root,
                        *seat,
                        *source,
                        Interaction::Activate,
                    )
                {
                    if matches!(command, Command::Sample) {
                        self.start_sample(tree, store, mount, surface, *seat)?;
                    } else {
                        self.command(tree, store, command, payload.as_ref(), *tx)?;
                    }
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Routes an input event after `UiTree::dispatch` (or a controller runtime's dispatch).
    /// Marks captured pointer input as consumed and publishes the new view before the next flush.
    pub fn handle_input(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Result<(), ColorSkinError> {
        if !self.open || !self.parts.live(tree, store) {
            return Ok(());
        }
        let cancel_seat = match event {
            InputEvent::KeyDown { stroke, .. }
                if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut() =>
            {
                Some(response.seat)
            }
            InputEvent::Cancel { seat, .. } => Some(*seat),
            _ => None,
        };
        if let Some(gesture) = self.gesture.filter(|gesture| gesture.surface == surface) {
            let escape = cancel_seat == Some(gesture.seat.seat);
            if !gesture.eligible(tree, self.parts.root) {
                self.cancel_gesture(tree);
                return self.publish(tree, store);
            }
            let same_device = response.pointer_device == gesture.device;
            let captured = tree
                .pointer_capture_for_device(gesture.device, gesture.pointer)
                .is_some_and(|capture| capture.target == gesture.node);
            if let InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                point,
            } = *event
                && same_device
                && id == gesture.pointer
                && response.target == Some(gesture.node)
            {
                if let Some([x, y]) = track_position(tree, gesture.node, point) {
                    let _ = gesture.track.apply_point(&mut self.picker, x, y);
                }
                self.gesture = None;
                let kind = gesture.edit_kind(&self.picker);
                if !self.color_changed(gesture.before, kind) {
                    self.edit(kind, EditPhase::Cancel, gesture.tx, gesture.before.linear);
                } else {
                    self.commit(tree, kind, gesture.tx, gesture.before.linear);
                }
                response.consumed = true;
                return self.publish(tree, store);
            }
            if !captured || escape || matches!(event, InputEvent::WindowFocus(false)) {
                self.cancel_gesture(tree);
                response.consumed |= escape
                    || same_device
                        && matches!(event, InputEvent::PointerCancel { id } if *id == gesture.pointer);
                return self.publish(tree, store);
            }
            if let InputEvent::PointerMove { id, point, .. } = *event
                && same_device
                && id == gesture.pointer
            {
                self.preview(tree, store, gesture, point)?;
                response.consumed = true;
            }
            return Ok(());
        }
        if surface != tree.interaction_root(self.parts.root) {
            return Ok(());
        }
        self.queue_unchanged_alpha_commit(tree, store, surface, event, response);
        let was_sampling = self.sample.is_some();
        let escape = cancel_seat == Some(SeatId::PRIMARY);
        if escape || matches!(event, InputEvent::WindowFocus(false)) {
            self.cancel_sample();
            response.consumed |= escape && was_sampling;
        }
        if let Some(invalid) = self.invalid
            && !tree.is_text_editing(invalid.node)
        {
            self.invalid = None;
            self.publish(tree, store)?;
        } else if was_sampling != self.sample.is_some() {
            self.publish(tree, store)?;
        }
        if let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            point,
        } = *event
            && let Some((track, node)) = self
                .parts
                .tracks
                .iter()
                .copied()
                .find(|&(_, node)| response.target == Some(node))
            && track_position(tree, node, point).is_some()
            && !tree
                .semantic_flags(self.parts.root)
                .intersects(SemanticsFlags::READ_ONLY | SemanticsFlags::DISABLED)
            && tree.can_interact_for_seat(surface, response.seat, node, Interaction::Edit)
            && let Some(occupant) = tree.occupant_id(node)
            && tree.capture_controller_edit_pointer_for_device(
                response.pointer_device,
                PointerCapture {
                    id,
                    button: PointerButton::Primary,
                    target: node,
                    pointer_lock: false,
                    cancel_on_escape: true,
                },
                Default::default(),
            )
        {
            self.cancel_sample();
            let gesture = Gesture {
                device: response.pointer_device,
                seat: tree.seat_stamp(response.seat),
                occupant,
                pointer: id,
                surface,
                node,
                track,
                tx: TransactionId::allocate(),
                before: self.picker.working,
            };
            self.gesture = Some(gesture);
            self.edit(
                gesture.edit_kind(&self.picker),
                EditPhase::Begin,
                gesture.tx,
                gesture.before.linear,
            );
            self.preview(tree, store, gesture, point)?;
            response.consumed = true;
        } else if let InputEvent::KeyDown { stroke, .. } = event
            && let Some((track, node)) = self
                .parts
                .tracks
                .iter()
                .copied()
                .find(|&(_, node)| tree.input_control_key() == Some(node))
            && tree.can_interact_in(surface, node, Interaction::Edit)
        {
            let before = self.picker.working;
            if track
                .apply_key(&mut self.picker, &stroke.key, stroke.modifiers.shift)
                .is_ok()
            {
                self.finish_track_edit(tree, store, before, track)?;
            }
        }
        Ok(())
    }

    fn finish_track_edit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        before: WorkingColor,
        track: Track,
    ) -> Result<(), ColorSkinError> {
        self.cancel_sample();
        let kind = track.edit_kind(false, self.picker.exposure().ev() - before.exposure.ev());
        if self.color_changed(before, kind) {
            self.commit(tree, kind, TransactionId::allocate(), before.linear);
        }
        self.publish(tree, store)
    }

    fn queue_unchanged_alpha_commit(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
        surface: NodeId,
        event: &InputEvent,
        response: &InputResponse,
    ) {
        let InputEvent::KeyDown {
            stroke,
            repeat: false,
        } = event
        else {
            return;
        };
        if !matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter)
            || stroke.modifiers.shortcut() && !tree.shortcut_platform().is_primary(stroke.modifiers)
            || response.seat != SeatId::PRIMARY
            || response.verdict != InputRoutingVerdict::ControlDefault
            || !response.consumed
            || response.ime_owned
            || tree.input_keymap_claimed()
        {
            return;
        }
        let Some(port) = self.parts.editors.iter().find(|port| {
            port.field == TextField::Number(ColorNumber::Alpha)
                && Some(port.node) == response.target
        }) else {
            return;
        };
        if tree.focused_for_seat(response.seat) != Some(port.node)
            || tree.is_text_editing(port.node)
            || !tree.can_interact_for_seat(surface, response.seat, port.node, Interaction::Edit)
            || tree.pending_actions().iter().any(|action| {
                matches!(action, UiAction::SetPath { source, path, phase: EditPhase::Commit, .. }
                    if *source == port.node && *path == port.path)
            })
        {
            return;
        }
        let Some(value) = store.public_value(port.path).filter(|value| {
            value.as_str().is_some_and(|text| {
                tree.text_edit(port.node)
                    .is_some_and(|edit| edit.draft() == text)
            })
        }) else {
            return;
        };
        let _ = tree.with_input_origin(surface, response.seat, |tree| {
            tree.edit_bound_value(
                port.node,
                "value",
                ValueEdit {
                    mode: EditMode::Absolute(value.clone()),
                    phase: EditPhase::Commit,
                    trigger: CommitPolicy::Enter,
                    source_kind: ChangeSource::Keyboard,
                },
            )
        });
    }

    fn color_changed(&self, before: WorkingColor, kind: ColorEditKind) -> bool {
        match kind {
            ColorEditKind::Exposure { stops, .. } => stops != 0.0,
            _ => self.picker.linear() != before.linear,
        }
    }

    fn command(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        command: Command,
        arg: Option<&UiValue>,
        tx: TransactionId,
    ) -> Result<(), ColorSkinError> {
        match command {
            Command::Close => return self.close(tree, store),
            Command::CancelSample => self.cancel_sample(),
            _ if self.gesture.is_some() => return Ok(()),
            Command::Plane(plane) => {
                self.cancel_text(tree);
                self.picker.set_plane(plane);
            }
            Command::Readout(readout) => {
                self.cancel_text(tree);
                self.picker.set_readout(readout);
            }
            Command::Save => {
                self.picker.save_current();
                self.publish_swatches(store)?;
            }
            Command::Swatch(saved) => {
                let palette = if saved {
                    self.picker.saved_swatches()
                } else {
                    self.picker.recent_swatches()
                };
                if let Some(color) = arg
                    .and_then(UiValue::as_color)
                    .filter(|color| palette.contains(color))
                {
                    self.cancel_text(tree);
                    self.cancel_sample();
                    let before = self.picker.linear();
                    self.picker.replace_color(color)?;
                    self.commit(tree, ColorEditKind::OneShot, tx, before);
                }
            }
            Command::Sample => return Ok(()),
        }
        self.publish(tree, store)
    }

    fn start_sample(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        surface: SurfaceOrigin,
        seat: SeatId,
    ) -> Result<(), ColorSkinError> {
        if self.sample.is_some() || self.gesture.is_some() {
            return Ok(());
        }
        let Some(plane) = self
            .parts
            .tracks
            .iter()
            .find_map(|&(track, node)| (track == Track::Plane).then_some(node))
        else {
            return Ok(());
        };
        let opening = successors(Some(plane), |&node| tree.parent(node)).find_map(|node| {
            tree.layer_open_generation(node)
                .map(|generation| (node, generation))
        });
        let (Some(mount), Some(picker), Some(surface), Some(plane)) = (
            tree.occupant_id(mount.root()),
            tree.occupant_id(self.parts.root),
            tree.occupant_id(surface.root),
            tree.occupant_id(plane),
        ) else {
            return Ok(());
        };
        let request = EyedropperRequest {
            id: TransactionId::allocate(),
        };
        let sample = SamplingSession {
            request,
            seat: tree.seat_stamp(seat),
            mount,
            picker,
            surface,
            plane,
            opening,
        };
        if sample.eligible(tree) {
            self.sample = Some(sample);
            self.publish_sampling(store)?;
            self.events
                .push(ColorPickerEvent::EyedropperRequested(request));
        }
        Ok(())
    }

    fn require_live(&self, tree: &UiTree, store: &DataStore) -> Result<(), ColorSkinError> {
        self.parts
            .live(tree, store)
            .then_some(())
            .ok_or(ColorSkinError::Attachment)
    }

    fn preview(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        gesture: Gesture,
        point: [f32; 2],
    ) -> Result<(), ColorSkinError> {
        let before = self.picker.working;
        if let Some([x, y]) = track_position(tree, gesture.node, point)
            && gesture.track.apply_point(&mut self.picker, x, y).is_ok()
            && self.color_changed(
                before,
                gesture
                    .track
                    .edit_kind(true, self.picker.exposure().ev() - before.exposure.ev()),
            )
        {
            self.edit(
                gesture.edit_kind(&self.picker),
                EditPhase::Live,
                gesture.tx,
                gesture.before.linear,
            );
        }
        self.publish(tree, store)
    }

    fn edit(&mut self, kind: ColorEditKind, phase: EditPhase, tx: TransactionId, before: Color) {
        self.events.push(ColorPickerEvent::Edit(ColorEdit {
            tx,
            phase,
            kind,
            before,
            after: self.picker.linear(),
        }));
    }

    fn commit(&mut self, tree: &UiTree, kind: ColorEditKind, tx: TransactionId, before: Color) {
        self.pending_commit = tree
            .occupant_id(self.parts.root)
            .map(|occupant| (tx, occupant));
        self.edit(kind, EditPhase::Commit, tx, before);
    }

    fn cancel_gesture(&mut self, tree: &mut UiTree) {
        if let Some(gesture) = self.gesture.take() {
            let _ = tree.release_pointer_capture_for_device(
                gesture.device,
                gesture.pointer,
                gesture.node,
            );
            self.picker.working = gesture.before;
            self.edit(
                gesture.edit_kind(&self.picker),
                EditPhase::Cancel,
                gesture.tx,
                gesture.before.linear,
            );
        }
    }

    fn cancel_sample(&mut self) {
        if let Some(sample) = self.sample.take() {
            self.events
                .push(ColorPickerEvent::EyedropperCancelled(sample.request));
        }
    }

    fn cancel_ineligible_sample(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
    ) -> Result<bool, ColorSkinError> {
        if tree.id() != self.parts.tree
            || store.id() != self.parts.store
            || !self.sample.is_some_and(|sample| {
                !self.open || !self.parts.live(tree, store) || !sample.eligible(tree)
            })
        {
            return Ok(false);
        }
        self.cancel_sample();
        self.publish_sampling(store)?;
        Ok(true)
    }

    fn publish_sampling(&self, store: &mut DataStore) -> Result<(), ColorSkinError> {
        if let Some(UiValue::Object(mut view)) = store.public_value(self.parts.view).cloned() {
            std::sync::Arc::make_mut(&mut view)
                .insert("sampling".into(), self.sample.is_some().into());
            store
                .commit_local_value(self.parts.view, UiValue::Object(view))
                .ok_or(ColorSkinError::Port(VIEW))?;
        }
        Ok(())
    }

    fn cancel_text(&mut self, tree: &mut UiTree) {
        for port in &self.parts.editors {
            let _ = tree.cancel_text_editing(port.node);
        }
        self.invalid = None;
    }

    fn retire_input(&mut self, tree: &mut UiTree) {
        self.cancel_gesture(tree);
        self.cancel_sample();
        self.cancel_text(tree);
        self.pending_text_commits.clear();
        self.pending_commit = None;
        self.action_floor = TransactionId::allocate().0;
    }

    fn publish(&self, tree: &mut UiTree, store: &mut DataStore) -> Result<(), ColorSkinError> {
        self.publish_view(store)?;
        self.sync_semantics(tree);
        Ok(())
    }

    fn publish_view(&self, store: &mut DataStore) -> Result<(), ColorSkinError> {
        let picker = &self.picker;
        let [hue, saturation, tone] = picker.coordinates();
        let [r, g, b] = picker.exposure().base_rgb().map(|channel| channel as f32);
        let color = picker.linear();
        let ev = picker.exposure().ev();
        let [ev_min, ev_max] = EV_SOFT_RANGE;
        let percent = |axis: f64| Length::Percent((100.0 * axis.clamp(0.0, 1.0)) as f32).into();
        let readout = match picker.readout() {
            ColorReadout::Linear => "linear",
            ColorReadout::Srgb => "srgb",
            ColorReadout::Hex => "hex",
        };
        let hex = picker.hex_preview();
        let mut view = [
            ("open", self.open.into()),
            ("linear", color.into()),
            (
                "base_rgba",
                UiValue::List([r.into(), g.into(), b.into(), color.a.into()].into()),
            ),
            ("hue", hue.into()),
            ("saturation", saturation.into()),
            ("tone", tone.into()),
            ("alpha", color.a.into()),
            ("ev", ev.into()),
            ("ev_min", ev_min.into()),
            ("ev_max", ev_max.into()),
            ("ev_step", EV_STEP.into()),
            ("plane_x", percent(saturation)),
            ("plane_y", percent(1.0 - tone)),
            ("hue_x", percent(hue / 360.0)),
            ("alpha_x", percent(color.a.into())),
            ("ev_x", percent((ev - ev_min) / (ev_max - ev_min))),
            (
                "plane_mode",
                f64::from(u8::from(picker.plane() == ColorPlane::Okhsl)).into(),
            ),
            ("readout", readout.into()),
            ("hex", hex.as_str().into()),
            ("hex_sdr_preview", picker.hex_is_sdr_preview().into()),
            (
                "invalid_part",
                self.invalid.map_or("", |port| port.field.part()).into(),
            ),
            ("sampling", self.sample.is_some().into()),
        ]
        .into_iter()
        .map(|(name, value)| (name.into(), value))
        .collect::<BTreeMap<_, _>>();
        let rgb = picker.rgb_readout();
        if self.parts.studio {
            view.remove("base_rgba");
            let [red, green, blue] =
                super::space::from_hsv([hue, 1.0, 1.0]).map(|value| value as f32);
            view.insert(
                "plane_color".into(),
                Color::from_linear(red, green, blue, 1.0).into(),
            );
            view.extend(
                ["red", "green", "blue"]
                    .into_iter()
                    .zip(rgb)
                    .map(|(name, value)| (name.into(), value.into())),
            );
        }
        store
            .commit_local_value(self.parts.view, view.into())
            .ok_or(ColorSkinError::Port(VIEW))?;
        for port in &self.parts.editors {
            let value = match port.field {
                TextField::Hex => hex.as_str().into(),
                TextField::Number(field) => {
                    let value = match field {
                        ColorNumber::Hue => hue,
                        ColorNumber::Saturation => saturation,
                        ColorNumber::Tone => tone,
                        ColorNumber::Red => rgb[0],
                        ColorNumber::Green => rgb[1],
                        ColorNumber::Blue => rgb[2],
                        ColorNumber::Alpha => color.a.into(),
                        ColorNumber::Exposure => ev,
                    };
                    value.to_string().into()
                }
            };
            store
                .commit_local_value(port.path, value)
                .ok_or(ColorSkinError::TextPort(port.field.part()))?;
        }
        Ok(())
    }

    fn publish_swatches(&self, store: &mut DataStore) -> Result<(), ColorSkinError> {
        if let Some(path) = self.parts.swatches {
            let to_rows = |colors: &[Color]| {
                UiValue::from(
                    colors
                        .iter()
                        .map(|&color| {
                            let [r, g, b, a] = color
                                .to_array()
                                .map(|channel| if channel == 0.0 { 0 } else { channel.to_bits() });
                            let id = if self.parts.studio {
                                let mut hash = DefaultHasher::new();
                                [r, g, b, a].hash(&mut hash);
                                hash.finish().into()
                            } else {
                                format!("{r:08x}{g:08x}{b:08x}{a:08x}").into()
                            };
                            object([
                                ("id", id),
                                ("color", color.into()),
                                (
                                    "display",
                                    Color::from_linear(
                                        color.r.min(1.0),
                                        color.g.min(1.0),
                                        color.b.min(1.0),
                                        color.a,
                                    )
                                    .into(),
                                ),
                                (
                                    "label",
                                    format!(
                                        "Linear RGBA {:.3}, {:.3}, {:.3}, {:.3}",
                                        color.r, color.g, color.b, color.a
                                    )
                                    .into(),
                                ),
                            ])
                        })
                        .collect::<Vec<_>>(),
                )
            };
            let value = object([
                ("saved", to_rows(self.picker.saved_swatches())),
                ("recent", to_rows(self.picker.recent_swatches())),
            ]);
            store
                .commit_local_value(path, value)
                .ok_or(ColorSkinError::Port(SWATCHES))?;
        }
        Ok(())
    }
}

fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::from(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn track_position(tree: &UiTree, node: NodeId, point: [f32; 2]) -> Option<[f64; 2]> {
    let bounds = tree.bounds(node)?;
    let [x, y] = tree.layout_point(node, point)?;
    let [x, y] = [
        (x - bounds.x) / bounds.width,
        (y - bounds.y) / bounds.height,
    ];
    (bounds.width > 0.0 && bounds.height > 0.0 && x.is_finite() && y.is_finite())
        .then(|| [f64::from(x.clamp(0.0, 1.0)), f64::from(y.clamp(0.0, 1.0))])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Track {
    Plane,
    Hue,
    Alpha,
    Exposure,
}

#[derive(Clone, Copy)]
enum PlaneAxis {
    Saturation,
    Tone,
}

impl PlaneAxis {
    const ALL: [Self; 2] = [Self::Saturation, Self::Tone];

    fn named(part: &str) -> Option<Self> {
        match part {
            "plane_saturation" => Some(Self::Saturation),
            "plane_tone" => Some(Self::Tone),
            _ => None,
        }
    }

    fn field(self) -> ColorNumber {
        match self {
            Self::Saturation => ColorNumber::Saturation,
            Self::Tone => ColorNumber::Tone,
        }
    }

    fn label(self, plane: ColorPlane) -> &'static str {
        match (self, plane) {
            (Self::Saturation, _) => "Saturation",
            (Self::Tone, ColorPlane::Sv) => "Value",
            (Self::Tone, ColorPlane::Okhsl) => "Lightness",
        }
    }

    fn numeric(self, picker: &ColorPicker) -> SemanticsNumeric {
        SemanticsNumeric {
            value: picker.number(self.field()),
            min: 0.0,
            max: 1.0,
            step: 0.01,
        }
    }
}

impl Track {
    fn for_number(field: ColorNumber) -> Self {
        match field {
            ColorNumber::Alpha => Self::Alpha,
            ColorNumber::Exposure => Self::Exposure,
            _ => Self::Plane,
        }
    }

    fn edit_kind(self, session: bool, stops: f64) -> ColorEditKind {
        match self {
            Self::Alpha => ColorEditKind::Alpha { session },
            Self::Exposure => ColorEditKind::Exposure { session, stops },
            _ if session => ColorEditKind::Session,
            _ => ColorEditKind::OneShot,
        }
    }

    fn named(name: &str) -> Option<Self> {
        [Self::Plane, Self::Hue, Self::Alpha, Self::Exposure]
            .into_iter()
            .find(|track| track.part() == name)
    }

    fn part(self) -> &'static str {
        match self {
            Self::Plane => "plane",
            Self::Hue => "hue_track",
            Self::Alpha => "alpha_track",
            Self::Exposure => "exposure_track",
        }
    }

    fn apply_point(self, picker: &mut ColorPicker, x: f64, y: f64) -> Result<(), ColorValueError> {
        match self {
            Self::Plane => picker.set_plane_point(x, 1.0 - y),
            Self::Hue => picker.set_number(ColorNumber::Hue, x * 360.0),
            Self::Alpha => picker.set_number(ColorNumber::Alpha, x),
            Self::Exposure => {
                let [min, max] = EV_SOFT_RANGE;
                let ev = min + x * (max - min);
                picker.set_number(ColorNumber::Exposure, (ev / EV_STEP).round() * EV_STEP)
            }
        }
    }

    fn slider_range(self) -> Option<(ColorNumber, [f64; 2], f64)> {
        Some(match self {
            Self::Plane => return None,
            Self::Hue => (ColorNumber::Hue, [0.0, 360.0], 1.0),
            Self::Alpha => (ColorNumber::Alpha, [0.0, 1.0], 0.01),
            Self::Exposure => (ColorNumber::Exposure, EV_SOFT_RANGE, EV_STEP),
        })
    }

    fn slider_numeric(self, picker: &ColorPicker) -> Option<(ColorNumber, SemanticsNumeric)> {
        let (field, [min, max], step) = self.slider_range()?;
        let value = picker.number(field).clamp(min, max);
        Some((
            field,
            SemanticsNumeric {
                value,
                min,
                max,
                step,
            },
        ))
    }

    fn apply_key(
        self,
        picker: &mut ColorPicker,
        key: &KeyCode,
        fine: bool,
    ) -> Result<(), ColorValueError> {
        let (field, [min, max], step) = self.slider_range().unwrap_or_else(|| {
            let field = if matches!(key, KeyCode::Arrow(NavDirection::Up | NavDirection::Down)) {
                ColorNumber::Tone
            } else {
                ColorNumber::Saturation
            };
            (field, [0.0, 1.0], 0.01)
        });
        let step = if fine { step * 0.1 } else { step };
        let value = picker.number(field);
        let next = match key {
            KeyCode::Home => min,
            KeyCode::End => max,
            KeyCode::Arrow(NavDirection::Left | NavDirection::Down) => {
                (value - step).max(min.min(value))
            }
            KeyCode::Arrow(NavDirection::Right | NavDirection::Up) => {
                (value + step).min(max.max(value))
            }
            _ => return Ok(()),
        };
        picker.set_number(field, next)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextPort {
    field: TextField,
    node: NodeId,
    path: PathId,
}

impl TextPort {
    fn matches_binding(self, mount: &MountedBlueprint) -> bool {
        mount
            .write_binding(self.node, "value")
            .is_some_and(|write| write.path == self.path && write.commit == CommitPolicy::Enter)
    }
}

#[derive(Debug)]
struct PendingTextCommit {
    port: TextPort,
    editor: OccupantId,
    surface: OccupantId,
    seat: SeatId,
    seat_generation: u64,
    tx: TransactionId,
    writer: WriterAuthority,
    stamp: Option<AuthoredActionStamp>,
}

impl PendingTextCommit {
    fn is_queued(&self, tree: &UiTree) -> bool {
        tree.pending_actions().iter().any(|action| {
            matches!(action, UiAction::SetPath { source, path, phase: EditPhase::Commit, tx, .. }
                if (*source, *path, *tx) == (self.port.node, self.port.path, self.tx))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextField {
    Hex,
    Number(ColorNumber),
}

impl TextField {
    const FIELDS: [Self; 9] = {
        use ColorNumber::*;
        [
            Self::Hex,
            Self::Number(Hue),
            Self::Number(Saturation),
            Self::Number(Tone),
            Self::Number(Red),
            Self::Number(Green),
            Self::Number(Blue),
            Self::Number(Alpha),
            Self::Number(Exposure),
        ]
    };

    fn named(name: &str) -> Option<Self> {
        Self::FIELDS.into_iter().find(|field| field.part() == name)
    }

    fn part(self) -> &'static str {
        match self {
            Self::Hex => "hex",
            Self::Number(ColorNumber::Hue) => "hue_number",
            Self::Number(ColorNumber::Saturation) => "saturation_number",
            Self::Number(ColorNumber::Tone) => "tone_number",
            Self::Number(ColorNumber::Red) => "red_number",
            Self::Number(ColorNumber::Green) => "green_number",
            Self::Number(ColorNumber::Blue) => "blue_number",
            Self::Number(ColorNumber::Alpha) => "alpha_number",
            Self::Number(ColorNumber::Exposure) => "exposure_number",
        }
    }

    fn apply(self, picker: &mut ColorPicker, text: &str) -> Result<ColorEditKind, ColorValueError> {
        Ok(match self {
            Self::Hex => match picker.apply_hex(text)? {
                HexChannels::Rgb => ColorEditKind::RgbOnly,
                HexChannels::Rgba => ColorEditKind::OneShot,
            },
            Self::Number(field) => {
                let before_ev = picker.exposure().ev();
                let value = text
                    .trim()
                    .parse()
                    .map_err(|_| ColorValueError::InvalidNumber)?;
                picker.set_number(field, value)?;
                Track::for_number(field).edit_kind(false, picker.exposure().ev() - before_ev)
            }
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Command {
    Plane(ColorPlane),
    Readout(ColorReadout),
    Swatch(bool),
    Save,
    Sample,
    CancelSample,
    Close,
}

impl Command {
    fn mode_button(part: &str) -> Option<Self> {
        Self::named(part).filter(|command| matches!(command, Self::Plane(_) | Self::Readout(_)))
    }

    fn named(part: &str) -> Option<Self> {
        Some(match part {
            "sv_tab" => Self::Plane(ColorPlane::Sv),
            "okhsl_tab" => Self::Plane(ColorPlane::Okhsl),
            "linear_tab" => Self::Readout(ColorReadout::Linear),
            "srgb_tab" => Self::Readout(ColorReadout::Srgb),
            "hex_tab" => Self::Readout(ColorReadout::Hex),
            "saved_swatch" => Self::Swatch(true),
            "recent_swatch" => Self::Swatch(false),
            "save_swatch" => Self::Save,
            "eyedropper" => Self::Sample,
            "cancel_eyedropper" => Self::CancelSample,
            "close" => Self::Close,
            _ => return None,
        })
    }
}
