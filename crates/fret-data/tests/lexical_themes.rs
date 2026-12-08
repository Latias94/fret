use fret_core::layout::{Length, ViewportMetrics};
use fret_core::{DirtyFlags, NodeId, UiTree};
use fret_data::patch::{EnvironmentScope, MountOptions, mount_blueprint, patch_blueprint};
use fret_data::{ColorScheme, DataStore, SurfaceEnvironment, UiValue, parse_blueprint};
use fret_render::Color;

fn background(tree: &UiTree, node: NodeId) -> Color {
    tree.style(node).unwrap().background
}

#[test]
fn contrast_alias_follows_a_live_lexical_override_on_mount_and_toggle() {
    let source = r#"
        @fret(1)

        @tokens {
            accent: #000000
            paint: #ffffff
        }
        theme contrast @theme(contrast: true) {
            @tokens {
                paint: $(accent)
            }
        }
        style (.swatch) {
            background: $(paint)
        }
        template Main {
            box {
                @tokens {
                    accent: ink
                }
                box {
                    class: "swatch"
                }
            }
        }
    "#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let red = Color::from_srgb8(255, 0, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let ink = store.path("ink");
    assert!(store.set(ink, UiValue::Color(red)));
    let environment = |high_contrast| SurfaceEnvironment {
        high_contrast,
        ..SurfaceEnvironment::new(ViewportMetrics::new([240.0, 120.0]), 1.0, 1.0)
    };
    let [mut normal, mut contrast] = [false, true].map(|high_contrast| {
        program
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    environment: EnvironmentScope::Initial(environment(high_contrast)),
                    ..Default::default()
                },
            )
            .unwrap()
    });
    let swatch = |tree: &UiTree, root| tree.children(tree.children(root)[0])[0];
    let [normal_swatch, contrast_swatch] =
        [normal.root(), contrast.root()].map(|root| swatch(&tree, root));
    assert_eq!(background(&tree, normal_swatch), Color::WHITE);
    assert_eq!(background(&tree, contrast_swatch), red);

    store.set_surface_environment(&tree, normal.root(), environment(true));
    normal.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, normal_swatch), red);
    assert!(store.set(ink, UiValue::Color(blue)));
    normal.flush(&mut tree, &mut store).unwrap();
    contrast.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, normal_swatch), blue);
    assert_eq!(background(&tree, contrast_swatch), blue);
    store.set_surface_environment(&tree, normal.root(), environment(false));
    normal.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, normal_swatch), Color::WHITE);
}

