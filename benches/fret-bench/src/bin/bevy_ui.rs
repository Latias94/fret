#![forbid(unsafe_code)]

use std::{hint::black_box, ops::Range};

use bevy::{
    asset::{AssetApp, AssetPlugin},
    camera::{ComputedCameraValues, RenderTarget, RenderTargetInfo},
    curve::CubicSegment,
    gizmos::{gizmos::GizmoBuffer, prelude::DefaultGizmoConfigGroup},
    image::{Image, TextureAtlasLayout},
    input::InputPlugin,
    prelude::*,
    text::{TextLayoutInfo, TextPlugin},
    transform::TransformPlugin,
    ui::{ComputedNode, ScrollPosition, UiPlugin, UiTargetCamera},
};
use fret_bench::{
    Report,
    fixtures::{
        CARD_SIZE, GRID_FILL, PAGE_CARDS, PAGE_COLUMNS, PAGE_SIZE, ROW_HEIGHT, SCROLL_STEP,
        WIRE_COUNT, page_label, row_label, row_window, wire_points,
    },
    measure, print_reports, sample, scroll_offset, wanted,
};
use serde_json::json;

fn main() {
    let mut reports = Vec::new();
    for (id, workload) in [
        ("PageSwitchCold", page as fn(&'static str) -> Report),
        ("Retained10k", retained),
        ("List10k", list),
        ("Wires1000", wires),
    ] {
        if wanted(id) {
            reports.push(workload(id));
        }
    }
    print_reports("bevy_ui", &reports);
}

fn headless() -> (App, Entity, TextFont) {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        InputPlugin,
        TransformPlugin,
        TextPlugin,
        UiPlugin,
    ));
    app.init_asset::<Image>().init_asset::<TextureAtlasLayout>();
    let size = UVec2::from_array(PAGE_SIZE);
    let camera = app
        .world_mut()
        .spawn((
            Camera2d,
            RenderTarget::None { size },
            Camera {
                computed: ComputedCameraValues {
                    target_info: Some(RenderTargetInfo {
                        physical_size: size,
                        scale_factor: 1.0,
                    }),
                    ..Default::default()
                },
                ..Default::default()
            },
        ))
        .id();
    let font = app
        .world_mut()
        .resource_mut::<Assets<Font>>()
        .add(Font::from_bytes(ttf_noto_sans::REGULAR.to_vec()));
    app.finish();
    app.cleanup();
    app.update();
    (
        app,
        camera,
        TextFont {
            font: font.into(),
            font_size: FontSize::Px(12.0),
            ..Default::default()
        },
    )
}

fn fill() -> BackgroundColor {
    BackgroundColor(Color::srgb_u8(GRID_FILL[0], GRID_FILL[1], GRID_FILL[2]))
}

fn size(width: f32, height: f32) -> Node {
    Node {
        width: Val::Px(width),
        height: Val::Px(height),
        flex_shrink: 0.0,
        ..Default::default()
    }
}

fn page(id: &'static str) -> Report {
    let labels: [_; PAGE_CARDS] = std::array::from_fn(page_label);
    sample(id, "Mount 64 cards and host labels in a fresh Bevy App with initialized schedules and font. Run native Bevy UI layout, Parley shaping and CPU glyph positioning", |_| {
        let (mut app, camera, font) = headless();
        let mut texts = [Entity::PLACEHOLDER; PAGE_CARDS];
        let measurement = measure(|| {
            let world = app.world_mut();
            let root = world.spawn((size(PAGE_SIZE[0] as f32, PAGE_SIZE[1] as f32), UiTargetCamera(camera))).id();
            for (index, label) in labels.iter().enumerate() {
                let card = world.spawn((Node {
                    position_type: PositionType::Absolute, flex_direction: FlexDirection::Column,
                    left: Val::Px((index % PAGE_COLUMNS) as f32 * 236.0), top: Val::Px((index / PAGE_COLUMNS) as f32 * 48.0),
                    ..size(CARD_SIZE[0], CARD_SIZE[1])
                }, fill(), ChildOf(root))).id();
                texts[index] = world.spawn((Text::new(label), font.clone(), ChildOf(card))).id();
                world.spawn((size(44.0, 3.0), BackgroundColor(Color::srgb_u8(231, 124, 149)), ChildOf(card)));
            }
            app.update();
            None
        });
        for text in texts {
            let world = app.world();
            assert!(world.get::<ComputedNode>(text).unwrap().size().y > 0.0);
            assert!(world.get::<TextLayoutInfo>(text).unwrap().glyphs.len() >= 20);
        }
        measurement
    }).with_details(json!({"cards": PAGE_CARDS, "render_extraction": false}))
}

