use fret_core::{SeatId, UiTree, layout::ViewportMetrics};
use fret_data::{
    DataStore, UiBlueprint, UiValue,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    frame::SurfaceFrameInput,
    parse_blueprint,
    patch::{MountOptions, patch_blueprint},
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
template Main {
    box &scroller {
        width: 100px
        height: 80px
        scroll-axis: "vertical"
        flex-direction: "column"
        box { height: 250px; flex-shrink: 0 }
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
    let scroll = tree.children(mount.root())[0];
    let target = tree.children(scroll)[1];
    let input =
        SurfaceFrameInput::new(mount.root(), ViewportMetrics::new([200.0, 200.0]), 1.0, 0.0);
    input.layout(&mut tree, &mut Default::default());
    assert!(tree.scroll_limit(scroll)[1] > 0.0);
    assert_eq!(tree.scroll_offset(scroll)[1], 0.0);

    assert!(store.set(sequence, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), Some(target));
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
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), Some(inside));
    assert_eq!(
        tree.kind(text),
        Some(&fret_core::NodeKind::Text("updated".into()))
    );

    assert!(store.set(open, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_ne!(tree.focused(), Some(target));
    assert!(store.set(sequence, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.focused(), Some(target));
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
