#![cfg(feature = "source")]

use fret_core::{
    UiTree,
    layout::{DisplayMode, LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, PathPrivacy, UiValue,
    omega::{OmegaBundle, OmegaMountOptions},
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};

fn assert_secret_error(source: &str) {
    let error = OmegaBundle::compile_single_module(source).unwrap_err();
    assert_eq!(error.diagnostic_code(), "E501", "{error:?}");
}

fn mount(source: &str, tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(tree, store, "Main", MountOptions::default())
        .unwrap()
}

#[test]
fn abi_v1_resolves_local_shadowing_without_exposing_the_secret_extern() {
    let bundle = OmegaBundle::compile_single_module(
        r#"@fret(1)
extern readonly secret caption: String = "host.caption"
export component Main() {
    state caption: String = "public-local"
    text &state_label(caption)
    col {
        let caption = "shadowed-let"
        text &let_label(caption)
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("host.caption");
    assert!(store.set(path, "private caption".into()));
    assert!(store.set_privacy(path, PathPrivacy::Secret));
    let mounted = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[path],
                ..Default::default()
            },
        )
        .unwrap();
    for (handle, text) in [
        ("state_label", "public-local"),
        ("let_label", "shadowed-let"),
    ] {
        let label = mounted.named_node(handle).unwrap();
        assert_eq!(tree.text_content(label).unwrap().as_str(), text);
    }
}

#[test]
fn unshadowed_secret_field_cannot_drive_intrinsic_text() {
    assert_secret_error(
        r#"@fret(1)
struct SecretBox { code: Int }
extern readonly secret box_val: SecretBox
export component Main() { text(f"{box_val.code}") }
"#,
    );
}

#[test]
fn pure_fn_cannot_launder_secret_geometry() {
    assert_secret_error(
        r#"@fret(1)
extern readonly secret code: Int
fn scale_up<T>(x: T) -> T = x * 2 + 4
export component Main() { row(w: scale_up(code) * 1dp) }
"#,
    );
}

#[test]
fn nominal_context_and_record_spread_cannot_launder_secret_geometry() {
    assert_secret_error(
        r#"@fret(1)
extern readonly secret secret_width: Length
context width_ctx: Length = 10dp
component Leaf() {
    consume width_ctx as extent
    row(w: extent)
}
export component Main() {
    provide width_ctx: secret_width
    Leaf()
}
"#,
    );
    assert_secret_error(
        r#"@fret(1)
struct Stats { score: Int; hidden: Length }
extern readonly secret stats: Stats
export component Main() {
    let copy: Stats = { ...stats, score: 1 }
    row(w: copy.hidden)
}
"#,
    );
}

#[test]
fn secret_values_cannot_control_focus_requests_or_target_presence() {
    for node in [
        "row @focus(request: serial)",
        "if serial == 0 { row @focus(request: 1) }",
    ] {
        assert_secret_error(&format!(
            "@fret(1)\nextern readonly secret serial: Int\nexport component Main() {{ {node} }}"
        ));
    }
}

#[test]
fn changing_path_privacy_revokes_live_text_and_diagnostic_visibility() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let caption = store.path("caption");
    let original = "initially public caption";
    let replacement = "new private caption";
    assert!(store.set(caption, original.into()));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly caption: String = "caption"
export component Main() { text &label(f"Label: {caption}", w: 160dp, truncate: true) }
"#,
        &mut tree,
        &mut store,
    );
    let label = mounted.named_node("label").unwrap();
    assert_eq!(
        tree.text_content(label).unwrap().as_str(),
        format!("Label: {original}")
    );
    let generation = store.privacy_generation();
    assert!(store.set_privacy(caption, PathPrivacy::Secret));
    assert_eq!(store.privacy_generation(), generation + 1);
    assert!(store.set(caption, replacement.into()));
    assert!(store.public_value(caption).is_none());
    assert_eq!(
        store
            .inspect_paths(usize::MAX)
            .find(|(id, ..)| *id == caption),
        Some((caption, "caption", None)),
    );
    let mut restored = DataStore::new();
    restored.hydrate(&store.snapshot());
    assert!(restored.find_path("caption").is_none());

    store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    assert_eq!(mounted.named_node("label"), Some(label));
    let displayed = tree.text_content(label).unwrap().as_str();
    assert!(!displayed.contains(original), "{displayed}");
    assert!(!displayed.contains(replacement), "{displayed}");

    assert!(store.set_privacy(caption, PathPrivacy::Public));
    store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    assert_eq!(
        tree.text_content(label).unwrap().as_str(),
        format!("Label: {replacement}")
    );
}

