#![cfg(not(target_arch = "wasm32"))]

use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    paint::{PaintCache, extract_draw_list_with_damage},
    text::TextLayoutCache,
};
use fret_cpu::{CpuFrameStats, CpuPixelFormat, CpuTarget, CpuUiRenderer};
use fret_render::{
    BackgroundClip, BoxShadow, Color, Corners, DamageHistory, DamageRegion, DrawCmd, DrawList,
    FontResolver, Isolation, QuadDecoration, Rect,
};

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
fn retained_effects_match_fresh_full_redraw_pixel_for_pixel() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        compare_effect_frames(scale);
    }
}

fn compare_effect_frames(scale: f32) {
    let [width, height] = [256, 160].map(|side| (side as f32 * scale) as u32);
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        background(Color::from_srgb8(26, 34, 45, 187)),
    );
    set_bounds(&mut tree, root, Rect::new(0.0, 0.0, 256.0, 160.0));
    let stripe = spawn_box(
        &mut tree,
        root,
        Rect::new(60.25, 32.25, 10.0, 56.0),
        background(Color::from_srgb8(185, 48, 72, 255)),
    );
    let moving = spawn_box(
        &mut tree,
        root,
        Rect::new(33.25, 84.75, 41.5, 35.5),
        decorated_card(-2.0),
    );
    let removable = spawn_box(
        &mut tree,
        root,
        Rect::new(210.25, 14.75, 29.5, 24.5),
        decorated_card(3.0),
    );
    let glass = spawn_box(
        &mut tree,
        root,
        Rect::new(72.25, 28.5, 89.5, 70.25),
        NodeStyle::default().with(|style| {
            style.background = Color::from_srgb8(160, 199, 230, 60);
            style.corners = Corners::all(12.0);
            style.backdrop_blur = 7.25;
            style.isolation = Isolation::Isolate;
            style.opacity = 0.75;
        }),
    );
    let inner_glass = spawn_box(
        &mut tree,
        glass,
        Rect::new(94.75, 41.25, 54.5, 47.25),
        NodeStyle::default().with(|style| {
            style.corners = Corners::all(8.0);
            style.backdrop_blur = 4.5;
            style.isolation = Isolation::Isolate;
            style.opacity = 0.65;
        }),
    );

    let mut renderer = CpuUiRenderer::new();
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut retained = vec![0; (width * height * 4) as usize];
    let mut previous = retained.clone();
    for (step, label) in [
        "initial paint",
        "backdrop source recolor",
        "card moves beneath glass",
        "border, ring and shadow mutation",
        "glass moves and opacity layers fade",
        "card removal and viewport-edge move",
        "unchanged frame",
    ]
    .into_iter()
    .enumerate()
    {
        match step {
            1 => edit_style(&mut tree, stripe, |style| {
                style.background = Color::from_srgb8(44, 219, 115, 255);
            }),
            2 => set_bounds(&mut tree, moving, Rect::new(99.75, 60.25, 41.5, 35.5)),
            3 => edit_style(&mut tree, moving, |style| {
                style.border_width = 4.25;
                let decoration = style.decoration.as_mut().unwrap();
                decoration.ring_offset = 4.0;
                decoration.shadows[0].offset = [-5.25, 1.5];
                decoration.shadows[0].blur = 2.25;
            }),
            4 => {
                set_bounds(&mut tree, glass, Rect::new(80.75, 45.25, 91.5, 69.5));
                edit_style(&mut tree, glass, |style| style.opacity = 0.42);
                edit_style(&mut tree, inner_glass, |style| style.opacity = 0.85);
            }
            5 => {
                assert!(tree.remove_subtree(removable));
                set_bounds(&mut tree, moving, Rect::new(-8.25, 143.75, 41.5, 35.5));
            }
            _ => {}
        }

        let context = || format!("scale {scale}, frame {step} ({label})");
        let damage =
            extract_draw_list_with_damage(&tree, root, &mut text, &mut paint, scale, &mut list);
        if step == 0 {
            assert!(damage.is_full(), "{}", context());
            let mut blur_count = 0;
            let mut layer_count = 0;
            let mut ring_offsets = Vec::new();
            for cmd in list.commands() {
                match *cmd {
                    DrawCmd::BackdropBlur { .. } => blur_count += 1,
                    DrawCmd::PushLayer { .. } => layer_count += 1,
                    DrawCmd::SdfQuad {
                        paint: Some(id), ..
                    } => {
                        if let Some(decoration) = list
                            .quad_paint(id)
                            .and_then(|paint| paint.decoration)
                            .and_then(|id| list.decoration(id))
                        {
                            ring_offsets.push(decoration.ring_offset);
                        }
                    }
                    _ => {}
                }
            }
            assert_eq!((blur_count, layer_count), (2, 2));
            assert_eq!(ring_offsets, [-2.0, 3.0]);
        } else {
            assert!(!damage.is_full(), "{}", context());
        }
        if step == 5 {
            assert!(damage.iter().count() > 1, "{}: {damage:?}", context());
        }

        let render = |renderer: &mut CpuUiRenderer, pixels: &mut [u8], damage| {
            renderer
                .render(
                    &list,
                    CpuTarget {
                        pixels,
                        width,
                        height,
                        stride: width as usize * 4,
                        format: CpuPixelFormat::Rgba8Srgb,
                        scale_factor: scale,
                    },
                    damage,
                    &text,
                )
                .unwrap()
        };
        let stats = render(&mut renderer, &mut retained, damage);
        let mut full = vec![0; retained.len()];
        render(&mut CpuUiRenderer::new(), &mut full, DamageRegion::FULL);
        if step == 6 {
            assert!(damage.is_empty(), "{}", context());
            assert_eq!(stats.pixels_touched, 0, "{}", context());
        } else if step != 0 {
            assert!(full != previous, "{} did not change the image", context());
            assert!(
                (1..(width * height) as usize).contains(&stats.pixels_touched),
                "{}: {stats:?}",
                context()
            );
        }
        if step == 1 {
            // The recolored stripe ends before the glass. This pixel only changes via blur.
            let [x, y] = [74.0, 52.0].map(|edge| (edge * scale) as usize);
            let index = y * width as usize + x;
            assert_ne!(
                full.as_chunks::<4>().0[index],
                previous.as_chunks::<4>().0[index],
                "{}: the blur should carry the stripe change to ({x}, {y})",
                context()
            );
        }
        let mut differences = retained
            .as_chunks::<4>()
            .0
            .iter()
            .zip(full.as_chunks::<4>().0)
            .enumerate()
            .filter(|(_, (incremental, reference))| incremental != reference);
        if let Some((index, (incremental, reference))) = differences.next() {
            let (x, y) = (index % width as usize, index / width as usize);
            panic!(
                "{}: {} differing pixels, first at ({x}, {y}): {incremental:?} != {reference:?}, damage {damage:?}",
                context(),
                1 + differences.count()
            );
        }
        previous = full;
    }
}

