use std::{
    num::NonZeroU32,
    sync::{Arc, LazyLock},
};

use fret_base::{BaseRuntime, CONTROL_TAGS, UiSurfaceRuntime};
use fret_core::{
    FrameClockSample, InputEvent, InputResponse, NodeId, OccupantId, ShortcutPlatform, UiTree,
    layout::{Direction, Length, ViewportMetrics},
    paint::PaintCache,
    text::{ImePurpose, TextLayoutCache, Utf16Range},
};
use fret_data::{
    BlueprintDraft, BlueprintError, ColorScheme, DataStore, GpuAdmissionLimits, GpuSurfaceBounds,
    MountId, SandboxPolicy, SandboxTags, SurfaceEnvironment, UiBlueprint, UiValue, ValueKey,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::{
        CustomTagSpec, EnvironmentScope, MountOptions, MountedBlueprint, ReloadDecision,
        VirtualAdapterError, VirtualAdapters, VirtualAxis, VirtualAxisSize, VirtualAxisWindow,
        VirtualKeyOracle, VirtualRevision, VirtualWindowItem, VirtualWindowSnapshot,
    },
    schema::{AdapterDescriptor, AdapterTopology, TagDescriptor},
};
use fret_render::{DrawList, UiSurface};
use serde::Serialize;

use crate::source::{Diagnostic, PARSE_LIMITS, grant_assets};

const MAX_PHYSICAL_EDGE: u32 = 2048;
const MAX_SCALE: f32 = 2.0;
const NAMESPACE: &str = "mod.browser";
const SHIELD_PATH: &str = "demo.shield_max";
const PRIVATE_PATH: &str = "demo.private_gauge";
const TRACE_TOP_PATH: &str = "demo.trace_top";
const TRACE_ADAPTER: &str = "trace_rows";
const ROW_COUNT: usize = 10_000;
const ROW_HEIGHT: f32 = 26.0;
const TRACE_CAPACITY: usize = 32;
const TRACE_OVERSCAN: usize = 2;
const TRACE_VISIBLE: usize = 24;

#[derive(Debug)]
struct TraceRowOracle {
    revision: VirtualRevision,
}

impl VirtualKeyOracle for TraceRowOracle {
    fn revision(&self) -> VirtualRevision {
        self.revision
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        if revision != self.revision {
            return Err(VirtualAdapterError::StaleRevision);
        }
        Ok((axis == VirtualAxis::Row && index < ROW_COUNT).then_some(ValueKey::U64(index as u64)))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        if revision != self.revision {
            return Err(VirtualAdapterError::StaleRevision);
        }
        match (axis, key) {
            (VirtualAxis::Row, ValueKey::U64(index)) if (*index as usize) < ROW_COUNT => {
                Ok(Some(*index as usize))
            }
            _ => Ok(None),
        }
    }
}

