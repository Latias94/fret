use fret_core::{
    ChangeSource, EventKind, NodeId, SeatId, UiTree, layout::ViewportMetrics, paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    native::parse_native_blueprint,
    patch::{MountOptions, MountedBlueprint},
};
use fret_render::DrawList;

const SOURCE: &str = r#"@fret(1)
export enum Mode { First, Second, Third }
state mode: Mode = First
state admitted: Bool = true
action outgoing_click()
keyframes glow { from { translate-x: 0px } to { translate-x: 80px } }
keyframes outgoing { from { opacity: 1 } to { opacity: 0 } }
keyframes incoming { from { opacity: 0 } to { opacity: 1 } }
keyframes interruption { from { opacity: 1 } to { opacity: 0.25 } }
style (.glow) {
    @animation(track: "glow", frames: "glow", duration: 1000ms, curve: "linear", iterations: "infinite")
}
template Main {
    choreography flow(mode) {
        from First -> Second {
            handoff: wait-exit
            &old { play "outgoing" duration: 200ms curve: "linear" phase: exit }
            &new { play "incoming" duration: 400ms curve: "linear" }
            cue("motion/arrival") at 0ms
            cue("motion/late") at 350ms
        }
        from Second -> Third {
            &new { play "interruption" duration: 200ms curve: "linear" }
            cue("motion/interruption") at 0ms
        }
    }
    row {
        width: 240px
        height: 50px
        if (mode == "First") @key("old-branch") {
            button &old { key: "old"; width: 100px; height: 40px; class: "glow"; on click => emit outgoing_click(); }
        }
        if (mode != "First") @key("new-branch") {
            button &new { key: "new"; width: 80px; height: 40px; opacity: 0.25; }
            if (admitted) { box { key: "guard"; } }
        }
        box &steady { key: "steady"; width: 30px; height: 40px; class: "glow"; }
    }
}
"#;

struct Harness {
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    paint: PaintCache,
    draw: DrawList,
}

impl Harness {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        tree.set_cue_capacity(16);
        let mount = parse_native_blueprint(source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        Self {
            tree,
            store,
            mount,
            text: TextLayoutCache::new(),
            paint: PaintCache::new(),
            draw: DrawList::new(),
        }
    }

    fn mode(&mut self, mode: &str) {
        let path = self
            .store
            .find_path(&self.mount.namespace().qualify("mode"))
            .unwrap();
        assert!(self.store.set(path, mode.into()));
    }

    fn frame(&mut self, epoch: u64, dt: f32) -> SurfaceFrameResult {
        let input = SurfaceFrameInput::new(
            self.mount.root(),
            ViewportMetrics::new([240.0, 50.0]),
            1.0,
            dt,
        )
        .with_frame_epoch(epoch);
        SurfaceFrame {
            tree: &mut self.tree,
            store: &mut self.store,
            text: &mut self.text,
            paint_cache: &mut self.paint,
            draw_list: &mut self.draw,
        }
        .step(input, [&mut self.mount], |_| {})
        .unwrap()
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree
            .find_by_key(self.mount.root(), key)
            .unwrap_or_else(|| panic!("missing retained key {key}"))
    }

    fn opacity(&self, node: NodeId) -> f32 {
        self.tree.style(node).unwrap().opacity
    }
}

