use fret_core::{NodeId, SeatId, UiTree, layout::ViewportMetrics};
use fret_data::{
    DataStore, UiBlueprint, UiValue,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint, VirtualRowPool, patch_blueprint},
};

fn choreography(edges: &str) -> String {
    format!(
        r#"@fret(1)
enum Mode {{ A, B, C, D }}
state mode: Mode = A
template Main {{
    choreography flow(mode) {{
        {edges}
    }}
    box &panel
}}"#
    )
}

#[test]
fn choreography_resolves_the_two_ranks_in_both_directions() {
    let source = choreography(
        r#"
        from A | D -> * { cue("motion/exit") at 0ms }
        from * -> B | D { cue("motion/entry") at 0ms }
        from Mode::A | B -> B | C { cue("motion/group") at 0ms }
        from A -> D { cue("motion/exact") at 0ms }
        from D -> B { cue("motion/exact") at 0ms }
        "#,
    );
    let module = parse_blueprint(&source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let mode = store.find_path(&mount.namespace().qualify("mode")).unwrap();
    assert_eq!(tree.drain_cues().count(), 0);
    for (next, cue) in [
        ("B", Some("motion/group")),
        ("B", None),
        ("C", Some("motion/group")),
        ("D", Some("motion/entry")),
        ("C", Some("motion/exit")),
        ("A", None),
        ("D", Some("motion/exact")),
        ("B", Some("motion/exact")),
    ] {
        let _ = store.set(mode, next.into());
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.drain_cues().map(|cue| cue.cue.0).collect::<Vec<_>>(),
            cue.into_iter().collect::<Vec<_>>(),
            "transition to {next}"
        );
    }
}

#[test]
fn choreography_reports_duplicate_empty_and_ambiguous_coverage() {
    for (edges, diagnostic) in [
        ("from * -> * {}", "from * -> *"),
        ("from A | Mode::A -> B {}", "duplicate state"),
        ("from * -> B | B {}", "duplicate state"),
        ("from A -> A {}", "no non-self transitions"),
        (
            "from A | B -> B | C {}\nfrom A -> C {}",
            "duplicate choreography edge",
        ),
        (
            "from A | B -> * {}\nfrom B -> * {}",
            "duplicate choreography exit edge",
        ),
        (
            "from * -> B | C {}\nfrom * -> C {}",
            "duplicate choreography entry edge",
        ),
        ("from * -> B {}\nfrom A -> * {}", "explicit `from A -> B`"),
    ] {
        let blueprint = parse_blueprint(&choreography(edges)).unwrap();
        let error = blueprint.compile(&[]).unwrap_err();
        assert!(error.message.contains(diagnostic), "{edges}: {error}");
    }
    parse_blueprint(&choreography("from A -> * {}\nfrom * -> A {}"))
        .unwrap()
        .compile(&[])
        .unwrap();
}