fn trace_rows_descriptor() -> TagDescriptor {
    let mut descriptor =
        CustomTagSpec::new("unused", &[]).descriptor("playground", 1, "playground.virtual");
    descriptor.key = "trace_viewport".into();
    descriptor.adapters.push(AdapterDescriptor {
        id: TRACE_ADAPTER.into(),
        viewport: "root".into(),
        topology: AdapterTopology::Fixed,
        capacity: TRACE_CAPACITY as u32,
        dimensions: 1,
        row_type: Some("String".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: "playground.reset".into(),
        lease: "playground.lease".into(),
    });
    descriptor
}

static PLAYGROUND_TAGS: LazyLock<Vec<CustomTagSpec>> = LazyLock::new(|| {
    let mut tags = CONTROL_TAGS.to_vec();
    tags.push(
        CustomTagSpec::new("trace_viewport", &[])
            .with_sandbox_tag(SandboxTags::BOX)
            .with_authoring_descriptor(trace_rows_descriptor),
    );
    tags
});

fn trace_window_snapshot(revision_num: u64, start: usize) -> (VirtualWindowSnapshot, usize) {
    let start = start.min(ROW_COUNT.saturating_sub(TRACE_VISIBLE));
    let end = (start + TRACE_VISIBLE).min(ROW_COUNT);
    let band_start = start.saturating_sub(TRACE_OVERSCAN);
    let band_end = (end + TRACE_OVERSCAN).min(ROW_COUNT);
    let revision = VirtualRevision {
        generation: 1,
        revision: revision_num,
    };
    let oracle: Arc<dyn VirtualKeyOracle> = Arc::new(TraceRowOracle { revision });
    let rows = VirtualAxisWindow {
        count: ROW_COUNT,
        visible: start..end,
        sticky: Vec::new(),
        pinned: Vec::new(),
        sizes: VirtualAxisSize::Fixed(ROW_HEIGHT),
    };
    let items = (band_start..band_end).map(|index| VirtualWindowItem {
        row: index,
        column: None,
        value: UiValue::from(format!("{:05}  ·  Signal recorded", index + 1)),
        fields: Vec::new(),
    });
    let snapshot =
        VirtualWindowSnapshot::new(revision, oracle, rows, None, items).expect("valid window");
    (snapshot, band_start)
}

fn initial_virtual_adapters() -> VirtualAdapters {
    let mut adapters = VirtualAdapters::default();
    let (snapshot, _) = trace_window_snapshot(1, 0);
    adapters
        .insert(TRACE_ADAPTER, snapshot)
        .expect("trace adapter");
    adapters
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Size {
    pub(crate) pixels: [u32; 2],
    pub(crate) scale: f32,
}

impl Size {
    pub(crate) fn new(width: f32, height: f32, dpr: f32) -> Self {
        let width = width.max(1.0);
        let height = height.max(1.0);
        let edge = MAX_PHYSICAL_EDGE as f32;
        let scale = dpr.clamp(0.5, MAX_SCALE).min(edge / width.max(height));
        Self {
            pixels: [width, height].map(|side| (side * scale).round().clamp(1.0, edge) as u32),
            scale,
        }
    }

    pub(crate) fn viewport(self) -> ViewportMetrics {
        ViewportMetrics::new(self.pixels.map(|side| side as f32 / self.scale))
    }

    pub(crate) fn surface(self) -> UiSurface {
        let [width, height] = self.viewport().size;
        UiSurface::ScreenOverlay {
            width,
            height,
            scale_factor: self.scale,
        }
    }
}

pub(crate) struct Session {
    pub(crate) tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: Option<MountedBlueprint>,
    pub(crate) policy: SandboxPolicy,
    pub(crate) size: Size,
    theme: ColorScheme,
    contrast: bool,
    pub(crate) text: TextLayoutCache,
    pub(crate) paint: PaintCache,
    pub(crate) list: DrawList,
    pub(crate) painted: u64,
    force_extract: bool,
    clock: FrameClockSample,
    trace_start: usize,
    trace_revision: u64,
}

impl Session {
    pub(crate) fn new(text: TextLayoutCache, mac_keys: bool, trusted: bool) -> Self {
        let mut tree = UiTree::new();
        tree.set_shortcut_platform(if mac_keys {
            ShortcutPlatform::MacOs
        } else {
            ShortcutPlatform::Control
        });
        let store = DataStore::new();
        let mut paint = PaintCache::new();
        paint.enable_damage_tracking();
        let policy = if trusted {
            SandboxPolicy::trusted().with_parse_limits(PARSE_LIMITS)
        } else {
            let mut policy =
                SandboxPolicy::for_mount(MountId(NAMESPACE.into())).with_parse_limits(PARSE_LIMITS);
            policy.allowed_tags = policy.allowed_tags | SandboxTags::VIEWPORT | SandboxTags::CUSTOM;
            policy.gpu_surface = Some(GpuSurfaceBounds {
                attachment_extent: [MAX_PHYSICAL_EDGE; 2],
                max_scale: MAX_SCALE,
                max_samples_per_pixel: NonZeroU32::MIN,
            });
            policy.limits.gpu = GpuAdmissionLimits {
                max_backdrop_blurs: 4,
                max_nesting_depth: 8,
                ..GpuAdmissionLimits::default()
            };
            policy
                .allow_read(SHIELD_PATH)
                .allow_read(PRIVATE_PATH)
                .allow_read(TRACE_TOP_PATH);
            grant_assets(&mut policy);
            policy
        };
        let mut session = Self {
            tree,
            store,
            base: BaseRuntime::default(),
            mount: None,
            policy,
            size: Size::new(640.0, 480.0, 1.0),
            theme: ColorScheme::Dark,
            contrast: false,
            text,
            paint,
            list: DrawList::new(),
            painted: 0,
            force_extract: true,
            clock: FrameClockSample {
                frame_epoch: 0,
                dt_seconds: 0.0,
                monotonic_ns: 0,
            },
            trace_start: 0,
            trace_revision: 1,
        };
        session.set_shield_max(100);
        let private_gauge = session.store.path(PRIVATE_PATH);
        let _ = session.store.set(private_gauge, UiValue::I64(48));
        let trace_top = session.store.path(TRACE_TOP_PATH);
        let _ = session
            .store
            .set(trace_top, UiValue::Length(Length::Px(0.0)));
        session
    }

    fn environment(&self) -> SurfaceEnvironment {
        let mut env =
            SurfaceEnvironment::new(self.size.viewport(), self.size.scale, self.size.scale);
        env.color_scheme = Some(self.theme);
        env.high_contrast = self.contrast;
        env
    }

    pub(crate) fn resize(&mut self, size: Size) {
        if self.size != size {
            self.size = size;
            self.force_extract = true;
        }
    }

    pub(crate) fn preferences(&mut self, theme: &str, rtl: bool) {
        self.theme = if theme == "light" {
            ColorScheme::Light
        } else {
            ColorScheme::Dark
        };
        self.contrast = theme == "hc";
        let (locale, direction) = if rtl {
            ("he", Direction::Rtl)
        } else {
            ("en", Direction::Ltr)
        };
        self.store.set_system_locale(Some(locale), direction);
        if let Some(mount) = &self.mount {
            self.store.set_surface_environment(
                &self.tree,
                mount.presenting_surface(),
                self.environment(),
            );
        }
    }

    pub(crate) fn root(&self) -> Option<NodeId> {
        self.mount.as_ref().map(MountedBlueprint::root)
    }

    pub(crate) fn reload(
        &mut self,
        blueprint: UiBlueprint,
    ) -> Result<Option<Survivors>, Diagnostic> {
        let focus = self.focus_snapshot();
        let scroll: Vec<_> = self
            .mount
            .iter()
            .flat_map(MountedBlueprint::live_nodes)
            .filter_map(|node| {
                let offset = self.tree.scroll_offset(node);
                (offset != [0.0, 0.0]).then_some((node, offset))
            })
            .collect();
        if let Some(mount) = self.mount.as_mut() {
            self.base
                .reload(&mut self.tree, &mut self.store, mount, blueprint)?;
        } else {
            let options = MountOptions {
                namespace: Some(MountId(NAMESPACE.into())),
                track_changes: true,
                environment: EnvironmentScope::Initial(self.environment()),
                virtual_adapters: Some(initial_virtual_adapters()),
                ..Default::default()
            };
            let mut mount = BlueprintDraft::new(blueprint)
                .mount_with_tags(
                    &mut self.tree,
                    &mut self.store,
                    "Demo",
                    options,
                    &self.policy,
                    &PLAYGROUND_TAGS,
                )
                .map_err(|issues| {
                    Diagnostic::from(issues.into_iter().next().expect("mount error"))
                })?;
            if let Err(error) = self.base.attach(&mut self.tree, &mut self.store, &mount) {
                mount.unmount(&mut self.tree, &mut self.store);
                return Err(error.into());
            }
            let _ = mount.take_delta(&mut self.store);
            self.mount = Some(mount);
        }
        self.force_extract = true;
        self.seed_virtual_rows();
        let report = self
            .mount
            .as_ref()
            .and_then(MountedBlueprint::reload_impact);
        Ok(report.map(|impact| {
            let mut result = Survivors {
                preserved: 0,
                reset: 0,
                removed: 0,
                entering: impact.entering.len(),
                focus_preserved: None,
                draft_preserved: None,
                ime_preserved: None,
                scroll_preserved: scroll
                    .iter()
                    .filter(|(node, offset)| self.tree.scroll_offset(*node) == *offset)
                    .count(),
                scroll_total: scroll.len(),
                nodes: Vec::new(),
            };
            let focus_now = self.focus_snapshot();
            if let Some(was) = focus {
                let same = focus_now
                    .as_ref()
                    .is_some_and(|now| now.occupant == was.occupant);
                result.focus_preserved = Some(same);
                if let Some(draft) = was.draft {
                    result.draft_preserved = Some(
                        same && focus_now.as_ref().and_then(|now| now.draft.as_ref())
                            == Some(&draft),
                    );
                }
                if was.marked.is_some() {
                    result.ime_preserved = Some(
                        same && focus_now.is_some_and(|now| {
                            now.marked == was.marked && now.ime_epoch == was.ime_epoch
                        }),
                    );
                }
            }
            for node in &impact.survivors {
                let reset = matches!(node.decision, ReloadDecision::Reset(_))
                    || matches!(node.resources.event_route, ReloadDecision::Reset(_));
                match node.decision {
                    ReloadDecision::Remove => result.removed += 1,
                    _ if reset => result.reset += 1,
                    _ => result.preserved += 1,
                }
                if let Some(name) = node
                    .evidence
                    .key
                    .as_deref()
                    .or(node.evidence.handle.as_deref())
                {
                    result.nodes.push(SurvivorRow {
                        name: name.to_owned(),
                        outcome: match node.decision {
                            ReloadDecision::Remove => "Removed",
                            _ if reset => "Reset",
                            _ => "Preserved",
                        },
                    });
                }
            }
            result
        }))
    }

    fn seed_virtual_rows(&mut self) {
        let Some(root) = self.root() else {
            return;
        };
        let Some(viewport) = self.tree.find_by_key(root, "trace-viewport") else {
            return;
        };
        let scroll_y = self.tree.scroll_offset(viewport)[1].max(0.0);
        let start =
            ((scroll_y / ROW_HEIGHT).floor() as usize).min(ROW_COUNT.saturating_sub(TRACE_VISIBLE));
        if start == self.trace_start {
            return;
        }
        self.trace_start = start;
        self.trace_revision += 1;
        let (snapshot, band_start) = trace_window_snapshot(self.trace_revision, start);
        if let Some(mount) = self.mount.as_mut() {
            let _ = mount.set_virtual_adapter(TRACE_ADAPTER, snapshot);
        }
        let trace_top = self.store.path(TRACE_TOP_PATH);
        let _ = self.store.set(
            trace_top,
            UiValue::Length(Length::Px(band_start as f32 * ROW_HEIGHT)),
        );
    }

    pub(crate) fn tick(&mut self, timestamp_ms: f64) -> Result<SurfaceFrameResult, BlueprintError> {
        self.seed_virtual_rows();
        let Some(mount) = self.mount.as_mut() else {
            return Ok(SurfaceFrameResult {
                repainted: false,
                motion_busy: false,
                wake: fret_core::WakeDemand::Parked,
            });
        };
        let ns = (timestamp_ms * 1_000_000.0) as u64;
        let previous = self.clock.monotonic_ns;
        self.clock = FrameClockSample {
            frame_epoch: self.clock.frame_epoch + 1,
            dt_seconds: ns.saturating_sub(previous).min(50_000_000) as f32 / 1_000_000_000.0,
            monotonic_ns: ns.max(previous),
        };
        let mut input =
            SurfaceFrameInput::new(mount.root(), self.size.viewport(), self.size.scale, 0.0)
                .with_clock(self.clock);
        input.force_extract = self.force_extract;
        let mut runtime = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut self.paint,
                draw_list: &mut self.list,
            },
            &mut self.base,
        );
        runtime.frame.tree.admit_anim_frame_requests(input.root);
        runtime.set_frame_metrics(input);
        // Local typed writes settle during publication. The demo does not execute host actions.
        let _ = runtime.publish([mount], |_, _, _, _| {})?;
        let frame = runtime.finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        });
        self.force_extract = false;
        self.painted += u64::from(frame.repainted);
        self.tree.drain_cues().for_each(drop);
        Ok(frame)
    }

    pub(crate) fn input(&mut self, input: InputEvent) -> InputResponse {
        self.root().map_or_else(InputResponse::default, |root| {
            self.base.dispatch(
                &mut self.tree,
                &mut self.store,
                root,
                input,
                Default::default(),
            )
        })
    }

    pub(crate) fn focus_callsign(&mut self) -> bool {
        let Some(root) = self.root() else {
            return false;
        };
        let Some(node) = self.tree.find_by_key(root, "callsign") else {
            return false;
        };
        self.tree.focused() == Some(node) || self.tree.set_focus_in(root, node)
    }

    pub(crate) fn editor_info(&mut self) -> Option<Editor> {
        let query = self.tree.ime_query(self.root()?, &mut self.text)?;
        let edit = self.tree.text_edit(query.node)?;
        let purpose = match query.purpose {
            ImePurpose::Number => "numeric",
            ImePurpose::Decimal => "decimal",
            ImePurpose::Email => "email",
            ImePurpose::Url => "url",
            ImePurpose::Phone => "tel",
            ImePurpose::Search => "search",
            _ => "text",
        };
        Some(Editor {
            token: format!(
                "{}:{}:{}",
                query.node.semantics_id(),
                edit.editor_incarnation(),
                self.tree.text_ime_epoch(query.node)?
            ),
            rect: [
                query.cursor_area.x,
                query.cursor_area.y,
                query.cursor_area.height,
            ],
            purpose,
            marked: query.marked_range_utf16.is_some(),
        })
    }

    pub(crate) fn cancel_ime(&mut self) {
        if let (Some(root), Some(node)) = (self.root(), self.tree.focused()) {
            self.tree.discard_text_preedit(root, node);
        }
    }

    fn focus_snapshot(&self) -> Option<FocusSnapshot> {
        let node = self.tree.focused()?;
        Some(FocusSnapshot {
            occupant: self.tree.occupant_id(node)?,
            draft: self
                .tree
                .text_edit(node)
                .filter(|edit| edit.is_editing())
                .map(|edit| edit.draft().to_owned()),
            marked: self.tree.marked_range_utf16(node),
            ime_epoch: self.tree.text_ime_epoch(node),
        })
    }

    pub(crate) fn set_shield_max(&mut self, max: i64) {
        let path = self.store.path(SHIELD_PATH);
        let _ = self.store.set(path, UiValue::I64(max));
    }

    pub(crate) fn zero_divisor_faults(&self) -> u64 {
        self.store.evaluation_faults().zero_divisor
    }
}

struct FocusSnapshot {
    occupant: OccupantId,
    draft: Option<String>,
    marked: Option<Utf16Range>,
    ime_epoch: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct Survivors {
    preserved: usize,
    reset: usize,
    removed: usize,
    entering: usize,
    focus_preserved: Option<bool>,
    draft_preserved: Option<bool>,
    ime_preserved: Option<bool>,
    scroll_preserved: usize,
    scroll_total: usize,
    nodes: Vec<SurvivorRow>,
}

#[derive(Serialize)]
struct SurvivorRow {
    name: String,
    outcome: &'static str,
}

#[derive(Serialize)]
pub(crate) struct Editor {
    token: String,
    rect: [f32; 3],
    purpose: &'static str,
    marked: bool,
}
