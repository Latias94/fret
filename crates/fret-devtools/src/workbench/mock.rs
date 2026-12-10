//! Hostless preview data, edit settlement, and reproducible fault inputs.

mod chaos;
mod loopback;
mod schema;

use std::{fmt, num::NonZeroUsize, sync::Arc};

use fret_base::{BaseRuntime, CONTROL_TAGS, UiSurfaceRuntime};
use fret_core::{
    ActionId, DispatchOptions, FrameClockSample, InputResponse, InputSample, NodeId, PathId,
    SeatId, UiTree, paint::PaintCache, text::TextLayoutCache,
};
use fret_data::{
    BlueprintError, DataStore, PathOrigin, SurfaceEnvironment, UiBlueprint, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_render::DrawList;

use crate::EventTap;
use chaos::{ARABIC_OVERFLOW, PROMPT_SEAT, PreviewLocalizer};
use loopback::Loopback;

pub use chaos::{ChaosBench, ChaosGlyphs, ChaosSeed};
pub use schema::{MockAction, MockExtern, MockField, MockInput, MockNumber, MockVariant};

type FixtureOverrides = Vec<(PathId, UiValue, u64)>;

/// A single preview with an owned store and the same controls used by embedded surfaces.
pub struct AutoMock {
    externs: Vec<MockExtern>,
    actions: Vec<MockAction>,
    tree: UiTree,
    store: DataStore,
    controls: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    paint: PaintCache,
    draw_list: DrawList,
    events: EventTap,
    chaos: ChaosBench,
    loopback: Loopback,
    zeroed: FixtureOverrides,
    translated: FixtureOverrides,
    presented_glyphs: Option<ChaosGlyphs>,
}

impl fmt::Debug for AutoMock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AutoMock")
            .field("root", &self.root())
            .field("chaos", &self.chaos)
            .finish_non_exhaustive()
    }
}

impl AutoMock {
    /// Compiles a blueprint using the shared Base control descriptors and mounts a preview.
    pub fn new(
        blueprint: UiBlueprint,
        template: &str,
        environment: SurfaceEnvironment,
    ) -> Result<Self, BlueprintError> {
        Self::mount(&blueprint.compile(CONTROL_TAGS)?, template, environment)
    }

    /// Mounts an already compiled blueprint, including linked imports and custom descriptors.
    pub fn mount(
        module: &Arc<CompiledModule>,
        template: &str,
        environment: SurfaceEnvironment,
    ) -> Result<Self, BlueprintError> {
        let (mut externs, actions) = schema::scan(module)?;
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        store.set_localizer(Some(Box::new(PreviewLocalizer::default())));
        for declaration in &externs {
            let path = store.path(&declaration.path);
            if is_public_host(&store, path)
                && let Some(value) = declaration.sample()
            {
                store.set_default(path, value);
            }
        }
        let mut mount = module.mount(
            &mut tree,
            &mut store,
            template,
            MountOptions {
                track_changes: true,
                environment: EnvironmentScope::Initial(environment),
                ..Default::default()
            },
        )?;
        externs.retain(|declaration| {
            store
                .find_path(&declaration.path)
                .is_some_and(|path| is_public_host(&store, path))
        });
        let mut controls = BaseRuntime::default();
        controls.attach(&mut tree, &mut store, &mount)?;
        let _ = mount.take_delta(&mut store);
        controls.flush(&mut tree, &mut store, &mut mount)?;
        let events = EventTap::new(
            tree.surface_origin(mount.presenting_surface()),
            store.id(),
            NonZeroUsize::new(512).expect("nonzero event capacity"),
        );
        Ok(Self {
            externs,
            actions,
            tree,
            store,
            controls,
            mount,
            text: TextLayoutCache::new(),
            paint: PaintCache::default(),
            draw_list: DrawList::default(),
            events,
            chaos: ChaosBench::default(),
            loopback: Loopback::default(),
            zeroed: Vec::new(),
            translated: Vec::new(),
            presented_glyphs: None,
        })
    }

    pub fn root(&self) -> NodeId {
        self.mount.presenting_surface()
    }

    pub fn tree(&self) -> &UiTree {
        &self.tree
    }

    /// Looks up a node by its handle in the entry component.
    pub fn named_node(&self, handle: &str) -> Option<NodeId> {
        self.mount.named_node(handle)
    }

    pub fn draw_list(&self) -> &DrawList {
        &self.draw_list
    }

    /// Provides the caller with the font resolver for the preview draw list.
    pub fn text(&self) -> &TextLayoutCache {
        &self.text
    }

    /// Lets the caller inject fonts before rendering and layout.
    pub fn text_mut(&mut self) -> &mut TextLayoutCache {
        &mut self.text
    }

    pub fn externs(&self) -> &[MockExtern] {
        &self.externs
    }

    pub fn actions(&self) -> &[MockAction] {
        &self.actions
    }

    pub fn events(&self) -> &EventTap {
        &self.events
    }

    pub fn action_name(&self, action: ActionId) -> Option<&str> {
        self.store.action_interner().resolve(action)
    }

    /// Reads a public extern value in its v1 host binding representation.
    pub fn value(&self, path: &str) -> Option<&UiValue> {
        self.store.public_value(self.extern_path(path)?)
    }

    /// Updates a public extern using its v1 host binding contract, returning whether it changed.
    /// The mock supplies host inputs, including externs declared read-only to the authored UI.
    pub fn set_value(&mut self, path: &str, value: UiValue) -> bool {
        self.extern_path(path)
            .is_some_and(|path| self.store.set(path, value))
    }

