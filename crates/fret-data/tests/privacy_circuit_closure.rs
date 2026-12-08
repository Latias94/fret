use fret_core::{
    NodeKind, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, PathPrivacy, SandboxPolicy, UiValue, parse_blueprint,
    patch::{CompiledIr, CompiledModule, MountOptions},
    schema::{EngineRegistryPins, EngineSchemaManifest},
};

fn manifest(module: &CompiledModule) -> EngineSchemaManifest {
    let digest = "0".repeat(64);
    module
        .engine_schema_manifest(
            1,
            EngineRegistryPins {
                intrinsics: digest.clone(),
                codecs: digest.clone(),
                directives: digest.clone(),
                capabilities: digest.clone(),
                reflection: digest,
            },
        )
        .unwrap()
}

fn compile_and_mount(
    source: &str,
) -> Result<(UiTree, DataStore, fret_data::patch::MountedBlueprint), fret_data::BlueprintError> {
    let blueprint = parse_blueprint(source)?;
    let module = blueprint.compile(&[])?;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = module.mount(&mut tree, &mut store, "Main", MountOptions::default())?;
    Ok((tree, store, mount))
}

#[test]
fn portable_ir_allows_local_bindings_shadowing_secret_extern_and_rejects_unshadowed_reads() {
    let shadowed = r#"@fret(1)
extern secret token: String
template Main {
    state token: String = "public-local"
    let token = "shadowed-let"
    text(token) { key: "out" }
}
"#;
    let module = parse_blueprint(shadowed).unwrap().compile(&[]).unwrap();
    let (ir, _) = module
        .compiled_ir()
        .expect("shadowed local should verify in portable IR");
    let bytes = ir.to_fretb(&manifest(&module), &[]).unwrap();
    let loaded = CompiledIr::load_fretb(
        &bytes,
        &manifest(&module),
        &[],
        &SandboxPolicy::trusted(),
        None,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = loaded
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "out").unwrap();
    assert_eq!(
        tree.kind(node),
        Some(&NodeKind::Text("shadowed-let".into()))
    );

    let unshadowed_field = r#"@fret(1)
struct SecretBox {
    code: Int
}
extern secret box_val: SecretBox
template Main {
    text(f"{box_val.code}") { key: "leak" }
}
"#;
    let module = parse_blueprint(unshadowed_field)
        .unwrap()
        .compile(&[])
        .unwrap();
    let err = module
        .compiled_ir()
        .expect_err("unshadowed secret struct field read must be rejected in portable IR");
    assert!(
        err.to_string().contains("secret")
            || matches!(err, fret_data::patch::FretbError::Invalid(_)),
        "unexpected error: {err}"
    );
}

#[test]
fn secret_taint_propagates_through_pure_fn_nominal_context_and_record_spread() {
    let through_fn = r#"@fret(1)
extern secret code: Int
fn scale_up(x: Int) -> Int = x * 2 + 4
template Main {
    box {
        width: scale_up(code) * 1px
        on click => {}
    }
}
"#;
    let err =
        compile_and_mount(through_fn).expect_err("secret through pure fn must taint geometry");
    assert!(
        err.to_string().contains("secret"),
        "unexpected error: {err}"
    );

    let through_context = r#"@fret(1)
extern secret secret_w: Int
context width_ctx: Int = 10
template Leaf {
    consume width_ctx as w
    box {
        width: w * 1px
        on click => {}
    }
}
template Main {
    provide width_ctx: secret_w
    Leaf()
}
"#;
    let err = compile_and_mount(through_context)
        .expect_err("secret through nominal context must taint geometry");
    assert!(
        err.to_string().contains("secret"),
        "unexpected error: {err}"
    );

    let through_spread = r#"@fret(1)
struct Stats {
    pub_val: Int
    hidden: Int
}
extern secret stats: Stats
template Main {
    let copy: Stats = { ...stats, pub_val: 1 }
    box {
        width: copy.hidden * 1px
        on click => {}
    }
}
"#;
    let err = compile_and_mount(through_spread)
        .expect_err("secret through record spread must taint geometry");
    assert!(
        err.to_string().contains("secret"),
        "unexpected error: {err}"
    );
}

