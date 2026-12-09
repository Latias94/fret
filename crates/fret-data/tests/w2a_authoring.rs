use fret_core::{NodeId, NodeKind, UiTree};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::{BlendMode, TextureFit};
use smol_str::SmolStr;

#[test]
fn w2a_properties_mount_through_styles_and_templates_and_patch_in_place() {
    let source = r#"
@fret(1)

style (&panel) {
    blend-mode: "darken"
    clip-path: "polygon(0% 25%, 25% 0%, 75% 0%, 100% 25%, 100% 75%, 75% 100%, 25% 100%, 0% 75%)"
}
style (.pass) {
    blend-mode: "dst-in"
}
style (viewport) {
    fit: "cover"
}
template Pass {
    param number: Int
    forward root: Props<Layout, Paint>
    render_slot ...root {
        key: "pass"
        class: "pass"
        id: number
    }
}
template Depth {
    forward root: Props<Layout, Paint>
    box ...root
}
template Main {
    box &panel { key: "panel" }
    box {
        blend-mode: "lighten"
        clip-path: "none"
    }
    box {
        blend-mode: "subtract"
    }
    Pass &instance(number: 4294967295) { root { clip-path: "polygon(0px 0px, 90px 0px, 0px 60px)" } }
    render_slot {
        id: 4294967295
    }
    host_slot &local_overlay { key: "overlay" }
    viewport &scene
    Depth() {
        root {
            skew-x: "30deg"; skew-y: -0.25; rotate-x: "0.3rad"; rotate-y: 0.4; translate-z: "-16px"; perspective: "650px"
        }
    }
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
    let root = mounted.root();
    let children: [NodeId; 8] = tree.children(root).try_into().unwrap();
    let [panel, plain, subtract, pass, same_id, host, scene, depth] = children;
    let panel_style = tree.style(panel).unwrap();
    assert_eq!(panel_style.blend_mode, BlendMode::Darken);
    assert!(panel_style.clip_path.is_some());
    assert_eq!(tree.key(panel), Some("panel"));
    let plain_style = tree.style(plain).unwrap();
    assert_eq!(plain_style.blend_mode, BlendMode::Lighten);
    assert!(plain_style.clip_path.is_none());
    assert_eq!(
        tree.style(subtract).unwrap().blend_mode,
        BlendMode::Subtract
    );
    let pass_style = tree.style(pass).unwrap();
    assert_eq!(pass_style.blend_mode, BlendMode::DstIn);
    assert!(pass_style.clip_path.is_some());
    for slot in [pass, same_id] {
        assert!(matches!(
            tree.kind(slot),
            Some(NodeKind::RenderSlot { id: u32::MAX })
        ));
    }
    assert_eq!(tree.key(pass), Some("pass"));
    assert_eq!(tree.key(same_id), None);
    assert_eq!(tree.key(host), Some("overlay"));
    assert_eq!(mounted.host_slot("overlay"), Some(host));
    assert_eq!(mounted.host_slot("local_overlay"), None);
    assert!(matches!(
        tree.kind(scene),
        Some(NodeKind::Viewport {
            fit: TextureFit::Cover,
            ..
        })
    ));
    let transform = tree.transform(depth).unwrap();
    assert_eq!(transform.skew, [30.0_f32.to_radians(), -0.25]);
    assert_eq!((transform.rotate_x, transform.rotate_y), (0.3, 0.4));
    assert_eq!(
        (transform.translate_z, transform.perspective),
        (-16.0, 650.0)
    );

    let revised = source
        .replace("number: 4294967295", "number: 0")
        .replace("fit: \"cover\"", "fit: \"fill\"")
        .replace("; perspective: \"650px\"", "");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&revised).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(root), &children);
    assert!(matches!(
        tree.kind(pass),
        Some(NodeKind::RenderSlot { id: 0 })
    ));
    assert!(matches!(
        tree.kind(same_id),
        Some(NodeKind::RenderSlot { id: u32::MAX })
    ));
    assert!(matches!(
        tree.kind(scene),
        Some(NodeKind::Viewport {
            fit: TextureFit::Fill,
            ..
        })
    ));
    assert_eq!(tree.transform(depth).unwrap().perspective, 0.0);
}

