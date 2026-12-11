use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{
    ChangeSource, EventKind, NodeId, SeatId, UiAction, UiTree, layout::ViewportMetrics,
    paint::PaintCache, text::TextLayoutCache,
};
use fret_data::{
    DataStore, PathId, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    runtime::{BundleMountOptions, FretBundle, MountedBundle},
};
use fret_loader::MountProfile;
use fret_render::DrawList;

const SOURCE: &str = r#"@fret(1)
export enum Mode { First, Second, Third }
extern readonly mode: Mode = "mode"
extern readonly admitted: Bool = "admitted"
action outgoing_click() = "outgoing_click"
action started() = "started"
action finished() = "finished"
keyframes glow { from { x: 0px } to { x: 80px } }
keyframes outgoing { from { opacity: 1 } to { opacity: 0 } }
keyframes incoming { from { opacity: 0 } to { opacity: 1 } }
keyframes interruption { from { opacity: 1 } to { opacity: 0.25 } }
export component Main() {
    choreography flow(mode) {
        from .First -> .Second {
            handoff: .wait_exit
            &old { play outgoing duration: 200ms curve: .linear phase: .exit }
            &new { play incoming duration: 400ms curve: .linear }
            cue("motion/arrival") at 0ms
            cue("motion/late") at 350ms
        }
        from .Second -> .Third {
            &new { play interruption duration: 200ms curve: .linear }
            cue("motion/interruption") at 0ms
        }
    }
    row &surface(w: 240px, h: 50px) {
        if mode == .First {
            button &old(w: 100px, h: 40px) @animation(frames: glow, track: "glow", duration: 1s, curve: .linear, iterations: .infinite) {
                on press => emit outgoing_click()
            }
        }
        if mode != .First {
            button &new(w: 80px, h: 40px, opacity: 0.25)
            if admitted { frame &guard }
        }
        frame &steady(w: 30px, h: 40px)
            @animation(frames: glow, track: "glow", duration: 1s, curve: .linear, iterations: .infinite)
    }
}
"#;

