//! Post-layout telemetry projection and a separately mounted inspection overlay.

mod telemetry;

use std::fmt;

use fret_core::{
    InputEvent, InputResponse, KeyCode, PointerButton, PointerId, Transform2d, TreeId, UiTree,
    input::{DispatchOptions, InputRoutingVerdict},
    layout::{LayoutPass, RootSizing, ViewportMetrics},
    paint::{PaintCache, extract_draw_list_unobserved},
    text::TextLayoutCache,
};
use fret_data::{
    BlueprintError, ContainerAxisProof, DataStore, SurfaceEnvironment, UiValue, parse_blueprint,
    runtime::{BundleError, BundleMountOptions, FretBundle, MountedBundle},
};
use fret_render::{Color, DrawList, Rect};

pub use telemetry::{FrameOverlay, FrameOverlayKind, InspectorSnapshot};

const SOURCE: &str = include_str!("inspector.fret");
const ENTRY: &str = "Inspector";
const OPEN: &str = "inspector_open";
const STATUS: &str = "inspector_status";
const ERROR: &str = "inspector_error";

/// Compiles the bundled v1 inspector App into portable `.fretb` bytes.
pub fn compile_inspector_package() -> Result<Vec<u8>, BlueprintError> {
    let module = parse_blueprint(SOURCE)?.compile(&[])?;
    module.fretb_bytes().map(<[u8]>::to_vec).ok_or_else(|| {
        BlueprintError::new(
            Default::default(),
            "Inspector compilation emitted no `.fretb`",
        )
    })
}

/// The inspector stores owned preview state and consumes only copied subject telemetry.
/// Its draw lists are submitted after the subject pass, with independent resources.
pub struct InspectorSession {
    open: bool,
    tree: UiTree,
    store: DataStore,
    mount: Option<MountedBundle>,
    panel_bounds: Option<Rect>,
    panel_presses: Vec<(PointerId, PointerButton)>,
    escape_held: bool,
    text: TextLayoutCache,
    paint: PaintCache,
    geometry: DrawList,
    panel: DrawList,
    snapshot: Option<InspectorSnapshot>,
    rollback: Option<String>,
}

impl fmt::Debug for InspectorSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InspectorSession")
            .field("tree", &self.tree.id())
            .field("open", &self.open)
            .field(
                "frame",
                &self.snapshot.as_ref().map(InspectorSnapshot::frame),
            )
            .finish_non_exhaustive()
    }
}

impl Default for InspectorSession {
    fn default() -> Self {
        Self::new()
    }
}

impl InspectorSession {
    pub fn new() -> Self {
        Self {
            open: false,
            tree: UiTree::new(),
            store: DataStore::new(),
            mount: None,
            panel_bounds: None,
            panel_presses: Vec::new(),
            escape_held: false,
            text: TextLayoutCache::default(),
            paint: PaintCache::default(),
            geometry: DrawList::new(),
            panel: DrawList::new(),
            snapshot: None,
            rollback: None,
        }
    }

    /// Mounts a precompiled inspector inside a fresh tree and store. The presenter
    /// supplies local fonts through [`Self::register_font_bytes`].
    pub fn from_fretb(bytes: &[u8]) -> Result<Self, BundleError> {
        Self::from_bundle(&FretBundle::from_fretb(bytes, &Default::default())?)
    }

    /// Mounts a verified inspector bundle, with fresh paths for its three inputs.
    pub fn from_bundle(bundle: &FretBundle) -> Result<Self, BundleError> {
        let mut session = Self::new();
        let paths = [
            (OPEN, false.into()),
            (STATUS, "".into()),
            (ERROR, "".into()),
        ]
        .map(|(name, value)| {
            let path = session.store.path(name);
            let _ = session.store.set(path, value);
            path
        });
        session.mount = Some(bundle.mount(
            ENTRY,
            &mut session.tree,
            &mut session.store,
            BundleMountOptions {
                extern_paths: &paths,
                ..Default::default()
            },
        )?);
        Ok(session)
    }

    pub fn register_font_bytes(&mut self, bytes: &[u8]) -> usize {
        self.text.register_font_bytes(bytes)
    }

