use std::collections::HashMap;

use fret_base::{CONTROL_TAGS, ControlKind};
use fret_core::behaviors::KeepLifecycle;
use fret_core::layout::{Length, ViewportMetrics};
use fret_core::paint::{PaintOverlay, PaintOverlayContext};
use fret_core::text::TextLayoutCache;
use fret_core::{InputEvent, NodeId, PointerId, UiTree};
use fret_data::asset::{AssetBytes, AssetUri, MemoryAssetProvider};
use fret_data::frame::SurfaceFrameInput;
use fret_data::patch::{CustomPropSpec, MountDelta, MountOptions, MountedBlueprint, TagSpec};
use fret_data::{BlueprintError, DataStore, UiBlueprint, UiValue, ValueKind, parse_blueprint};
use fret_render::{DrawList, Rect};

use super::{HostedSurface, driver::suspend_surface};
use crate::hot_reload::{LiveBlueprint, ReloadOutcome};
use crate::{HostApp, SurfaceId, UiSurfaceRuntime};

const SURFACE: SurfaceId = SurfaceId(42);
const KIT_PANEL: TagSpec = TagSpec::new(
    "kit_panel",
    &[CustomPropSpec {
        name: "panel-height",
        kind: ValueKind::I64,
        required: true,
    }],
);
const SOURCE: &str = r#"
    @fret(1)

    template Main {
        if (visible) {
            kit_panel &panel {
                width: 80px
                panel-height: height
            }
        }
    }
"#;

#[derive(Default)]
struct Panels {
    heights: HashMap<NodeId, i64>,
}

impl Panels {
    fn receive(
        &mut self,
    ) -> impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta) + '_ {
        move |tree, store, mount, delta| {
            for id in &delta.removed {
                self.heights.remove(id);
            }
            for &id in delta.spawned.iter().chain(&delta.props_changed) {
                if mount.tag(id) == Some(KIT_PANEL.tag) {
                    let Some(UiValue::I64(height)) = mount.active_prop(store, id, "panel-height")
                    else {
                        panic!("expected the panel's resolved height");
                    };
                    self.heights.insert(id, height);
                    tree.node_mut(id)
                        .unwrap()
                        .edit_style(|style| style.height = Length::Px(height as f32))
                        .unwrap();
                }
            }
        }
    }
}

struct PanelOverlay {
    panel: NodeId,
    painted_height: Option<f32>,
}

impl PaintOverlay for PanelOverlay {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (node == self.panel).then_some(bounds)
    }

    fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, _: &mut DrawList) {
        self.painted_height = Some(context.bounds.height);
    }
}

fn fixture(blueprint: UiBlueprint) -> (HostedSurface, MountedBlueprint, SurfaceFrameInput, NodeId) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let height = store.key::<i64>("height");
    let visible = store.key::<bool>("visible");
    assert!(store.set_typed(height, 12));
    assert!(store.set_typed(visible, true));
    let mount = blueprint
        .compile(&[KIT_PANEL])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let panel = tree.children(root)[0];
    let ui = HostedSurface::new(tree, store, Default::default(), root);
    let input = SurfaceFrameInput::new(
        NodeId::default(),
        ViewportMetrics::new([96.0, 80.0]),
        1.0,
        0.0,
    );
    (ui, mount, input, panel)
}

#[test]
fn hosted_surface_dispatches_tracked_mounts_before_layout_and_overlay() {
    let (mut ui, mut mount, input, panel) = fixture(parse_blueprint(SOURCE).unwrap());
    let mut text = TextLayoutCache::new();
    let mut panels = Panels::default();
    ui.flush_with_mount_deltas(&mut text, [&mut mount], panels.receive())
        .unwrap();
    assert_eq!(panels.heights.get(&panel), Some(&12));
    assert_eq!(mount.take_delta(&mut ui.store), MountDelta::default());

    let height = ui.store.key::<i64>("height");
    assert!(ui.store.set_typed(height, 24));
    ui.step_with_mount_deltas(input, &mut text, [&mut mount], panels.receive())
        .unwrap();
    assert_eq!(panels.heights.get(&panel), Some(&24));
    assert_eq!(ui.tree.bounds(panel).unwrap().height, 24.0);

    let mut overlay = PanelOverlay {
        panel,
        painted_height: None,
    };
    assert!(ui.store.set_typed(height, 32));
    assert!(
        ui.step_with_overlay_and_mount_deltas(
            input,
            &mut text,
            [&mut mount],
            &mut overlay,
            panels.receive(),
        )
        .unwrap()
        .repainted
    );
    assert_eq!(overlay.painted_height, Some(32.0));

    let visible = ui.store.key::<bool>("visible");
    assert!(ui.store.set_typed(visible, false));
    ui.step_with_mount_deltas(input, &mut text, [&mut mount], panels.receive())
        .unwrap();
    assert!(panels.heights.is_empty());
    assert!(ui.tree.kind(panel).is_none());
}

