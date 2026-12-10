use fret_core::layout::{AxisSizing, LayoutPass, Length, ViewportMetrics};
use fret_core::{NodeId, UiTree};
use fret_data::omega::{OmegaBundle, OmegaMountOptions};
use fret_data::{DataStore, SurfaceEnvironment, UiValue};
use fret_render::Color;

fn background(tree: &UiTree, node: NodeId) -> Color {
    tree.style(node).unwrap().background
}

const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);
const BLUE: Color = Color::from_linear(0.0, 0.0, 1.0, 1.0);
const GREEN: Color = Color::from_linear(0.0, 1.0, 0.0, 1.0);

#[test]
fn contrast_alias_resolves_after_inherited_theme_overrides() {
    let bundle = OmegaBundle::compile_single_module(r##"@fret(1)
tokens Palette {
    accent: Color = #000000
    paint: Color = #ffffff
}
theme contrast for Palette { paint = $Palette.accent }
theme red_contrast for Palette extends contrast { accent = #ff0000 }
theme blue_contrast for Palette extends contrast { accent = #0000ff }
extern readonly cool: Bool
export component Main() {
    col @theme(apply: $env.prefers_high_contrast ? (cool ? blue_contrast : red_contrast) : Palette) {
        row &swatch(bg: $Palette.paint)
    }
}
"##).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let cool = store.path("cool");
    assert!(store.set(cool, UiValue::Bool(false)));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[cool],
                ..Default::default()
            },
        )
        .unwrap();
    let swatch = mount.named_node("swatch").unwrap();
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new([240.0, 120.0]), 1.0, 1.0);
    assert_eq!(background(&tree, swatch), Color::WHITE);

    environment.high_contrast = true;
    mount.set_surface_environment(environment);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, swatch), RED);
    assert!(store.set(cool, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, swatch), BLUE);
    environment.high_contrast = false;
    mount.set_surface_environment(environment);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, swatch), Color::WHITE);
}

