use crate::fixture::find_by_key;

use std::time::Duration;

use fret_base::{BaseRuntime, CONTROL_TAGS, WriteOutcome};
use fret_core::{
    FocusMode, FocusOnPointer, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle,
    PointerButton, PointerId, TreeError, UiTree,
    behaviors::{Interaction, Layer, LayerKind},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    ActionPermission, BlueprintDraft, DataStore, MountId, SandboxLimit, SandboxPolicy,
    ValidationKind, parse_blueprint,
    patch::{EnvironmentScope, MountOptions, MountedBlueprint},
    runtime::{BundleError, BundleMountOptions, FretBundle},
};

const SOURCE: &str = r#"
@fret(1)
action held() = "held"
export component Main() {
    col(w: 220px, h: 220px) {
        hold_button(hold_duration: 80ms) {
            on press => emit held()
            row(key: "first", w: 90px, h: 30px) as export part trigger
        }
        hold_button(hold_duration: 80ms) {
            on press => emit held()
            row(key: "second", w: 90px, h: 30px) as export part trigger
        }
    }
}
"#;

const DIALOGS: &str = r#"
@fret(1)
extern first_open: Bool
extern second_open: Bool
export component Main() {
    col(w: 220px, h: 220px, hit: .passthrough) {
        dialog(key: "first", open <=> first_open, dismiss_on_backdrop: true) {
            row(w: 75px, h: 55px, key: "first-panel") as export part content
        }
        dialog(key: "second", open <=> second_open) {
            row(w: 75px, h: 55px, key: "second-panel") as export part content
        }
    }
}
"#;

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    surface: NodeId,
}

impl Scene {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        Self {
            tree,
            store: DataStore::new(),
            base: BaseRuntime::default(),
            surface,
        }
    }

    fn mount(&mut self, id: &str) -> MountedBlueprint {
        self.mount_source(id, SOURCE)
    }

    fn mount_source(&mut self, id: &str, source: &str) -> MountedBlueprint {
        let namespace = MountId(id.into());
        let mut policy = SandboxPolicy::for_mount(namespace.clone());
        policy.limits.max_overlays = 1;
        policy.limits.max_timers = 1;
        policy.allow_action(namespace.qualify("held"), ActionPermission::default());
        for path in ["first_open", "second_open"] {
            policy.allow_read(path).allow_write(path);
        }
        let mount = BlueprintDraft::new(parse_blueprint(source).unwrap())
            .mount_with_tags(
                &mut self.tree,
                &mut self.store,
                "Main",
                MountOptions {
                    namespace: Some(namespace),
                    track_changes: true,
                    environment: EnvironmentScope::Shared(self.surface),
                    ..Default::default()
                },
                &policy,
                CONTROL_TAGS,
            )
            .unwrap();
        self.tree.append_child(self.surface, mount.root()).unwrap();
        self.base
            .attach(&mut self.tree, &mut self.store, &mount)
            .unwrap();
        mount
    }

    fn node(&self, mount: &MountedBlueprint, key: &str) -> NodeId {
        find_by_key(&self.tree, &self.store, mount, mount.root(), key).unwrap()
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([640.0, 360.0])));
    }

    fn point(&self, node: NodeId) -> [f32; 2] {
        let r = self.tree.visual_bounds(node).unwrap();
        [r.x + r.width / 2.0, r.y + r.height / 2.0]
    }

    fn input(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.surface,
            event,
            Default::default(),
        );
    }

    fn key(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        self.input(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.input(InputEvent::KeyUp { stroke });
    }

    fn pointer(&mut self, id: PointerId, point: [f32; 2], down: bool) {
        let button = PointerButton::Primary;
        self.input(if down {
            InputEvent::PointerDown { id, point, button }
        } else {
            InputEvent::PointerUp { id, point, button }
        });
    }

    fn modal(&mut self, owner: NodeId) -> Layer {
        let root = self
            .tree
            .spawn_child(
                owner,
                NodeKind::Box,
                NodeStyle::default().with(|s| {
                    s.focus_mode = FocusMode::All;
                }),
            )
            .unwrap();
        Layer::new(root, LayerKind::Modal).with(|layer| {
            layer.dismiss_on_escape = true;
            layer.dismiss_on_backdrop = true;
            layer.initial_focus_or_root = true;
        })
    }
}

