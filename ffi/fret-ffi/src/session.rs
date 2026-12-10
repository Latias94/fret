use std::{collections::BTreeSet, ptr, time::Duration};

use fret_base::{
    BaseRuntime, CONTROL_TAGS, EditKey, UiSurfaceRuntime, WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeReason, Direction, FrameClockSample, InputEvent, NodeEligibility, NodeId, NodeKind,
    NodeStyle, OccupantId, UiAction, UiTree,
    input::DispatchOptions,
    layout::ViewportMetrics,
    paint::PaintCache,
    semantics::{A11yAnnouncementCursor, LiveRegion, SemanticsFlags},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, PathId, SurfaceEnvironment,
    frame::{PublishedAction, PublishedBatch, SettlementOutcome, SurfaceFrame, SurfaceFrameInput},
    patch::VirtualAdapters,
    runtime::{BundleError, BundleMountOptions, FretBundle, MountedBundle},
};
use fret_loader::{
    DOMAIN_HOSTABI, EXTERN_FLAG_CONTAINS_SECRET, EXTERN_FLAG_IS_OUTER_SECRET, MountProfile,
    SectionKind, blake3_64, blake3_128_domain,
};
use fret_render::DrawList;

use crate::{
    abi::*,
    arena::{Allocator, Buffer, Owned},
    packet::{FretRenderPacket, PacketBuilder},
    sync::*,
    telemetry::{FretTelemetryIngress, TelemetryBindings},
    virtual_rows::{FretVirtualWindowDesc, build_virtual_window, virtual_adapter_status},
};

const DEFAULT_ASSET_BYTES: u32 = 8 * 1024 * 1024;
const DEFAULT_WINDOW_ROWS: u32 = 1024;

pub(crate) struct Session {
    pub(crate) ingress: Owned<FretTelemetryIngress>,
    pub(crate) symbols: Symbols,
    pub(crate) actions: ActionTape,
    ui: Ui,
    exposures: Buffer<Exposure>,
    bindings: TelemetryBindings,
    packet: PacketBuilder,
    size: SurfaceSize,
    clock: FrameClockSample,
    rows: FretVirtualSource,
    staged_rows: VirtualAdapters,
    max_rows: u32,
    pub(crate) max_asset: usize,
    active: Buffer<Lease>,
    pending: Buffer<Lease>,
    a11y: A11yStream,
    suspended: bool,
}

pub(crate) struct AppAsset<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) entry: &'a str,
    pub(crate) host_schema_hash: [u8; 16],
    pub(crate) externs: &'a [&'a str],
    pub(crate) actions: &'a [&'a str],
}

struct App {
    mount: MountedBundle,
    extern_paths: Vec<PathId>,
}

#[derive(Clone, Copy)]
struct Exposure {
    occupant: OccupantId,
    generation: u32,
}

#[derive(Clone, Copy)]
struct Lease {
    tx: u64,
    source_identity: u64,
    source: NodeId,
    kind: u32,
    mode: u32,
    seat: u32,
    source_kind: u32,
    channel: u32,
    action: Option<fret_core::ActionId>,
    path: Option<fret_data::PathId>,
    key: Option<EditKey>,
}

impl Lease {
    fn matches(self, other: Self) -> bool {
        self.tx == other.tx
            && self.source_identity == other.source_identity
            && self.action == other.action
            && self.path == other.path
            && self.channel == other.channel
    }

