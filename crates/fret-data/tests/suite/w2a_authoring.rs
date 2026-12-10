use fret_core::{
    NodeKind, UiTree,
    layout::{AxisSizing, Length},
};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::Color;

#[test]
fn skins_and_root_props_reach_render_slots_and_reload_in_place() {
    let source = r#"@fret(1)
skin PreviewSkin { opacity: 0.75 }
component Preview(number: Int, ...root: Props<Layout, Paint>) {
    render_slot(id: number, skin: PreviewSkin, ...root)
}
export component Main() {
    Preview &first(number: 4294967295, w: 90px, h: 60px, opacity: 0.5)
    render_slot &second(id: 4294967295)
    host_slot &local_overlay(key: "overlay")
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [first, second, host] = tree.children(mounted.root()).try_into().unwrap();
    assert_eq!(mounted.named_node("first"), Some(first));
    assert_eq!(mounted.named_node("second"), Some(second));
    assert!(matches!(
        tree.kind(first),
        Some(NodeKind::RenderSlot { id: u32::MAX })
    ));
    assert!(matches!(
        tree.kind(second),
        Some(NodeKind::RenderSlot { id: u32::MAX })
    ));
    assert_eq!(tree.style(first).unwrap().opacity, 0.5);
    assert_eq!(
        tree.style(first).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(90.0)))
    );
    assert_eq!(tree.key(host), Some("overlay"));
    assert_eq!(mounted.host_slot("overlay"), Some(host));
    assert_eq!(mounted.host_slot("local_overlay"), None);

    let revised = source
        .replace("number: 4294967295", "number: 0")
        .replace(", opacity: 0.5", "");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mounted.root()), [first, second, host]);
    assert!(matches!(
        tree.kind(first),
        Some(NodeKind::RenderSlot { id: 0 })
    ));
    assert!(matches!(
        tree.kind(second),
        Some(NodeKind::RenderSlot { id: u32::MAX })
    ));
    assert_eq!(tree.style(first).unwrap().opacity, 0.75);
}

#[test]
fn reactive_render_slot_id_and_width_update_independently() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly slot_id: Int
extern readonly wide: Bool
export component Main() {
    render_slot &preview(id: slot_id, w: wide ? 80px : 40px)
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let slot = store.key::<i64>("slot_id");
    let wide = store.key::<bool>("wide");
    assert!(store.set_typed(slot, 7));
    assert!(store.set_typed(wide, false));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let preview = mounted.named_node("preview").unwrap();
    assert!(matches!(
        tree.kind(preview),
        Some(NodeKind::RenderSlot { id: 7 })
    ));

    assert!(store.set_typed(slot, i64::from(u32::MAX) + 1));
    assert!(store.set_typed(wide, true));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(preview).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(80.0)))
    );
    assert!(matches!(
        tree.kind(preview),
        Some(NodeKind::RenderSlot { id: 7 })
    ));

    assert!(store.set_typed(slot, 9));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mounted.named_node("preview"), Some(preview));
    assert!(matches!(
        tree.kind(preview),
        Some(NodeKind::RenderSlot { id: 9 })
    ));
}

#[test]
fn invalid_render_slot_ids_have_source_diagnostics() {
    for actual in [
        "id: -1",
        "id: 4294967296",
        "id: 1.0",
        "id: \"1\"",
        "id: null",
        "id: true",
        "id <=> slot_id",
    ] {
        let source = format!(
            "@fret(1)\nextern slot_id: Int\nexport component Main() {{ render_slot({actual}) }}"
        );
        let error = parse_blueprint(&source)
            .and_then(|blueprint| blueprint.compile(&[]))
            .unwrap_err();
        assert!(error.message.starts_with("E"), "{actual}: {error}");
        assert!(error.span.len > 0, "{actual}: {error}");
    }
}

#[test]
fn typed_keyframes_interpolate_and_restore_authored_values() {
    let source = parse_blueprint(
        r##"@fret(1)
tokens Colors as ink { muted: Color = #444444 }
keyframes change {
    from { opacity: 0.0; x: 0px; bg: $ink.muted }
    to { opacity: 1.0; x: 80px; bg: #aaaaaa }
}
export component Main() {
    frame &panel(opacity: 0.8, x: 10px, bg: #000000)
        @animation(track: "change", frames: change, duration: 1000ms, curve: .linear, fill: .none)
}
"##,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let panel = mounted.named_node("panel").unwrap();
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.style(panel).unwrap().opacity, 0.5);
    assert_eq!(tree.transform(panel).unwrap().translate[0], 40.0);
    let _ = tree.tick_animations(0.5);
    assert_eq!(tree.style(panel).unwrap().opacity, 0.8);
    assert_eq!(tree.style(panel).unwrap().background, Color::BLACK);
    assert_eq!(tree.transform(panel).unwrap().translate[0], 10.0);
}

#[test]
fn keyframes_reject_wrong_units_and_non_finite_values() {
    for property in ["x: 20deg", "rotate: 5px", "scale: 1e100", "opacity: true"] {
        let source = format!(
            "@fret(1)\nkeyframes invalid {{ from {{ {property} }} }}\nexport component Main() {{ frame @animation(track: \"test\", frames: invalid, duration: 100ms) }}"
        );
        let error = parse_blueprint(&source)
            .and_then(|blueprint| blueprint.compile(&[]))
            .expect_err(property);
        assert!(error.span.len > 0, "{property}: {error}");
    }
}

#[test]
fn host_slot_requires_a_literal_public_key() {
    for properties in [
        r#"id: "legacy""#,
        r#"key: """#,
        r#"key: "overlay", id: "legacy""#,
        "key: 17",
        "key: name",
        "key: name ?? \"fallback\"",
        "key <=> name",
    ] {
        let source = format!(
            "@fret(1)\nextern name: String\nexport component Main() {{ host_slot &local({properties}) }}"
        );
        let error = parse_blueprint(&source)
            .and_then(|blueprint| blueprint.compile(&[]))
            .unwrap_err();
        assert!(
            error.message.contains("E205") || error.message.contains("E407"),
            "{properties}: {error}"
        );
        assert!(error.span.len > 0, "{properties}: {error}");
    }
}
