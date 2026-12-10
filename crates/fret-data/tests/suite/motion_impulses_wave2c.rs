use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{
    FocusMode, NodeId, SeatId, UiAction, UiTree,
    behaviors::{Layer, LayerKind},
    layout::{DisplayMode, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint, patch_blueprint},
    runtime::{BundleMountOptions, FretBundle},
};
use fret_loader::MountProfile;

fn choreography(edges: &str) -> String {
    format!(
        r#"@fret(1)
export enum Mode {{ A, B, C, D }}
extern readonly mode: Mode = "mode"
action hit_exit() = "hit_exit"
action hit_entry() = "hit_entry"
action hit_group() = "hit_group"
action hit_exact() = "hit_exact"
keyframes leaving {{ to {{ opacity: 1; emit hit_exit() }} }}
keyframes entering {{ to {{ opacity: 1; emit hit_entry() }} }}
keyframes grouped {{ to {{ opacity: 1; emit hit_group() }} }}
keyframes exact {{ to {{ opacity: 1; emit hit_exact() }} }}
export component Main() {{
    choreography flow(mode) {{ {edges} }}
    row &panel
}}
"#
    )
}

#[test]
fn choreography_resolves_the_two_ranks_in_both_directions() {
    let source = choreography(
        r#"
        from .A | .D -> * { &panel { play leaving duration: 20ms } }
        from * -> .B | .D { &panel { play entering duration: 20ms } }
        from Mode::A | .B -> .B | .C { &panel { play grouped duration: 20ms } }
        from .A -> .D { &panel { play exact duration: 20ms } }
        from .D -> .B { &panel { play exact duration: 20ms } }
    "#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mode = store.path("mode");
    assert!(store.set(mode, UiValue::U64(0)));
    let mut mount = mount(&source, &mut tree, &mut store, MountOptions::default());
    let panel = mount.named_node("panel").unwrap();
    assert!(tree.pending_actions().is_empty());
    for (next, action) in [
        (1, Some("hit_group")),
        (1, None),
        (2, Some("hit_group")),
        (3, Some("hit_entry")),
        (2, Some("hit_exit")),
        (0, None),
        (3, Some("hit_exact")),
        (1, Some("hit_exact")),
    ] {
        let _ = store.set(mode, UiValue::U64(next));
        mount.flush(&mut tree, &mut store).unwrap();
        let input = SurfaceFrameInput::new(
            mount.root(),
            ViewportMetrics::new([100.0, 40.0]),
            1.0,
            0.025,
        );
        SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut Default::default(),
            paint_cache: &mut Default::default(),
            draw_list: &mut Default::default(),
        }
        .finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        });
        assert_eq!(
            markers(&mut tree, &store),
            action
                .into_iter()
                .map(|action| (panel, action.to_owned()))
                .collect::<Vec<_>>(),
            "transition to enum case {next}"
        );
    }
}

#[test]
fn choreography_reports_duplicate_empty_and_ambiguous_coverage() {
    for edges in [
        "from * -> * {}",
        "from .A | Mode::A -> .B {}",
        "from * -> .B | .B {}",
        "from .A -> .A {}",
        "from .A | .B -> .B | .C {}\nfrom .A -> .C {}",
        "from .A | .B -> * {}\nfrom .B -> * {}",
        "from * -> .B | .C {}\nfrom * -> .C {}",
        "from * -> .B {}\nfrom .A -> * {}",
    ] {
        assert!(
            FretBundle::compile_single_module(&choreography(edges)).is_err(),
            "compiled invalid edge coverage {edges}"
        );
    }
    FretBundle::compile_single_module(&choreography("from .A -> * {}\nfrom * -> .A {}")).unwrap();
}

fn imported_motion(frames: &str) -> fret_compiler::CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'motion_import'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text(
        "src/motion.fret",
        r#"@fret(1)
export keyframes pulse { from { opacity: 0 } to { opacity: 1 } }
keyframes hidden { from { opacity: 0 } }
export component WrongKind() { frame }
"#,
    );
    fs.insert_text(
        "src/main.fret",
        format!(
            r#"@fret(1)
import "./motion.fret" as motion
keyframes local {{ from {{ opacity: 0 }} to {{ opacity: 1 }} }}
export component Main() {{
    row &panel @animation(frames: {frames}, track: "pulse", duration: 100ms, curve: .linear)
}}
"#
        ),
    );
    compile_package(&fs, "", None, &CompileOptions::default())
}