    fn name(self, store: &DataStore) -> &str {
        self.action
            .and_then(|action| store.action_interner().resolve(action))
            .or_else(|| self.path.and_then(|path| store.resolve_path(path)))
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
struct SurfaceSize {
    logical: [f32; 2],
    scale: f32,
}

impl SurfaceSize {
    const DEFAULT: Self = Self {
        logical: [640.0, 480.0],
        scale: 1.0,
    };

    fn changed(self, [width, height, scale]: [f32; 3]) -> FretResult<Self> {
        if [width, height, scale]
            .into_iter()
            .any(|v| !v.is_finite() || v < 0.0)
        {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        let next = Self {
            logical: [
                if width == 0.0 { self.logical[0] } else { width },
                if height == 0.0 {
                    self.logical[1]
                } else {
                    height
                },
            ],
            scale: if scale == 0.0 { self.scale } else { scale },
        };
        if next
            .logical
            .into_iter()
            .any(|side| side * next.scale > 16_384.0 || side * next.scale < 1.0)
        {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        Ok(next)
    }

    fn metrics(self, root: NodeId, clock: FrameClockSample) -> SurfaceFrameInput {
        SurfaceFrameInput::new(
            root,
            ViewportMetrics::new(self.logical),
            self.scale,
            clock.dt_seconds,
        )
        .with_clock(clock)
    }

    fn environment(self) -> SurfaceEnvironment {
        SurfaceEnvironment::new(ViewportMetrics::new(self.logical), self.scale, self.scale)
    }
}

struct Ui {
    tree: UiTree,
    store: DataStore,
    controls: BaseRuntime,
    app: Option<App>,
    root: NodeId,
    text: TextLayoutCache,
    paint: PaintCache,
    list: DrawList,
    announcements: A11yAnnouncementCursor,
}

impl Ui {
    fn new(direction: Direction) -> Self {
        let mut tree = UiTree::new();
        tree.set_root_language(direction, None);
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let announcements = tree.subscribe_a11y_announcements(root);
        Self {
            tree,
            store: DataStore::new(),
            controls: BaseRuntime::default(),
            app: None,
            root,
            text: TextLayoutCache::new(),
            paint: PaintCache::new(),
            list: DrawList::new(),
            announcements,
        }
    }

    fn surface_runtime(&mut self) -> UiSurfaceRuntime<'_> {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut self.paint,
                draw_list: &mut self.list,
            },
            &mut self.controls,
        )
    }

    fn publish(
        &mut self,
        size: SurfaceSize,
        clock: FrameClockSample,
        paint: bool,
    ) -> FretResult<PublishedBatch> {
        let root = self.root;
        let metrics = size.metrics(root, clock);
        let published = {
            let mut runtime = self.surface_runtime();
            runtime.set_frame_metrics(metrics);
            if paint {
                runtime.frame.tree.admit_anim_frame_requests(root);
                runtime.advance(
                    Duration::try_from_secs_f32(clock.dt_seconds)
                        .map_err(|_| FRET_ERR_INVALID_ARGUMENT)?,
                );
            }
            runtime
                .publish([], |_, _, _, _| {})
                .map_err(|_| FRET_ERR_REJECTED)?
        };
        if let Some(app) = &mut self.app {
            self.controls.settle_bundle_edits(
                &mut self.tree,
                &mut self.store,
                &app.mount,
                &published.settlements,
            );
            app.mount.set_surface_environment(size.environment());
            self.controls
                .flush_bundle(&mut self.tree, &mut self.store, &mut app.mount)
                .map_err(|_| FRET_ERR_REJECTED)?;
        }
        let mut runtime = self.surface_runtime();
        if paint {
            let _ = runtime.finish_with_context(
                metrics,
                (),
                |(), input, tree, text| input.layout(tree, text),
                |()| None,
            );
        } else {
            runtime.layout_for_input(metrics, SurfaceFrameInput::layout);
        }
        Ok(published)
    }

    fn dispatch(&mut self, event: InputEvent) -> bool {
        self.controls
            .dispatch(
                &mut self.tree,
                &mut self.store,
                self.root,
                event,
                DispatchOptions::default(),
            )
            .consumed
    }
}

impl Session {
    pub(crate) fn new(
        allocator: Allocator,
        desc: FretSessionDesc,
        limits: FretSessionLimits,
    ) -> FretResult<Self> {
        let size = SurfaceSize::DEFAULT.changed([desc.width, desc.height, desc.scale])?;
        if desc.action_capacity > 65_536
            || desc.action_str_capacity > DEFAULT_ASSET_BYTES
            || desc.rows.pull_fn.is_none() && desc.rows.count != 0
        {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        let direction = match desc.direction {
            FRET_DIRECTION_LTR => Direction::Ltr,
            FRET_DIRECTION_RTL => Direction::Rtl,
            _ => return Err(FRET_ERR_INVALID_ARGUMENT),
        };
        Ok(Self {
            ingress: Owned::new(FretTelemetryIngress::default(), allocator)?,
            symbols: Symbols::new(allocator),
            actions: ActionTape::new(
                allocator,
                reserve(desc.action_capacity, 64),
                reserve(desc.action_str_capacity, 4096),
            )?,
            ui: Ui::new(direction),
            exposures: Buffer::new(allocator),
            bindings: TelemetryBindings::default(),
            packet: PacketBuilder::new(allocator),
            size,
            clock: FrameClockSample {
                frame_epoch: 0,
                dt_seconds: 0.0,
                monotonic_ns: 0,
            },
            rows: desc.rows,
            staged_rows: VirtualAdapters::default(),
            max_rows: if limits.max_virtual_rows == 0 {
                DEFAULT_WINDOW_ROWS
            } else {
                limits.max_virtual_rows.min(DEFAULT_WINDOW_ROWS)
            },
            max_asset: reserve(
                limits.max_asset_bytes.min(DEFAULT_ASSET_BYTES),
                DEFAULT_ASSET_BYTES as usize,
            ),
            active: Buffer::new(allocator),
            pending: Buffer::new(allocator),
            a11y: A11yStream::new(allocator),
            suspended: false,
        })
    }

    pub(crate) fn load(&mut self, asset: AppAsset<'_>) -> FretResult<()> {
        if self.ui.app.is_some() {
            return Err(FRET_ERR_BUSY);
        }
        let AppAsset {
            bytes,
            entry,
            host_schema_hash,
            externs,
            actions,
        } = asset;
        let profile = MountProfile {
            max_app_bundle_bytes: self.max_asset as u32,
            ..MountProfile::default()
        };
        let bundle = FretBundle::from_fretb(bytes, &profile).map_err(|_| FRET_ERR_ASSET)?;
        let host_bus = bundle
            .section(SectionKind::HostBusBindings)
            .ok_or(FRET_ERR_ASSET)?;
        if bundle.header().binding_hash != host_schema_hash
            || blake3_128_domain(DOMAIN_HOSTABI, &[], host_bus) != host_schema_hash
        {
            return Err(FRET_ERR_ASSET);
        }
        let bus = bundle.host_bus().ok_or(FRET_ERR_ASSET)?;
        let public_externs: BTreeSet<_> = (0..bus.header.extern_count as usize)
            .filter_map(|index| bus.extern_slot(index))
            .filter(|desc| {
                desc.flags & (EXTERN_FLAG_IS_OUTER_SECRET | EXTERN_FLAG_CONTAINS_SECRET) == 0
            })
            .map(|desc| desc.key_hash)
            .collect();
        let mut extern_paths: Vec<_> = externs
            .iter()
            .filter(|name| public_externs.contains(&blake3_64(name.as_bytes())))
            .map(|name| self.ui.store.path(name))
            .collect();
        extern_paths.sort_unstable();
        extern_paths.dedup();
        let mount = bundle
            .mount(
                if entry.is_empty() { "Main" } else { entry },
                &mut self.ui.tree,
                &mut self.ui.store,
                BundleMountOptions {
                    extern_paths: &extern_paths,
                    actions,
                    tags: CONTROL_TAGS,
                    host_schema_hash: Some(host_schema_hash),
                    environment: Some(self.size.environment()),
                    virtual_adapters: Some(&self.staged_rows),
                    profile,
                    ..Default::default()
                },
            )
            .map_err(|_| FRET_ERR_ASSET)?;
        if self
            .ui
            .controls
            .attach_bundle(&mut self.ui.tree, &mut self.ui.store, &mount)
            .is_err()
        {
            let _ = mount.unmount(&mut self.ui.tree, &mut self.ui.store);
            return Err(FRET_ERR_ASSET);
        }
        let root = mount.root();
        self.ui.announcements = self.ui.tree.subscribe_a11y_announcements(root);
        let _ = self.ui.tree.remove_subtree(self.ui.root);
        self.ui.root = root;
        self.ui.app = Some(App {
            mount,
            extern_paths,
        });
        self.staged_rows = VirtualAdapters::default();
        Ok(())
    }

    pub(crate) fn unload(&mut self) -> FretResult<()> {
        if self.ui.app.is_none() {
            return Err(FRET_ERR_NOT_FOUND);
        }
        self.cancel(FRET_CANCEL_HOST)?;
        let app = self.ui.app.take().ok_or(FRET_ERR_NOT_FOUND)?;
        self.ui
            .controls
            .unmount_bundle(&mut self.ui.tree, &mut self.ui.store, app.mount)
            .map_err(|_| FRET_ERR_REJECTED)?;
        self.ui.root = self.ui.tree.spawn(NodeKind::Box, NodeStyle::default());
        self.ui.announcements = self.ui.tree.subscribe_a11y_announcements(self.ui.root);
        self.exposures.clear();
        self.bindings = TelemetryBindings::default();
        self.tick_telemetry();
        Ok(())
    }

    pub(crate) fn register_font(&mut self, bytes: &[u8]) -> FretResult<()> {
        if bytes.len() > self.max_asset {
            return Err(FRET_ERR_CAPACITY);
        }
        if self.ui.text.register_font_bytes(bytes) == 0 {
            return Err(FRET_ERR_ASSET);
        }
        Ok(())
    }

    pub(crate) fn patch(&mut self, tape: &[u8]) -> FretResult<()> {
        if tape.len() > self.max_asset {
            return Err(FRET_ERR_CAPACITY);
        }
        let extern_paths = self
            .ui
            .app
            .as_ref()
            .map_or(&[][..], |app| &app.extern_paths);
        apply_patch(
            tape,
            &self.symbols,
            &mut self.ui.store,
            extern_paths,
            &mut self.actions,
        )
    }

    pub(crate) fn render(&mut self, desc: FretFrameDesc) -> FretResult<FretRenderPacket> {
        let size = self.size.changed([desc.width, desc.height, desc.scale])?;
        let clock = FrameClockSample {
            frame_epoch: self
                .clock
                .frame_epoch
                .checked_add(1)
                .ok_or(FRET_ERR_CAPACITY)?,
            monotonic_ns: if desc.monotonic_ns == 0 {
                self.clock.monotonic_ns
            } else {
                desc.monotonic_ns
            },
            dt_seconds: desc.delta_seconds,
        };
        if clock.monotonic_ns < self.clock.monotonic_ns
            || Duration::try_from_secs_f32(clock.dt_seconds).is_err()
        {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        self.size = size;
        self.clock = clock;
        self.tick_telemetry();
        let published = self.ui.publish(size, clock, true)?;
        if !self.suspended {
            self.record(published)?;
        }
        self.packet
            .prepare(&self.ui.list, &self.ui.text, size.logical, size.scale)
    }

    pub(crate) fn input(&mut self, event: InputEvent) -> FretResult<bool> {
        if self.suspended {
            return Err(FRET_ERR_BUSY);
        }
        self.tick_telemetry();
        let previous = self.ui.publish(self.size, self.clock, false)?;
        self.record(previous)?;
        let consumed = self.ui.dispatch(event);
        let current = self.ui.publish(self.size, self.clock, false)?;
        self.record(current)?;
        Ok(consumed)
    }

    pub(crate) fn resume(&mut self) -> FretResult<()> {
        if self.suspended {
            // Drain abandoned controller effects before accepting new input.
            self.ui.publish(self.size, self.clock, false)?;
            self.ui.dispatch(InputEvent::WindowFocus(true));
            self.suspended = false;
        }
        Ok(())
    }

    pub(crate) fn cancel(&mut self, reason: u32) -> FretResult<()> {
        if !matches!(
            reason,
            FRET_CANCEL_CONTROLLER_DISCONNECTED | FRET_CANCEL_OS_OVERLAY | FRET_CANCEL_HOST
        ) {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        if self.suspended {
            return Ok(());
        }
        let bytes = self.active.iter().try_fold(0usize, |bytes, lease| {
            bytes
                .checked_add(lease.name(&self.ui.store).len())
                .ok_or(FRET_ERR_CAPACITY)
        })?;
        self.actions.prepare_append(self.active.len())?;
        self.actions.reserve_strings(bytes)?;
        // Terminate every published Begin in its original order. The controller's later
        // publication may omit a Cancel if a node vanished, or may carry duplicate Cancels.
        for lease in self.active.iter().copied() {
            let pod = cancel_pod(&self.ui.store, &mut self.actions, lease, reason)?;
            self.actions.actions.push(pod)?;
        }
        self.active.clear();
        self.pending.clear();
        if let Some(node) = self.ui.tree.focused() {
            self.ui.tree.cancel_node_edits(node);
        }
        self.suspended = true;
        self.ui.dispatch(InputEvent::WindowFocus(false));
        Ok(())
    }

    pub(crate) fn settle(
        &mut self,
        transaction: u64,
        accepted: bool,
        message: &str,
    ) -> FretResult<()> {
        let lease = self
            .pending
            .iter()
            .find(|lease| lease.tx == transaction)
            .copied()
            .ok_or(FRET_ERR_STALE_HANDLE)?;
        let key = lease.key.ok_or(FRET_ERR_STALE_HANDLE)?;
        let (outcome, revision) = if accepted {
            let path = lease.path.ok_or(FRET_ERR_INVALID_ARGUMENT)?;
            let canonical = self
                .ui
                .store
                .public_value(path)
                .cloned()
                .ok_or(FRET_ERR_REJECTED)?;
            let revision = self.ui.store.revision(path).ok_or(FRET_ERR_REJECTED)?;
            (
                WriteOutcome::Accepted {
                    canonical,
                    revision,
                },
                revision,
            )
        } else {
            (
                WriteOutcome::Rejected(WriteRejection {
                    code: "ffi.host-rejected".into(),
                    message: message.into(),
                }),
                0,
            )
        };
        self.actions.prepare_append(1)?;
        self.actions.reserve_strings(message.len())?;
        if !self
            .ui
            .controls
            .acknowledge_write(&mut self.ui.tree, &mut self.ui.store, key, outcome)
        {
            return Err(FRET_ERR_STALE_HANDLE);
        }
        remove_leases(&mut self.pending, |other| other.matches(lease));
        let name = self.actions.write(message.as_bytes())?;
        self.actions.actions.push(FretActionPod {
            kind: FRET_ACTION_SETTLEMENT,
            tx: transaction,
            source_identity: lease.source_identity,
            revision,
            status: if accepted { FRET_OK } else { FRET_ERR_REJECTED },
            name,
            ..Default::default()
        })
    }

    pub(crate) fn locate(&self, key: &str) -> Option<NodeId> {
        self.ui
            .app
            .as_ref()?
            .mount
            .named_node(key)
            .filter(|&node| {
                self.ui.tree.kind(node).is_some() && !self.ui.tree.is_exiting_snapshot(node)
            })
            .or_else(|| {
                self.ui
                    .tree
                    .find_by_key(self.ui.root, key)
                    .filter(|&node| !self.ui.tree.is_exiting_snapshot(node))
            })
    }

    pub(crate) fn hit(&mut self, point: [f32; 2]) -> Option<NodeId> {
        self.tick_telemetry();
        self.ui.tree.hit_test(self.ui.root, point)
    }

    pub(crate) fn expose(
        &mut self,
        node: NodeId,
        issue: impl FnOnce() -> FretResult<u32>,
    ) -> FretResult<FretNodeHandle> {
        if self.ui.tree.is_exiting_snapshot(node) {
            return Err(FRET_ERR_STALE_HANDLE);
        }
        let occupant = self
            .ui
            .tree
            .occupant_id(node)
            .ok_or(FRET_ERR_STALE_HANDLE)?;
        if let Some(index) = self
            .exposures
            .iter()
            .position(|entry| entry.occupant == occupant)
        {
            return Ok(FretNodeHandle {
                id: handle_id(self.exposures[index].generation, index),
            });
        }
        let index = self
            .exposures
            .iter()
            .position(|entry| !entry.occupant.is_live_in(&self.ui.tree))
            .unwrap_or(self.exposures.len());
        if index >= u32::MAX as usize {
            return Err(FRET_ERR_CAPACITY);
        }
        let generation = issue()?;
        let entry = Exposure {
            occupant,
            generation,
        };
        if let Some(slot) = self.exposures.get_mut(index) {
            *slot = entry;
        } else {
            self.exposures.push(entry)?;
        }
        Ok(FretNodeHandle {
            id: handle_id(generation, index),
        })
    }

    fn resolve(&self, node: FretNodeHandle) -> FretResult<OccupantId> {
        let (generation, index) = split_handle(node.id)?;
        self.exposures
            .get(index)
            .filter(|entry| {
                generation == entry.generation
                    && entry.occupant.is_live_in(&self.ui.tree)
                    && !self.ui.tree.is_exiting_snapshot(entry.occupant.node)
            })
            .map(|entry| entry.occupant)
            .ok_or(FRET_ERR_STALE_HANDLE)
    }

    pub(crate) fn bind_telemetry(&mut self, lane: u32, node: FretNodeHandle) -> FretResult<()> {
        let target = self.resolve(node)?;
        self.bindings.bind(&self.ui.tree, lane, target)
    }

    pub(crate) fn tick_telemetry(&mut self) -> u32 {
        self.ingress
            .consume_latest(|sample| self.bindings.apply(&mut self.ui.tree, sample))
    }

    pub(crate) fn focus(&mut self, node: FretNodeHandle) -> FretResult<()> {
        let node = self.resolve(node)?.node;
        if self.suspended {
            return Err(FRET_ERR_BUSY);
        }
        if !self.ui.tree.set_focus_in(self.ui.root, node) {
            return Err(FRET_ERR_REJECTED);
        }
        Ok(())
    }

    pub(crate) fn announce(&mut self, text: &str, priority: u32) -> FretResult<()> {
        let priority = match priority {
            FRET_A11Y_POLITE => LiveRegion::Polite,
            FRET_A11Y_ASSERTIVE => LiveRegion::Assertive,
            _ => return Err(FRET_ERR_INVALID_ARGUMENT),
        };
        self.ui.tree.announce(self.ui.root, text, priority);
        Ok(())
    }

    pub(crate) fn a11y(&mut self) -> FretResult<FretA11yAlerts> {
        self.a11y.pull(&mut self.ui, self.suspended)
    }

    pub(crate) fn pull_rows(&self, first: u64, count: u32) -> FretResult<FretVirtualRows> {
        let available = self.rows.count.saturating_sub(first);
        let count = count
            .min(self.max_rows)
            .min(available.min(u64::from(u32::MAX)) as u32);
        if count == 0 {
            return Ok(FretVirtualRows::default());
        }
        let pull = self.rows.pull_fn.ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let mut out = FretVirtualRows::default();
        // SAFETY: The callback and user data are live throughout the session and its read borrows.
        let status = unsafe { pull(self.rows.user_data, first, count, &mut out) };
        if status != FRET_OK {
            return Err(status);
        }
        if out.count > count || out.reserved != 0 {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        if out.count == 0 {
            return Ok(FretVirtualRows::default());
        }
        checked_ptr(out.rows)?;
        Ok(out)
    }

    pub(crate) fn set_virtual_window(&mut self, desc: FretVirtualWindowDesc) -> FretResult<()> {
        if desc.adapter_id.len > self.max_asset {
            return Err(FRET_ERR_CAPACITY);
        }
        // SAFETY: The ABI caller supplies readable descriptor bytes and provider callbacks
        // and state that remain live throughout the session and its retained snapshots.
        let (id, snapshot) = unsafe { build_virtual_window(self.rows, desc, self.max_rows)? };
        let Some(app) = &mut self.ui.app else {
            return self
                .staged_rows
                .insert(id, snapshot)
                .map_err(virtual_adapter_status);
        };
        app.mount
            .set_virtual_adapter(&mut self.ui.tree, &mut self.ui.store, &id, snapshot)
            .map_err(|error| match error {
                BundleError::VirtualAdapter(error) => virtual_adapter_status(error),
                _ => FRET_ERR_ASSET,
            })?;
        self.ui
            .controls
            .reconcile_bundle(&mut self.ui.tree, &mut self.ui.store, &mut app.mount);
        Ok(())
    }

    fn record(&mut self, batch: PublishedBatch) -> FretResult<()> {
        self.actions
            .prepare_append(batch.actions.len() + batch.settlements.len())?;
        self.active.reserve(batch.actions.len())?;
        self.pending.reserve(batch.actions.len())?;
        for item in batch.actions {
            if !item.is_deliverable_in(&self.ui.tree) {
                continue;
            }
            self.record_action(&item)?;
        }
        for receipt in batch.settlements {
            remove_leases(&mut self.pending, |lease| {
                lease.tx == receipt.tx.0 && lease.source == receipt.occupant.node
            });
            let (status, revision) = match receipt.outcome {
                SettlementOutcome::Applied { revision } => (FRET_OK, revision),
                SettlementOutcome::Rejected => (FRET_ERR_REJECTED, 0),
                SettlementOutcome::Superseded => (FRET_ERR_BUSY, 0),
                SettlementOutcome::Retired => (FRET_ERR_STALE_HANDLE, 0),
            };
            self.actions.actions.push(FretActionPod {
                kind: FRET_ACTION_SETTLEMENT,
                tx: receipt.tx.0,
                source_identity: self.ui.tree.semantics_id(receipt.occupant.node),
                revision,
                status,
                ..Default::default()
            })?;
        }
        Ok(())
    }

    fn record_action(&mut self, item: &PublishedAction) -> FretResult<()> {
        let (source, seat, tx, source_kind) = match item.action {
            UiAction::Trigger {
                source,
                seat,
                tx,
                source_kind,
                ..
            }
            | UiAction::SetPath {
                source,
                seat,
                tx,
                source_kind,
                ..
            } => (source, seat, tx, source_kind),
            _ => {
                return self.actions.actions.push(FretActionPod {
                    kind: FRET_ACTION_OTHER,
                    status: FRET_ERR_UNSUPPORTED,
                    ..Default::default()
                });
            }
        };
        let mut pod = FretActionPod {
            tx: item.edit.as_ref().map_or(tx, |edit| edit.tx).0,
            source_identity: self.ui.tree.semantics_id(source),
            seat: seat.0,
            source_kind: source_code(source_kind),
            ..Default::default()
        };
        let mut action_id = None;
        let mut path_id = None;
        match &item.action {
            UiAction::Trigger {
                action,
                payload,
                point,
                ..
            } => {
                pod.kind = FRET_ACTION_TRIGGER;
                action_id = Some(*action);
                let name = self
                    .ui
                    .store
                    .action_interner()
                    .resolve(*action)
                    .unwrap_or_default();
                pod.name = self.actions.write(name.as_bytes())?;
                if let Some(payload) = payload {
                    pod.payload = self.actions.value(payload)?;
                }
                if let Some(point) = point {
                    pod.flags |= 1;
                    pod.point_bits = point.map(f32::to_bits);
                }
                if let Some(edit) = &item.edit {
                    self.actions
                        .edit(&mut pod, edit.phase, edit.reason, &edit.mode)?;
                }
            }
            UiAction::SetPath {
                path,
                mode,
                phase,
                reason,
                channel,
                ..
            } => {
                pod.kind = FRET_ACTION_EDIT;
                pod.channel = channel.map_or(0, |channel| channel.index() as u32 + 1);
                path_id = Some(*path);
                let name = self.ui.store.resolve_path(*path).unwrap_or_default();
                pod.name = self.actions.write(name.as_bytes())?;
                self.actions.edit(&mut pod, *phase, *reason, mode)?;
            }
            _ => unreachable!(),
        }
        if pod.phase != 0 {
            let lease = Lease {
                tx: pod.tx,
                source_identity: pod.source_identity,
                source,
                kind: pod.kind,
                mode: pod.mode,
                seat: pod.seat,
                source_kind: pod.source_kind,
                channel: pod.channel,
                action: action_id,
                path: path_id,
                key: self.ui.controls.edit_key_for_action(&item.action),
            };
            match pod.phase {
                FRET_PHASE_BEGIN if !self.active.iter().any(|other| other.matches(lease)) => {
                    self.active.push(lease)?
                }
                FRET_PHASE_COMMIT | FRET_PHASE_CANCEL => {
                    let comparison = |other: Lease| {
                        other.matches(lease)
                            || (pod.phase == FRET_PHASE_CANCEL
                                && other.tx == lease.tx
                                && other.kind == lease.kind
                                && other.source == lease.source
                                && other.action == lease.action
                                && other.path == lease.path
                                && other.channel == lease.channel)
                    };
                    if pod.phase == FRET_PHASE_CANCEL
                        && let Some(begin) =
                            self.active.iter().copied().find(|lease| comparison(*lease))
                    {
                        pod.source_identity = begin.source_identity;
                    }
                    remove_leases(&mut self.active, comparison);
                    remove_leases(&mut self.pending, comparison);
                    if pod.phase == FRET_PHASE_COMMIT && lease.key.is_some() {
                        self.pending.push(lease)?;
                    }
                }
                _ => {}
            }
        }
        self.actions.actions.push(pod)
    }
}

fn remove_leases(active: &mut Buffer<Lease>, remove: impl Fn(Lease) -> bool) {
    let mut next = 0;
    for index in 0..active.len() {
        let lease = active[index];
        if !remove(lease) {
            active[next] = lease;
            next += 1;
        }
    }
    active.truncate(next);
}

fn cancel_pod(
    store: &DataStore,
    tape: &mut ActionTape,
    lease: Lease,
    reason: u32,
) -> FretResult<FretActionPod> {
    Ok(FretActionPod {
        kind: lease.kind,
        phase: FRET_PHASE_CANCEL,
        mode: lease.mode,
        cancel_reason: reason,
        reason: reason_code(ChangeReason::CaptureLost),
        seat: lease.seat,
        tx: lease.tx,
        source_identity: lease.source_identity,
        name: tape.write(lease.name(store).as_bytes())?,
        edit: match lease.mode {
            FRET_EDIT_RELATIVE => scalar(0.0),
            FRET_EDIT_RATIO => scalar(1.0),
            _ => FretValuePod {
                kind: FRET_VALUE_NULL,
                ..Default::default()
            },
        },
        source_kind: lease.source_kind,
        channel: lease.channel,
        ..Default::default()
    })
}

pub(crate) fn handle_id(generation: u32, index: usize) -> u64 {
    (u64::from(generation) << 32) | (index as u64 + 1)
}

pub(crate) fn split_handle(id: u64) -> FretResult<(u32, usize)> {
    let index = (id as u32).checked_sub(1).ok_or(FRET_ERR_STALE_HANDLE)?;
    let generation = (id >> 32) as u32;
    if generation == 0 {
        return Err(FRET_ERR_STALE_HANDLE);
    }
    Ok((generation, index as usize))
}

fn reserve(count: u32, default: usize) -> usize {
    if count == 0 { default } else { count as usize }
}

struct A11yStream {
    alerts: Buffer<FretA11yAlert>,
    text: Buffer<u8>,
    focus: Option<OccupantId>,
}

impl A11yStream {
    fn new(allocator: Allocator) -> Self {
        Self {
            alerts: Buffer::new(allocator),
            text: Buffer::new(allocator),
            focus: None,
        }
    }

    fn pull(&mut self, ui: &mut Ui, suspended: bool) -> FretResult<FretA11yAlerts> {
        self.alerts.clear();
        self.text.clear();
        let focus = if suspended {
            None
        } else {
            ui.tree.focused().and_then(|id| ui.tree.occupant_id(id))
        };
        let label = focus
            .filter(|_| focus != self.focus)
            .and_then(|current| ui.tree.semantic_node(current.node))
            .filter(|node| {
                NodeEligibility::projects_semantics(node.flags)
                    && !node.flags.contains(SemanticsFlags::SECRET)
            })
            .and_then(|node| node.label.or(node.description));
        // A failed allocation must leave the announcements unread for a later pull.
        let mut cursor = ui.announcements.clone();
        let messages = cursor.pull(&ui.tree);
        let size = messages.iter().try_fold(
            label.as_ref().map_or(0, |label| label.len()),
            |bytes, msg| bytes.checked_add(msg.text.len()).ok_or(FRET_ERR_CAPACITY),
        )?;
        self.alerts
            .reserve(messages.len() + usize::from(label.is_some()))?;
        self.text.reserve(size)?;
        if let Some(label) = label {
            self.push(FRET_A11Y_FOCUS, &label)?;
        }
        for message in messages {
            self.push(
                match message.priority {
                    LiveRegion::Polite => FRET_A11Y_POLITE,
                    LiveRegion::Assertive => FRET_A11Y_ASSERTIVE,
                },
                &message.text,
            )?;
        }
        self.focus = focus;
        ui.announcements = cursor;
        Ok(FretA11yAlerts {
            alerts: if self.alerts.is_empty() {
                ptr::null()
            } else {
                self.alerts.as_ptr()
            },
            count: self.alerts.len(),
        })
    }

    fn push(&mut self, kind: u32, s: &str) -> FretResult<()> {
        let start = self.text.len();
        self.text.extend_from_slice(s.as_bytes())?;
        self.alerts.push(FretA11yAlert {
            kind,
            reserved: 0,
            text: FretBytes::of(&self.text[start..]),
        })
    }
}