#[test]
fn w2a_reactive_values_apply_and_invalid_updates_do_not_replace_them() {
    let source = parse_blueprint(
        r#"
        @fret(1)
        extern skin: "" | "resized"

        style (.resized) {
            width: 80px
        }
        style (viewport) {
            @transition(rotate-y, 1000.0ms, "linear")
        }
        template Main {
            render_slot {
                class: skin
                id: slot
                blend-mode: blend
                clip-path: outline
                skew-x: angle
                translate-z: depth
            }
            viewport {
                fit: fit
                rotate-y: turn
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let slot = store.key::<i64>("slot");
    let skin = store.key::<SmolStr>("skin");
    assert!(store.set_typed(skin, "".into()));
    let blend = store.key::<SmolStr>("blend");
    let outline = store.key::<SmolStr>("outline");
    let angle = store.key::<SmolStr>("angle");
    let depth = store.key::<SmolStr>("depth");
    let fit = store.key::<SmolStr>("fit");
    let turn = store.key::<f64>("turn");
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [pass, viewport]: [NodeId; 2] = tree.children(mounted.root()).try_into().unwrap();
    assert!(matches!(
        tree.kind(viewport),
        Some(NodeKind::Viewport {
            fit: TextureFit::Contain,
            ..
        })
    ));

    let polygon = "polygon(10px 5%, 100% 0%, 100% 100%, 0% 100%)";
    assert!(store.set_typed(slot, 7));
    assert!(store.set_typed(blend, "subtract".into()));
    assert!(store.set_typed(outline, polygon.into()));
    assert!(store.set_typed(angle, "10deg".into()));
    assert!(store.set_typed(depth, "25px".into()));
    assert!(store.set_typed(fit, "cover".into()));
    assert!(store.set_typed(turn, 0.4));
    mounted.flush(&mut tree, &mut store).unwrap();
    let _ = tree.tick_animations(0.5);
    assert!(matches!(
        tree.kind(pass),
        Some(NodeKind::RenderSlot { id: 7 })
    ));
    assert!(matches!(
        tree.kind(viewport),
        Some(NodeKind::Viewport {
            fit: TextureFit::Cover,
            ..
        })
    ));
    let style = tree.style(pass).unwrap();
    let transform = tree.transform(pass).unwrap();
    assert_eq!(style.blend_mode, BlendMode::Subtract);
    assert!(style.clip_path.is_some());
    assert_eq!(transform.skew[0], 10.0_f32.to_radians());
    assert_eq!(transform.translate_z, 25.0);
    assert_eq!(tree.transform(viewport).unwrap().rotate_y, 0.2);

    assert!(store.set_typed(slot, i64::from(u32::MAX) + 1));
    assert!(store.set_typed(blend, "overlay".into()));
    assert!(store.set_typed(outline, "polygon(0% 0%, 100% 100%)".into()));
    assert!(store.set(
        angle.id(),
        UiValue::Length(fret_core::layout::Length::Px(10.0))
    ));
    assert!(store.set_typed(depth, "25%".into()));
    assert!(store.set_typed(fit, "stretch".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(pass).unwrap(), style);
    assert_eq!(tree.transform(pass), Some(transform));
    assert!(matches!(
        tree.kind(pass),
        Some(NodeKind::RenderSlot { id: 7 })
    ));
    assert!(matches!(
        tree.kind(viewport),
        Some(NodeKind::Viewport {
            fit: TextureFit::Cover,
            ..
        })
    ));

    assert!(store.set_typed(skin, "resized".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let resized = tree.style(pass).unwrap();
    assert_eq!(resized.width, fret_core::layout::Length::Px(80.0));
    assert_eq!(resized.blend_mode, style.blend_mode);
    assert_eq!(resized.clip_path, style.clip_path);
    assert_eq!(tree.transform(pass), Some(transform));
    assert!(matches!(
        tree.kind(pass),
        Some(NodeKind::RenderSlot { id: 7 })
    ));

    assert!(store.set(outline.id(), UiValue::Null));
    assert!(store.set_typed(fit, "fill".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(tree.style(pass).unwrap().clip_path.is_none());
    assert!(matches!(
        tree.kind(viewport),
        Some(NodeKind::Viewport {
            fit: TextureFit::Fill,
            ..
        })
    ));
}

#[test]
fn w2a_invalid_values_produce_source_diagnostics() {
    for (element, property) in [
        ("render_slot", "`id`"),
        ("render_slot { id: -1 }", "u32"),
        ("render_slot { id: 4294967296 }", "u32"),
        ("render_slot { id: 1.0 }", "u32"),
        ("render_slot { id: \"1\" }", "u32"),
        ("render_slot { id: null }", "u32"),
        ("render_slot { id: true }", "u32"),
        ("render_slot { id <=> slot }", "id"),
        ("box { blend-mode: \"overlay\" }", "`blend-mode`"),
        ("box { blend-mode: 1 }", "`blend-mode`"),
        ("box { clip-path: true }", "`clip-path`"),
        (
            "box { clip-path: \"polygon(0% 0%, 100% 0%)\" }",
            "`clip-path`",
        ),
        (
            "box { clip-path: \"polygon(0% 0%, 100% 0%, 25% 25%, 100% 100%, 0% 100%)\" }",
            "`clip-path`",
        ),
        (
            "box { clip-path: \"polygon(0px 0px, 100px 0px, 0px 100vw)\" }",
            "`clip-path`",
        ),
        (
            "box { clip-path: \"polygon(0% 25%, 25% 0%, 75% 0%, 100% 25%, 100% 75%, 75% 100%, 50% 110%, 25% 100%, 0% 75%)\" }",
            "`clip-path`",
        ),
        ("viewport { fit: \"stretch\" }", "`fit`"),
        ("box { skew-x: \"1turn\" }", "`skew-x`"),
        ("box { rotate-x: \"2px\" }", "`rotate-x`"),
        ("box { translate-z: \"50%\" }", "`translate-z`"),
        ("box { perspective: \"4vw\" }", "`perspective`"),
    ] {
        let source = parse_blueprint(&format!("@fret(1)\ntemplate Main {{ {element} }}")).unwrap();
        let error = mount_blueprint(
            &mut UiTree::new(),
            &mut DataStore::new(),
            source,
            "Main",
            None,
        )
        .unwrap_err();
        assert!(error.message.contains(property), "{element}: {error}");
        assert!(error.span.len > 0, "{element}: {error}");
    }

    let source = parse_blueprint(
        r"
@fret(1)

template Pass {
    param number: Int
    render_slot {
        id: number
    }
}
template Main {
    Pass(number: -1)
}
    ",
    )
    .unwrap();
    let error = mount_blueprint(
        &mut UiTree::new(),
        &mut DataStore::new(),
        source,
        "Main",
        None,
    )
    .unwrap_err();
    assert!(error.message.contains("u32"), "{error}");
}

#[test]
fn w2a_keyframes_interpolate_typed_values_and_restore_authored_bases() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.animated) {
            @animation(track: "tilt", frames: tilt, duration: 1000.0ms, curve: "linear")
        }
        keyframes tilt {
            from {
                skew-x: "0deg"
                skew-y: 0
                rotate-x: 0
                rotate-y: 0
                translate-z: 0px
                perspective: 400px
            }
            to {
                skew-x: "30deg"
                skew-y: -0.2
                rotate-x: "0.8rad"
                rotate-y: 0.4
                translate-z: $(depth)
                perspective: 800px
            }
        }
        @tokens {
            depth: 80px
        }
        template Main {
            box {
                class: "animated"
                skew-x: 0.1
                skew-y: 0.2
                rotate-x: 0.3
                rotate-y: 0.4
                translate-z: 10px
                perspective: 900px
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let node = tree.children(mounted.root())[0];
    let _ = tree.tick_animations(0.5);
    let transform = tree.transform(node).unwrap();
    assert_eq!(transform.skew, [15.0_f32.to_radians(), -0.1]);
    assert_eq!((transform.rotate_x, transform.rotate_y), (0.4, 0.2));
    assert_eq!(
        (transform.translate_z, transform.perspective),
        (40.0, 600.0)
    );
    let _ = tree.tick_animations(0.5);
    let transform = tree.transform(node).unwrap();
    assert_eq!(transform.skew, [0.1, 0.2]);
    assert_eq!((transform.rotate_x, transform.rotate_y), (0.3, 0.4));
    assert_eq!(
        (transform.translate_z, transform.perspective),
        (10.0, 900.0)
    );
}

#[test]
fn w2a_keyframes_reject_wrong_units_and_non_finite_values() {
    for (name, value) in [
        ("skew-y", "\"5px\""),
        ("rotate-x", "\"15turn\""),
        ("rotate-y", "\"NaNrad\""),
        ("translate-z", "\"20%\""),
        ("perspective", "\"5rem\""),
        ("perspective", "1e100"),
    ] {
        let source = parse_blueprint(&format!(
            r"
@fret(1)

keyframes invalid {{
    from {{
        {name}: {value}
    }}
}}
template Main {{
    box
}}
"
        ))
        .unwrap();
        let error = source.compile(&[]).unwrap_err();
        assert!(
            error.message.contains("keyframe"),
            "{name} {value}: {error}"
        );
        assert!(error.span.len > 0, "{name} {value}: {error}");
    }
}

#[test]
fn render_slot_handle_is_independent_of_the_numeric_id() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(
            r#"@fret(1)
template Main { render_slot &scene { key: "preview"; id: 7 } }
"#,
        )
        .unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let slot = tree.find_by_key(mounted.root(), "preview").unwrap();
    assert!(matches!(
        tree.kind(slot),
        Some(NodeKind::RenderSlot { id: 7 })
    ));
}

#[test]
fn host_slot_requires_a_literal_public_key() {
    for properties in [
        r#"id: "legacy""#,
        r#"key: ""; id: "legacy""#,
        "key: 17",
        "key: name",
        "key: name ?? \"fallback\"",
        r#"key: "overlay"; key <=> name"#,
    ] {
        let source = format!(
            "@fret(1)\nextern name: String = \"host.name\"\n\
             template Main {{ host_slot &local {{ {properties} }} }}\n"
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let error = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`host_slot` requires a non-empty literal `key`"),
            "{error}"
        );
    }

    let error = parse_blueprint(
        "@fret(1)\ntemplate Main { host_slot { key: \"overlay\"; id: \"legacy\" } }",
    )
    .unwrap()
    .compile(&[])
    .unwrap_err();
    assert!(error.to_string().contains("Remove `id`"), "{error}");
}