    fn extern_path(&self, path: &str) -> Option<PathId> {
        self.externs
            .binary_search_by(|declaration| declaration.path.as_str().cmp(path))
            .ok()?;
        self.store
            .find_path(path)
            .filter(|&path| is_public_host(&self.store, path))
    }

    pub fn chaos(&self) -> ChaosBench {
        self.chaos
    }

    /// Changes fault inputs for the next publication. Numeric and text fixtures are injected
    /// when enabled and restored when disabled if the value has not been edited since.
    /// Pending writes keep the policy captured when they were published.
    pub fn set_chaos(&mut self, chaos: ChaosBench) {
        if self.chaos.zero_numbers != chaos.zero_numbers {
            fixtures(
                &mut self.store,
                &self.externs,
                &mut self.zeroed,
                chaos.zero_numbers,
                |input| match input.nonnull() {
                    MockInput::Slider(number) => Some(number.sample(true)),
                    _ => None,
                },
            );
        }
        if self.chaos.arabic_rtl != chaos.arabic_rtl {
            self.store.set_localizer(Some(Box::new(PreviewLocalizer {
                arabic: chaos.arabic_rtl,
            })));
            fixtures(
                &mut self.store,
                &self.externs,
                &mut self.translated,
                chaos.arabic_rtl,
                |input| (*input.nonnull() == MockInput::Text).then(|| ARABIC_OVERFLOW.into()),
            );
        }
        self.chaos = chaos;
    }

    /// Routes a supplied sample through the preview's ordinary input path.
    pub fn dispatch(
        &mut self,
        sample: impl Into<InputSample>,
        monotonic_ns: u64,
        options: DispatchOptions<'_>,
    ) -> InputResponse {
        let sample = sample.into();
        let root = self.root();
        self.tree.sample_frame_time(monotonic_ns);
        self.controls.sample_timer_time(&self.tree, monotonic_ns);
        let response = self.controls.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            sample.clone(),
            options,
        );
        self.events
            .record_input(self.tree.surface_origin(root), &sample.event, &response);
        response
    }

    /// Publishes input, settles ready commits, then lays out and extracts the preview.
    /// Latency counts distinct, increasing frame epochs after the proposal was published.
    pub fn frame(
        &mut self,
        mut environment: SurfaceEnvironment,
        clock: FrameClockSample,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        let root = self.root();
        if self.chaos.glyphs != self.presented_glyphs {
            self.tree.sample_frame_time(clock.monotonic_ns);
            let seat = if let Some(glyphs) = self.chaos.glyphs {
                glyphs.sample(&mut self.tree);
                PROMPT_SEAT
            } else {
                SeatId::PRIMARY
            };
            self.mount
                .set_presentation_seat(&self.tree, &mut self.store, seat)?;
            self.presented_glyphs = self.chaos.glyphs;
        }
        if self.chaos.elevated_hdr {
            environment.hdr_headroom = environment.hdr_headroom.max(4.0);
        }
        self.store
            .set_surface_environment(&self.tree, root, environment);
        let input = SurfaceFrameInput::new(root, environment.viewport, environment.scale, 0.0)
            .with_clock(clock);
        self.tree.admit_anim_frame_requests(root);
        let surface = self.tree.surface_origin(root);
        let mut runtime = UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut self.paint,
                draw_list: &mut self.draw_list,
            },
            &mut self.controls,
        )
        .with_clock(clock);
        let batch = runtime.publish([&mut self.mount], |_, _, _, _| {})?;
        self.loopback.advance(clock.frame_epoch);
        for action in batch.actions {
            self.events
                .record_action(runtime.frame.store, &action.action);
            self.loopback.receive(
                runtime.frame.store,
                runtime.controls,
                surface,
                self.chaos,
                action,
            );
        }
        let settled =
            self.loopback
                .settle(runtime.frame.tree, runtime.frame.store, runtime.controls);
        if settled.changed_store {
            runtime.flush([&mut self.mount])?;
        }
        if settled.acknowledge(runtime.frame.tree, runtime.frame.store, runtime.controls) {
            runtime.flush([&mut self.mount])?;
        }
        Ok(runtime.finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        }))
    }

    /// A presenter can request additional frames while a delayed commit awaits settlement.
    pub fn has_pending_writes(&self) -> bool {
        self.loopback.is_pending()
    }
}

fn is_public_host(store: &DataStore, path: PathId) -> bool {
    store.origin(path) == Some(PathOrigin::Host) && !store.is_diagnostic_redacted(path)
}

fn fixtures(
    store: &mut DataStore,
    externs: &[MockExtern],
    saved: &mut FixtureOverrides,
    active: bool,
    fixture: impl Fn(&MockInput) -> Option<UiValue>,
) {
    if !active {
        for (path, value, revision) in saved.drain(..) {
            if is_public_host(store, path) && store.revision(path) == Some(revision) {
                let _ = store.set(path, value);
            }
        }
        return;
    }
    for declaration in externs {
        if let Some(path) = store.find_path(&declaration.path)
            && is_public_host(store, path)
            && let Some(value) = fixture(&declaration.input)
            && let Some(previous) = store.public_value(path).cloned()
            && store.set(path, value)
            && let Some(revision) = store.revision(path)
        {
            saved.push((path, previous, revision));
        }
    }
}