    pub fn tree_id(&self) -> TreeId {
        self.tree.id()
    }
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if !open {
            self.panel_bounds = None;
        }
    }

    /// Call on the inspector before routing to the observed application.
    pub fn route_input(&mut self, event: InputEvent) -> Option<InputResponse> {
        match &event {
            InputEvent::KeyDown { stroke, repeat }
                if stroke.key == KeyCode::Function(12) && !stroke.modifiers.shortcut() =>
            {
                if !repeat {
                    self.set_open(!self.open);
                }
            }
            InputEvent::KeyUp { stroke }
                if stroke.key == KeyCode::Function(12) && !stroke.modifiers.shortcut() => {}
            InputEvent::KeyDown { stroke, repeat }
                if stroke.key == KeyCode::Escape
                    && (self.escape_held
                        || (!repeat && self.open && !stroke.modifiers.shortcut())) =>
            {
                if !self.escape_held {
                    self.escape_held = true;
                    self.set_open(false);
                }
            }
            InputEvent::KeyUp { stroke } if stroke.key == KeyCode::Escape && self.escape_held => {
                self.escape_held = false;
            }
            _ => return self.route_panel(event),
        }
        Some(InputResponse {
            verdict: InputRoutingVerdict::ConsumedByUi,
            consumed: true,
            ..Default::default()
        })
    }

    fn route_panel(&mut self, event: InputEvent) -> Option<InputResponse> {
        let root = self.mount.as_ref().map(MountedBundle::root);
        if let InputEvent::WindowFocus(focused) = event {
            if !focused {
                self.panel_presses.clear();
                self.escape_held = false;
            }
            if let Some(root) = root {
                let _ = self.tree.dispatch(root, event, DispatchOptions::default());
            }
            return None;
        }
        let panel = self.panel_bounds.filter(|_| self.open);
        let inside = |[x, y]: [f32; 2]| panel.is_some_and(|panel| panel.contains(x, y));
        let owns = match event {
            InputEvent::PointerDown { id, button, point } => {
                let press = (id, button);
                let already_owned = self.panel_presses.contains(&press);
                let hit = inside(point);
                if hit && !already_owned {
                    self.panel_presses.push(press);
                }
                already_owned || hit
            }
            InputEvent::PointerUp { id, button, .. } => self
                .panel_presses
                .iter()
                .position(|press| *press == (id, button))
                .is_some_and(|index| {
                    self.panel_presses.swap_remove(index);
                    true
                }),
            InputEvent::PointerCancel { id } => {
                let before = self.panel_presses.len();
                self.panel_presses.retain(|(pointer, _)| *pointer != id);
                self.panel_presses.len() < before
            }
            InputEvent::PointerMove { id, .. } => {
                self.panel_presses.iter().any(|(pointer, _)| *pointer == id)
            }
            InputEvent::Wheel { point, .. } | InputEvent::TrackpadScroll { point, .. } => {
                inside(point)
            }
            _ => false,
        };
        let root = root?;
        if !owns && (panel.is_none() || event.pointer_id().is_some()) {
            return None;
        }
        let mut response = self.tree.dispatch(root, event, DispatchOptions::default());
        if owns {
            response.consumed = true;
            if response.verdict == InputRoutingVerdict::PassToEngine {
                response.verdict = InputRoutingVerdict::ConsumedByUi;
            }
        }
        (response.consumed || response.suppressed).then_some(response)
    }

    /// Retains the latest settled snapshot. A delayed result from an older frame
    /// cannot replace the current frame's overlays.
    pub fn publish(&mut self, snapshot: InspectorSnapshot) -> bool {
        if self
            .snapshot
            .as_ref()
            .is_some_and(|old| old.frame() > snapshot.frame())
        {
            return false;
        }
        self.snapshot = Some(snapshot);
        true
    }

    /// Records a public-facing error after a rejected reload. The last good frame
    /// stays available, and the banner remains until the host confirms a reload.
    pub fn record_rollback(&mut self, message: &str) {
        self.rollback = Some(message.to_owned());
    }
    pub fn clear_rollback(&mut self) {
        self.rollback = None;
    }

    pub fn overlay_primitives(&self) -> &[FrameOverlay] {
        self.snapshot
            .as_ref()
            .filter(|_| self.open)
            .map_or(&[], InspectorSnapshot::marks)
    }

    /// Produces an independent, unbudgeted overlay pass. Draw the optional panel
    /// over `geometry`, resolving glyphs from this inspector's font cache.
    pub fn render(&mut self, scale: f32) -> InspectorPass<'_> {
        self.geometry.clear();
        self.panel.clear();
        self.panel_bounds = None;
        let Some(snapshot) = self.snapshot.as_ref() else {
            return InspectorPass {
                frame: None,
                rollback: None,
                geometry: &self.geometry,
                panel: &self.panel,
                fonts: &self.text,
            };
        };
        let viewport = snapshot.viewport();
        let frame = snapshot.frame();
        if self.open {
            for mark in snapshot.marks() {
                paint_mark(&mut self.geometry, *mark);
            }
        }
        let banner_bounds = self
            .rollback
            .as_ref()
            .filter(|_| crate::valid_rect(viewport))
            .map(|_| {
                let width = viewport.width.min(360.0);
                Rect::new(
                    viewport.x + viewport.width - width,
                    viewport.y,
                    width,
                    viewport.height.min(26.0),
                )
            });
        if let Some(bounds) = banner_bounds {
            self.geometry.push_quad(
                bounds,
                Color::from_srgb8(133, 28, 51, 255),
                Default::default(),
                1.0,
                Default::default(),
            );
        }
        if (self.open || banner_bounds.is_some()) && crate::valid_rect(viewport) {
            self.render_panel(viewport, frame, scale);
        }
        InspectorPass {
            frame: Some(frame),
            geometry: &self.geometry,
            panel: &self.panel,
            fonts: &self.text,
            rollback: banner_bounds
                .zip(self.rollback.as_deref())
                .map(|(bounds, message)| RollbackBanner { bounds, message }),
        }
    }

    fn render_panel(&mut self, viewport: Rect, frame: u64, scale: f32) {
        let Some(mount) = &mut self.mount else { return };
        let (count, tail) = self.snapshot.as_ref().map_or((0, ""), |snapshot| {
            (
                snapshot.marks().len(),
                if snapshot.truncated() {
                    " (truncated)"
                } else {
                    ""
                },
            )
        });
        let status = format!("Frame {frame} · {count} marks{tail}");
        for (name, value) in [
            (OPEN, UiValue::Bool(self.open)),
            (STATUS, UiValue::from(status.as_str())),
            (
                ERROR,
                UiValue::from(self.rollback.as_deref().unwrap_or_default()),
            ),
        ] {
            let path = self.store.path(name);
            let _ = self.store.set(path, value);
        }
        let metrics = ViewportMetrics::new([viewport.width, viewport.height]);
        mount.set_surface_environment(SurfaceEnvironment::new(metrics, 1.0, scale));
        if mount.flush(&mut self.tree, &mut self.store).is_err() {
            return;
        }
        let root = mount.root();
        if self
            .tree
            .node_mut(root)
            .and_then(|mut node| {
                node.set_transform(Transform2d {
                    translate: [viewport.x, viewport.y],
                    ..Default::default()
                })
            })
            .is_err()
        {
            return;
        }
        self.tree.layout(
            LayoutPass::new(metrics)
                .for_root(root, RootSizing::Surface)
                .with_text(&mut self.text, scale),
        );
        self.panel_bounds = mount
            .named_node("panel")
            .filter(|&node| self.tree.is_available(node))
            .and_then(|node| self.tree.visual_bounds(node));
        extract_draw_list_unobserved(
            &self.tree,
            root,
            &mut self.text,
            &mut self.paint,
            scale,
            &mut self.panel,
        );
    }
}

