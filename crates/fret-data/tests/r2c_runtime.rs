#![cfg(feature = "source")]

use fret_core::{
    UiTree,
    layout::{DisplayMode, LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, PathPrivacy, SurfaceEnvironment, UiValue,
    omega::{OmegaBundle, OmegaMountOptions},
};

#[test]
fn a_fault_in_one_binding_does_not_suppress_independent_presence_updates() {
    let source = r#"@fret(1)
extern readonly divisor: Number
extern readonly opened: Bool
export component Main() {
    stack &panel(w: 280px, h: 100px) @portal_host(space: .local, clip: .panel, modal: .local) {
        row &meter(opacity: 1.0 / divisor)
        if opened {
            row &dialog(w: 100px, h: 40px) @portal(to: &panel)
        }
    }
}
"#;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let divisor = store.path("divisor");
    let opened = store.path("opened");
    assert!(store.set(divisor, UiValue::F64(2.0)));
    assert!(store.set(opened, false.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[divisor, opened],
                ..Default::default()
            },
        )
        .unwrap();
    let node = mount.named_node("dialog").unwrap();
    assert_eq!(tree.style(node).unwrap().display_mode, DisplayMode::None);
    assert!(store.set(divisor, UiValue::F64(0.0)));
    assert!(store.set(opened, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(node).unwrap().display_mode, DisplayMode::Auto);
    assert!(store.set(divisor, UiValue::F64(4.0)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(mount.named_node("meter").unwrap())
            .unwrap()
            .opacity,
        0.25
    );
}

#[test]
fn secret_inputs_cannot_control_operations_or_public_presence() {
    for body in [
        "row { on press => { if hidden { emit publish() } } }",
        "row { on press => { if hidden { set published = true } } }",
        "if hidden { row }",
        "row(disabled: hidden)",
    ] {
        let source = format!(
            "@fret(1)\nextern readonly hidden: Secret<Bool>\nstate published: Bool = false\naction publish()\nexport component Main() {{ {body} }}"
        );
        let error = OmegaBundle::compile_single_module(&source).unwrap_err();
        assert_eq!(error.diagnostic_code(), "E501", "{body}: {error}");
    }
}

#[test]
fn hdr_colors_keep_linear_channels_and_live_surface_headroom() {
    let bundle = OmegaBundle::compile_single_module(
        r#"@fret(1)
export component Main() { row &light(bg: linear_rgba(2.0 * $env.hdr_headroom, 0.5, 1.0, 1.0)) }
"#,
    )
    .unwrap();
    assert!(bundle.header().uses_hdr_color);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let lamp = mount.named_node("light").unwrap();
    assert_eq!(tree.style(lamp).unwrap().background.r, 2.0);
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([200.0; 2]), 96.0, 1.0);
    environment.hdr_headroom = 2.0;
    mount.set_surface_environment(environment);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(lamp).unwrap().background.r, 4.0);
}

#[test]
fn rejected_reload_does_not_reacquire_a_retired_host_node_or_restore_public_read_access() {
    let source = r#"@fret(1)
extern readonly caption: String
export component Main() { col &panel { text &label(caption) } }
"#;
    let initial = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let caption = store.path("caption");
    assert!(store.set(caption, "visible".into()));
    let options = OmegaMountOptions {
        extern_paths: &[caption],
        ..Default::default()
    };
    let mut mount = initial
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let label = mount.named_node("label").unwrap();
    let panel = mount.named_node("panel").unwrap();
    let hosted = tree.spawn(fret_core::NodeKind::Box, Default::default());
    tree.append_child(panel, hosted).unwrap();
    assert!(tree.remove_subtree(hosted));
    assert!(store.set_privacy(caption, PathPrivacy::Secret));
    assert!(
        mount
            .reload(&initial, "Main", &mut tree, &mut store, options)
            .is_err()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.named_node("label"), Some(label));
    assert_eq!(tree.text_content(label).unwrap().as_str(), "");
    assert!(tree.kind(hosted).is_none());
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
}
