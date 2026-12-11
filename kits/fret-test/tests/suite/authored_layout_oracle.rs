#![cfg(feature = "surface-audit")]

use fret_core::{
    NodeId, UiTree,
    layout::{Overflow, ViewportMetrics},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{MountedBlueprint, mount_blueprint},
};
use fret_render::DrawList;

const CONTENT_HEIGHT: f32 = 100.0;
const GUTTER: f32 = 12.0;
const SCALE: f32 = 1.25;
const SOURCE: &str = r#"@fret(1)

extern readonly reference_width: Length

export component Main() {
    col(key: "viewport", w: 100vw, h: 100vh) {
        col(h: 100px) {
            text &caption(
                "A caption that wraps at the viewport gutter.",
                key: "caption",
                w: 100%,
                h: .fit,
            )
        }
    }
}
"#;

struct Fixture {
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    paint: PaintCache,
    list: DrawList,
}

impl Fixture {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let width = store.path("reference_width");
        let _ = store.set(width, fret_core::layout::Length::Px(0.0).into());
        let mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let mut text = TextLayoutCache::new();
        text.register_font_bytes(include_bytes!(
            "../../../../registries/fret-ui-app/fonts/InterVariable.ttf"
        ));
        Self {
            tree,
            store,
            mount,
            text,
            paint: PaintCache::default(),
            list: DrawList::default(),
        }
    }

    fn caption(&self) -> NodeId {
        self.tree.find_by_key(self.mount.root(), "caption").unwrap()
    }

    fn viewport(&self) -> NodeId {
        self.tree
            .find_by_key(self.mount.root(), "viewport")
            .unwrap()
    }

    fn frame(&mut self, size: [f32; 2], auto_overflow: bool) {
        let input =
            SurfaceFrameInput::new(self.mount.root(), ViewportMetrics::new(size), SCALE, 0.0);
        let viewport = self.viewport();
        SurfaceFrame {
            tree: &mut self.tree,
            store: &mut self.store,
            text: &mut self.text,
            paint_cache: &mut self.paint,
            draw_list: &mut self.list,
        }
        .step(input, [&mut self.mount], |tree| {
            if auto_overflow {
                // The host supplies the automatic gutter policy after authored styles publish.
                tree.node_mut(viewport)
                    .unwrap()
                    .edit_style(|style| style.overflow_y = Overflow::Auto)
                    .unwrap();
            }
        })
        .unwrap();
    }
}

fn replay(omit_gutter: bool) {
    let mut live = Fixture::new(SOURCE);
    let scroller = live.viewport();
    let mut reference = Fixture::new(&SOURCE.replace("w: 100vw", "w: reference_width"));
    let mut gutter = false;

    for size @ [width, height] in [
        [112.0, 101.5],
        [108.5, 99.0],
        [110.75, 100.5],
        [108.0, 101.5],
        [114.0, 100.5],
        [106.75, 97.25],
        [112.5, 104.0],
    ] {
        // This fixture has a fixed-height child. The independent reference carries only
        // the previous gutter decision through the one-pixel release band.
        let overflow = CONTENT_HEIGHT - height;
        gutter = overflow > 0.0 || gutter && overflow >= -1.0;
        let inner_width = width - if gutter { GUTTER } else { 0.0 };
        let path = reference.store.path("reference_width");
        let _ = reference
            .store
            .set(path, fret_core::layout::Length::Px(inner_width).into());
        reference.frame(size, false);
        live.frame(size, !omit_gutter);

        let viewport = |fixture: &Fixture| fixture.tree.content_bounds(fixture.viewport()).unwrap();
        assert_eq!(viewport(&reference).width, inner_width);
        assert_eq!(
            viewport(&live),
            viewport(&reference),
            "authored viewport at {size:?}"
        );
        assert_eq!(live.tree.scroll_limit(scroller), [0.0, overflow.max(0.0)]);

        let a = live.caption();
        let b = reference.caption();
        assert_eq!(live.tree.local_bounds(a), reference.tree.local_bounds(b));
        assert_eq!(live.tree.kind(a), reference.tree.kind(b));
        let lines = live.text.semantic_lines(&live.tree, a).collect::<Vec<_>>();
        assert!(lines.len() > 1);
        assert_eq!(
            lines,
            reference
                .text
                .semantic_lines(&reference.tree, b)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn authored_wrapping_matches_an_independent_gutter_history() {
    replay(false);
}

#[test]
#[should_panic(expected = "authored viewport")]
fn authored_oracle_detects_a_missing_gutter() {
    replay(true);
}
