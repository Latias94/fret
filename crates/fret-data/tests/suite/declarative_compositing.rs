use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::TextLayoutCache;
use fret_core::{DirtyFlags, NodeId, PseudoState, UiTree};
use fret_data::{DataStore, blueprint::parse_blueprint, patch::mount_blueprint};
use fret_render::{BlendMode, Color, DrawCmd, DrawList, Isolation};
use smol_str::SmolStr;

#[test]
fn compositing_properties_cascade_and_bind_into_the_draw_list() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        @tokens {
            group-blend: "multiply"
        }
        style (.mixed) {
            isolate-layer: true
            blend-mode: $(group-blend)
        }
        style (.mixed:hover) {
            isolate-layer: false
            blend-mode: "src-over"
        }
        template Main {
            box {
                width: 20px
                height: 20px
                bg: #ffffff
            }
            box {
                class: "mixed"
                width: 20px
                height: 20px
                bg: #000000
                opacity: 0.5
            }
            box {
                width: 20px
                height: 20px
                bg: #ffffff
                blend-mode: mode
                isolate-layer: isolated
            }
        }
    "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mode = store.key::<SmolStr>("mode");
    let isolated = store.key::<bool>("isolated");
    assert!(store.set_typed(mode, "screen".into()));
    assert!(store.set_typed(isolated, false));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let root = mounted.root();
    let [plain, styled, bound]: [NodeId; 3] = tree.children(root).try_into().unwrap();
    let style = tree.style(plain).unwrap();
    assert_eq!(
        (style.isolation, style.blend_mode),
        (Isolation::Auto, BlendMode::SrcOver)
    );
    let style = tree.style(styled).unwrap();
    assert_eq!(
        (style.isolation, style.blend_mode),
        (Isolation::Isolate, BlendMode::Multiply)
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 60.0])));
    let mut text = TextLayoutCache::new();
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(matches!(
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
    ));

    tree.set_pseudo_state(styled, PseudoState::HOVERED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    tree.clear_dirty();
    assert!(store.set_typed(mode, "additive".into()));
    store.flush(&mut tree);
    assert_eq!(tree.dirty_flags(bound), DirtyFlags::PAINT);
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(matches!(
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
    ));

    assert!(store.set_typed(mode, "src-over".into()));
    assert!(store.set_typed(isolated, true));
    store.flush(&mut tree);
    extract_draw_list(
        &tree,
        root,
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(matches!(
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
    ));
}