#[test]
fn restricted_mounts_share_a_surface_without_sharing_modal_input_or_overlay_slots() {
    let mut ui = Scene::new();
    let bundle = FretBundle::compile_single_module(SOURCE).unwrap();
    let namespaces = ["mod.a", "mod.b"].map(|id| MountId(id.into()));
    let policies = namespaces.each_ref().map(|namespace| {
        let mut policy = SandboxPolicy::for_mount(namespace.clone());
        policy.limits.max_overlays = 1;
        policy.limits.max_timers = 1;
        policy.allow_action(namespace.qualify("held"), ActionPermission::default());
        policy
    });
    let surface = ui.surface;
    let options = |index| BundleMountOptions {
        parent: Some(surface),
        tags: CONTROL_TAGS,
        actions: &["held"],
        sandbox: Some(&policies[index]),
        namespace: Some(&namespaces[index]),
        capture_properties: true,
        ..Default::default()
    };
    let mount = |ui: &mut Scene, index| {
        let mount = bundle
            .mount("Main", &mut ui.tree, &mut ui.store, options(index))
            .unwrap();
        ui.base
            .attach_bundle(&mut ui.tree, &mut ui.store, &mount)
            .unwrap();
        mount
    };
    let [mut a, b] = [0, 1].map(|index| mount(&mut ui, index));
    let [a_first, b_first] =
        [&a, &b].map(|mount| ui.tree.find_by_key(mount.root(), "first").unwrap());
    let [a_modal, a_extra, b_modal] = [a.root(), a.root(), b.root()].map(|root| ui.modal(root));
    ui.layout();
    assert!(ui.tree.set_focus_in(ui.surface, b_first));
    ui.tree.open_layer(ui.surface, a_modal).unwrap();
    assert_eq!(
        ui.tree.open_layer(ui.surface, a_extra),
        Err(TreeError::MountOverlayLimit(1))
    );
    let mut tighter = policies[0].clone();
    tighter.limits.max_overlays = 0;
    let error = a
        .reload(
            &bundle,
            "Main",
            &mut ui.tree,
            &mut ui.store,
            BundleMountOptions {
                sandbox: Some(&tighter),
                ..options(0)
            },
        )
        .unwrap_err();
    let BundleError::Sandbox(issue) = error else {
        panic!("expected a sandbox admission failure, got {error}");
    };
    assert_eq!(issue.kind, ValidationKind::Limit(SandboxLimit::Overlays));
    assert!(ui.tree.layers().contains(a_modal.root));
    assert_eq!(ui.tree.focused(), Some(b_first));
    assert!(
        ui.tree
            .can_interact_in(ui.surface, b_first, Interaction::Activate)
    );
    assert!(
        !ui.tree
            .can_interact_in(ui.surface, a_first, Interaction::Activate)
    );
    ui.layout();
    assert_eq!(
        ui.tree.hit_test(ui.surface, ui.point(b_first)),
        Some(b_first)
    );
    assert_ne!(
        ui.tree.hit_test(ui.surface, ui.point(a_first)),
        Some(a_first)
    );
    ui.key(KeyCode::Escape);
    assert!(ui.tree.drain_dismiss_attempts().next().is_none());
    let b_point = ui.point(b_first);
    ui.pointer(PointerId::Mouse, b_point, true);
    ui.pointer(PointerId::Mouse, b_point, false);
    assert!(ui.tree.drain_dismiss_attempts().next().is_none());

    ui.tree.open_layer(ui.surface, b_modal).unwrap();
    assert!(ui.tree.set_focus_in(ui.surface, a_modal.root));
    ui.key(KeyCode::Escape);
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].root, a_modal.root);
    ui.tree.set_exit_transition(a_modal.root, true);
    assert!(ui.tree.resolve_dismiss_attempt(attempts[0], true));
    assert!(ui.tree.layers().contains(b_modal.root));
    assert!(ui.tree.layers().contains(a_modal.root));
    assert_eq!(ui.tree.active_modal_for(ui.surface, a_first), None);
    assert_eq!(
        ui.tree.open_layer(ui.surface, a_extra),
        Err(TreeError::MountOverlayLimit(1))
    );
    ui.tree.finish_exit_transition(a_modal.root);
    let _ = ui.tree.tick_animations_for_frame(1, 0.016);
    ui.tree.open_layer(ui.surface, a_extra).unwrap();

    let global = ui.modal(ui.surface);
    ui.tree.open_layer(ui.surface, global).unwrap();
    assert!(
        !ui.tree
            .can_interact_in(ui.surface, b_modal.root, Interaction::Activate)
    );
    assert_eq!(
        ui.tree.active_modal_for(ui.surface, b_modal.root),
        Some(global)
    );
    assert!(ui.tree.close_layer(global.root));

    ui.base
        .unmount_bundle(&mut ui.tree, &mut ui.store, a)
        .unwrap();
    assert!(!ui.tree.layers().contains(a_extra.root));
    assert!(ui.tree.layers().contains(b_modal.root));
    let remount = mount(&mut ui, 0);
    let fresh = ui.modal(remount.root());
    ui.tree.open_layer(ui.surface, fresh).unwrap();
}