struct PanelApp {
    mount: MountedBlueprint,
    panels: Panels,
    final_delta: Option<MountDelta>,
}

impl HostApp for PanelApp {
    fn frame_mounts(&mut self, id: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        (id == SURFACE).then_some(&mut self.mount).into_iter()
    }

    fn flush_surface_mounts(
        &mut self,
        id: SurfaceId,
        runtime: &mut UiSurfaceRuntime<'_>,
    ) -> Result<(), BlueprintError> {
        assert_eq!(id, SURFACE);
        runtime.flush_with_mount_deltas([&mut self.mount], self.panels.receive())
    }

    fn on_surface_destroyed(&mut self, id: SurfaceId, ui: &mut HostedSurface) {
        assert_eq!(id, SURFACE);
        assert_eq!(self.mount.root(), ui.root);
        assert!(ui.tree.kind(ui.root).is_some());
        let delta = self.mount.unmount(&mut ui.tree, &mut ui.store);
        self.panels.receive()(&mut ui.tree, &ui.store, &self.mount, &delta);
        assert!(self.final_delta.replace(delta).is_none());
    }
}

#[test]
fn app_flush_dispatches_before_input_and_after_hot_reload() {
    let blueprint = parse_blueprint(SOURCE).unwrap();
    let uri = AssetUri::new("panel.fret").unwrap();
    let mut live = LiveBlueprint::new(uri.clone(), &blueprint);
    let (mut ui, mount, input, panel) = fixture(blueprint);
    let mut text = TextLayoutCache::new();
    let mut app = PanelApp {
        mount,
        panels: Panels::default(),
        final_delta: None,
    };
    let pointer_move = InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: [4.0, 4.0],
        delta: [0.0, 0.0],
    };
    ui.prepare_input_layout(SURFACE, &pointer_move, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(ui.tree.bounds(panel).unwrap().height, 12.0);

    let mut assets = MemoryAssetProvider::default();
    let revised = SOURCE.replace("panel-height: height", "panel-height: 36");
    assets
        .insert(
            uri.as_str(),
            AssetBytes::Shared(revised.into_bytes().into()),
        )
        .unwrap();
    assert_eq!(
        live.reload(
            &mut assets,
            &mut ui.tree,
            ui.root,
            &mut ui.store,
            &mut app.mount
        )
        .unwrap(),
        ReloadOutcome::Applied
    );
    ui.step_with_app(SURFACE, input, &mut text, &mut app)
        .unwrap();
    assert_eq!(app.panels.heights.get(&panel), Some(&36));
    assert_eq!(ui.tree.bounds(panel).unwrap().height, 36.0);

    let final_delta = app.mount.unmount(&mut ui.tree, &mut ui.store);
    assert_eq!(final_delta.removed, [panel]);
    ui.flush_mounts_with_app(SURFACE, &mut text, &mut app)
        .unwrap();
    assert_eq!(app.panels.heights.get(&panel), Some(&36));
    app.panels.receive()(&mut ui.tree, &ui.store, &app.mount, &final_delta);
    assert!(app.panels.heights.is_empty());
}

#[test]
fn destroying_surface_delivers_final_mount_delta_while_owners_are_live() {
    let (mut ui, mount, _, panel) = fixture(parse_blueprint(SOURCE).unwrap());
    let mut text = TextLayoutCache::new();
    let mut app = PanelApp {
        mount,
        panels: Panels::default(),
        final_delta: None,
    };
    ui.flush_mounts_with_app(SURFACE, &mut text, &mut app)
        .unwrap();
    assert_eq!(app.panels.heights.get(&panel), Some(&12));

    let mut surfaces = HashMap::from([(SURFACE, (Box::new(ui), KeepLifecycle::Keep))]);
    let mut clipboard = Default::default();
    for lifecycle in [KeepLifecycle::Keep, KeepLifecycle::Release] {
        surfaces.get_mut(&SURFACE).unwrap().1 = lifecycle;
        suspend_surface(
            &mut app,
            &mut clipboard,
            &mut surfaces,
            (crate::HostWindowId::PRIMARY, SURFACE),
            &mut text,
        );
        assert!(app.final_delta.is_none());
        assert_eq!(app.panels.heights.get(&panel), Some(&12));
    }

    surfaces.get_mut(&SURFACE).unwrap().1 = KeepLifecycle::Destroy;
    suspend_surface(
        &mut app,
        &mut clipboard,
        &mut surfaces,
        (crate::HostWindowId::PRIMARY, SURFACE),
        &mut text,
    );
    assert!(!surfaces.contains_key(&SURFACE));
    assert!(app.panels.heights.is_empty());
    assert_eq!(app.final_delta.as_ref().unwrap().removed, [panel]);
    suspend_surface(
        &mut app,
        &mut clipboard,
        &mut surfaces,
        (crate::HostWindowId::PRIMARY, SURFACE),
        &mut text,
    );
}