#[test]
fn focus_request_rejects_secret_control_taint_on_focus_eligibility_props() {
    let disabled_on_self = r#"@fret(1)
extern secret blocked: Bool
state ready: Bool = false
template Main {
    button {
        key: "target"
        disabled: blocked
        @focus { request: ready }
    }
}
"#;
    let err = compile_and_mount(disabled_on_self)
        .expect_err("@focus { request: } must reject secret disabled prop on self");
    assert!(
        err.to_string().contains("secret"),
        "unexpected error: {err}"
    );

    let disabled_on_ancestor = r#"@fret(1)
extern secret blocked: Bool
state ready: Bool = false
template Main {
    box {
        disabled: blocked
        button {
            key: "target"
            @focus { request: ready }
        }
    }
}
"#;
    let err = compile_and_mount(disabled_on_ancestor)
        .expect_err("@focus { request: } must reject secret disabled prop on ancestor");
    assert!(
        err.to_string().contains("secret"),
        "unexpected error: {err}"
    );

    let focus_mode_secret = r#"@fret(1)
extern secret blocked: Bool
state ready: Bool = false
template Main {
    button {
        key: "target"
        focus-mode: blocked ? "none" : "all"
        @focus { request: ready }
    }
}
"#;
    let err = compile_and_mount(focus_mode_secret)
        .expect_err("@focus { request: } must reject secret focus-mode prop");
    assert!(
        err.to_string().contains("secret"),
        "unexpected error: {err}"
    );
}

#[test]
fn dynamic_set_privacy_secret_rejects_compound_focus_eligibility_and_cancels_restart_markers() {
    // 1. Dynamic set_privacy on a compound disabled expression feeding a @focus { request: } target.
    // Using `gate == false` (which evaluates to Bool even when redacted to Null) proves
    // `validate_effect_ownership` itself re-runs and blocks the secret side channel!
    let dynamic_focus = r#"@fret(1)
extern gate: Bool
extern ready: Bool
template Main {
    button {
        key: "target"
        disabled: gate == false
        @focus { request: ready }
    }
}
"#;
    let module = parse_blueprint(dynamic_focus)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let gate = store.path("gate");
    let ready = store.path("ready");
    let _ = store.set(gate, UiValue::Bool(true));
    let _ = store.set(ready, UiValue::Bool(false));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    assert!(store.set_privacy(gate, PathPrivacy::Secret));
    let _ = store.set(ready, UiValue::Bool(true));
    let err = store
        .publish_frame(&mut tree, [&mut mount])
        .expect_err("promoting gate to Secret must fail admission for @focus { request: } target");
    assert!(
        err.to_string().contains("secret"),
        "unexpected error: {err}"
    );
    assert_eq!(tree.focused(), None);

    // 2. Dynamic set_privacy mid-flight on @animation(restart:) cancels queued marker emissions!
    let restart_markers = r#"@fret(1)
extern pulse: Int
action hit() = "hit"
keyframes ping {
    from { opacity: 0.2 }
    50% { @cue(marker, "motion/mid") }
    to { opacity: 1.0; emit hit() }
}
template Main {
    box {
        key: "actor"
        @animation(track: "ping", frames: "ping", duration: 1000ms, curve: "linear", restart: pulse)
    }
}
"#;
    let module = parse_blueprint(restart_markers)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let pulse = store.path("pulse");
    let _ = store.set(pulse, UiValue::I64(0));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 200.0])));

    // Trigger restart while pulse is still Public.
    let _ = store.set(pulse, UiValue::I64(1));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    // Advance 200ms (before the 50% / 500ms marker).
    assert!(tree.tick_animations(0.2));
    assert_eq!(tree.drain_actions().count(), 0);

    // Promote pulse to Secret mid-flight before the 50% marker fires.
    assert!(store.set_privacy(pulse, PathPrivacy::Secret));
    let _ = store.flush(&mut tree);

    // Advance past 50% and completion: the cancelled animation must emit ZERO markers!
    let _ = tree.tick_animations(1.0);
    let emitted: Vec<_> = tree
        .drain_actions()
        .filter(|action| matches!(action, UiAction::Trigger { .. }))
        .collect();
    assert!(
        emitted.is_empty(),
        "mid-flight set_privacy(Secret) on @animation(restart:) leaked queued markers: {emitted:?}"
    );
}