#[test]
fn state_initializers_read_tokens_in_their_component_entry_scope() {
    let bundle = OmegaBundle::compile_single_module(
        r##"@fret(1)
tokens Palette { ink: Color = #000000 }
theme warm for Palette { ink = #ff0000 }
theme cool for Palette { ink = #0000ff }
component Chip() {
    state paint: Color = $Palette.ink
    row(bg: paint)
}
export component Main() {
    col @theme(apply: warm) { Chip &warm_chip() }
    col @theme(apply: cool) { Chip &cool_chip() }
}
"##,
    )
    .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    assert_eq!(
        background(&tree, mount.named_node("warm_chip").unwrap()),
        RED
    );
    assert_eq!(
        background(&tree, mount.named_node("cool_chip").unwrap()),
        BLUE
    );
}

#[test]
fn switching_sibling_themes_updates_only_their_lexical_readers() {
    let bundle = OmegaBundle::compile_single_module(
        r##"@fret(1)
tokens Palette { accent: Color = #000000 }
theme warm for Palette { accent = #ff0000 }
theme cool for Palette { accent = #0000ff }
theme bright for Palette { accent = #ffffff }
extern readonly left_bright: Bool
extern readonly right_bright: Bool
extern readonly show_right: Bool
export component Main() {
    col @theme(apply: left_bright ? bright : warm) { row &left(bg: $Palette.accent) }
    col @theme(apply: right_bright ? bright : cool) {
        row &right { when (show_right) { bg: $Palette.accent } }
    }
    row &base(bg: $Palette.accent)
}
"##,
    )
    .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let paths = ["left_bright", "right_bright", "show_right"].map(|name| store.path(name));
    let [left_bright, right_bright, show_right] = paths;
    for path in paths {
        assert!(store.set(path, UiValue::Bool(false)));
    }
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &paths,
                ..Default::default()
            },
        )
        .unwrap();
    let [left, right, base] = ["left", "right", "base"].map(|name| mount.named_node(name).unwrap());
    assert_eq!(background(&tree, left), RED);
    assert_eq!(background(&tree, base), Color::BLACK);

    assert!(store.set(show_right, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(background(&tree, right), BLUE);

    for (input, changed, sibling, sibling_color) in [
        (left_bright, left, right, BLUE),
        (right_bright, right, left, Color::WHITE),
    ] {
        tree.clear_dirty();
        let sibling_context = tree.node_theme_context(sibling);
        assert!(store.set(input, UiValue::Bool(true)));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(background(&tree, changed), Color::WHITE);
        assert_eq!(background(&tree, sibling), sibling_color);
        assert_eq!(tree.node_theme_context(sibling), sibling_context);
        assert_eq!(background(&tree, base), Color::BLACK);
        assert!(!tree.dirty_nodes().contains(&sibling));
        assert!(!tree.dirty_nodes().contains(&base));
    }
}

#[test]
fn portals_and_slots_follow_lexical_themes_across_mount_parents() {
    let bundle = OmegaBundle::compile_single_module(r##"@fret(1)
tokens Palette { accent: Color = #000000; span: Length = 36px }
theme caller for Palette { accent = #ff0000; span = 28px }
theme callee for Palette extends caller { accent = #00ff00 }
theme toolbar for Palette { accent = #0000ff }
theme bright for Palette extends caller { accent = #ffffff }
extern readonly highlight: Bool
component Panel() {
    col @theme(apply: callee) {
        row(bg: $Palette.accent, w: $Palette.span)
        slot body
        slot footer { row(bg: $Palette.accent) }
    }
}
export component Main() {
    col &surface(w: 240px, h: 120px) @portal_host(space: .local, clip: .panel, modal: .local) {
        col &scope @theme(apply: highlight ? bright : caller) {
            row &popup(w: $Palette.span, h: 10px, bg: $Palette.accent)
                @portal(to: &surface) @anchor_to(&opener, placement: .bottom_start, collision: .none)
            Panel &panel() { fill body { row(bg: $Palette.accent) } }
        }
        col @theme(apply: toolbar) {
            row &opener(w: 20px, h: 20px, bg: $Palette.accent)
        }
    }
}
"##).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let highlight = store.path("highlight");
    assert!(store.set(highlight, UiValue::Bool(false)));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            OmegaMountOptions {
                extern_paths: &[highlight],
                ..Default::default()
            },
        )
        .unwrap();
    let [surface, popup, opener, panel] =
        ["surface", "popup", "opener", "panel"].map(|name| mount.named_node(name).unwrap());
    let [body, projected, fallback]: [_; 3] = tree.children(panel).try_into().unwrap();
    assert_eq!(tree.portal_host(popup).unwrap().panel(), surface);
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])));
    let anchor = tree.bounds(opener).unwrap();
    assert_eq!(
        tree.layer_placement(popup).unwrap().bounds.y,
        anchor.y + anchor.height
    );
    for (node, color) in [
        (body, GREEN),
        (fallback, GREEN),
        (projected, RED),
        (popup, RED),
        (opener, BLUE),
    ] {
        assert_eq!(background(&tree, node), color, "{node:?}");
    }
    assert_eq!(
        tree.style(body).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(28.0)))
    );
    assert_eq!(tree.style(projected).unwrap().w, None);

    assert!(store.set(highlight, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(panel), [body, projected, fallback]);
    for (node, color) in [
        (body, GREEN),
        (fallback, GREEN),
        (projected, Color::WHITE),
        (popup, Color::WHITE),
        (opener, BLUE),
    ] {
        assert_eq!(background(&tree, node), color, "{node:?}");
    }
}

#[test]
fn contrast_and_view_scale_stay_surface_local_with_explicit_density() {
    let bundle = OmegaBundle::compile_single_module(
        r##"@fret(1)
tokens Palette { ink: Color = #202020 }
theme contrast for Palette { ink = #ffffff }
tokens Density { control: Length = 36px }
theme compact for Density { control = 28px }
theme comfortable for Density { control = 40px }
component Controls() {
    col @theme(apply: $env.prefers_high_contrast ? contrast : Palette) {
        row &control(w: 10px * $view.hud_scale, h: $Density.control, bg: $Palette.ink)
        row &compact_control(h: $Density.control, bg: $Palette.ink) @theme(apply: compact)
    }
}
export component Roomy() { col @theme(apply: comfortable) { Controls() } }
export component Dense() { col @theme(apply: compact) { Controls() } }
"##,
    )
    .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let environment = |scale, high_contrast| SurfaceEnvironment {
        high_contrast,
        ..SurfaceEnvironment::new(ViewportMetrics::new([800.0, 600.0]), 1.0, scale)
    };
    let [mut left, mut right] =
        [("Roomy", 1.0, false), ("Dense", 2.0, true)].map(|(entry, scale, high_contrast)| {
            bundle
                .mount(
                    entry,
                    &mut tree,
                    &mut store,
                    OmegaMountOptions {
                        environment: Some(environment(scale, high_contrast)),
                        ..Default::default()
                    },
                )
                .unwrap()
        });
    let normal = Color::from_srgb8(32, 32, 32, 255);
    let controls = [&left, &right].map(|mount| {
        tree.children(tree.children(tree.children(mount.root())[0])[0])
            .try_into()
            .unwrap()
    });
    let [[left_default, left_compact], [right_default, right_compact]]: [[NodeId; 2]; 2] = controls;
    let check_surfaces = |tree: &UiTree, left_contrast, right_contrast| {
        for (node, height, high_contrast) in [
            (left_default, 40.0, left_contrast),
            (left_compact, 28.0, left_contrast),
            (right_default, 28.0, right_contrast),
            (right_compact, 28.0, right_contrast),
        ] {
            let style = tree.style(node).unwrap();
            assert_eq!(style.h, Some(AxisSizing::Fixed(Length::Px(height))));
            assert_eq!(
                style.background,
                if high_contrast { Color::WHITE } else { normal }
            );
        }
        for (node, width) in [(left_default, 10.0), (right_default, 20.0)] {
            assert_eq!(
                tree.style(node).unwrap().w,
                Some(AxisSizing::Fixed(Length::Px(width)))
            );
        }
    };
    check_surfaces(&tree, false, true);
    left.set_surface_environment(environment(1.0, true));
    right.set_surface_environment(environment(2.0, false));
    right.flush(&mut tree, &mut store).unwrap();
    left.flush(&mut tree, &mut store).unwrap();
    check_surfaces(&tree, true, false);
}

#[test]
fn keyed_theme_scopes_survive_reorder_reload_and_removal() {
    let source = r##"@fret(1)
struct Swatch { id: Int, bright: Bool }
extern readonly rows: List<Swatch>
tokens Palette { base: Color = #000000; tone: Color = $Palette.base }
theme light for Palette { base = #ffffff }
export component Main() {
    col &list {
        for item in rows key item.id {
            row &chip(bg: $Palette.tone) @theme(apply: item.bright ? light : Palette)
        }
    }
}
"##;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let rows = store.path("rows");
    let row = |id: i64, bright: bool| UiValue::List([id.into(), bright.into()].into());
    let populate = |store: &mut DataStore, values: Vec<UiValue>| {
        assert!(store.set(rows, UiValue::List(values.into())));
    };
    populate(&mut store, vec![row(1, false), row(2, true)]);
    let options = OmegaMountOptions {
        extern_paths: &[rows],
        ..Default::default()
    };
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let list = mount.named_node("list").unwrap();
    let [first, second]: [_; 2] = tree.children(list).try_into().unwrap();
    assert_eq!(background(&tree, first), Color::BLACK);
    assert_eq!(background(&tree, second), Color::WHITE);

    populate(&mut store, vec![row(2, true), row(1, false)]);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(list), [second, first]);
    let revised =
        OmegaBundle::compile_single_module(&format!("// Leading source text.\n{source}")).unwrap();
    mount
        .reload(&revised, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.named_node("list"), Some(list));
    assert_eq!(tree.children(list), [second, first]);
    assert_eq!(background(&tree, first), Color::BLACK);
    assert_eq!(background(&tree, second), Color::WHITE);

    populate(&mut store, vec![row(2, false)]);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(list), [second]);
    assert!(tree.kind(first).is_none());
    assert_eq!(background(&tree, second), Color::BLACK);
    populate(&mut store, vec![row(2, false), row(3, true)]);
    mount.flush(&mut tree, &mut store).unwrap();
    let [survivor, added]: [_; 2] = tree.children(list).try_into().unwrap();
    assert_eq!(survivor, second);
    assert_eq!(background(&tree, survivor), Color::BLACK);
    assert_eq!(background(&tree, added), Color::WHITE);
}

#[test]
fn removing_a_lexical_theme_reveals_the_parent_theme_on_reload() {
    let source = r##"@fret(1)
tokens Palette { accent: Color = #ffffff }
theme parent for Palette { accent = #0000ff }
theme local for Palette extends parent { accent = #000000 }
export component Main() {
    col @theme(apply: parent) { row &swatch(bg: $Palette.accent) @theme(apply: local) }
}
"##;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let options = OmegaMountOptions::default();
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let swatch = mount.named_node("swatch").unwrap();
    assert_eq!(background(&tree, swatch), Color::BLACK);

    let cyclic = source.replace("accent = #000000", "accent = $Palette.accent");
    let error = OmegaBundle::compile_single_module(&cyclic).unwrap_err();
    assert!(error.to_string().contains("cycl"), "{error:?}");
    assert_eq!(background(&tree, swatch), Color::BLACK);

    let revised =
        OmegaBundle::compile_single_module(&source.replace(" @theme(apply: local)", "")).unwrap();
    mount
        .reload(&revised, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(mount.named_node("swatch"), Some(swatch));
    assert_eq!(background(&tree, swatch), BLUE);
}