#[test]
fn hold_timers_are_admitted_per_mount_and_released_on_cancel_and_retirement() {
    let mut ui = Scene::new();
    let [mut a, b] = ["mod.a", "mod.b"].map(|id| ui.mount(id));
    let [a_first, b_first] = [&a, &b].map(|mount| ui.node(mount, "first"));
    let a_second = ui.node(&a, "second");
    for node in [a_first, a_second, b_first] {
        ui.tree
            .set_focus_on_pointer(node, FocusOnPointer::KeepPrior);
    }
    ui.layout();
    let [a_point, alternate_point, b_point] = [a_first, a_second, b_first].map(|id| ui.point(id));
    let [a_pointer, b_pointer, denied_pointer] = [1, 2, 3].map(PointerId::Touch);
    ui.pointer(a_pointer, a_point, true);
    assert!(matches!(
        ui.tree.reserve_mount_timer(a_second),
        Err(TreeError::MountTimerLimit(1))
    ));
    ui.pointer(denied_pointer, alternate_point, true);
    ui.pointer(b_pointer, b_point, true);
    assert!(matches!(
        ui.tree.reserve_mount_timer(b_first),
        Err(TreeError::MountTimerLimit(1))
    ));
    ui.input(InputEvent::PointerCancel { id: a_pointer });
    drop(ui.tree.reserve_mount_timer(a_second).unwrap().unwrap());
    ui.pointer(denied_pointer, alternate_point, false);
    ui.pointer(denied_pointer, alternate_point, true);
    assert!(matches!(
        ui.tree.reserve_mount_timer(a_first),
        Err(TreeError::MountTimerLimit(1))
    ));

    let delta = a.unmount(&mut ui.tree, &mut ui.store);
    ui.base.reconcile(&mut ui.tree, &mut ui.store, &a, &delta);
    let replacement = ui.mount("mod.a");
    drop(
        ui.tree
            .reserve_mount_timer(replacement.root())
            .unwrap()
            .unwrap(),
    );
    assert!(matches!(
        ui.tree.reserve_mount_timer(b_first),
        Err(TreeError::MountTimerLimit(1))
    ));
    for frame in 1..=2 {
        ui.base.advance(
            &mut ui.tree,
            &mut ui.store,
            frame,
            Duration::from_millis(50),
        );
    }
    assert_eq!(
        ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .actions
            .len(),
        1
    );
    ui.pointer(b_pointer, b_point, false);
    assert!(ui.tree.reserve_mount_timer(b_first).is_ok());
}