#[test]
fn removing_host_slot_retires_child_mount_and_flushes_later_sibling() {
    let parent_module = parse_blueprint(
        r#"
            @fret(1)

            extern readonly show_child: Bool = "show_child"
            template Main {
                if (show_child) {
                    host_slot &child { key: "child" }
                }
                host_slot &sibling { key: "sibling" }
            }
            "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let toggle = *CONTROL_TAGS.iter().find(|tag| tag.tag == "toggle").unwrap();
    let panel_module = parse_blueprint(
        r#"
            @fret(1)

            extern readonly height: Int = "height"
            template Main {
                kit_panel {
                    width: 80px
                    panel-height: height
                }
                toggle {
                    width: 80px
                    height: 8px
                    button @part(trigger)
                }
            }
            "#,
    )
    .unwrap()
    .compile(&[KIT_PANEL, toggle])
    .unwrap();
    for child_first in [false, true] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let show_child = store.key::<bool>("show_child");
        let height = store.key::<i64>("height");
        assert!(store.set_typed(show_child, true));
        assert!(store.set_typed(height, 12));
        let mut parent = parent_module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let options = || MountOptions {
            track_changes: true,
            ..Default::default()
        };
        let mut child = panel_module
            .mount(&mut tree, &mut store, "Main", options())
            .unwrap();
        let mut sibling = panel_module
            .mount(&mut tree, &mut store, "Main", options())
            .unwrap();
        let child_panel = tree.children(child.root())[0];
        let child_toggle = tree.children(child.root())[1];
        let sibling_panel = tree.children(sibling.root())[0];
        let sibling_toggle = tree.children(sibling.root())[1];
        tree.append_child(parent.host_slot("child").unwrap(), child.root())
            .unwrap();
        tree.append_child(parent.host_slot("sibling").unwrap(), sibling.root())
            .unwrap();
        let mut ui = HostedSurface::new(tree, store, Default::default(), parent.root());
        let mut text = TextLayoutCache::new();
        let input = SurfaceFrameInput::new(ui.root, ViewportMetrics::new([96.0, 80.0]), 1.0, 0.0);
        let mut panels = Panels::default();
        for mount in [&mut child, &mut sibling] {
            ui.controls
                .attach(&mut ui.tree, &mut ui.store, mount)
                .unwrap();
        }
        ui.flush_with_mount_deltas(
            &mut text,
            [&mut parent, &mut child, &mut sibling],
            panels.receive(),
        )
        .unwrap();
        assert_eq!(panels.heights.get(&child_panel), Some(&12));
        assert_eq!(panels.heights.get(&sibling_panel), Some(&12));
        assert_eq!(
            ui.controls
                .control(child_toggle)
                .and_then(|id| ui.controls.state(id))
                .map(|state| state.spec().kind),
            Some(ControlKind::Toggle)
        );

        assert!(ui.store.set_typed(show_child, false));
        assert!(ui.store.set_typed(height, 24));
        let mounts = if child_first {
            [&mut child, &mut parent, &mut sibling]
        } else {
            [&mut parent, &mut child, &mut sibling]
        };
        ui.step_with_mount_deltas(input, &mut text, mounts, panels.receive())
            .unwrap();
        assert_eq!(child.root(), NodeId::default());
        assert!(ui.tree.kind(child_panel).is_none());
        assert!(!panels.heights.contains_key(&child_panel));
        assert_eq!(
            ui.controls
                .control(child_toggle)
                .and_then(|id| ui.controls.state(id))
                .map(|state| state.spec().kind),
            None
        );
        assert_eq!(
            ui.controls
                .control(sibling_toggle)
                .and_then(|id| ui.controls.state(id))
                .map(|state| state.spec().kind),
            Some(ControlKind::Toggle)
        );
        assert_eq!(panels.heights.get(&sibling_panel), Some(&24));
        assert_eq!(ui.tree.bounds(sibling_panel).unwrap().height, 24.0);

        ui.flush_with_mount_deltas(
            &mut text,
            [&mut parent, &mut child, &mut sibling],
            |_, _, _, delta| {
                panic!("unexpected delta after retirement: {delta:?}");
            },
        )
        .unwrap();
    }
}