#[test]
fn animations_link_local_and_imported_keyframes_through_abi_v1() {
    for name in ["motion::pulse", "local"] {
        let output = imported_motion(name);
        let bytes = output
            .fretb
            .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
        let bundle = FretBundle::from_fretb(&bytes, &MountProfile::default()).unwrap();
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        let mount = bundle
            .mount("Main", &mut tree, &mut store, BundleMountOptions::default())
            .unwrap();
        let panel = mount.named_node("panel").unwrap();
        assert_eq!(opacity(&tree, panel), 0.0);
        assert!(tree.tick_animations(0.05));
        assert_eq!(opacity(&tree, panel), 0.5);
    }
}

#[test]
fn animation_rejects_invisible_missing_and_wrong_kind_exports() {
    for name in ["motion::hidden", "motion::missing", "motion::WrongKind"] {
        let result = imported_motion(name);
        assert!(result.fretb.is_none(), "compiled {name}");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == fret_compiler::Severity::Error),
            "{name}: {:?}",
            result.diagnostics
        );
    }
}

const PULSE: &str = r#"@fret(1)
extern readonly sequence: Int? = "sequence"
action started() = "started"
action ended() = "ended"
keyframes pulse {
    from { opacity: 0; emit started() }
    to { opacity: 1; emit ended() }
}
export component Main() {
    row &panel(opacity: 0.8)
        @animation(track: "pulse", frames: pulse, duration: 100ms, curve: .linear, restart: sequence)
}
"#;

fn mount(
    source: &str,
    tree: &mut UiTree,
    store: &mut DataStore,
    options: MountOptions,
) -> MountedBlueprint {
    parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(tree, store, "Main", options)
        .unwrap()
}

fn reload(source: &str, tree: &mut UiTree, store: &mut DataStore, mount: &mut MountedBlueprint) {
    patch_blueprint(tree, store, mount, parse_blueprint(source).unwrap()).unwrap();
}

fn markers(tree: &mut UiTree, store: &DataStore) -> Vec<(NodeId, String)> {
    tree.drain_actions()
        .map(|event| match event {
            UiAction::Trigger {
                source,
                action,
                payload: None,
                ..
            } => (
                source,
                store.action_interner().resolve(action).unwrap().to_owned(),
            ),
            _ => panic!("unexpected action {event:?}"),
        })
        .collect()
}

fn opacity(tree: &UiTree, node: NodeId) -> f32 {
    tree.style(node).unwrap().opacity
}

fn step(tree: &mut UiTree, store: &mut DataStore, mount: &mut MountedBlueprint, size: [f32; 2]) {
    SurfaceFrame {
        tree,
        store,
        text: &mut Default::default(),
        paint_cache: &mut Default::default(),
        draw_list: &mut Default::default(),
    }
    .step(
        SurfaceFrameInput::new(mount.root(), ViewportMetrics::new(size), 1.0, 0.0),
        [mount],
        |_| {},
    )
    .unwrap();
}