#[test]
fn synchronous_circuit_diamond_rank_branch_gating_and_comparator_cutoff() {
    // 1. Diamond single-pass topological rank: zero transient clamp faults.
    let diamond = r#"@fret(1)
extern base: Int
computed lo: Int = base * 2
computed hi: Int = base * 2 + 10
computed clamped: Int = clamp(base * 2 + 5, lo, hi)
template Main {
    text(f"{clamped}") { key: "out" }
}
"#;
    let module = parse_blueprint(diamond).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let base = store.path("base");
    let _ = store.set(base, UiValue::I64(0));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let out = tree.find_by_key(mount.root(), "out").unwrap();
    assert_eq!(tree.kind(out), Some(&NodeKind::Text("5".into())));

    let _ = store.set(base, UiValue::I64(100));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(tree.kind(out), Some(&NodeKind::Text("205".into())));
    assert_eq!(store.evaluation_faults(), Default::default());

    // 2. Structural branch-gating priority: deactivating `if (hp_max > 0)` in the same frame as
    // `hp_max = 0` must emit ZERO zero-divisor faults for both inline bindings and child
    // template `computed` values.
    let branch_gating = r#"@fret(1)
extern hp: Number
extern hp_max: Number
template Meter {
    computed ratio: Number = hp / hp_max
    text(f"{ratio}") { key: "child_ratio" }
}
template Main {
    if (hp_max > 0.0) {
        box {
            text(f"{hp / hp_max}") { key: "inline_ratio" }
            Meter()
        }
    }
}
"#;
    let module = parse_blueprint(branch_gating)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hp = store.path("hp");
    let hp_max = store.path("hp_max");
    let _ = store.set(hp, UiValue::F64(50.0));
    let _ = store.set(hp_max, UiValue::F64(100.0));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    assert_eq!(store.evaluation_faults().zero_divisor, 0);

    let _ = store.set(hp_max, UiValue::F64(0.0));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(
        store.evaluation_faults().zero_divisor,
        0,
        "deactivating branch in the same transaction as hp_max=0 must not record zero_divisor"
    );
    assert!(tree.find_by_key(mount.root(), "inline_ratio").is_none());
    assert!(tree.find_by_key(mount.root(), "child_ratio").is_none());

    // 2b. Exiting `@animation(..., phase: "exit")` branch stays mounted as `PseudoState::EXITING`,
    // and its frozen bindings must likewise emit ZERO zero-divisor faults when `hp_max` drops to 0.
    let exiting_branch = r#"@fret(1)
extern hp: Number
extern hp_max: Number
keyframes fade_out {
    from { opacity: 1.0 }
    to { opacity: 0.0 }
}
style (.panel) {
    @animation(track: "exit", frames: "fade_out", duration: 200ms, curve: "linear", phase: "exit")
}
template Main {
    if (hp_max > 0.0) {
        box {
            class: "panel"
            key: "panel"
            text(f"{hp / hp_max}") { key: "exit_ratio" }
        }
    }
}
"#;
    let module = parse_blueprint(exiting_branch)
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hp = store.path("hp");
    let hp_max = store.path("hp_max");
    let _ = store.set(hp, UiValue::F64(50.0));
    let _ = store.set(hp_max, UiValue::F64(100.0));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let _ = store.set(hp_max, UiValue::F64(0.0));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert!(
        tree.find_by_key(mount.root(), "panel").is_some(),
        "exit animation must keep panel mounted in EXITING state"
    );
    assert_eq!(
        store.evaluation_faults().zero_divisor,
        0,
        "exiting branch must not evaluate frozen interior bindings into zero_divisor"
    );

    // 3. Comparator equality latch cutoff & numeric -0.0 == 0.0 semantics.
    let cutoff = r#"@fret(1)
extern hp: Number
computed is_low: Bool = hp < 20.0
computed neg_zero_eq: Bool = (-0.0) == 0.0
template Main {
    text(is_low ? "LOW" : "OK") { key: "status" }
    text(neg_zero_eq ? "EQ" : "NE") { key: "negz" }
}
"#;
    let module = parse_blueprint(cutoff).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hp = store.path("hp");
    let _ = store.set(hp, UiValue::F64(100.0));
    let mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let negz = tree.find_by_key(mount.root(), "negz").unwrap();
    assert_eq!(tree.kind(negz), Some(&NodeKind::Text("EQ".into())));

    // Moving hp from 100.0 -> 80.0 keeps `is_low == false`, so downstream binding must NOT rerun!
    let _ = store.set(hp, UiValue::F64(80.0));
    let stats = store.flush(&mut tree);
    assert_eq!(stats.derived_evaluated, 1);
    assert_eq!(
        stats.bindings_evaluated, 0,
        "unchanged comparator output must short-circuit downstream binding evaluation"
    );
}