fn imported_motion(source: &str) -> UiBlueprint {
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    for (path, bytes) in [
        ("root.fret", source.as_bytes()),
        (
            "motion.fret",
            br#"@fret(1)
export keyframes pulse { from { @cue(marker, "motion/nominal") } }
keyframes hidden { from { opacity: 0 } }
export template WrongKind { box }
"#,
        ),
    ] {
        provider
            .insert(path, AssetBytes::Shared(bytes.into()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new("root.fret").unwrap()).unwrap()
    else {
        panic!("expected ready motion imports");
    };
    blueprint
}

#[test]
fn nominal_play_uses_the_same_module_projection_as_quoted_play() {
    for name in ["motion::pulse", "\"motion::pulse\"", "local"] {
        let source = format!(
            "@fret(1)\nimport \"motion.fret\" as motion\n\
             keyframes local {{ from {{ @cue(marker, \"motion/nominal\") }} }}\n{}",
            choreography(&format!(
                "from A -> B {{ &panel {{ play {name} duration: 20ms curve: \"linear\" }} }}"
            ))
            .strip_prefix("@fret(1)\n")
            .unwrap(),
        );
        let mut store = DataStore::new();
        let mut tree = UiTree::new();
        tree.set_cue_capacity(8);
        let mut mount = imported_motion(&source)
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let mode = store.find_path(&mount.namespace().qualify("mode")).unwrap();
        assert!(store.set(mode, "B".into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.drain_cues().map(|cue| cue.cue.0).collect::<Vec<_>>(),
            ["motion/nominal"]
        );
    }
}

#[test]
fn nominal_play_rejects_invisible_missing_and_wrong_kind_exports() {
    for name in ["hidden", "missing", "WrongKind"] {
        let source = format!(
            "@fret(1)\nimport \"motion.fret\" as motion\n{}",
            choreography(&format!(
                "from A -> B {{ &panel {{ play motion::{name} duration: 20ms curve: \"linear\" }} }}"
            ))
            .strip_prefix("@fret(1)\n")
            .unwrap(),
        );
        let error = imported_motion(&source).compile(&[]).unwrap_err();
        assert!(
            error
                .message
                .contains(&format!("unknown keyframes `motion::{name}`")),
            "{error}"
        );
    }
}

const PULSE: &str = r#"@fret(1)
state sequence: Int? = 0
keyframes pulse {
    from { opacity: 0; @cue(marker, "motion/start") }
    to { opacity: 1; @cue(marker, "motion/end") }
}
template Main {
    box &panel {
        @animation(track: "pulse", frames: "pulse", duration: 100ms, curve: "linear", restart: sequence)
        opacity: 0.8
    }
}"#;

fn cues(tree: &mut UiTree) -> Vec<smol_str::SmolStr> {
    tree.drain_cues().map(|cue| cue.cue.0).collect()
}

fn step(tree: &mut UiTree, store: &mut DataStore, mount: &mut MountedBlueprint, size: [f32; 2]) {
    let input = SurfaceFrameInput::new(mount.root(), ViewportMetrics::new(size), 1.0, 0.0);
    SurfaceFrame {
        tree,
        store,
        text: &mut Default::default(),
        paint_cache: &mut Default::default(),
        draw_list: &mut Default::default(),
    }
    .step(input, [mount], |_| {})
    .unwrap();
}

fn layout(tree: &mut UiTree, root: NodeId) {
    SurfaceFrameInput::new(root, ViewportMetrics::new([200.0, 200.0]), 1.0, 0.0)
        .layout(tree, &mut Default::default());
}

#[test]
fn restart_is_silent_until_a_non_null_edge_and_preserves_an_interrupted_pose() {
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(PULSE)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    let panel = tree.children(mount.root())[0];
    let opacity = |tree: &UiTree| tree.style(panel).unwrap().opacity;
    assert!(!tree.animation_running(panel));
    assert!(cues(&mut tree).is_empty());
    assert_eq!(opacity(&tree), 0.8);

    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);
    assert_eq!(opacity(&tree), 0.0);
    let _ = tree.tick_animations(0.05);
    let sampled = opacity(&tree);
    assert!((sampled - 0.5).abs() < 0.001);

    assert!(store.set(sequence, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);
    assert_eq!(opacity(&tree), sampled);
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(cues(&mut tree).is_empty());
    let _ = tree.tick_animations(0.05);
    assert!((opacity(&tree) - 0.75).abs() < 0.001);

    assert!(store.set(sequence, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(cues(&mut tree).is_empty());
    assert!(store.set(sequence, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);
    let _ = tree.tick_animations(0.2);
    assert_eq!(cues(&mut tree), ["motion/end"]);
}

#[test]
fn restart_preserves_its_observation_on_reload_and_snaps_in_reduced_motion() {
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(PULSE)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    let panel = tree.children(mount.root())[0];
    let occupant = tree.occupant_id(panel).unwrap();
    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);

    let reloaded = PULSE.replace("opacity: 0.8", "opacity: 0.9");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&reloaded).unwrap(),
    )
    .unwrap();
    assert!(occupant.is_live_in(&tree));
    assert!(cues(&mut tree).is_empty());

    tree.set_reduced_motion(true);
    assert!(store.set(sequence, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(!tree.animation_running(panel));
    assert!(cues(&mut tree).is_empty());
    assert_eq!(tree.style(panel).unwrap().opacity, 0.9);
}

#[test]
fn reload_cancels_a_restart_with_deleted_markers_until_the_next_edge() {
    let source = PULSE
        .replace(
            "state sequence:",
            "action done() = \"motion/done\"\nstate sequence:",
        )
        .replace(
            "@cue(marker, \"motion/end\")",
            "@cue(marker, \"motion/end\"); emit done()",
        );
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = tree.children(mount.root())[0];
    let occupant = tree.occupant_id(panel).unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);
    let _ = tree.tick_animations(0.05);

    let reloaded = source.replace("; @cue(marker, \"motion/end\"); emit done()", "");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&reloaded).unwrap(),
    )
    .unwrap();
    assert!(occupant.is_live_in(&tree));
    let _ = tree.tick_animations(0.2);
    assert!(!tree.animation_running(panel));
    assert!(cues(&mut tree).is_empty());
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );

    assert!(store.set(sequence, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);
    let _ = tree.tick_animations(0.2);
    assert!(cues(&mut tree).is_empty());
}

#[test]
fn completed_restart_on_a_layer_does_not_play_on_reopen() {
    let source = r#"@fret(1)
action done() = "motion/done"
state sequence: Int = 0
state shown: Bool = true
keyframes pulse {
    from { opacity: 0; @cue(marker, "motion/start") }
    to { opacity: 1; emit done() }
}
template Main {
    box &opener { width: 20px; height: 20px }
    box &panel @anchor-to(&opener) {
        layer: "popover"
        open <=> shown
        width: 80px
        height: 50px
        @animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", restart: sequence)
    }
}"#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let root = mount.root();
    let panel = tree.children(root)[1];
    let [sequence, shown] = ["sequence", "shown"]
        .map(|name| store.find_path(&mount.namespace().qualify(name)).unwrap());
    // A request during the first opening is delivered with the final layer placement.
    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(cues(&mut tree).is_empty());
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert!(tree.layers().contains(panel));
    assert_eq!(cues(&mut tree), ["motion/start"]);
    let _ = tree.tick_animations(0.2);
    let actions = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .actions;
    assert_eq!(actions.len(), 1);
    assert!(
        matches!(actions[0].action, fret_core::UiAction::Trigger { source, action, .. }
        if source == panel && store.action_interner().resolve(action) == Some("motion/done"))
    );

    for open in [false, true] {
        assert!(store.set(shown, open.into()));
        step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
        assert_eq!(tree.layers().contains(panel), open);
        let _ = tree.tick_animations(0.2);
        assert!(cues(&mut tree).is_empty());
        assert!(
            store
                .publish_frame(&mut tree, [&mut mount])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn restart_rejects_non_discrete_literals_infinite_iterations_and_exit_phase() {
    for (input, diagnostic) in [
        ("restart: 1.5", "discrete impulse"),
        (
            "restart: sequence, iterations: \"infinite\"",
            "finite iterations",
        ),
        (
            "restart: sequence, phase: \"exit\"",
            "forbidden in exit phase",
        ),
    ] {
        let source = PULSE.replace("restart: sequence", input);
        let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
}

#[test]
fn impulse_linking_checks_the_declared_type_before_storage_erasure() {
    for ty in [
        "Number?",
        "Material",
        "Texture",
        "NodeRef",
        "Action",
        "List<Int>",
    ] {
        for directive in [
            "@focus { request: sequence }",
            r#"@animation(track: "pulse", frames: "pulse", duration: 100ms, curve: "linear", restart: sequence)"#,
        ] {
            let source = format!(
                r#"@fret(1)
keyframes pulse {{ from {{ opacity: 0 }} }}
template Main {{
    param sequence: {ty}
    box {{ {directive} }}
}}"#
            );
            let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
            assert!(error.message.contains("discrete impulse"), "{ty}: {error}");
        }
    }

    let source = PULSE.replace(
        "state sequence: Int? = 0",
        "state sequence: Int? = 0\nstate spacing: Number = 1.5",
    );
    let source = source.replace("restart: sequence", "restart: sequence, delay: spacing");
    let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
    assert!(error.message.contains("type Duration"), "{error}");
}

#[test]
fn impulse_linking_rejects_action_references_and_untyped_objects_in_both_directives() {
    for directive in [
        "@focus { request: INPUT }",
        r#"@animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", restart: INPUT)"#,
    ] {
        let source = format!(
            r#"@fret(1)
action ping() = "ping"
enum Signal {{ Idle, Fired(Int) }}
keyframes pulse {{ from {{ opacity: 0 }} }}
template Main {{ box {{ {directive} }} }}"#
        );
        for input in ["ping", "(ping)", "{made_up: 1}"] {
            let error = parse_blueprint(&source.replace("INPUT", input))
                .unwrap()
                .compile(&[])
                .unwrap_err();
            assert!(
                error.message.contains("discrete impulse"),
                "{input}: {error}"
            );
        }
        let mut forged = parse_blueprint(&source.replace("INPUT", "0")).unwrap();
        let root = &mut forged.declarations.last_mut().unwrap().children[0];
        let input = if let Some(style) = root.children.first_mut() {
            &mut style.children[0]
        } else {
            root
        };
        let entry = std::sync::Arc::make_mut(&mut input.entries)
            .iter_mut()
            .find(|entry| entry.value == fret_data::PropExpr::Literal(0.into()))
            .unwrap();
        entry.value = fret_data::PropExpr::Literal(UiValue::Object(
            std::collections::BTreeMap::from([("MadeUp".into(), 1.into())]).into(),
        ));
        let error = forged.compile(&[]).unwrap_err();
        assert!(error.message.contains("discrete impulse"), "{error}");
        for input in ["Signal::Fired(1)", "\"ping\""] {
            parse_blueprint(&source.replace("INPUT", input))
                .unwrap()
                .compile(&[])
                .unwrap();
        }
        let shadowed = source.replace("template Main {", "template Main { state ping: Int = 0;");
        parse_blueprint(&shadowed.replace("INPUT", "ping"))
            .unwrap()
            .compile(&[])
            .unwrap();
    }
}

#[test]
fn delay_requires_a_nonnullable_duration_in_lexical_scope() {
    let source = r#"@fret(1)
state spacing: Duration? = 30ms
state rows: List<Int> = [10, 20]
keyframes pulse { from { opacity: 0 } }
template Main {
    for row, idx in (rows) key (row.self) {
        box { @animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", delay: INPUT) }
    }
}"#;
    for input in ["1.5", "spacing", "idx", "100ms / 10ms", "min(idx, 300ms)"] {
        let error = parse_blueprint(&source.replace("INPUT", input))
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(error.message.contains("type Duration"), "{input}: {error}");
    }
    for input in ["min(idx * 30ms, 300ms)", "(spacing ?? 0ms)", "300ms / 2"] {
        parse_blueprint(&source.replace("INPUT", input))
            .unwrap()
            .compile(&[])
            .unwrap();
    }
}

#[test]
fn both_impulses_observe_enum_payload_changes_and_null_rearms() {
    let source = r#"@fret(1)
enum Signal { Idle, Fired(Int) }
state sequence: Signal? = Idle
keyframes pulse { from { @cue(marker, "motion/start") } }
template Main {
    box &other { focusable: true }
    box &target {
        focusable: true
        @animation(track: "pulse", frames: "pulse", duration: 100ms, curve: "linear", restart: sequence)
        @focus { request: sequence }
    }
}"#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    let root = mount.root();
    let [other, target]: [_; 2] = tree.children(root).try_into().unwrap();
    layout(&mut tree, root);
    let fired = |number: i64| {
        UiValue::Object(std::collections::BTreeMap::from([("Fired".into(), number.into())]).into())
    };
    assert_eq!(tree.focused(), None);
    assert!(cues(&mut tree).is_empty());

    for (next, edge) in [
        (fired(3), true),
        (fired(3), false),
        (fired(4), true),
        (UiValue::Null, false),
        (fired(4), true),
        ("Idle".into(), true),
    ] {
        assert!(tree.set_focus_in(root, other));
        let _ = store.set(sequence, next);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.focused(), Some(if edge { target } else { other }));
        assert_eq!(cues(&mut tree).len(), usize::from(edge));
        let _ = tree.tick_animations(0.11);
    }
}

#[test]
fn dynamic_delay_uses_row_indices_and_keeps_the_last_valid_delay_after_a_fault() {
    let source = r#"@fret(1)
state rows: List<Int> = [1, 2, 3]
state spacing: Duration = 30ms
state divisor: Int = 1
state sequence: Int = 0
keyframes pulse { from { @cue(marker, "motion/start") } }
template Main {
    for row, idx in (rows) key (row.self) {
        box {
            @animation(track: "pulse", frames: "pulse", duration: 100ms, curve: "linear", delay: min(idx * spacing / divisor, 300ms), restart: sequence)
        }
    }
}"#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    let spacing = store
        .find_path(&mount.namespace().qualify("spacing"))
        .unwrap();
    let divisor = store
        .find_path(&mount.namespace().qualify("divisor"))
        .unwrap();
    let nodes = tree.children(mount.root()).to_vec();
    for next in 1..=3 {
        if next == 2 {
            assert!(store.set(spacing, UiValue::F64(-30.0)));
        } else if next == 3 {
            assert!(store.set(divisor, 0.into()));
        }
        assert!(store.set(sequence, next.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.drain_cues().map(|cue| cue.source).collect::<Vec<_>>(),
            nodes[..1]
        );
        let _ = tree.tick_animations(0.035);
        assert_eq!(
            tree.drain_cues().map(|cue| cue.source).collect::<Vec<_>>(),
            nodes[1..2]
        );
        let _ = tree.tick_animations(0.035);
        assert_eq!(
            tree.drain_cues().map(|cue| cue.source).collect::<Vec<_>>(),
            nodes[2..]
        );
        let _ = tree.tick_animations(0.2);
        assert!(cues(&mut tree).is_empty());
    }
    assert_eq!(store.evaluation_faults().zero_divisor, 3);
}

#[test]
fn dynamic_delay_progresses_after_a_first_observation_above_the_motion_limit() {
    let source = PULSE
        .replace(
            "state sequence: Int? = 0",
            "state sequence: Int? = 0\nstate spacing: Duration = 70s",
        )
        .replace("restart: sequence", "restart: sequence, delay: spacing");
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    let spacing = store
        .find_path(&mount.namespace().qualify("spacing"))
        .unwrap();

    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);
    let _ = tree.tick_animations(0.2);
    assert_eq!(cues(&mut tree), ["motion/end"]);

    assert!(store.set(spacing, UiValue::F64(60.0)));
    assert!(store.set(sequence, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(cues(&mut tree).is_empty());
    let _ = tree.tick_animations(0.065);
    assert_eq!(cues(&mut tree), ["motion/start"]);
}

#[test]
fn finite_playback_checks_the_exact_combined_delay_in_milliseconds() {
    for (delay, stagger, faults, immediate) in [
        (59_900, 0, 0, false),
        (59_901, 0, 1, true),
        (59_899, 1, 0, false),
        (59_899, 2, 1, false),
        (0, -1, 1, true),
    ] {
        let source = PULSE
            .replace(
                "restart: sequence",
                &format!("restart: sequence, delay: {delay}ms"),
            )
            .replace(
                "opacity: 0.8",
                &format!("opacity: 0.8; animation-delay: {stagger}"),
            );
        let mut tree = UiTree::new();
        tree.set_cue_capacity(8);
        let mut store = DataStore::new();
        let mut mount = parse_blueprint(&source)
            .unwrap()
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let sequence = store
            .find_path(&mount.namespace().qualify("sequence"))
            .unwrap();
        assert_eq!(
            store.evaluation_faults().animation_delay_out_of_range,
            faults,
            "delay={delay}, stagger={stagger}"
        );
        assert!(store.set(sequence, 1.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            store.evaluation_faults().animation_delay_out_of_range,
            faults
        );
        if immediate {
            assert_eq!(cues(&mut tree), ["motion/start"]);
        } else {
            assert!(cues(&mut tree).is_empty());
            let _ = tree.tick_animations(59.89);
            assert!(cues(&mut tree).is_empty());
            let _ = tree.tick_animations(0.02);
            assert_eq!(cues(&mut tree), ["motion/start"]);
        }
    }
}

#[test]
fn delay_fault_counts_follow_evaluations_instead_of_style_refreshes() {
    let source = PULSE
        .replace("state sequence: Int? = 0", "state sequence: Int? = 0\nstate spacing: Duration = 50ms\nstate divisor: Int = 1\nstate muted: Bool = false\nstyle (.muted) { bg: #123456 }")
        .replace("box &panel", "box &panel @class(muted, muted)")
        .replace("restart: sequence", "restart: sequence, delay: spacing / divisor");
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let [spacing, divisor, muted] = ["spacing", "divisor", "muted"]
        .map(|name| store.find_path(&mount.namespace().qualify(name)).unwrap());
    assert!(store.set(spacing, UiValue::F64(-1.0)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(store.evaluation_faults().animation_delay_out_of_range, 1);
    assert!(store.set(spacing, UiValue::F64(59_901.0)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(store.evaluation_faults().animation_delay_out_of_range, 2);
    assert!(store.set(divisor, 0.into()));
    assert!(store.set(muted, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(store.evaluation_faults().zero_divisor, 1);
    assert!(store.set(muted, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(store.evaluation_faults().zero_divisor, 1);
    assert_eq!(store.evaluation_faults().animation_delay_out_of_range, 2);
}

#[test]
fn theme_switch_installs_and_removes_effect_bindings() {
    let source = r#"@fret(1)
state sequence: Int = 0
state divisor: Int = 1
keyframes pulse { from { @cue(marker, "motion/start") } }
theme animated {
    style (.pulse) { @animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", delay: 0ms / divisor, restart: sequence) }
}
template Main { box { class: "pulse" } }
"#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let [sequence, divisor] = ["sequence", "divisor"]
        .map(|name| store.find_path(&mount.namespace().qualify(name)).unwrap());
    mount
        .set_themes(&mut tree, &mut store, ["animated".into()])
        .unwrap();
    assert!(cues(&mut tree).is_empty());
    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(cues(&mut tree), ["motion/start"]);

    mount.set_themes(&mut tree, &mut store, []).unwrap();
    assert!(store.set(sequence, 2.into()));
    assert!(store.set(divisor, 0.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(cues(&mut tree).is_empty());
    assert_eq!(store.evaluation_faults().zero_divisor, 0);
}

const FOCUS: &str = r#"@fret(1)
state sequence: Int? = 0
template Main {
    box &first { focusable: true; @focus { request: sequence } }
    box &second { focusable: true; @focus { request: sequence } }
    box &ineligible { @focus { request: sequence } }
    box &other { focusable: true }
}"#;

#[test]
fn focus_request_preserves_the_observation_and_uses_document_order_and_presentation_seat() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let seat = SeatId(2);
    let mut mount = parse_blueprint(FOCUS)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                presentation_seat: seat,
                ..Default::default()
            },
        )
        .unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    let root = mount.root();
    let [first, second, _, other]: [_; 4] = tree.children(root).try_into().unwrap();
    layout(&mut tree, root);
    assert_eq!(tree.focused_for_seat(seat), None);
    assert!(tree.set_focus_in(root, other));

    assert!(store.set(sequence, 1.into()));
    store.flush_mounts(&mut tree, [&mut mount]).unwrap();
    assert_eq!(tree.focused_for_seat(seat), Some(second));
    assert_eq!(tree.focused(), Some(other));

    assert!(tree.set_focus_for_seat(root, seat, first));
    let reload = FOCUS.replace(
        "box &other { focusable: true }",
        "box &other { focusable: true; opacity: 0.5 }",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&reload).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.focused_for_seat(seat), Some(first));

    assert!(store.set(sequence, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused_for_seat(seat), Some(first));
    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused_for_seat(seat), Some(second));
}

#[test]
fn focus_request_reveals_a_node_in_a_laid_out_scroll_container() {
    let source = r#"@fret(1)
state sequence: Int = 0
state spacer: Length = 20px
template Main {
    box &scroller {
        width: 100px
        height: 80px
        scroll-axis: "vertical"
        flex-direction: "column"
        box { height: spacer; flex-shrink: 0 }
        box &target { height: 40px; flex-shrink: 0; focusable: true; @focus { request: sequence } }
    }
}"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    let spacer = store
        .find_path(&mount.namespace().qualify("spacer"))
        .unwrap();
    let scroll = tree.children(mount.root())[0];
    let target = tree.children(scroll)[1];
    let input =
        SurfaceFrameInput::new(mount.root(), ViewportMetrics::new([200.0, 200.0]), 1.0, 0.0);
    input.layout(&mut tree, &mut Default::default());
    assert_eq!(tree.scroll_limit(scroll)[1], 0.0);
    assert_eq!(tree.scroll_offset(scroll)[1], 0.0);

    assert!(store.set(spacer, fret_core::layout::Length::Px(250.0).into()));
    assert!(store.set(sequence, 1.into()));
    SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut Default::default(),
        paint_cache: &mut Default::default(),
        draw_list: &mut Default::default(),
    }
    .step(input, [&mut mount], |_| {})
    .unwrap();
    assert_eq!(tree.focused(), Some(target));
    assert_eq!(tree.scroll_offset(scroll)[1], tree.scroll_limit(scroll)[1]);
    assert!(tree.scroll_offset(scroll)[1] > 0.0);
}

#[test]
fn focus_request_blocked_by_a_modal_does_not_replay_when_it_closes() {
    let source = r#"@fret(1)
state sequence: Int = 0
state open: Bool = true
state label: String = "initial"
template Main {
    box &target { focusable: true; @focus { request: sequence } }
    box &opener { focusable: true; width: 20px; height: 20px }
    box &popup @anchor-to(&opener) {
        layer: "modal"
        open <=> open
        width: 100px
        height: 60px
        button &inside { value: "Stay" }
    }
    text { value: label }
}"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let root = mount.root();
    let [target, _, popup, text]: [_; 4] = tree.children(root).try_into().unwrap();
    let inside = tree.children(popup)[0];
    let [sequence, open, label] = ["sequence", "open", "label"]
        .map(|name| store.find_path(&mount.namespace().qualify(name)).unwrap());
    SurfaceFrameInput::new(root, ViewportMetrics::new([200.0, 200.0]), 1.0, 0.0)
        .layout(&mut tree, &mut Default::default());
    assert_eq!(tree.focused(), Some(inside));

    assert!(store.set(sequence, 1.into()));
    assert!(store.set(label, "updated".into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused(), Some(inside));
    assert_eq!(
        tree.kind(text),
        Some(&fret_core::NodeKind::Text("updated".into()))
    );

    assert!(store.set(open, false.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_ne!(tree.focused(), Some(target));
    assert!(store.set(sequence, 2.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused(), Some(target));
}

#[test]
fn command_context_focus_request_slot_remains_a_command_value() {
    use fret_core::ContextLookup;

    let mut blueprint = parse_blueprint(
        r#"@fret(1)
state sequence: Int = 0
template Main {
    box &other { focusable: true }
    box &target { focusable: true; command-context { custom: sequence } }
}"#,
    )
    .unwrap();
    // The Blueprint API allows context keys beyond the source surface-key grammar.
    let template = blueprint
        .declarations
        .iter_mut()
        .find(|node| node.tag == "template")
        .unwrap();
    let slot = std::sync::Arc::make_mut(&mut template.children[1].entries)
        .iter_mut()
        .find(|entry| entry.name.as_deref() == Some("context-slot:custom"))
        .unwrap();
    slot.name = Some("context-slot:@focus-request".into());
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = blueprint
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let root = mount.root();
    let [other, target]: [_; 2] = tree.children(root).try_into().unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    layout(&mut tree, root);
    assert!(tree.set_focus_in(root, other));
    for value in [0, 1] {
        let _ = store.set(sequence, value.into());
        mount.flush(&mut tree, &mut store).unwrap();
        let context = tree
            .capture_command_context(root, SeatId::PRIMARY, Some(target))
            .unwrap();
        assert_eq!(
            context.slot_typed("@focus-request", UiValue::as_i64),
            ContextLookup::Found(value)
        );
        assert_eq!(tree.focused(), Some(other));
    }
}

#[test]
fn layout_focus_observes_the_initial_width_and_then_the_threshold_crossing() {
    let source = r#"@fret(1)
template Main { box &target { width: 100vw; focusable: true; @focus { request: $(self.width) > 100 } } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let target = tree.children(mount.root())[0];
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
fn call_instance_focus_request_targets_the_single_root_from_caller_scope() {
    let source = r#"@fret(1)
template Field { state seq: Int = 99; box { focusable: true } }
template Main {
    state seq: Int = 0
    Field() { @focus { request: seq } }
}"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let target = tree.children(mount.root())[0];
    let seq = mount.local_path(mount.root_instance(), "seq").unwrap();
    layout(&mut tree, mount.root());
    assert_eq!(tree.focused(), None);
    assert!(store.set(seq, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), Some(target));

    let ambiguous = source.replace("box { focusable: true }", "box { focusable: true }; box");
    let error = parse_blueprint(&ambiguous)
        .unwrap()
        .compile(&[])
        .unwrap_err();
    assert!(
        error.message.contains("exactly one concrete root"),
        "{error}"
    );
}

#[test]
fn retiring_a_seat_discards_queued_and_future_focus_requests_for_its_old_route() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let seat = SeatId(2);
    let mut mount = parse_blueprint(FOCUS)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                presentation_seat: seat,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    let other = *tree.children(root).last().unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    assert!(tree.set_focus_for_seat(root, seat, other));
    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused_for_seat(seat), Some(other));
    tree.disconnect_gamepad_seat(seat);

    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focus_surface(seat), None);
    assert!(store.set(sequence, 2.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused_for_seat(seat), None);
    assert_eq!(tree.focus_surface(seat), None);
}

#[test]
fn normal_refresh_routes_restart_cues_and_haptics_to_each_nodes_seat() {
    use fret_core::input::HapticKind;

    let source = r#"@fret(1)
state sequence: Int = 0
keyframes pulse { from { @cue(marker, "motion/start", haptic: "light") } }
template Main {
    box &left @input-seat(left) {
        @animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", restart: sequence)
    }
    box &right {
        @animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", restart: sequence)
    }
}"#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                presentation_seat: SeatId(3),
                input_roles: vec![("left".into(), SeatId(2))],
                ..Default::default()
            },
        )
        .unwrap();
    let [left, right]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let sequence = store
        .find_path(&mount.namespace().qualify("sequence"))
        .unwrap();
    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let mut origins = tree
        .drain_cues()
        .map(|cue| {
            assert_eq!(cue.haptic, HapticKind::Light);
            (cue.source, cue.seat)
        })
        .collect::<Vec<_>>();
    origins.sort_by_key(|(_, seat)| *seat);
    assert_eq!(origins, [(left, SeatId(2)), (right, SeatId(3))]);

    tree.disconnect_gamepad_seat(SeatId(2));
    assert!(store.set(sequence, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.drain_cues()
            .map(|cue| (cue.source, cue.seat))
            .collect::<Vec<_>>(),
        [(right, SeatId(3))]
    );
}

#[test]
fn reentering_a_retained_exit_samples_the_pose_and_rebases_both_impulses() {
    let source = r#"@fret(1)
state present: Bool = true
state sequence: Int = 0
keyframes pulse { from { @cue(marker, "motion/start") } }
keyframes leave { from { opacity: 1 } to { opacity: 0 } }
template Main {
    box &other { focusable: true }
    if (present) {
        box &target {
            key: "target"
            focusable: true
            @focus { request: sequence }
            @animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", restart: sequence)
            @animation(track: "leave", frames: leave, duration: 1s, curve: "linear", phase: "exit")
        }
    }
}"#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let root = mount.root();
    let [other, target]: [_; 2] = tree.children(root).try_into().unwrap();
    layout(&mut tree, root);
    assert!(tree.set_focus_in(root, other));
    let [present, sequence] = ["present", "sequence"]
        .map(|name| store.find_path(&mount.namespace().qualify(name)).unwrap());
    assert!(store.set(present, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(0.4);
    let pose = tree.style(target).unwrap().opacity;
    assert!((0.0..1.0).contains(&pose));

    assert!(store.set(sequence, 1.into()));
    assert!(store.set(present, true.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.find_by_key(root, "target"), Some(target));
    assert_eq!(tree.style(target).unwrap().opacity, pose);
    assert_eq!(tree.focused(), Some(other));
    assert!(cues(&mut tree).is_empty());

    assert!(store.set(sequence, 2.into()));
    step(&mut tree, &mut store, &mut mount, [200.0, 200.0]);
    assert_eq!(tree.focused(), Some(target));
    assert_eq!(cues(&mut tree), ["motion/start"]);
}

#[test]
fn row_pool_mount_reacts_in_place_and_rebases_when_its_slot_is_recycled() {
    let source = r#"@fret(1)
keyframes pulse { from { @cue(marker, "motion/start") } }
template Row {
    state sequence: Int = 0
    state spacing: Duration = 0ms
    box {
        focusable: true
        @focus { request: sequence }
        @animation(track: "pulse", frames: pulse, duration: 100ms, curve: "linear", restart: sequence, delay: spacing)
    }
}"#;
    let mut tree = UiTree::new();
    tree.set_cue_capacity(8);
    let mut store = DataStore::new();
    let root = tree.spawn(fret_core::NodeKind::Box, Default::default());
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut pool = VirtualRowPool::new(module, "Row", 2, ["sequence", "spacing"]);
    let initial = [5.into(), UiValue::F64(0.0)];
    pool.reconcile(
        &mut tree,
        &mut store,
        root,
        [("first", &initial[..]), ("neighbor", &initial[..])],
    )
    .unwrap();
    let row_node = |pool: &VirtualRowPool<&str>, tree: &UiTree, key| {
        tree.children(pool.row_mount(&key).unwrap().root())[0]
    };
    let target = row_node(&pool, &tree, "first");
    let neighbor = row_node(&pool, &tree, "neighbor");
    let occupant = tree.occupant_id(target).unwrap();
    let neighbor_occupant = tree.occupant_id(neighbor).unwrap();
    layout(&mut tree, root);
    pool.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), None);
    assert!(cues(&mut tree).is_empty());

    let sequence = pool.row_path(&"first", "sequence").unwrap();
    let spacing = pool.row_path(&"first", "spacing").unwrap();
    assert!(store.set(sequence, 6.into()));
    assert!(store.set(spacing, UiValue::F64(20.0)));
    pool.flush(&mut tree, &mut store).unwrap();
    assert!(occupant.is_live_in(&tree));
    assert!(neighbor_occupant.is_live_in(&tree));
    assert_eq!(tree.focused(), Some(target));
    assert!(cues(&mut tree).is_empty());
    let _ = tree.tick_animations(0.03);
    assert_eq!(
        tree.drain_cues().map(|cue| cue.source).collect::<Vec<_>>(),
        [target]
    );
    assert!(tree.set_focus_in(root, neighbor));

    let recycled = [13.into(), UiValue::F64(0.0)];
    pool.reconcile(
        &mut tree,
        &mut store,
        root,
        [("second", &recycled[..]), ("neighbor", &initial[..])],
    )
    .unwrap();
    assert_eq!(row_node(&pool, &tree, "second"), target);
    assert!(!occupant.is_live_in(&tree));
    assert!(neighbor_occupant.is_live_in(&tree));
    layout(&mut tree, root);
    pool.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), Some(neighbor));
    assert!(cues(&mut tree).is_empty());
    assert!(store.set(pool.row_path(&"second", "sequence").unwrap(), 14.into()));
    pool.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), Some(target));
    assert_eq!(
        tree.drain_cues().map(|cue| cue.source).collect::<Vec<_>>(),
        [target]
    );
}

#[test]
fn secret_expressions_cannot_drive_either_impulse() {
    for source in [PULSE, FOCUS] {
        let source = source.replace("state sequence: Int? = 0", "extern secret sequence: Int?");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let result = blueprint
            .compile(&[])
            .and_then(|module| module.mount(&mut tree, &mut store, "Main", Default::default()));
        let error = result.unwrap_err();
        assert!(error.message.contains("secret expression"), "{error}");
        assert_eq!(tree.drain_cues().count(), 0);
        assert_eq!(tree.focused(), None);
    }
}