#[test]
fn restart_is_silent_until_a_non_null_edge_and_preserves_an_interrupted_pose() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    assert!(store.set(sequence, 0_i64.into()));
    let mut mount = mount(PULSE, &mut tree, &mut store, MountOptions::default());
    let panel = mount.named_node("panel").unwrap();
    assert!(!tree.animation_running(panel));
    assert!(tree.pending_actions().is_empty());
    assert_eq!(opacity(&tree, panel), 0.8);

    assert!(store.set(sequence, 1_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    assert_eq!(opacity(&tree, panel), 0.0);
    assert!(tree.tick_animations(0.05));
    let sampled = opacity(&tree, panel);
    assert!((sampled - 0.5).abs() < 0.001);

    assert!(store.set(sequence, 2_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    assert_eq!(opacity(&tree, panel), sampled);
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pending_actions().is_empty());
    assert!(tree.tick_animations(0.05));
    assert!((opacity(&tree, panel) - 0.75).abs() < 0.001);

    assert!(store.set(sequence, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pending_actions().is_empty());
    assert!(store.set(sequence, 2_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    assert!(tree.tick_animations(0.2));
    assert_eq!(markers(&mut tree, &store), [(panel, "ended".into())]);
}

#[test]
fn restart_preserves_its_observation_on_reload_and_snaps_in_reduced_motion() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    assert!(store.set(sequence, 0_i64.into()));
    let mut mount = mount(PULSE, &mut tree, &mut store, MountOptions::default());
    let panel = mount.named_node("panel").unwrap();
    let occupant = tree.occupant_id(panel).unwrap();
    assert!(store.set(sequence, 1_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    assert!(tree.tick_animations(0.04));
    let sample = opacity(&tree, panel);

    reload(
        &PULSE.replace("opacity: 0.8", "opacity: 0.9"),
        &mut tree,
        &mut store,
        &mut mount,
    );
    assert!(occupant.is_live_in(&tree));
    assert_eq!(opacity(&tree, panel), sample);
    assert!(tree.pending_actions().is_empty());
    assert!(tree.tick_animations(0.061));
    assert_eq!(markers(&mut tree, &store), [(panel, "ended".into())]);

    tree.set_reduced_motion(true);
    assert!(store.set(sequence, 2_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!tree.animation_running(panel));
    assert_eq!(markers(&mut tree, &store), [(panel, "ended".into())]);
    assert!(tree.drain_cues().next().is_none());
}

#[test]
fn reload_cancels_a_restart_with_deleted_markers_until_the_next_edge() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    assert!(store.set(sequence, 0_i64.into()));
    let mut mount = mount(PULSE, &mut tree, &mut store, MountOptions::default());
    let panel = mount.named_node("panel").unwrap();
    let occupant = tree.occupant_id(panel).unwrap();
    assert!(store.set(sequence, 1_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    assert!(tree.tick_animations(0.05));

    reload(
        &PULSE.replace("; emit ended()", ""),
        &mut tree,
        &mut store,
        &mut mount,
    );
    assert!(occupant.is_live_in(&tree));
    let _ = tree.tick_animations(0.2);
    assert!(!tree.animation_running(panel));
    assert!(tree.pending_actions().is_empty());

    assert!(store.set(sequence, 2_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    assert!(tree.tick_animations(0.2));
    assert!(tree.pending_actions().is_empty());
}

#[test]
fn completed_restart_on_an_anchored_portal_does_not_play_on_reopen() {
    let source = PULSE.replace("export component Main() {", r#"extern readonly shown: Bool = "shown"
export component Main() {
    stack &surface(w: 200px, h: 200px) @portal_host(space: .local, clip: .panel, modal: .local) {
        row &opener(w: 20px, h: 20px)
        if shown {"#)
        .replace("row &panel(opacity: 0.8)", "row &panel(w: 80px, h: 50px, opacity: 0.8) @portal(to: &surface) @anchor_to(&opener, placement: .bottom_start)") + "}\n}\n";
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    let shown = store.path("shown");
    assert!(store.set(sequence, 0_i64.into()));
    assert!(store.set(shown, UiValue::Bool(true)));
    let mut mount = mount(&source, &mut tree, &mut store, MountOptions::default());
    let panel = mount.named_node("panel").unwrap();
    assert!(store.set(sequence, 1_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(
        tree.pending_actions().is_empty(),
        "portal emitted before its first placement"
    );
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    assert!(tree.tick_animations(0.2));
    assert_eq!(markers(&mut tree, &store), [(panel, "ended".into())]);

    for open in [false, true] {
        assert!(store.set(shown, UiValue::Bool(open)));
        step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
        if open {
            let reopened = mount.named_node("panel").unwrap();
            assert_ne!(reopened, panel);
            assert_eq!(
                tree.style(reopened).unwrap().display_mode,
                DisplayMode::Auto
            );
        } else {
            assert!(mount.named_node("panel").is_none());
            assert!(tree.kind(panel).is_none());
        }
        let _ = tree.tick_animations(0.2);
        assert!(tree.pending_actions().is_empty());
    }
}

#[test]
fn restart_rejects_non_discrete_literals_infinite_iterations_and_exit_phase() {
    for input in [
        "restart: 1.5",
        "restart: sequence, iterations: .infinite",
        "restart: sequence, phase: .exit",
    ] {
        let source = PULSE.replace("restart: sequence", input);
        assert!(
            FretBundle::compile_single_module(&source).is_err(),
            "compiled {input}"
        );
    }
}

#[test]
fn impulse_linking_checks_declared_types_before_storage_erasure() {
    for ty in ["Number", "Length", "List<Int>"] {
        for directive in [
            "@focus(request: sequence)",
            r#"@animation(track: "pulse", frames: pulse, duration: 100ms, restart: sequence)"#,
        ] {
            let source = format!(
                r#"@fret(1)
keyframes pulse {{ from {{ opacity: 0 }} }}
export component Main(sequence: {ty}) {{ row {directive} }}
"#
            );
            assert!(
                FretBundle::compile_single_module(&source).is_err(),
                "compiled {directive} with {ty}"
            );
        }
    }
    for input in ["started", "(started)", "{ made_up: 1 }"] {
        let source = PULSE.replace("restart: sequence", &format!("restart: {input}"));
        assert!(
            FretBundle::compile_single_module(&source).is_err(),
            "compiled {input}"
        );
    }
}

#[test]
fn delay_requires_a_nonnullable_duration_in_lexical_scope() {
    let source = r#"@fret(1)
extern readonly spacing: Duration? = "spacing"
keyframes pulse { from { opacity: 0 } }
export component Main() {
    for item, idx in [10, 20] key item {
        row @animation(track: "pulse", frames: pulse, duration: 100ms, curve: .linear, delay: INPUT)
    }
}
"#;
    for input in ["1.5", "spacing", "idx", "100ms / 10ms"] {
        assert!(
            FretBundle::compile_single_module(&source.replace("INPUT", input)).is_err(),
            "compiled {input}"
        );
    }
    for input in ["idx * 30ms", "spacing ?? 0ms", "300ms / 2"] {
        let candidate = source.replace("INPUT", input);
        FretBundle::compile_single_module(&candidate)
            .unwrap_or_else(|error| panic!("{input}: {error}"));
    }
}

#[test]
fn restart_observes_enum_payload_changes_and_null_rearms() {
    let source = PULSE.replace(
        "extern readonly sequence: Int?",
        "enum Signal { Idle, Fired(Int) }\nextern readonly sequence: Signal?",
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    assert!(store.set(sequence, UiValue::U64(0)));
    let mut mount = mount(&source, &mut tree, &mut store, MountOptions::default());
    let target = mount.named_node("panel").unwrap();
    let fired = |number| UiValue::List([UiValue::U64(1), UiValue::I64(number)].into());
    assert!(tree.pending_actions().is_empty());
    for (next, edge) in [
        (fired(3), true),
        (fired(3), false),
        (fired(4), true),
        (UiValue::Null, false),
        (fired(4), true),
        (UiValue::U64(0), true),
    ] {
        let _ = store.set(sequence, next);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            markers(&mut tree, &store),
            edge.then(|| (target, "started".to_owned()))
                .into_iter()
                .collect::<Vec<_>>()
        );
        let _ = tree.tick_animations(0.11);
        drop(tree.drain_actions());
    }
}

#[test]
fn dynamic_delay_uses_row_indices_and_keeps_the_last_valid_delay_after_a_fault() {
    let source = r#"@fret(1)
extern readonly spacing: Duration = "spacing"
extern readonly divisor: Int = "divisor"
extern readonly sequence: Int = "sequence"
action started() = "started"
keyframes pulse { from { opacity: 0; emit started() } to { opacity: 1 } }
export component Main() {
    col &list {
        for item, idx in [1, 2, 3] key item {
            row @animation(track: "pulse", frames: pulse, duration: 100ms, curve: .linear, delay: idx * spacing / divisor, restart: sequence)
        }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [spacing, divisor, sequence] =
        ["spacing", "divisor", "sequence"].map(|name| store.path(name));
    assert!(store.set(spacing, UiValue::F64(30.0)));
    assert!(store.set(divisor, 1_i64.into()));
    assert!(store.set(sequence, 0_i64.into()));
    let mut mount = mount(source, &mut tree, &mut store, MountOptions::default());
    let list = mount.named_node("list").unwrap();
    let [first, second, third]: [NodeId; 3] = tree.children(list).try_into().unwrap();
    for next in 1..=3 {
        if next == 2 {
            assert!(store.set(spacing, UiValue::F64(-30.0)));
        } else if next == 3 {
            assert!(store.set(divisor, 0_i64.into()));
        }
        assert!(store.set(sequence, next.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(markers(&mut tree, &store), [(first, "started".into())]);
        let _ = tree.tick_animations(0.035);
        assert_eq!(markers(&mut tree, &store), [(second, "started".into())]);
        let _ = tree.tick_animations(0.035);
        assert_eq!(markers(&mut tree, &store), [(third, "started".into())]);
        let _ = tree.tick_animations(0.2);
        assert!(tree.pending_actions().is_empty());
    }
    assert_eq!(store.evaluation_faults().zero_divisor, 3);
}

#[test]
fn finite_playback_checks_the_exact_combined_delay_in_milliseconds() {
    for (delay, stagger, faults, delayed) in [
        (59_900, 0, 0, true),
        (59_901, 0, 1, false),
        (59_899, 1, 0, true),
        (59_899, 2, 1, false),
        (0, -1, 1, false),
    ] {
        let source = PULSE
            .replace(
                "extern readonly sequence",
                "extern readonly spacing: Duration = \"spacing\"\nextern readonly sequence",
            )
            .replace(
                "restart: sequence",
                &format!("restart: sequence, delay: {delay}ms + spacing"),
            );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let sequence = store.path("sequence");
        let spacing = store.path("spacing");
        assert!(store.set(sequence, 0_i64.into()));
        assert!(store.set(spacing, UiValue::F64(f64::from(stagger))));
        let mut mount = mount(&source, &mut tree, &mut store, MountOptions::default());
        let panel = mount.named_node("panel").unwrap();
        assert_eq!(
            store.evaluation_faults().animation_delay_out_of_range,
            faults,
            "delay={delay}, stagger={stagger}"
        );
        assert!(store.set(sequence, 1_i64.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            store.evaluation_faults().animation_delay_out_of_range,
            faults
        );
        if delayed {
            assert!(tree.pending_actions().is_empty());
            let _ = tree.tick_animations(59.89);
            assert!(tree.pending_actions().is_empty());
            let _ = tree.tick_animations(0.02);
        }
        assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    }
}

#[test]
fn dynamic_delay_recovers_after_a_first_observation_above_the_motion_limit() {
    let source = PULSE
        .replace(
            "extern readonly sequence",
            "extern readonly spacing: Duration = \"spacing\"\nextern readonly sequence",
        )
        .replace("restart: sequence", "restart: sequence, delay: spacing");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [spacing, sequence] = ["spacing", "sequence"].map(|name| store.path(name));
    assert!(store.set(sequence, 0_i64.into()));
    assert!(store.set(spacing, UiValue::F64(70_000.0)));
    let mut mount = mount(&source, &mut tree, &mut store, MountOptions::default());
    let panel = mount.named_node("panel").unwrap();
    assert!(store.set(sequence, 1_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
    let _ = tree.tick_animations(0.2);
    assert_eq!(markers(&mut tree, &store), [(panel, "ended".into())]);

    assert!(store.set(spacing, UiValue::F64(60.0)));
    assert!(store.set(sequence, 2_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pending_actions().is_empty());
    let _ = tree.tick_animations(0.065);
    assert_eq!(markers(&mut tree, &store), [(panel, "started".into())]);
}

const FOCUS: &str = r#"@fret(1)
extern readonly sequence: Int = "sequence"
export component Main() {
    col(w: 200px, h: 200px) {
        row &first(w: 40px, h: 20px) @focus(request: sequence)
        row &second(w: 40px, h: 20px) @focus(request: sequence)
        row &ineligible(w: 40px, h: 20px) @focus(request: sequence)
        row &other(w: 40px, h: 20px)
    }
}
"#;

fn enable_focus(tree: &mut UiTree, nodes: impl IntoIterator<Item = NodeId>) {
    for node in nodes {
        tree.set_control_focus_mode(node, Some(FocusMode::All));
    }
}

#[test]
fn focus_request_preserves_the_observation_and_uses_document_order_and_presentation_seat() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    assert!(store.set(sequence, 0_i64.into()));
    let seat = SeatId(2);
    let mut mount = mount(
        FOCUS,
        &mut tree,
        &mut store,
        MountOptions {
            presentation_seat: seat,
            ..Default::default()
        },
    );
    let root = mount.root();
    let [first, second, other] =
        ["first", "second", "other"].map(|name| mount.named_node(name).unwrap());
    enable_focus(&mut tree, [first, second, other]);
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused_for_seat(seat), None);
    assert!(tree.set_focus_in(root, other));

    assert!(store.set(sequence, 1_i64.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused_for_seat(seat), Some(second));
    assert_eq!(tree.focused(), Some(other));

    assert!(tree.set_focus_for_seat(root, seat, first));
    reload(
        &FOCUS.replace("row &other(w:", "row &other(opacity: 0.5, w:"),
        &mut tree,
        &mut store,
        &mut mount,
    );
    assert_eq!(tree.focused_for_seat(seat), Some(first));
    assert!(store.set(sequence, 2_i64.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused_for_seat(seat), Some(second));
}

#[test]
fn focus_request_reveals_a_node_in_a_laid_out_scroll_container() {
    let source = r#"@fret(1)
extern readonly sequence: Int = "sequence"
extern readonly empty_space: Length = "spacer"
export component Main() {
    scroll_view &scroller(w: 100px, h: 80px) {
        spacer(empty_space)
        row &target(w: 100px, h: 40px) @focus(request: sequence)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [sequence, spacer] = ["sequence", "spacer"].map(|name| store.path(name));
    assert!(store.set(sequence, 0_i64.into()));
    assert!(store.set(spacer, fret_core::layout::Length::Px(20.0).into()));
    let mut mount = mount(source, &mut tree, &mut store, MountOptions::default());
    let [scroll, target] = ["scroller", "target"].map(|name| mount.named_node(name).unwrap());
    enable_focus(&mut tree, [target]);
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.scroll_limit(scroll)[1], 0.0);
    assert_eq!(tree.scroll_offset(scroll)[1], 0.0);

    assert!(store.set(spacer, fret_core::layout::Length::Px(250.0).into()));
    assert!(store.set(sequence, 1_i64.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused(), Some(target));
    assert_eq!(tree.scroll_offset(scroll)[1], tree.scroll_limit(scroll)[1]);
    assert!(tree.scroll_offset(scroll)[1] > 0.0);
}

#[test]
fn focus_request_blocked_by_a_modal_does_not_replay_when_it_closes() {
    let source = r#"@fret(1)
extern readonly sequence: Int = "sequence"
extern readonly label: String = "label"
export component Main() {
    col(w: 200px, h: 200px) {
        row &target(w: 40px, h: 20px) @focus(request: sequence)
        frame &popup(w: 100px, h: 60px) { row &inside(w: 40px, h: 20px) }
        text &caption(label)
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [sequence, label] = ["sequence", "label"].map(|name| store.path(name));
    assert!(store.set(sequence, 0_i64.into()));
    assert!(store.set(label, "initial".into()));
    let mut mount = mount(source, &mut tree, &mut store, MountOptions::default());
    let [target, popup, inside, caption] =
        ["target", "popup", "inside", "caption"].map(|name| mount.named_node(name).unwrap());
    enable_focus(&mut tree, [target, inside]);
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    tree.open_layer(mount.root(), Layer::new(popup, LayerKind::Modal))
        .unwrap();
    assert_eq!(tree.focused(), Some(inside));
    assert!(store.set(sequence, 1_i64.into()));
    assert!(store.set(label, "updated".into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused(), Some(inside));
    assert_eq!(tree.text_content(caption).unwrap().as_str(), "updated");

    assert!(tree.close_layer(popup));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_ne!(tree.focused(), Some(target));
    assert!(store.set(sequence, 2_i64.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused(), Some(target));
}

#[test]
fn command_context_focus_request_slot_remains_a_command_value() {
    use fret_core::ContextLookup;

    let source = r#"@fret(1)
extern readonly sequence: Int = "sequence"
export component Main() {
    row &other(w: 40px, h: 20px)
    row &target(w: 40px, h: 20px) { command_context { request: sequence } }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    assert!(store.set(sequence, 0_i64.into()));
    let mut mount = mount(source, &mut tree, &mut store, MountOptions::default());
    let [other, target] = ["other", "target"].map(|name| mount.named_node(name).unwrap());
    enable_focus(&mut tree, [other, target]);
    let root = mount.root();
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert!(tree.set_focus_in(root, other));
    for value in [0, 1] {
        let _ = store.set(sequence, value.into());
        mount.flush(&mut tree, &mut store).unwrap();
        let context = tree
            .capture_command_context(root, SeatId::PRIMARY, Some(target))
            .unwrap();
        assert_eq!(
            context.slot_typed("request", UiValue::as_i64),
            ContextLookup::Found(value)
        );
        assert_eq!(tree.focused(), Some(other));
    }
}

#[test]
fn surface_width_focus_observes_the_initial_value_and_then_the_threshold_crossing() {
    let source = r#"@fret(1)
export component Main() {
    row &target(w: $view.w, h: 30px) @focus(request: $view.w > 100px ? 1 : 0)
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount(source, &mut tree, &mut store, MountOptions::default());
    let target = mount.named_node("target").unwrap();
    enable_focus(&mut tree, [target]);
    step(&mut tree, &mut store, &mut mount, [160.0, 80.0]);
    assert!(tree.bounds(target).unwrap().width > 100.0);
    assert_eq!(tree.focused(), None);
    step(&mut tree, &mut store, &mut mount, [80.0, 80.0]);
    assert!(tree.bounds(target).unwrap().width < 100.0);
    assert_eq!(tree.focused(), Some(target));
    tree.clear_focus_for_seat(SeatId::PRIMARY);
    step(&mut tree, &mut store, &mut mount, [160.0, 80.0]);
    assert_eq!(tree.focused(), Some(target));
}

#[test]
fn retiring_a_seat_discards_queued_and_future_focus_requests_for_its_old_route() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let sequence = store.path("sequence");
    assert!(store.set(sequence, 0_i64.into()));
    let seat = SeatId(2);
    let mut mount = FretBundle::compile_single_module(FOCUS)
        .unwrap()
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                presentation_seat: seat,
                extern_paths: &[sequence],
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let [first, second, other] =
        ["first", "second", "other"].map(|name| mount.named_node(name).unwrap());
    enable_focus(&mut tree, [first, second, other]);
    let layout = |tree: &mut UiTree, store: &mut DataStore| {
        let input = SurfaceFrameInput::new(root, ViewportMetrics::new([200.0, 200.0]), 1.0, 0.0);
        SurfaceFrame {
            tree,
            store,
            text: &mut Default::default(),
            paint_cache: &mut Default::default(),
            draw_list: &mut Default::default(),
        }
        .finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        });
    };
    layout(&mut tree, &mut store);
    assert!(tree.set_focus_for_seat(root, seat, other));
    assert!(store.set(sequence, 1_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused_for_seat(seat), Some(other));
    tree.disconnect_gamepad_seat(seat);

    layout(&mut tree, &mut store);
    assert_eq!(tree.focus_surface(seat), None);
    assert!(store.set(sequence, 2_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree, &mut store);
    assert_eq!(tree.focused_for_seat(seat), None);
    assert_eq!(tree.focus_surface(seat), None);
}

#[test]
fn secret_expressions_cannot_drive_either_impulse() {
    for source in [PULSE, FOCUS] {
        let source = source.replace(
            "extern readonly sequence",
            "extern readonly secret sequence",
        );
        let error = FretBundle::compile_single_module(&source).unwrap_err();
        assert_eq!(error.diagnostic_code(), "E501", "{error}");
    }
}
