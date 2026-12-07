use fret_core::{EditPhase, PointerButton, PointerId, UiTree, UiValue, input::PointerPhase};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{CustomTagSpec, MountDelta, MountOptions, MountedBlueprint, patch_blueprint},
};

#[path = "../../fret-canvas/tests/custom_control_cookbook.rs"]
mod cookbook;

use cookbook::{
    Timeline,
    fixture::{START, Scene},
};

const SOURCE: &str = r#"
    @fret(1)

    extern key_time: Number = "key_time"
    template Timeline {
        timeline &track {
            key: "track"
            width: 200px
            height: 100px
            bg: #202630
        }
    }
"#;
const TAG: CustomTagSpec = CustomTagSpec::new("timeline", &[]);
const PRIMARY: PointerButton = PointerButton::Primary;

fn receive(scene: &mut Scene, mount: &MountedBlueprint, delta: &MountDelta) {
    let tracks = delta
        .spawned
        .iter()
        .copied()
        .filter(|&node| mount.tag(node) == Some(TAG.tag));
    scene.timeline.reconcile(
        &mut scene.tree,
        &delta.removed,
        &delta.sessions_reset,
        tracks,
    );
}

fn mounted_scene() -> (Scene, DataStore, MountedBlueprint) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("key_time");
    assert!(store.set(path, START.into()));
    let timeline = Timeline::new(&tree, path, START);
    let mount = parse_blueprint(SOURCE)
        .unwrap()
        .compile(&[TAG])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Timeline",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let track = tree.find_by_key(mount.root(), "track").unwrap();
    let mut scene = Scene::new(tree, mount.root(), track, timeline);
    let delta = mount.take_delta(&mut store);
    assert!(delta.spawned.contains(&track));
    receive(&mut scene, &mount, &delta);
    (scene, store, mount)
}

fn settle(scene: &mut Scene, store: &mut DataStore) -> Vec<EditPhase> {
    let actions = store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let phases = scene.settle(actions);
    let path = store.path("key_time");
    let _ = store.set(path, scene.time.into());
    phases
}

fn begin_drag(scene: &mut Scene, store: &mut DataStore) -> [f32; 2] {
    let [x, y] = scene.key_point();
    assert!(scene.send(PointerPhase::Down(PRIMARY), [x, y]));
    assert!(scene.send(PointerPhase::Move([20.0, 0.0]), [x + 20.0, y]));
    assert_eq!(settle(scene, store), [EditPhase::Begin, EditPhase::Live]);
    [x, y]
}

#[test]
fn mount_reload_preserves_navigation_capture_and_the_live_undo_transaction() {
    let (mut scene, mut store, mut mount) = mounted_scene();
    let pivot = scene.key_point();
    assert!(scene.send(PointerPhase::Wheel([0.0, 40.0], Default::default()), pivot));
    assert!(scene.send(PointerPhase::Wheel([12.0, 0.0], Default::default()), pivot));
    let [x, y] = begin_drag(&mut scene, &mut store);
    let view = scene.view().unwrap();
    let (zoom, center) = (view.zoom(), view.center());
    let capture = scene.tree.pointer_capture(PointerId::Mouse).unwrap();
    let live_time = scene.time;

    let revised = SOURCE.replace("#202630", "#303547");
    patch_blueprint(
        &mut scene.tree,
        &mut store,
        &mut mount,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    let delta = mount.take_delta(&mut store);
    assert!(delta.props_changed.contains(&scene.track));
    assert!(delta.sessions_reset.is_empty());
    receive(&mut scene, &mount, &delta);
    scene.layout();
    assert_eq!(
        scene.tree.find_by_key(scene.root, "track"),
        Some(scene.track)
    );
    assert_eq!(scene.tree.pointer_capture(PointerId::Mouse), Some(capture));
    let view = scene.view().unwrap();
    assert_eq!((view.zoom(), view.center()), (zoom, center));
    assert_eq!(
        store
            .get(store.find_path("key_time").unwrap())
            .and_then(UiValue::as_f64),
        Some(live_time)
    );

    assert!(scene.send(PointerPhase::Up(PRIMARY), [x + 36.0, y]));
    assert_eq!(settle(&mut scene, &mut store), [EditPhase::Commit]);
    assert!((scene.time - (START + 36.0 / zoom)).abs() < 1e-5);
    assert_eq!(scene.undo, [(START, scene.time)]);
    assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
}

#[test]
fn mount_unmount_retires_the_track_and_cancels_the_live_document_edit() {
    let (mut scene, mut store, mut mount) = mounted_scene();
    let [x, y] = begin_drag(&mut scene, &mut store);
    assert_eq!(scene.time, START + 20.0);

    let delta = mount.unmount(&mut scene.tree, &mut store);
    assert!(delta.removed.contains(&scene.track));
    receive(&mut scene, &mount, &delta);
    assert!(scene.view().is_none());
    assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(settle(&mut scene, &mut store), [EditPhase::Cancel]);
    assert_eq!(scene.time, START);
    assert!(scene.undo.is_empty());
    assert!(!scene.send(PointerPhase::Up(PRIMARY), [x + 20.0, y]));
    assert!(settle(&mut scene, &mut store).is_empty());
}

#[test]
fn mount_reset_cancels_the_gesture_on_the_retained_track() {
    let (mut scene, mut store, mut mount) = mounted_scene();
    let [x, y] = begin_drag(&mut scene, &mut store);
    mount.hard_reset_state(&mut scene.tree, &mut store).unwrap();
    let delta = mount.take_delta(&mut store);
    assert!(delta.sessions_reset.contains(&scene.track));
    receive(&mut scene, &mount, &delta);
    assert!(scene.view().is_some());
    assert!(scene.tree.pointer_capture(PointerId::Mouse).is_none());
    assert_eq!(settle(&mut scene, &mut store), [EditPhase::Cancel]);
    assert_eq!(scene.time, START);
    assert!(!scene.send(PointerPhase::Up(PRIMARY), [x + 20.0, y]));
    assert!(settle(&mut scene, &mut store).is_empty());
    assert!(scene.undo.is_empty());
}
