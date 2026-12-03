#![cfg(not(target_arch = "wasm32"))]

use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    paint::{PaintCache, extract_draw_list_with_damage},
    text::TextLayoutCache,
};
use fret_cpu::{CpuFrameStats, CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{Color, DamageHistory, DamageRegion, DrawList, FontResolver, Rect};

const WIDTH: u32 = 800;
const HEIGHT: u32 = 600;
const PIXELS: usize = (WIDTH * HEIGHT) as usize;

struct Panel {
    tree: UiTree,
    root: NodeId,
    cursor: NodeId,
    list: DrawList,
    text: TextLayoutCache,
    paint: PaintCache,
}

impl Panel {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            background(Color::from_srgb8(26, 34, 45, 255)),
        );
        tree.node_mut(root)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, WIDTH as f32, HEIGHT as f32))
            .unwrap();
        for i in 0..24 {
            let node = tree
                .spawn_child(
                    root,
                    NodeKind::Box,
                    background(Color::from_srgb8(55, 68, 78, 255)),
                )
                .unwrap();
            tree.node_mut(node)
                .unwrap()
                .set_bounds(Rect::new(
                    8.0 + (i % 6) as f32 * 132.0,
                    12.0 + (i / 6) as f32 * 142.0,
                    120.0,
                    110.0,
                ))
                .unwrap();
        }
        let cursor = tree
            .spawn_child(
                root,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.background = Color::from_srgb8(248, 188, 55, 192);
                    style.corners = fret_render::Corners::all(6.0);
                }),
            )
            .unwrap();
        let mut panel = Self {
            tree,
            root,
            cursor,
            list: DrawList::new(),
            text: TextLayoutCache::new(),
            paint: PaintCache::new(),
        };
        panel.move_cursor(0);
        panel
    }

    fn move_cursor(&mut self, step: usize) {
        self.tree
            .node_mut(self.cursor)
            .unwrap()
            .set_bounds(Rect::new(34.25 + 42.0 * step as f32, 47.75, 34.0, 22.0))
            .unwrap();
    }

    fn extract(&mut self) -> DamageRegion {
        extract_draw_list_with_damage(
            &self.tree,
            self.root,
            &mut self.text,
            &mut self.paint,
            1.0,
            &mut self.list,
        )
    }
}

fn background(color: Color) -> NodeStyle {
    NodeStyle::default().with(|style| style.background = color)
}

fn frame(
    renderer: &mut CpuUiRenderer,
    list: &DrawList,
    fonts: &dyn FontResolver,
    pixels: &mut [u8],
    damage: DamageRegion,
) -> CpuFrameStats {
    renderer
        .render(
            list,
            CpuTarget {
                pixels,
                width: WIDTH,
                height: HEIGHT,
                stride: WIDTH as usize * 4,
                format: CpuPixelFormat::Rgba8Srgb,
                scale_factor: 1.0,
            },
            damage,
            fonts,
        )
        .unwrap()
}

#[test]
fn retained_move_repaints_less_than_one_percent_and_matches_full_redraw() {
    let mut panel = Panel::new();
    let mut renderer = CpuUiRenderer::new();
    let mut pixels = vec![0; PIXELS * 4];
    let damage = panel.extract();
    assert!(damage.is_full());
    frame(&mut renderer, &panel.list, &panel.text, &mut pixels, damage);
    let initial = pixels.clone();
    let damage = panel.extract();
    assert!(damage.is_empty());
    assert_eq!(
        frame(&mut renderer, &panel.list, &panel.text, &mut pixels, damage).pixels_touched,
        0
    );
    assert_eq!(pixels, initial);

    panel.move_cursor(1);
    let damage = panel.extract();
    let stats = frame(&mut renderer, &panel.list, &panel.text, &mut pixels, damage);
    assert!(
        (1..=PIXELS / 100).contains(&stats.pixels_touched),
        "{stats:?}"
    );
    let mut full = vec![0; PIXELS * 4];
    frame(
        &mut renderer,
        &panel.list,
        &panel.text,
        &mut full,
        DamageRegion::FULL,
    );
    assert_eq!(pixels, full);
    assert_ne!(pixels, initial);
}

#[test]
fn triple_buffer_history_catches_up_across_five_consecutive_moves() {
    let mut panel = Panel::new();
    panel.extract();
    let mut renderer = CpuUiRenderer::new();
    let mut full = vec![0; PIXELS * 4];
    let mut buffers = std::array::from_fn::<_, 3, _>(|_| vec![0; PIXELS * 4]);
    let mut history = DamageHistory::<3>::new();
    for buffer in &mut buffers {
        let damage = history.damage_for_age(DamageRegion::EMPTY, 0);
        assert_eq!(
            frame(&mut renderer, &panel.list, &panel.text, buffer, damage).pixels_touched,
            PIXELS
        );
        history.record(DamageRegion::EMPTY);
    }
    for step in 1..=5 {
        let buffer = &mut buffers[(step - 1) % 3];
        panel.move_cursor(step);
        let damage = panel.extract();
        let catch_up = history.damage_for_age(damage, 3);
        let stats = frame(&mut renderer, &panel.list, &panel.text, buffer, catch_up);
        // Three moves can cover four cursor positions. Their padded physical
        // footprints fit in a 42×30 strip per position, including any merged gaps.
        let max_touched = (step + 1).min(4) * 42 * 30;
        assert!(
            (1..=max_touched).contains(&stats.pixels_touched),
            "frame {step}: {stats:?}"
        );
        history.record(damage);
        frame(
            &mut renderer,
            &panel.list,
            &panel.text,
            &mut full,
            DamageRegion::FULL,
        );
        assert_eq!(*buffer, full, "frame {step}");
    }
}

#[test]
fn warmed_incremental_frame_allocates_nothing() {
    use std::{
        hint::black_box,
        time::{Duration, Instant},
    };

    let mut panel = Panel::new();
    let mut renderer = CpuUiRenderer::new();
    let mut pixels = vec![0; PIXELS * 4];
    panel.extract();
    frame(
        &mut renderer,
        &panel.list,
        &panel.text,
        &mut pixels,
        DamageRegion::FULL,
    );
    let mut draw_move = |step| {
        panel.move_cursor(step);
        let damage = panel.extract();
        black_box(frame(
            &mut renderer,
            &panel.list,
            &panel.text,
            &mut pixels,
            damage,
        ));
    };
    draw_move(1);
    draw_move(0);
    let mut samples = [Duration::ZERO; 64];
    let allocations = allocation_counter::measure(|| {
        for (i, sample) in samples.iter_mut().enumerate() {
            let start = Instant::now();
            draw_move(1 - i % 2);
            *sample = start.elapsed();
        }
    });
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    println!("800×600 moved node: median {median:?}, 0 allocations");
    if !cfg!(debug_assertions) {
        assert!(median < Duration::from_millis(1), "median {median:?}");
    }
}