#[test]
fn wait_exit_releases_on_the_finite_clock_despite_authored_infinite_animation() {
    let mut ui = Harness::new(SOURCE);
    let old = ui.node("old");
    let steady = ui.node("steady");
    ui.frame(1, 0.05);
    let old_bounds = ui.tree.local_bounds(old).unwrap();
    let old_transform = ui.tree.transform(old).unwrap();
    assert!(ui.tree.animation_running(old));
    assert!(ui.tree.drain_cues().next().is_none());

    ui.mode("Second");
    let origin = (ChangeSource::Gamepad, SeatId(3));
    ui.tree
        .with_cue_origin(origin, |tree| ui.mount.flush(tree, &mut ui.store))
        .unwrap();
    let new = ui.node("new");
    assert!(!ui.mount.is_live_node(old));
    assert!(
        !ui.tree
            .trigger(old, &EventKind::Click, ChangeSource::Programmatic)
    );
    assert_eq!(ui.opacity(new), 0.0);

    assert!(ui.frame(2, 0.125).motion_busy);
    assert_eq!(ui.tree.local_bounds(old), Some(old_bounds));
    assert_eq!(ui.tree.local_bounds(new).unwrap().x, old_bounds.x);
    assert_eq!(ui.tree.transform(old), Some(old_transform));
    assert!(ui.tree.animation_running(steady));
    assert!(ui.tree.drain_cues().next().is_none());
    let exit = ui.opacity(old);
    let steady_sample = ui.tree.transform(steady).unwrap();
    assert!((0.35..0.4).contains(&exit));
    ui.frame(2, 0.5);
    assert_eq!(ui.opacity(old), exit);
    assert_eq!(ui.tree.transform(steady), Some(steady_sample));
    ui.frame(1, 0.5);
    assert_eq!(ui.opacity(old), exit);
    assert_eq!(ui.tree.transform(steady), Some(steady_sample));

    ui.frame(3, 0.075);
    assert!(ui.tree.kind(old).is_none());
    assert!(ui.opacity(new) < 1e-6);
    assert!(ui.tree.animation_running(steady));
    let cues: Vec<_> = ui.tree.drain_cues().collect();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].cue.0.as_str(), "motion/arrival");
    assert_eq!((cues[0].source_kind, cues[0].seat), origin);
    ui.frame(3, 0.5);
    assert!(ui.tree.drain_cues().next().is_none());
    ui.frame(4, 0.1);
    assert!((0.24..0.26).contains(&ui.opacity(new)));
}

#[test]
fn wait_exit_with_only_an_infinite_animation_opens_at_commit() {
    let source = SOURCE.replace(
        r#"&old { play "outgoing" duration: 200ms curve: "linear" phase: exit }"#,
        "",
    );
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.05);
    let old = ui.node("old");
    let steady = ui.node("steady");
    assert!(ui.tree.animation_running(old));
    ui.mode("Second");
    ui.mount.flush(&mut ui.tree, &mut ui.store).unwrap();
    assert!(ui.tree.kind(old).is_none());
    assert!(ui.tree.animation_running(steady));
    assert_eq!(
        ui.tree.drain_cues().next().unwrap().cue.0.as_str(),
        "motion/arrival"
    );
    ui.frame(2, 0.1);
    assert!((0.24..0.26).contains(&ui.opacity(ui.node("new"))));
}

#[test]
fn an_enum_expression_observes_the_selected_case_without_retriggering() {
    for expression in [
        r#"(mode == "First") ? Mode::First : Mode::Second"#,
        "match (mode) { First => Mode::First, Second | Third => Mode::Second }",
    ] {
        let source = SOURCE.replace("flow(mode)", &format!("flow({expression})"));
        let mut ui = Harness::new(&source);
        ui.frame(1, 0.05);
        assert!(ui.tree.drain_cues().next().is_none());
        ui.mode("Second");
        ui.frame(2, 0.3);
        let new = ui.node("new");
        assert!((0.24..0.26).contains(&ui.opacity(new)));
        assert_eq!(
            ui.tree.drain_cues().next().unwrap().cue.0.as_str(),
            "motion/arrival"
        );
        ui.mode("Third");
        ui.frame(3, 0.1);
        assert_eq!(ui.node("new"), new);
        assert!((0.49..0.51).contains(&ui.opacity(new)));
        assert!(ui.tree.drain_cues().next().is_none());
    }
}

#[test]
fn interrupt_blends_from_live_sample_and_reduced_motion_settles() {
    let mut ui = Harness::new(SOURCE);
    ui.frame(1, 0.0);
    ui.mode("Second");
    ui.frame(2, 0.3);
    let new = ui.node("new");
    let sampled = ui.opacity(new);
    assert!((0.24..0.26).contains(&sampled), "sample {sampled}");
    ui.tree.drain_cues().for_each(drop);
    ui.mode("Third");
    ui.mount.flush(&mut ui.tree, &mut ui.store).unwrap();
    assert_eq!(ui.opacity(new), sampled);
    let cues: Vec<_> = ui.tree.drain_cues().map(|cue| cue.cue.0).collect();
    assert_eq!(cues, ["motion/interruption"]);
    ui.tree.set_reduced_motion(true);
    ui.frame(3, 0.5);
    assert_eq!(ui.opacity(new), 0.25);
    assert!(ui.tree.drain_cues().next().is_none());
}