fn package(source: &str) -> FretBundle {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[package]\nname = 'motion_app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n[assets]\ninclude = ['assets/motion/*.wav']\n");
    fs.insert_text("main.fret", source);
    for (sample, name) in ["arrival", "late", "interruption", "unrelated"]
        .into_iter()
        .enumerate()
    {
        // Mono 16-bit PCM with one sample. Distinct samples give each cue its own asset ID.
        let mut wave = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0".to_vec();
        wave.extend((sample as i16).to_le_bytes());
        fs.insert_bytes(format!("assets/motion/{name}.wav"), wave);
    }
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    let bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    FretBundle::from_fretb(&bytes, &MountProfile::default()).unwrap()
}

struct Harness {
    tree: UiTree,
    store: DataStore,
    mount: MountedBundle,
    mode: PathId,
    admitted: PathId,
    text: TextLayoutCache,
    paint: PaintCache,
    draw: DrawList,
}

fn options(paths: &[PathId]) -> BundleMountOptions<'_> {
    BundleMountOptions {
        extern_paths: paths,
        actions: &["outgoing_click", "started", "finished"],
        ..Default::default()
    }
}

impl Harness {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        tree.set_cue_capacity(16);
        let mode = store.path("mode");
        let admitted = store.path("admitted");
        assert!(store.set(mode, UiValue::U64(0)));
        assert!(store.set(admitted, UiValue::Bool(true)));
        let mount = package(source)
            .mount("Main", &mut tree, &mut store, options(&[mode, admitted]))
            .unwrap();
        Self {
            tree,
            store,
            mount,
            mode,
            admitted,
            text: TextLayoutCache::new(),
            paint: PaintCache::new(),
            draw: DrawList::new(),
        }
    }

    fn mode(&mut self, mode: &str) {
        let ordinal = match mode {
            "First" => 0,
            "Second" => 1,
            "Third" => 2,
            _ => panic!("unknown Mode {mode}"),
        };
        let _ = self.store.set(self.mode, UiValue::U64(ordinal));
    }

    fn reload(&mut self, source: &str) {
        self.mount
            .reload(
                &package(source),
                "Main",
                &mut self.tree,
                &mut self.store,
                options(&[self.mode, self.admitted]),
            )
            .unwrap();
    }

    fn frame(&mut self, epoch: u64, dt: f32) -> SurfaceFrameResult {
        self.mount.flush(&mut self.tree, &mut self.store).unwrap();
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
        .finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        })
    }

    fn node(&self, handle: &str) -> NodeId {
        self.mount
            .named_node(handle)
            .unwrap_or_else(|| panic!("missing retained handle {handle}"))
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
    let old_bounds = ui
        .tree
        .bounds(old)
        .expect("the outgoing node must occupy its initial layout slot");
    let old_transform = ui.tree.transform(old).unwrap();
    assert!(ui.tree.animation_running(old));
    assert!(ui.tree.drain_cues().next().is_none());

    ui.mode("Second");
    let origin = (ChangeSource::Gamepad, SeatId(3));
    ui.tree
        .with_cue_origin(origin, |tree| ui.mount.flush(tree, &mut ui.store))
        .unwrap();
    let new = ui.node("new");
    assert!(ui.tree.is_exiting_snapshot(old));
    assert!(
        !ui.tree
            .trigger(old, &EventKind::Click, ChangeSource::Programmatic)
    );
    assert_eq!(ui.opacity(new), 0.0);

    assert!(ui.frame(2, 0.125).motion_busy);
    assert_eq!(ui.tree.bounds(old), Some(old_bounds));
    assert_eq!(ui.tree.bounds(new).unwrap().x, old_bounds.x);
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
        r#"&old { play outgoing duration: 200ms curve: .linear phase: .exit }"#,
        "",
    );
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.05);
    let old = ui.node("old");
    let steady = ui.node("steady");
    assert!(ui.tree.animation_running(old));
    ui.mode("Second");
    ui.mount.flush(&mut ui.tree, &mut ui.store).unwrap();
    assert!(!ui.tree.is_exiting_snapshot(old));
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
        r#"(mode == .First) ? Mode::First : Mode::Second"#,
        "match mode { .First => Mode::First, .Second | .Third => Mode::Second }",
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
        .replace("handoff: .wait_exit", "handoff: .overlap(300ms)")
        .replace(
            "duration: 200ms curve: .linear phase: .exit",
            "duration: 100ms curve: .linear phase: .exit",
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
fn failed_reload_preserves_the_running_epoch_and_its_pending_cue() {
    let mut ui = Harness::new(SOURCE);
    ui.frame(1, 0.0);
    ui.mode("Second");
    ui.frame(2, 0.3);
    let new = ui.node("new");
    let sampled = ui.opacity(new);
    assert!((0.24..0.26).contains(&sampled));
    ui.tree.drain_cues().for_each(drop);

    let replacement = package(&SOURCE.replace("component Main()", "component Other()"));
    let error = ui
        .mount
        .reload(
            &replacement,
            "Main",
            &mut ui.tree,
            &mut ui.store,
            options(&[ui.mode, ui.admitted]),
        )
        .unwrap_err();
    assert_eq!(error.diagnostic_code(), "E408");
    assert_eq!(ui.opacity(new), sampled);
    assert!(ui.tree.drain_cues().next().is_none());

    ui.frame(3, 0.26);
    assert!((0.89..0.91).contains(&ui.opacity(new)));
    assert_eq!(
        ui.tree.drain_cues().next().unwrap().cue.0.as_str(),
        "motion/late"
    );
}

#[test]
fn unrelated_reload_preserves_the_running_handoff_and_its_pending_markers() {
    let source = SOURCE
        .replace(
            "keyframes outgoing { from { opacity: 1 } to { opacity: 0 } }",
            r#"keyframes outgoing { from { opacity: 1; emit started() } to { opacity: 0 } }"#,
        )
        .replace(
            "keyframes incoming { from { opacity: 0 } to { opacity: 1 } }",
            r#"keyframes incoming { from { opacity: 0 } to { opacity: 1; emit finished() } }"#,
        );
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.0);
    let old = ui.node("old");
    let old_bounds = ui
        .tree
        .bounds(old)
        .expect("the outgoing node must occupy its initial layout slot");
    ui.mode("Second");
    let origin = (ChangeSource::Gamepad, SeatId(3));
    ui.tree
        .with_cue_origin(origin, |tree| ui.mount.flush(tree, &mut ui.store))
        .unwrap();
    assert!(
        matches!(ui.tree.drain_actions().next(), Some(UiAction::Trigger { source, action, source_kind, seat, .. })
        if source == old && ui.store.action_interner().resolve(action) == Some("started") && (source_kind, seat) == origin)
    );
    ui.frame(2, 0.125);
    let new = ui.node("new");
    let exit_sample = ui.opacity(old);
    assert!((0.35..0.4).contains(&exit_sample));
    assert!(ui.tree.drain_cues().next().is_none());

    let revised = source.replace(
        "from .First -> .Second {",
        r#"from .Third -> .First {
            &steady { transition .opacity duration: 80ms curve: .linear }
            cue("motion/unrelated") at 0ms
        }
        from .First -> .Second {"#,
    );
    ui.reload(&revised);
    assert_eq!(ui.node("new"), new);
    assert_eq!(ui.tree.bounds(old), Some(old_bounds));
    assert!(ui.tree.is_exiting_snapshot(old));
    assert_eq!(ui.opacity(old), exit_sample);
    assert_eq!(ui.opacity(new), 0.0);
    assert!(ui.tree.drain_cues().next().is_none());

    ui.frame(3, 0.1);
    assert!(ui.tree.kind(old).is_none());
    assert!((0.06..0.07).contains(&ui.opacity(new)));
    let arrival: Vec<_> = ui.tree.drain_cues().collect();
    assert_eq!(arrival.len(), 1);
    assert_eq!(arrival[0].cue.0, "motion/arrival");
    assert_eq!((arrival[0].source_kind, arrival[0].seat), origin);

    ui.frame(4, 0.4);
    assert_eq!(ui.opacity(new), 0.25);
    let cues: Vec<_> = ui.tree.drain_cues().collect();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].cue.0, "motion/late");
    assert_eq!((cues[0].source_kind, cues[0].seat), origin);
    assert!(
        matches!(ui.tree.drain_actions().next(), Some(UiAction::Trigger { source, action, source_kind, seat, .. })
        if source == new && ui.store.action_interner().resolve(action) == Some("finished") && (source_kind, seat) == origin)
    );
    ui.frame(5, 0.2);
    assert!(ui.tree.drain_cues().next().is_none());
}

#[test]
fn reload_retires_changed_choreography_declarations_and_edges() {
    for (before, after) in [
        ("choreography flow(mode)", "choreography renamed(mode)"),
        (
            "flow(mode)",
            r#"flow((mode == .Third) ? Mode::Third : Mode::Second)"#,
        ),
        ("from .First -> .Second", "from .Third -> .Second"),
        ("handoff: .wait_exit", "handoff: .overlap(100ms)"),
        ("cue(\"motion/late\") at 350ms", ""),
        (
            "keyframes incoming { from { opacity: 0 } to { opacity: 1 } }",
            "keyframes incoming { from { opacity: 0 } to { opacity: 0.75 } }",
        ),
    ] {
        let mut ui = Harness::new(SOURCE);
        ui.frame(1, 0.0);
        let old = ui.node("old");
        ui.mode("Second");
        ui.frame(2, 0.125);
        let new = ui.node("new");
        assert!(ui.tree.kind(old).is_some());
        assert_eq!(ui.opacity(new), 0.0);

        ui.reload(&SOURCE.replace(before, after));
        assert_eq!(ui.node("new"), new);
        assert!(ui.tree.kind(old).is_none(), "edit to {before}");
        assert_eq!(ui.opacity(new), 0.25, "edit to {before}");
        ui.frame(3, 0.6);
        assert!(ui.tree.drain_cues().next().is_none(), "edit to {before}");

        ui.mode("Third");
        ui.mount.flush(&mut ui.tree, &mut ui.store).unwrap();
        let cues: Vec<_> = ui.tree.drain_cues().map(|cue| cue.cue.0).collect();
        assert_eq!(cues, ["motion/interruption"], "edit to {before}");
    }
}

#[test]
fn reload_retires_playback_when_the_linked_site_gets_a_new_occupant() {
    let source = SOURCE;
    let mut ui = Harness::new(source);
    ui.frame(1, 0.0);
    let old = ui.node("old");
    ui.mode("Second");
    ui.frame(2, 0.125);
    let new = ui.node("new");
    assert!(ui.tree.kind(old).is_some());

    ui.reload(&source.replace("&new", "&replacement"));
    assert_ne!(ui.node("replacement"), new);
    assert!(ui.tree.kind(new).is_none());
    assert!(ui.tree.kind(old).is_none());
    ui.frame(3, 0.6);
    assert!(ui.tree.drain_cues().next().is_none());
}

#[test]
fn reload_retires_playback_for_a_replaced_component_instance() {
    let source = SOURCE.replace(
        "export component Main() {",
        "export component Main() { Panel &panel() }\ncomponent Panel() {",
    );
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.0);
    let panel = ui.node("panel");
    let old = ui.tree.children(panel)[0];
    ui.mode("Second");
    ui.frame(2, 0.125);
    let new = ui.tree.children(panel)[1];
    assert!(ui.tree.is_exiting_snapshot(old));

    ui.reload(&source.replace("Panel &panel()", "Panel &replacement()"));
    let replacement = ui.node("replacement");
    assert_ne!(ui.tree.children(replacement)[1], new);
    assert!(ui.tree.kind(old).is_none());
    ui.frame(3, 0.6);
    assert!(ui.tree.drain_cues().next().is_none());
}

#[test]
fn a_reopened_site_seeds_its_new_generation_from_the_retiring_pose() {
    let source = SOURCE
        .replace("from .Second -> .Third", "from .Second -> .First")
        .replace("&new { play interruption", "&old { play interruption");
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
    assert_eq!(reopened, old);
    assert!(!ui.tree.is_exiting_snapshot(old));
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

#[test]
fn choreography_reports_the_crossing_inside_a_split_real_frame() {
    let source = SOURCE.replace("handoff: .wait_exit", "").replace(
        "cue(\"motion/late\") at 350ms",
        "cue(\"motion/late\") at 250ms",
    );
    let mut ui = Harness::new(&source);
    ui.frame(1, 0.0);
    ui.mode("Second");
    ui.mount.flush(&mut ui.tree, &mut ui.store).unwrap();
    assert!(
        ui.tree
            .drain_cues()
            .any(|cue| cue.cue.0.as_str() == "motion/arrival")
    );
    assert!(ui.tree.catch_up_animations(0.5, 0.1));
    ui.frame(2, 0.0);
    let cues: Vec<_> = ui.tree.drain_cues().collect();
    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].cue.0.as_str(), "motion/late");
    assert_eq!(cues[0].subframe_offset_s, 0.25);
}

#[test]
fn unrelated_reload_preserves_a_queued_crossing_after_the_exit_lease_ends() {
    let source = SOURCE.replace(
        "cue(\"motion/late\") at 350ms",
        "cue(\"motion/late\") at 0ms",
    );
    let mut ui = Harness::new(&source);
    ui.tree.set_cue_capacity(1);
    ui.frame(1, 0.0);
    let old = ui.node("old");
    ui.mode("Second");
    ui.frame(2, 0.21);
    assert!(ui.tree.kind(old).is_none());

    ui.reload(&source.replace("w: 30px", "w: 32px"));
    assert!(
        ui.tree
            .drain_cues()
            .map(|cue| cue.cue.0)
            .eq(["motion/arrival"])
    );
    ui.frame(2, 0.0);
    assert!(
        ui.tree
            .drain_cues()
            .map(|cue| cue.cue.0)
            .eq(["motion/late"])
    );
    ui.frame(3, 0.5);
    assert!(ui.tree.drain_cues().next().is_none());
}