fn retained(id: &'static str) -> Report {
    let (mut app, camera, _) = headless();
    let mut last = Entity::PLACEHOLDER;
    let spawn = allocation_counter::measure(|| {
        let world = app.world_mut();
        let root = world
            .spawn((
                Node {
                    flex_direction: FlexDirection::Column,
                    ..size(960.0, 768.0)
                },
                UiTargetCamera(camera),
            ))
            .id();
        for _ in 0..99 {
            let row = world.spawn((Node::default(), ChildOf(root))).id();
            for _ in 0..100 {
                last = world.spawn((size(9.0, 7.0), fill(), ChildOf(row))).id();
            }
        }
    });
    let layout = allocation_counter::measure(|| app.update());
    assert_eq!(
        app.world_mut().query::<&Node>().iter(app.world()).count(),
        10_000
    );
    assert_eq!(
        app.world().get::<ComputedNode>(last).unwrap().size(),
        Vec2::new(9.0, 7.0)
    );
    sample(id, "One fill change in a 10,000-node retained Bevy UI grid. Run the Bevy App schedule including UI layout, clipping and transforms", |index| {
        measure(|| {
            *app.world_mut().get_mut::<BackgroundColor>(last).unwrap() = if index.is_multiple_of(2) { BackgroundColor(Color::WHITE) } else { fill() };
            app.update();
            None
        })
    }).with_details(json!({"retained_nodes": 10_000, "tree_pre_layout_heap_bytes": spawn.bytes_current, "tree_post_layout_heap_bytes": spawn.bytes_current + layout.bytes_current, "render_extraction": false}))
}

fn list(id: &'static str) -> Report {
    const ROWS: usize = 10_000;
    let width = PAGE_SIZE[0] as f32;
    let height = PAGE_SIZE[1] as f32;
    let (mut app, camera, font) = headless();
    let world = app.world_mut();
    let viewport = world
        .spawn((
            Node {
                overflow: Overflow::scroll_y(),
                ..size(width, height)
            },
            UiTargetCamera(camera),
        ))
        .id();
    let content = world
        .spawn((size(width, ROWS as f32 * ROW_HEIGHT), ChildOf(viewport)))
        .id();
    let mut materialized = std::collections::VecDeque::new();
    let mut resident: Range<usize> = 0..0;
    sample(id, "29 px steps through a 960 × 768 Bevy scroll viewport with 24 px labeled rows. Host window with two overscan rows per edge, native Bevy UI layout and glyph positioning", |index| {
        let offset = scroll_offset(index, SCROLL_STEP, f64::from(ROWS as f32 * ROW_HEIGHT - height)) as f32;
        let visible = row_window(offset, height, ROWS);
        let band = visible.start.saturating_sub(2)..(visible.end + 2).min(ROWS);
        let measurement = measure(|| {
            let world = app.world_mut();
            world.get_mut::<ScrollPosition>(viewport).unwrap().0.y = offset;
            while resident.start < band.start && !materialized.is_empty() {
                world.despawn(materialized.pop_front().unwrap());
                resident.start += 1;
            }
            while resident.end > band.end && !materialized.is_empty() {
                world.despawn(materialized.pop_back().unwrap());
                resident.end -= 1;
            }
            let spawn = |world: &mut World, row: usize| world.spawn((
                Node { position_type: PositionType::Absolute, top: Val::Px(row as f32 * ROW_HEIGHT), ..size(width, ROW_HEIGHT) },
                Text::new(row_label(row)), font.clone(), fill(), ChildOf(content),
            )).id();
            if materialized.is_empty() {
                resident = band.start..band.start;
            }
            for row in (band.start..resident.start).rev() {
                materialized.push_front(spawn(world, row));
            }
            for row in resident.end..band.end {
                materialized.push_back(spawn(world, row));
            }
            resident = band.clone();
            app.update();
            None
        });
        let visible_row = materialized[visible.start - resident.start];
        assert_eq!(app.world().get::<ComputedNode>(viewport).unwrap().scroll_position.y, offset);
        assert!(!app.world().get::<TextLayoutInfo>(visible_row).unwrap().glyphs.is_empty());
        assert_eq!(materialized.len(), resident.len());
        assert!(materialized.len() <= 37);
        measurement
    }).with_details(json!({"model_rows": ROWS, "materialized_rows_last_frame": materialized.len(), "render_extraction": false}))
}

fn wires(id: &'static str) -> Report {
    let mut buffer = GizmoBuffer::<DefaultGizmoConfigGroup, ()>::new();
    sample(id, "Generate the same 1,000 moving cubic curves with Bevy math and write 16-segment polylines into the Bevy GizmoBuffer. Stroke extrusion is on Bevy's render path", |frame| {
        measure(|| {
            buffer.strip_positions.clear();
            buffer.strip_colors.clear();
            for wire in 0..WIRE_COUNT {
                let points = wire_points(wire, frame).map(Vec2::from_array);
                let curve = CubicSegment::new_bezier(points);
                buffer.linestrip_2d(curve.iter_positions(16), Color::WHITE);
            }
            assert!(buffer.strip_positions.len() >= WIRE_COUNT * 17);
            black_box(&buffer);
            None
        })
    }).with_details(json!({"wires": WIRE_COUNT, "polyline_vertices_including_separators": buffer.strip_positions.len()}))
}