#[derive(Debug)]
pub struct InspectorPass<'a> {
    pub frame: Option<u64>,
    pub rollback: Option<RollbackBanner<'a>>,
    pub geometry: &'a DrawList,
    pub panel: &'a DrawList,
    /// Font resolver for the panel stream.
    pub fonts: &'a TextLayoutCache,
}

#[derive(Debug)]
pub struct RollbackBanner<'a> {
    pub bounds: Rect,
    pub message: &'a str,
}

fn stroke(out: &mut DrawList, rect: Rect, color: Color) {
    let width = 1.0_f32.min(rect.width);
    let height = 1.0_f32.min(rect.height);
    for edge in [
        Rect::new(rect.x, rect.y, rect.width, height),
        Rect::new(rect.x, rect.y + rect.height - height, rect.width, height),
        Rect::new(rect.x, rect.y, width, rect.height),
        Rect::new(rect.x + rect.width - width, rect.y, width, rect.height),
    ] {
        out.push_quad(edge, color, Default::default(), 1.0, Default::default());
    }
}

fn paint_mark(out: &mut DrawList, mark: FrameOverlay) {
    let rect = mark.bounds;
    let color = mark.kind.color();
    if mark.kind == FrameOverlayKind::AlphaHit {
        out.push_quad(
            rect,
            color.modulate_alpha(0.4),
            Default::default(),
            1.0,
            Default::default(),
        );
    } else {
        stroke(out, rect, color);
    }
    if let FrameOverlayKind::Container(axes) = mark.kind {
        let [width, height] = [1.0_f32.min(rect.width), 1.0_f32.min(rect.height)];
        let cross = [
            (
                axes != ContainerAxisProof::Block,
                Rect::new(
                    rect.x,
                    rect.y + (rect.height - height) / 2.0,
                    rect.width,
                    height,
                ),
            ),
            (
                axes != ContainerAxisProof::Inline,
                Rect::new(
                    rect.x + (rect.width - width) / 2.0,
                    rect.y,
                    width,
                    rect.height,
                ),
            ),
        ];
        for (enabled, axis) in cross {
            if enabled {
                out.push_quad(axis, color, Default::default(), 1.0, Default::default());
            }
        }
    }
}