#[test]
fn state_initializers_read_tokens_in_their_own_template() {
    let source = r#"
        @fret(1)

        @tokens {
            ink: #000000
        }
        template Chip {
            param fallback: Color = #0000ff
            @tokens {
                ink: fallback
            }
            state paint: Color = $(ink)
            box {
                bg: paint
            }
        }
        template Main {
            @tokens {
                ink: #ff0000
            }
            state paint: Color = $(ink)
            box {
                bg: paint
            }
            Chip()
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [root, chip]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    assert_eq!(background(&tree, root), Color::from_srgb8(255, 0, 0, 255));
    assert_eq!(background(&tree, chip), Color::from_srgb8(0, 0, 255, 255));
}

#[test]
fn popup_rebinds_its_theme_when_an_anchor_parameter_changes() {
    let source = r#"
        @fret(1)

        @tokens {
            ink: #ffffff
        }
        extern readonly select_second: Bool = "select_second"
        template Popup {
            param opener: NodeRef
            box @anchor-to(opener) {
                layer: "popover"
                open: true
                box {
                    bg: $(ink)
                }
            }
            box {
                @tokens {
                    ink: #ff0000
                }
                button &first
            }
            box {
                @tokens {
                    ink: #0000ff
                }
                button &second
            }
        }
        template Main {
            Popup(opener: select_second ? &second : &first)
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let target = store.key::<bool>("select_second");
    assert!(store.set_typed(target, false));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [popup, first, second]: [_; 3] = tree.children(root).try_into().unwrap();
    let content = tree.children(popup)[0];
    let first = tree.children(first)[0];
    let second = tree.children(second)[0];
    let anchor = |tree: &UiTree| {
        tree.surface_layers(root)
            .find(|layer| layer.root == popup)
            .unwrap()
            .anchor
    };
    assert_eq!(anchor(&tree), Some(first));
    assert_eq!(
        background(&tree, content),
        Color::from_srgb8(255, 0, 0, 255)
    );
    assert!(store.set_typed(target, true));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(anchor(&tree), Some(second));
    assert_eq!(
        background(&tree, content),
        Color::from_srgb8(0, 0, 255, 255)
    );
}

#[test]
fn sibling_overrides_update_only_the_readers_of_their_own_token() {
    let source = r#"
        @fret(1)
        extern right_class: "" | "swatch"

        @tokens {
            accent: #000000
        }
        theme controls {
            @tokens {
                accent: #ffffff
            }
        }
        style (.swatch) {
            background: $(accent)
        }
        template Main {
            box &left @theme(apply: "controls") {
                @tokens {
                    accent: left_color
                }
                box &left_swatch {
                    class: "swatch"
                }
            }
            box &right @theme(apply: "controls") {
                @tokens {
                    accent: right_color
                }
                box &right_swatch { class: right_class }
            }
            box &base {
                class: "swatch"
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let left_input = store.path("left_color");
    let right_input = store.path("right_color");
    let right_class = store.key::<smol_str::SmolStr>("right_class");
    assert!(store.set_typed(right_class, "".into()));
    let red = Color::from_srgb8(255, 0, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let _ = store.set(left_input, UiValue::Color(red));
    let _ = store.set(right_input, UiValue::Color(blue));
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let [left, right, base]: [_; 3] = tree.children(mount.root()).try_into().unwrap();
    let left_swatch = tree.children(left)[0];
    let right_swatch = tree.children(right)[0];
    assert_eq!(background(&tree, left_swatch), red);
    assert_eq!(background(&tree, base), Color::BLACK);

    // Resolve a style after the first expansion, using the retained lexical scope.
    assert!(store.set_typed(right_class, "swatch".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, right_swatch), blue);
    mount.take_delta(&mut store);

    for (input, swatch, other, other_color) in [
        (left_input, left_swatch, right_swatch, blue),
        (right_input, right_swatch, left_swatch, Color::WHITE),
    ] {
        tree.clear_dirty();
        assert!(store.set(input, UiValue::Color(Color::WHITE)));
        let stats = mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(stats.derived_evaluated, 1);
        assert_eq!(stats.bindings_evaluated, 1);
        assert_eq!(stats.bindings_patched, 1);
        assert_eq!(mount.take_delta(&mut store).props_changed, [swatch]);
        assert_eq!(tree.dirty_nodes(), &[swatch]);
        assert_eq!(tree.dirty_flags(swatch), DirtyFlags::PAINT);
        assert_eq!(background(&tree, swatch), Color::WHITE);
        assert_eq!(background(&tree, other), other_color);
        assert_eq!(background(&tree, base), Color::BLACK);
    }
}

#[test]
fn popup_anchor_and_projected_slots_use_their_logical_theme_scopes() {
    let source = r#"
        @fret(1)

        @tokens {
            accent: #000000
            control.width: 36
        }
        theme outer {
            @tokens {
                control.width: 28
            }
        }
        theme inner {
            style (.chip) {
                width: $(control.width)
            }
        }
        style (.chip) {
            background: $(accent)
        }
        template Frame {
            box &frame @theme(apply: "inner") {
                @tokens {
                    accent: #00ff00
                }
                box &skin {
                    class: "chip"
                }
                slot default
                slot details {
                    box &fallback {
                        class: "chip"
                    }
                }
            }
        }
        template Main {
            box &caller @theme(apply: "outer") {
                @tokens {
                    accent: caller_color
                }
                box &popup @anchor-to(&opener) {
                    layer: "popover"
                    open: true
                    box &popup_content {
                        class: "chip"
                    }
                }
                box &opener {
                    width: 20px
                    height: 20px
                    @tokens {
                        accent: opener_color
                    }
                }
                Frame &instance() {
                    box &projected {
                        class: "chip"
                    }
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let caller_input = store.path("caller_color");
    let opener_input = store.path("opener_color");
    let red = Color::from_srgb8(255, 0, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let green = Color::from_srgb8(0, 255, 0, 255);
    let _ = store.set(caller_input, UiValue::Color(red));
    let _ = store.set(opener_input, UiValue::Color(blue));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let caller = tree.children(mount.root())[0];
    let [popup, opener, frame]: [_; 3] = tree.children(caller).try_into().unwrap();
    let popup_content = tree.children(popup)[0];
    let [skin, projected, fallback]: [_; 3] = tree.children(frame).try_into().unwrap();
    assert!(
        tree.surface_layers(mount.root())
            .any(|layer| { layer.root == popup && layer.anchor == Some(opener) })
    );
    assert_eq!(background(&tree, skin), green);
    assert_eq!(background(&tree, fallback), green);
    assert_eq!(background(&tree, popup_content), blue);
    assert_eq!(background(&tree, projected), red);
    assert_eq!(tree.style(skin).unwrap().width, Length::Px(28.0));
    assert_eq!(tree.style(projected).unwrap().width, Length::Auto);

    for (input, target) in [(caller_input, projected), (opener_input, popup_content)] {
        tree.clear_dirty();
        assert!(store.set(input, UiValue::Color(Color::WHITE)));
        let stats = mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(stats.bindings_evaluated, 1);
        assert_eq!(stats.bindings_patched, 1);
        assert_eq!(tree.dirty_nodes(), &[target]);
        assert_eq!(background(&tree, target), Color::WHITE);
    }
}

#[test]
fn popup_inherits_a_later_opener_across_authored_parents() {
    let source = r#"
        @fret(1)

        theme roomy {
            @tokens {
                control.height: 40
            }
        }
        theme compact {
            @tokens {
                control.height: 28
            }
        }
        style (.swatch) {
            background: $(accent)
            height: $(control.height)
        }
        template Main {
            box &popup_parent @theme(apply: "roomy") {
                @tokens {
                    accent: #ff0000
                }
                box &popup @anchor-to(&opener) {
                    layer: "popover"
                    open: true
                    box &content {
                        class: "swatch"
                    }
                }
                box &other {
                    class: "swatch"
                }
            }
            box &toolbar @theme(apply: "compact") {
                @tokens {
                    accent: toolbar_accent
                }
                box &controls {
                    box &opener {
                        width: 20px
                        height: 20px
                    }
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let accent = store.path("toolbar_accent");
    let red = Color::from_srgb8(255, 0, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let _ = store.set(accent, UiValue::Color(blue));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [popup_parent, toolbar]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let [popup, other]: [_; 2] = tree.children(popup_parent).try_into().unwrap();
    let content = tree.children(popup)[0];
    let opener = tree.children(tree.children(toolbar)[0])[0];
    assert!(
        tree.surface_layers(mount.root())
            .any(|layer| { layer.root == popup && layer.anchor == Some(opener) })
    );
    assert_eq!(background(&tree, content), blue);
    assert_eq!(tree.style(content).unwrap().height, Length::Px(28.0));
    assert_eq!(background(&tree, other), red);
    assert_eq!(tree.style(other).unwrap().height, Length::Px(40.0));

    tree.clear_dirty();
    assert!(store.set(accent, UiValue::Color(Color::WHITE)));
    let stats = mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(stats.bindings_evaluated, 1);
    assert_eq!(stats.bindings_patched, 1);
    assert_eq!(tree.dirty_nodes(), &[content]);
    assert_eq!(background(&tree, content), Color::WHITE);
    assert_eq!(background(&tree, other), red);
}

#[test]
fn popup_uses_the_unique_active_opener_in_its_authored_scope() {
    let source = r#"
        @fret(1)

        @tokens {
            accent: #000000
        }
        template Main {
            box &popup @anchor-to(&opener) {
                layer: "popover"
                open: true
                box &content {
                    bg: $(accent)
                }
            }
            box &toolbar {
                if (primary) {
                    @tokens {
                        accent: #ff0000
                    }
                    box &opener {
                        width: 20px
                        height: 20px
                    }
                }
                else {
                    @tokens {
                        accent: #0000ff
                    }
                    box &opener {
                        width: 20px
                        height: 20px
                    }
                }
            }
            if (duplicate) {
                box &duplicate {
                    box &opener {
                        width: 20px
                        height: 20px
                    }
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let primary = store.path("primary");
    let duplicate = store.path("duplicate");
    assert!(store.set(primary, UiValue::Bool(true)));
    assert!(store.set(duplicate, UiValue::Bool(false)));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [popup, toolbar]: [_; 2] = tree.children(root).try_into().unwrap();
    let content = tree.children(popup)[0];
    let anchor = |tree: &UiTree| {
        tree.surface_layers(root)
            .find(|layer| layer.root == popup)
            .and_then(|layer| layer.anchor)
    };
    assert_eq!(anchor(&tree), Some(tree.children(toolbar)[0]));
    assert_eq!(
        background(&tree, content),
        Color::from_srgb8(255, 0, 0, 255)
    );

    assert!(store.set(primary, UiValue::Bool(false)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(anchor(&tree), Some(tree.children(toolbar)[0]));
    assert_eq!(
        background(&tree, content),
        Color::from_srgb8(0, 0, 255, 255)
    );

    assert!(store.set(duplicate, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(anchor(&tree), None);
    assert_eq!(background(&tree, content), Color::BLACK);
}

#[test]
fn palette_and_contrast_follow_the_surface_with_explicit_density() {
    let module = parse_blueprint(
        r#"
        @fret(1)

        @tokens {
            accent: #000000
            panel: #101010
            control.height: 36
        }
        theme day @theme(palette: "light") {
            @tokens {
                accent: #262626
                panel: #eeeeee
            }
        }
        theme night @theme(palette: "dark") {
            @tokens {
                accent: #404040
                panel: #222222
            }
        }
        theme contrast @theme(contrast: true) {
            @tokens {
                accent: #ffffff
            }
        }
        theme compact {
            @tokens {
                control.height: 28
            }
        }
        theme comfortable {
            @tokens {
                control.height: 40
            }
        }
        template Main {
            box &panel {
                bg: $(panel)
            }
            box &control {
                bg: $(accent)
                width: $(env.dpi)
                height: $(control.height)
            }
            box &compact @theme(apply: "compact") {
                bg: $(accent)
                height: $(control.height)
            }
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let environment = |dpi, color_scheme, high_contrast| {
        let mut environment =
            SurfaceEnvironment::new(ViewportMetrics::new([800.0, 600.0]), dpi, dpi);
        environment.color_scheme = Some(color_scheme);
        environment.high_contrast = high_contrast;
        environment
    };
    let light = environment(1.0, ColorScheme::Light, false);
    let dark = environment(2.0, ColorScheme::Dark, true);
    let mut mount = |environment| {
        module
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    environment: EnvironmentScope::Initial(environment),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    let mut left = mount(light);
    let mut right = mount(dark);
    left.set_themes(&mut tree, &mut store, ["comfortable".into()])
        .unwrap();
    right
        .set_themes(&mut tree, &mut store, ["compact".into()])
        .unwrap();

    let [left_panel, left_control, left_compact]: [_; 3] =
        tree.children(left.root()).try_into().unwrap();
    let [right_panel, right_control, right_compact]: [_; 3] =
        tree.children(right.root()).try_into().unwrap();
    let gray = |channel| Color::from_srgb8(channel, channel, channel, 255);
    assert_eq!(background(&tree, left_panel), gray(0xee));
    assert_eq!(background(&tree, right_panel), gray(0x22));
    assert_eq!(background(&tree, left_control), gray(0x26));
    assert_eq!(background(&tree, right_control), Color::WHITE);
    assert_eq!(tree.style(left_control).unwrap().width, Length::Px(1.0));
    assert_eq!(tree.style(right_control).unwrap().width, Length::Px(2.0));

    tree.clear_dirty();
    store.set_surface_environment(
        &tree,
        left.root(),
        environment(1.0, ColorScheme::Light, true),
    );
    assert_eq!(
        right
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    let stats = left.flush(&mut tree, &mut store).unwrap();
    assert_eq!(stats.bindings_patched, 2);
    assert_eq!(tree.dirty_nodes().len(), 2);
    assert!(tree.dirty_nodes().contains(&left_control));
    assert!(tree.dirty_nodes().contains(&left_compact));
    for (node, height) in [
        (left_control, 40.0),
        (left_compact, 28.0),
        (right_control, 28.0),
        (right_compact, 28.0),
    ] {
        assert_eq!(background(&tree, node), Color::WHITE);
        assert_eq!(tree.style(node).unwrap().height, Length::Px(height));
    }
    assert_eq!(background(&tree, left_panel), gray(0xee));
    assert_eq!(background(&tree, right_panel), gray(0x22));

    store.set_surface_environment(
        &tree,
        right.root(),
        environment(2.0, ColorScheme::Light, false),
    );
    right.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        left.flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    assert_eq!(background(&tree, right_panel), gray(0xee));
    assert_eq!(background(&tree, right_control), gray(0x26));
    assert_eq!(background(&tree, left_control), Color::WHITE);
    assert_eq!(tree.style(right_control).unwrap().height, Length::Px(28.0));
}

#[test]
fn keyed_token_scopes_survive_reorder_and_release_removed_rows() {
    let source = r#"
        @fret(1)

        template Chip {
            param tint: Value
            @tokens {
                tone: $(accent)
                accent: tint
            }
            box &chip {
                bg: $(tone)
            }
        }
        template Main {
            for chip in (rows) key (chip.id) @key("chips") {
                Chip &chip(tint: chip.tint)
            }
        }
    "#;
    let row = |id, tint| {
        UiValue::Object(
            [
                ("id".into(), UiValue::I64(id)),
                ("tint".into(), UiValue::Color(tint)),
            ]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>()
            .into(),
        )
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let black = row(1, Color::BLACK);
    let white = row(2, Color::WHITE);
    let _ = store.set(rows, UiValue::List([black.clone(), white.clone()].into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [first, second]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let paths = |store: &DataStore, color: Color| {
        store
            .inspect_paths(usize::MAX)
            .find(|(_, name, value)| {
                name.ends_with("::$tone") && *value == Some(&UiValue::Color(color))
            })
            .unwrap()
            .0
    };
    assert_eq!(background(&tree, first), Color::BLACK);
    assert_eq!(background(&tree, second), Color::WHITE);
    let black_path = paths(&store, Color::BLACK);
    let white_path = paths(&store, Color::WHITE);

    assert!(store.set(rows, UiValue::List([white.clone(), black].into())));
    assert_eq!(
        mount
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    assert_eq!(tree.children(mount.root()), &[second, first]);
    let reloaded = format!("\n// Leading source text.\n{source}");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&reloaded).unwrap(),
    )
    .unwrap();
    assert_eq!(paths(&store, Color::BLACK), black_path);
    assert_eq!(paths(&store, Color::WHITE), white_path);

    assert!(store.set(rows, UiValue::List([white].into())));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(mount.root()), &[second]);
    assert_eq!(store.get(black_path), None);
    assert_eq!(store.get(white_path), Some(&UiValue::Color(Color::WHITE)));
}

#[test]
fn removing_an_inline_override_rebinds_the_named_token_and_retires_the_path() {
    let source = r#"
        @fret(1)

        theme named {
            @tokens {
                accent: #ffffff
            }
        }
        template Main {
            box &swatch @theme(apply: "named") {
                bg: $(accent)
                @tokens {
                    accent: #000000
                }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let swatch = tree.children(mount.root())[0];
    let (token, _, _) = store
        .inspect_paths(usize::MAX)
        .find(|(_, name, _)| name.ends_with("::$accent"))
        .unwrap();
    assert_eq!(background(&tree, swatch), Color::BLACK);
    let cycle = source.replace("accent: #000000", "accent: $(accent)");
    assert!(
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&cycle).unwrap()
        )
        .is_err()
    );
    assert_eq!(background(&tree, swatch), Color::BLACK);
    assert_eq!(store.get(token), Some(&UiValue::Color(Color::BLACK)));

    let next = source.replace(
        "@tokens {\n                    accent: #000000\n                }",
        "",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        parse_blueprint(&next).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.children(mount.root()), &[swatch]);
    assert_eq!(background(&tree, swatch), Color::WHITE);
    assert_eq!(store.get(token), None);
}
