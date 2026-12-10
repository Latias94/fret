use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{DirtyFlags, PseudoState, UiTree};
use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};
use fret_render::{BlendMode, Color, DrawCmd, DrawList, Isolation};

#[test]
fn compositing_properties_cascade_and_bind_into_the_draw_list() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly additive: Bool = "additive"
extern readonly isolated: Bool = "isolated"
tokens Paint { group_opacity: Number = 0.5 }
skin Mixed {
    isolation: .isolate
    blend_mode: .multiply
    opacity: $Paint.group_opacity
    when .hover { isolation: .auto; blend_mode: .normal }
}
export component Main() {
    row {
        frame &plain(size: 20px, bg: #ffffff)
        frame &styled(size: 20px, bg: #000000, skin: Mixed)
        frame &bound(size: 20px, bg: #ffffff, blend_mode: .screen) {
            when additive { blend_mode: .additive }
            when isolated { blend_mode: .normal; isolation: .isolate }
        }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let additive = store.path("additive");
    let isolated = store.path("isolated");
    assert!(store.set(additive, false.into()));
    assert!(store.set(isolated, false.into()));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mounted.root();
    let [plain, styled, bound] =
        ["plain", "styled", "bound"].map(|name| mounted.named_node(name).unwrap());
    let style = tree.style(plain).unwrap();
    assert_eq!(
        (style.isolation, style.blend_mode),
        (Isolation::Auto, BlendMode::SrcOver)
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 60.0])));
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut draw = |tree: &UiTree, list: &mut DrawList| {
        extract_draw_list(tree, root, &mut text, &mut cache, 1.0, list);
        assert!(list.is_balanced());
    };
    draw(&tree, &mut list);
    assert!(
        matches!(
            list.commands(),
            [
                DrawCmd::SdfQuad {
                    fill: Color::WHITE,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::PushLayer {
                    blend_mode: BlendMode::Multiply,
                    opacity: 0.5,
                    ..
                },
                DrawCmd::SdfQuad {
                    fill: Color::BLACK,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::PopLayer,
                DrawCmd::PushLayer {
                    blend_mode: BlendMode::Screen,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::SdfQuad {
                    fill: Color::WHITE,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::PopLayer,
            ]
        ),
        "{:?}",
        list.commands()
    );
    let style = tree.style(styled).unwrap();
    assert_eq!(
        (style.isolation, style.blend_mode),
        (Isolation::Isolate, BlendMode::Multiply)
    );

    tree.set_pseudo_state(styled, PseudoState::HOVERED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.clear_dirty();
    assert!(store.set(additive, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.dirty_flags(bound), DirtyFlags::PAINT);
    draw(&tree, &mut list);
    assert!(
        matches!(
            list.commands(),
            [
                DrawCmd::SdfQuad {
                    fill: Color::WHITE,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::SdfQuad {
                    fill: Color::BLACK,
                    opacity: 0.5,
                    ..
                },
                DrawCmd::PushLayer {
                    blend_mode: BlendMode::Additive,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::SdfQuad {
                    fill: Color::WHITE,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::PopLayer,
            ]
        ),
        "{:?}",
        list.commands()
    );

    assert!(store.set(isolated, true.into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    draw(&tree, &mut list);
    assert!(
        matches!(
            list.commands(),
            [
                DrawCmd::SdfQuad { .. },
                DrawCmd::SdfQuad { .. },
                DrawCmd::PushLayer {
                    blend_mode: BlendMode::SrcOver,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::SdfQuad {
                    fill: Color::WHITE,
                    opacity: 1.0,
                    ..
                },
                DrawCmd::PopLayer,
            ]
        ),
        "{:?}",
        list.commands()
    );
}