#[test]
fn promoting_a_restart_source_to_secret_cancels_pending_markers() {
    let bundle = OmegaBundle::compile_single_module(
        r#"@fret(1)
extern readonly pulse: Int? = "pulse"
action completed() = "completed"
keyframes ping {
    from { opacity: 0.2 }
    50% { opacity: 0.6; emit completed() }
    to { opacity: 1.0; emit completed() }
}
export component Main() {
    row &actor(w: 30dp, h: 20dp)
        @animation(track: "ping", frames: ping, duration: 1s, curve: .linear, restart: pulse)
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let pulse = store.path("pulse");
    assert!(store.set(pulse, 0_i64.into()));
    let mut mounted = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[pulse],
                actions: &["completed"],
                ..Default::default()
            },
        )
        .unwrap();
    let actor = mounted.named_node("actor").unwrap();
    assert!(store.set(pulse, 1_i64.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.animation_running(actor));
    for elapsed in [0.6, 0.5] {
        assert!(tree.tick_animations(elapsed));
        assert!(
            matches!(tree.drain_actions().collect::<Vec<_>>().as_slice(),
            [fret_core::UiAction::Trigger { source, action, .. }]
                if *source == actor && store.action_interner().resolve(*action) == Some("completed"))
        );
    }

    assert!(store.set(pulse, 2_i64.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.tick_animations(0.2));
    assert!(tree.animation_running(actor));
    assert_eq!(tree.pending_actions().len(), 0);
    assert!(store.set_privacy(pulse, PathPrivacy::Secret));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(1.0);
    assert!(!tree.animation_running(actor));
    assert_eq!(tree.drain_actions().count(), 0);
}

#[test]
fn synchronous_circuit_settles_a_diamond_before_its_consumer() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let base = store.path("base");
    assert!(store.set(base, 0_i64.into()));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly base: Int = "base"
export component Main() {
    computed lo: Int = base * 2
    computed hi: Int = base * 2 + 10
    computed bounded: Int = clamp(lo, base * 2 + 5, hi)
    text &label(f"{bounded}")
}
"#,
        &mut tree,
        &mut store,
    );
    let label = mounted.named_node("label").unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "5");
    assert!(store.set(base, 100_i64.into()));
    store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "205");
    assert_eq!(store.evaluation_faults(), Default::default());
}

#[test]
fn deactivating_a_branch_keeps_its_exit_snapshot_frozen() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hp = store.path("hp");
    let hp_max = store.path("hp_max");
    assert!(store.set(hp, UiValue::F64(50.0)));
    assert!(store.set(hp_max, UiValue::F64(100.0)));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly hp: Number = "hp"
extern readonly hp_max: Number = "hp_max"
keyframes fade_out { from { opacity: 1.0 } to { opacity: 0.0 } }
component Meter() {
    computed fraction: Number = hp / hp_max
    text(f"{fraction:.2}")
}
export component Main() {
    if hp_max > 0.0 {
        col &panel(w: 100dp, h: 60dp)
            @animation(track: "exit", frames: fade_out, duration: 200ms, curve: .linear, phase: .exit) {
            text &label(f"{hp / hp_max:.2}")
            Meter()
        }
    }
}
"#,
        &mut tree,
        &mut store,
    );
    let panel = mounted.named_node("panel").unwrap();
    let label = mounted.named_node("label").unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "0.50");
    tree.layout(LayoutPass::new(ViewportMetrics::new([320.0, 200.0])));
    let bounds = tree.bounds(panel).unwrap();
    assert!(store.set(hp_max, UiValue::F64(0.0)));
    store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    assert!(tree.is_exiting_snapshot(panel));
    assert_eq!(tree.exit_snapshot_bounds(panel), Some(bounds));
    assert_eq!(tree.text_content(label).unwrap().as_str(), "0.50");
    assert_eq!(store.evaluation_faults().zero_divisor, 0);
    assert!(tree.tick_animations(0.25));
    store.publish_frame(&mut tree, [&mut mounted]).unwrap();
    assert!(!tree.is_exiting_snapshot(panel));
    assert_eq!(tree.style(panel).unwrap().display_mode, DisplayMode::None);
}

#[test]
fn equal_comparator_output_preserves_the_projected_node_until_the_threshold_changes() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let hp = store.path("hp");
    assert!(store.set(hp, UiValue::F64(100.0)));
    let mut mounted = mount(
        r#"@fret(1)
extern readonly hp: Number = "hp"
export component Main() {
    computed is_low: Bool = hp < 20.0
    computed neg_zero_eq: Bool = (-0.0) == 0.0
    text &status(is_low ? "LOW" : "OK")
    text &negz(neg_zero_eq ? "EQ" : "NE")
}
"#,
        &mut tree,
        &mut store,
    );
    let status = mounted.named_node("status").unwrap();
    let negz = mounted.named_node("negz").unwrap();
    assert_eq!(tree.text_content(negz).unwrap().as_str(), "EQ");
    for (value, text) in [(80.0, "OK"), (10.0, "LOW")] {
        assert!(store.set(hp, UiValue::F64(value)));
        store.publish_frame(&mut tree, [&mut mounted]).unwrap();
        assert_eq!(mounted.named_node("status"), Some(status));
        assert_eq!(tree.text_content(status).unwrap().as_str(), text);
    }
}