fn decorated_card(ring_offset: f32) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.background = Color::from_srgb8(234, 159, 61, 210);
        style.border_color = Color::from_srgb8(47, 33, 78, 240);
        style.border_width = 2.75;
        style.corners = Corners::all(10.5);
        style.decoration = Some(QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            ring_width: 2.0,
            ring_offset,
            ring_color: Color::from_srgb8(56, 225, 220, 240),
            shadows: [BoxShadow {
                offset: [3.25, 4.5],
                blur: 3.75,
                spread: 0.75,
                color: Color::from_srgb8(12, 17, 34, 185),
                inset: false,
            }]
            .into_iter()
            .collect(),
            ..QuadDecoration::default()
        });
    })
}

fn spawn_box(tree: &mut UiTree, parent: NodeId, bounds: Rect, style: NodeStyle) -> NodeId {
    let node = tree.spawn_child(parent, NodeKind::Box, style).unwrap();
    set_bounds(tree, node, bounds);
    node
}

fn set_bounds(tree: &mut UiTree, node: NodeId, bounds: Rect) {
    tree.node_mut(node).unwrap().set_bounds(bounds).unwrap();
}

fn edit_style(tree: &mut UiTree, node: NodeId, edit: impl FnOnce(&mut NodeStyle)) {
    tree.node_mut(node).unwrap().edit_style(edit).unwrap();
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