#[test]
fn base_dialog_honors_overlay_admission_and_routes_local_backdrop_dismissal() {
    let mut ui = Scene::new();
    let first_open = ui.store.path("first_open");
    let second_open = ui.store.path("second_open");
    assert!(ui.store.set(first_open, true.into()));
    assert!(ui.store.set(second_open, true.into()));
    let mut mount = ui.mount_source("mod.dialogs", DIALOGS);
    let [first, second] =
        ["first", "second"].map(|key| ui.base.control(ui.node(&mount, key)).unwrap());
    let [first_panel, second_panel] =
        ["first-panel", "second-panel"].map(|key| ui.node(&mount, key));
    ui.layout();
    assert!(ui.base.overlay_state(&ui.tree, first).unwrap().presented);
    assert!(!ui.base.overlay_state(&ui.tree, second).unwrap().presented);
    assert!(ui.tree.layers().is_layer_root(second_panel));
    assert!(ui.tree.layers().contains(first_panel));
    let bounds = ui.tree.visual_bounds(mount.root()).unwrap();
    let backdrop = [bounds.x + 3.0, bounds.y + 3.0];
    assert_eq!(ui.tree.hit_test(ui.surface, backdrop), None);
    ui.pointer(PointerId::Mouse, backdrop, true);
    ui.pointer(PointerId::Mouse, backdrop, false);
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let edit = actions
        .iter()
        .find_map(|action| ui.base.edit_key_for_action(action))
        .expect("backdrop dismissal should request a port write");
    assert_eq!(edit.control, first);
    assert!(ui.store.set(first_open, false.into()));
    let revision = ui.store.revision(first_open).unwrap();
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Accepted {
            canonical: false.into(),
            revision,
        },
    ));
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut mount)
        .unwrap();
    assert!(!ui.tree.layers().contains(first_panel));

    // Change the denied request explicitly after the slot has been released.
    for open in [false, true] {
        assert!(ui.store.set(second_open, open.into()));
        ui.base
            .flush(&mut ui.tree, &mut ui.store, &mut mount)
            .unwrap();
    }
    assert!(ui.base.overlay_state(&ui.tree, second).unwrap().presented);
}

#[test]
fn dropping_a_restricted_mount_revokes_its_layer_and_timer_admission() {
    let mut ui = Scene::new();
    let mount = ui.mount("mod.retired");
    let first = ui.node(&mount, "first");
    let root = mount.root();
    let modal = ui.modal(root);
    let timer = ui.tree.reserve_mount_timer(first).unwrap().unwrap();
    ui.tree.open_layer(ui.surface, modal).unwrap();
    drop(mount);
    assert!(!ui.tree.interaction_mount_live(first));
    assert!(matches!(
        ui.tree.reserve_mount_timer(first),
        Err(TreeError::MountRetired)
    ));
    let _ = ui.tree.tick_animations_for_frame(1, 0.0);
    assert!(!ui.tree.layers().contains(modal.root));
    assert!(ui.tree.remove_subtree(root));

    let fresh = ui.mount("mod.retired");
    let fresh_first = ui.node(&fresh, "first");
    let fresh_timer = ui.tree.reserve_mount_timer(fresh_first).unwrap().unwrap();
    drop(timer);
    assert!(matches!(
        ui.tree.reserve_mount_timer(fresh_first),
        Err(TreeError::MountTimerLimit(1))
    ));
    drop(fresh_timer);
    assert!(ui.tree.reserve_mount_timer(fresh_first).is_ok());
}