#[test]
fn overlap_keeps_the_outgoing_pose_only_for_its_finite_lease() {
    let source = SOURCE
        .replace("handoff: wait-exit", "handoff: overlap(300ms)")
        .replace(
            "duration: 200ms curve: \"linear\" phase: exit",
            "duration: 100ms curve: \"linear\" phase: exit",
        );
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.0);
    let old = ui.node("old");
    ui.mode("Second");
    ui.frame(2, 0.125);
    assert_eq!(ui.opacity(old), 0.0);
    assert!((0.30..0.33).contains(&ui.opacity(ui.node("new"))));
    assert_eq!(
        ui.tree.drain_cues().next().unwrap().cue.0.as_str(),
        "motion/arrival"
    );
    ui.frame(3, 0.19);
    assert!(ui.tree.kind(old).is_none());
}

#[test]
fn failed_structure_preserves_the_running_epoch_and_its_pending_cue() {
    let source = SOURCE
        .replace(
            "state admitted: Bool = true",
            "state divisor: Int = 1\nstate numerator: Int = 1",
        )
        .replace("if (admitted)", "if (numerator / divisor > 0)");
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.0);
    ui.mode("Second");
    ui.frame(2, 0.3);
    let new = ui.node("new");
    let sampled = ui.opacity(new);
    assert!((0.24..0.26).contains(&sampled));
    ui.tree.drain_cues().for_each(drop);

    let divisor = ui
        .store
        .find_path(&ui.mount.namespace().qualify("divisor"))
        .unwrap();
    ui.mode("Third");
    assert!(ui.store.set(divisor, 0.into()));
    let error = ui.mount.flush(&mut ui.tree, &mut ui.store).unwrap_err();
    assert!(error.to_string().contains("zero"), "{error}");
    assert_eq!(ui.opacity(new), sampled);
    assert!(ui.tree.drain_cues().next().is_none());

    ui.mode("Second");
    assert!(ui.store.set(divisor, 1.into()));
    ui.frame(3, 0.26);
    assert!((0.89..0.91).contains(&ui.opacity(new)));
    assert_eq!(
        ui.tree.drain_cues().next().unwrap().cue.0.as_str(),
        "motion/late"
    );
}

#[test]
fn a_reopened_site_seeds_its_new_generation_from_the_retiring_pose() {
    let source = SOURCE
        .replace("from Second -> Third", "from Second -> First")
        .replace(
            "&new { play \"interruption\"",
            "&old { play \"interruption\"",
        );
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.0);
    let old = ui.node("old");
    ui.mode("Second");
    ui.frame(2, 0.125);
    let interrupted = ui.opacity(old);
    assert!((0.35..0.4).contains(&interrupted));
    ui.mode("First");
    ui.mount.flush(&mut ui.tree, &mut ui.store).unwrap();
    let reopened = ui.node("old");
    assert_ne!(reopened, old);
    assert!(ui.tree.kind(old).is_none());
    assert_eq!(ui.opacity(reopened), interrupted);
    let cues: Vec<_> = ui.tree.drain_cues().map(|cue| cue.cue.0).collect();
    assert_eq!(cues, ["motion/interruption"]);
}

#[test]
fn a_saturated_cue_queue_retries_the_crossing_once() {
    let source = SOURCE.replace(
        "cue(\"motion/late\") at 350ms",
        "cue(\"motion/late\") at 0ms",
    );
    let mut ui = Harness::new(&source);
    ui.tree.set_cue_capacity(1);
    ui.frame(1, 0.0);
    ui.mode("Second");
    ui.frame(2, 0.21);
    let mut cues = ui.tree.drain_cues();
    assert_eq!(cues.next().unwrap().cue.0.as_str(), "motion/arrival");
    assert!(cues.next().is_none());
    drop(cues);
    ui.frame(2, 0.5);
    let mut cues = ui.tree.drain_cues();
    assert_eq!(cues.next().unwrap().cue.0.as_str(), "motion/late");
    assert!(cues.next().is_none());
    drop(cues);
    ui.frame(3, 0.5);
    assert!(ui.tree.drain_cues().next().is_none());
}
