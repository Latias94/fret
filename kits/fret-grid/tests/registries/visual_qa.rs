use std::time::Duration;

use fret_core::{
    ActiveInputDevice, ChangeSource, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeId, NodeKind, PseudoState, SeatId, UiAction,
    behaviors::{Layer, LayerKind, PlacementTarget},
    input::{PointerId, PointerPhase},
    layout::Direction,
    observe::SnapshotMode,
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{DataStore, PathPrivacy, UiValue};
use fret_render::{
    Affine2d, BorderWidths, Color, DrawCmd, GlyphRunSource, PositionedGlyph, QuadPaint, Rect,
};
use fret_test::{Finder, FretTester, check_a11y_invariants};
use swash::{
    FontRef,
    scale::ScaleContext,
    zeno::{Angle, Transform},
};

use super::{keyed, mount_registry_fixture, record, set_list, text, token};

const SIZE: [u32; 2] = [512, 384];
const SCALE: f32 = 2.0;
const TICK: Duration = Duration::from_millis(16);

fn mount(registry: &'static str, theme: &str, body: &str, store: DataStore) -> FretTester {
    let [width, height] = SIZE;
    let source = format!(
        r#"
        import "@fret-ui/{registry}/index.fret"
        import "@fret-ui/{registry}/themes/{theme}.fret"
        template Fixture {{
            box id=canvas width={width} height={height} padding=20 gap=12 flex-direction=column \
                align-items=start bg=$surface.base {{
                {body}
            }}
        }}
        "#
    );
    mount_fixture(registry, source, store)
}

fn mount_fixture(registry: &'static str, source: String, store: DataStore) -> FretTester {
    configure(mount_registry_fixture(
        registry,
        "Fixture",
        source,
        logical_size(),
        store,
    ))
}

fn configure(mut ui: FretTester) -> FretTester {
    ui.set_scale_factor(SCALE).unwrap();
    ui.set_screen_overlay(true);
    ui
}

fn logical_size() -> (f32, f32) {
    (SIZE[0] as f32, SIZE[1] as f32)
}

fn settle(ui: &mut FretTester) {
    ui.settle(TICK, 120).unwrap();
}

fn only(ui: &FretTester, finder: Finder<'_>) -> NodeId {
    let found = finder.find(&ui.snapshot());
    assert_eq!(found.len(), 1, "{finder:?} matched {found:?}");
    found[0]
}

fn visual(ui: &FretTester, node: NodeId) -> Rect {
    ui.tree.visual_bounds(node).expect("visible fixture node")
}

fn content(ui: &FretTester, node: NodeId) -> Rect {
    let outer = ui.tree.bounds(node).unwrap();
    let content = ui.tree.content_bounds(node).unwrap();
    ui.tree
        .world_affine(node)
        .unwrap()
        .bounds(content.translated([-outer.x, -outer.y]))
}

fn bounds(ui: &FretTester, key: &str) -> Rect {
    visual(ui, keyed(ui, key))
}

fn center(rect: Rect) -> [f32; 2] {
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

fn key(ui: &mut FretTester, code: KeyCode, modifiers: Modifiers) {
    let stroke = KeyStroke::logical(code.clone(), modifiers);
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false
        })
        .consumed,
        "{code:?}"
    );
    let _ = ui.dispatch(InputEvent::KeyUp { stroke });
}

fn click(ui: &mut FretTester, key: &str) {
    ui.click(&Finder::Key(key), true).unwrap();
}

fn named_records(rows: impl IntoIterator<Item = (&'static str, &'static str)>) -> UiValue {
    UiValue::List(
        rows.into_iter()
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))]))
            .collect(),
    )
}

fn paint_commands(ui: &FretTester) -> impl Iterator<Item = (&DrawCmd, Affine2d)> {
    let list = ui.draw_list();
    let mut transforms = vec![Affine2d::IDENTITY];
    list.commands().iter().filter_map(move |cmd| {
        match cmd {
            DrawCmd::PushTransform(id) => {
                let [x, y, _, offset] = *list.transform(*id).unwrap();
                let affine =
                    Affine2d::from_cols([x[0], x[1]], [y[0], y[1]], [offset[0], offset[1]]);
                transforms.push(transforms.last().unwrap().compose(affine));
            }
            DrawCmd::PopTransform => {
                transforms.pop().unwrap();
            }
            _ => return Some((cmd, *transforms.last().unwrap())),
        }
        None
    })
}

fn text_glyphs(ui: &FretTester) -> impl Iterator<Item = (Color, PositionedGlyph)> {
    let list = ui.draw_list();
    paint_commands(ui)
        .filter_map(move |(cmd, world)| {
            let DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start, count },
                color,
            } = cmd
            else {
                return None;
            };
            let start = *start as usize;
            Some(
                list.glyphs()[start..start + *count as usize]
                    .iter()
                    .copied()
                    .map(move |mut glyph| {
                        [glyph.x, glyph.y] = world.point([glyph.x, glyph.y]);
                        (*color, glyph)
                    }),
            )
        })
        .flatten()
}

fn glyphs_in(ui: &FretTester, rect: Rect) -> impl Iterator<Item = PositionedGlyph> {
    text_glyphs(ui).filter_map(move |(_, glyph)| rect.contains(glyph.x, glyph.y).then_some(glyph))
}

fn assert_glyph_text(ui: &FretTester, glyphs: &[PositionedGlyph], text: &str) {
    assert_eq!(
        glyphs.len(),
        text.chars().count(),
        "glyph count for {text:?}"
    );
    for (glyph, ch) in glyphs.iter().zip(text.chars()) {
        let font = ui.glyph_font(glyph.key.font_id).unwrap();
        let face = FontRef::from_index(font.face.data.as_ref(), font.face.index as usize).unwrap();
        let expected = face.charmap().map(ch);
        assert_ne!(expected, 0, "missing fixture glyph for {ch:?}");
        assert_eq!(glyph.key.glyph_id, expected, "{ch:?} in {text:?}");
    }
}

fn set_text_ink(ui: &mut FretTester, node: NodeId, color: Color) {
    ui.tree
        .node_mut(node)
        .unwrap()
        .set_text_color(color)
        .unwrap();
}

fn quad(ui: &FretTester, rect: Rect) -> (Color, BorderWidths, Option<&QuadPaint>) {
    let list = ui.draw_list();
    paint_commands(ui)
        .find_map(|(cmd, world)| match cmd {
            DrawCmd::SdfQuad {
                bounds,
                fill,
                border_width,
                paint,
                ..
            } if world.bounds(*bounds) == rect => Some((
                *fill,
                *border_width,
                paint.and_then(|id| list.quad_paint(id)),
            )),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing DrawList quad at {rect:?}"))
}

fn glyph_outline(ui: &FretTester, context: &mut ScaleContext, glyph: PositionedGlyph) -> Rect {
    let font = ui.glyph_font(glyph.key.font_id).unwrap();
    let face = FontRef::from_index(font.face.data.as_ref(), font.face.index as usize).unwrap();
    let size = f32::from(glyph.key.size_px_q4) / 16.0;
    let mut scaler = context
        .builder(face)
        .size(size)
        .normalized_coords(font.normalized_coords.iter())
        .build();
    let mut outline = scaler
        .scale_outline(glyph.key.glyph_id)
        .expect("outline for fixture text");
    if font.synthesis.embolden() {
        outline.embolden(size / 32.0, size / 32.0);
    }
    if let Some(skew) = font.synthesis.skew() {
        outline.transform(&Transform::skew(Angle::from_degrees(skew), Angle::ZERO));
    }
    let bounds = outline.bounds();
    Rect::new(
        glyph.x + bounds.min.x / SCALE,
        glyph.y - bounds.max.y / SCALE,
        bounds.width() / SCALE,
        bounds.height() / SCALE,
    )
}

fn corners(rect: Rect, radius: f32) -> [Rect; 4] {
    std::array::from_fn(|index| {
        let x = if index % 2 == 0 {
            rect.x
        } else {
            rect.x + rect.width - radius
        };
        let y = if index / 2 == 0 {
            rect.y
        } else {
            rect.y + rect.height - radius
        };
        Rect::new(x, y, radius, radius)
    })
}

fn strictly_contains(outer: Rect, inner: Rect) -> bool {
    inner.x > outer.x
        && inner.y > outer.y
        && inner.x + inner.width < outer.x + outer.width
        && inner.y + inner.height < outer.y + outer.height
}

#[test]
fn visual_qa_rounded_corner_clearance_data_table_and_grid() {
    const BODY: &str = r#"
        use DataTable width=264 viewport_height=30 columns="{columns}" rows="{rows}" {
            slot header { text "Exports" id=table-title color=$text.primary font-size=$font.size-md; }
        }
        use DataGrid width=264 viewport_height=56 tile_width=106 {
            slot tile {
                box id=tile-a class=app-data-grid-tile width=106 height=54 {
                    text "Atlas" id=atlas color=$text.primary font-size=$font.size-md
                }
                box id=tile-b class=app-data-grid-tile width=106 height=54 {
                    text "Meshes" id=meshes color=$text.primary font-size=$font.size-md
                }
            }
        }
    "#;
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for theme in ["light", "dark"] {
        let mut store = DataStore::new();
        let columns = store.path("columns");
        assert!(store.set(columns, named_records([("file", "File")])));
        set_list(
            &mut store,
            "rows",
            [record([
                ("id", text("one")),
                ("cells", named_records([("file", "atlas.png")])),
            ])],
        );
        let mut ui = mount("app", theme, BODY, store);
        settle(&mut ui);
        let table = bounds(&ui, "data-table");
        let grid = bounds(&ui, "data-grid");
        let panels = [table, grid].map(|panel| {
            let radius = quad(&ui, panel).2.unwrap().corners.top_left;
            assert_eq!(radius, 12.0, "{theme}");
            (panel, corners(panel, radius))
        });
        // Distinct ink identifies each complete run regardless of where it lands.
        let labels = [
            (
                "table-title",
                "Exports",
                Color::from_srgb8(16, 114, 236, 255),
            ),
            (
                "data-table-column",
                "File",
                Color::from_srgb8(216, 70, 32, 255),
            ),
            (
                "data-table-cell",
                "atlas.png",
                Color::from_srgb8(24, 142, 78, 255),
            ),
            ("atlas", "Atlas", Color::from_srgb8(167, 58, 199, 255)),
            ("meshes", "Meshes", Color::from_srgb8(11, 147, 158, 255)),
        ];
        let label_nodes = labels.map(|(key, _, color)| (keyed(&ui, key), color));
        for (node, color) in label_nodes {
            set_text_ink(&mut ui, node, color);
        }
        settle(&mut ui);
        let mut outlines = ScaleContext::new();
        let glyph_ink = labels.map(|(key, expected, color)| {
            let glyphs = text_glyphs(&ui)
                .filter_map(|(ink, glyph)| (ink == color).then_some(glyph))
                .collect::<Vec<_>>();
            assert_glyph_text(&ui, &glyphs, expected);
            (
                key,
                glyphs
                    .into_iter()
                    .map(|glyph| glyph_outline(&ui, &mut outlines, glyph))
                    .collect::<Vec<_>>(),
            )
        });
        for (index, (key, glyph_ink)) in glyph_ink.iter().enumerate() {
            let (panel, excluded) = &panels[usize::from(index >= 3)];
            for &ink in glyph_ink {
                assert!(strictly_contains(*panel, ink), "{theme}/{key} at {ink:?}");
                assert!(
                    excluded
                        .iter()
                        .all(|corner| corner.intersection(ink).is_none()),
                    "{theme}/{key} at {ink:?}"
                );
            }
        }
        for tile in ["tile-a", "tile-b"] {
            let tile = bounds(&ui, tile);
            assert!(tile.x >= grid.x + 9.0 && tile.y >= grid.y + 9.0);
            assert_eq!(grid.intersection(tile), Some(tile));
        }
        assert_eq!(
            ui.tree
                .semantic_node(keyed(&ui, "data-table"))
                .unwrap()
                .role,
            SemanticsRole::Table
        );
        check_a11y_invariants(&ui.snapshot()).unwrap();

        #[cfg(feature = "registry-goldens")]
        {
            let drawn = pixels::capture(&mut gpu, &ui);
            for (node, _) in label_nodes {
                set_text_ink(&mut ui, node, Color::TRANSPARENT);
            }
            settle(&mut ui);
            let clipped_blank = pixels::capture(&mut gpu, &ui);
            for key in [
                "data-table",
                "data-table-viewport",
                "data-grid",
                "data-grid-viewport",
                "tile-a",
                "tile-b",
            ] {
                let node = keyed(&ui, key);
                ui.tree
                    .node_mut(node)
                    .unwrap()
                    .edit_style(|style| {
                        style.clip_children = false;
                        style.overflow_x = fret_core::layout::Overflow::Visible;
                        style.overflow_y = fret_core::layout::Overflow::Visible;
                    })
                    .unwrap();
            }
            settle(&mut ui);
            let unclipped_blank = pixels::capture(&mut gpu, &ui);
            for (node, color) in label_nodes {
                set_text_ink(&mut ui, node, color);
            }
            settle(&mut ui);
            let reference = pixels::capture(&mut gpu, &ui);
            for (key, outlines) in &glyph_ink {
                for &ink in outlines {
                    assert!(
                        pixels::region_changed(&reference, &unclipped_blank, ink),
                        "{theme}/{key} missing ink at {ink:?}"
                    );
                }
            }
            for (_, excluded) in panels {
                for corner in excluded {
                    pixels::assert_same_region(&reference, &unclipped_blank, corner);
                }
            }
            assert!(
                pixels::changed_pixels(&drawn, &clipped_blank)
                    .eq(pixels::changed_pixels(&reference, &unclipped_blank)),
                "{theme}: clipping changed table or grid text ink"
            );
        }
    }
}

#[test]
fn visual_qa_straight_edge_border_contrast_light_and_hc() {
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for (registry, theme) in [
        ("app", "light"),
        ("app", "high-contrast"),
        ("studio", "high-contrast"),
    ] {
        let mut store = DataStore::new();
        let number = store.path("number");
        assert!(store.set(number, 12.0.into()));
        let control = if registry == "app" {
            r#"use Button label="Apply" variant=outline width=136"#
        } else {
            r#"use ScrubNumber target="{number}" width=136"#
        };
        let body = ["base", "raised", "elevated"]
            .map(|surface| {
                format!(
                    "box id={surface} bg=$surface.{surface} padding=10 width=220 {{ {control}; }}"
                )
            })
            .join("\n");
        let mut ui = mount(registry, theme, &body, store);
        settle(&mut ui);
        let border = token(&ui, "$border.default");
        #[cfg(feature = "registry-goldens")]
        let image = pixels::capture(&mut gpu, &ui);
        for (surface, light_background) in [
            ("base", [255, 255, 255, 255]),
            ("raised", [250, 250, 250, 255]),
            ("elevated", [244, 244, 245, 255]),
        ] {
            let stage = keyed(&ui, surface);
            let control = ui
                .tree
                .find_by_key(stage, if registry == "app" { "button" } else { "frame" })
                .unwrap();
            let rect = visual(&ui, control);
            let (_, widths, paint) = quad(&ui, rect);
            assert_eq!(widths, BorderWidths::all(1.0));
            assert_eq!(paint.unwrap().border_color, border);
            let ground = token(&ui, &format!("$surface.{surface}"));
            if theme == "light" {
                let [red, green, blue, alpha] = light_background;
                assert_eq!(ground, Color::from_srgb8(red, green, blue, alpha));
            }
            assert!(
                linear_contrast(composite_over(border, ground), ground) >= 3.0,
                "{registry}/{theme}/{surface}"
            );

            #[cfg(feature = "registry-goldens")]
            {
                let [x, y] = center(rect);
                let right = rect.x + rect.width;
                let bottom = rect.y + rect.height;
                for (edge_name, on_edge, off_edge) in [
                    ("top", [x, rect.y + 0.5], [x, rect.y - 2.0]),
                    ("bottom", [x, bottom - 0.5], [x, bottom + 2.0]),
                    ("left", [rect.x + 0.5, y], [rect.x - 2.0, y]),
                    ("right", [right - 0.5, y], [right + 2.0, y]),
                ] {
                    let outside = pixels::at(&image, off_edge);
                    pixels::assert_color(outside, pixels::srgb(ground));
                    let edge = pixels::at(&image, on_edge);
                    pixels::assert_color(
                        edge,
                        pixels::srgb(composite_over(border, pixels::linear(outside))),
                    );
                    assert!(
                        pixels::contrast_ratio(edge, outside) >= 3.0,
                        "{registry}/{theme}/{surface}/{edge_name}: {edge:?} over {outside:?}"
                    );
                }
            }
        }
    }
}

fn composite_over(fg: Color, bg: Color) -> Color {
    Color::from_linear(
        fg.r * fg.a + bg.r * (1.0 - fg.a),
        fg.g * fg.a + bg.g * (1.0 - fg.a),
        fg.b * fg.a + bg.b * (1.0 - fg.a),
        1.0,
    )
}

fn linear_contrast(a: Color, b: Color) -> f32 {
    let luma = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    let (a, b) = (luma(a), luma(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn visual_qa_disabled_button_contrast() {
    const VARIANTS: [&str; 5] = ["solid", "secondary", "outline", "ghost", "destructive"];
    let body = VARIANTS
        .map(|variant| {
            format!(
                r#"use Button label="MMMM {variant}" variant={variant} disabled=#true width=172"#,
            )
        })
        .join("\n");
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for theme in ["light", "dark", "high-contrast"] {
        let mut ui = mount("app", theme, &body, DataStore::new());
        settle(&mut ui);
        #[cfg(feature = "registry-goldens")]
        let image = pixels::capture(&mut gpu, &ui);
        for variant in VARIANTS {
            let name = format!("MMMM {variant}");
            let button = only(
                &ui,
                Finder::Label(&name).and(Finder::Role(SemanticsRole::Button)),
            );
            assert!(
                ui.tree
                    .semantic_flags(button)
                    .contains(SemanticsFlags::DISABLED)
            );
            let rect = visual(&ui, button);
            let (fill, _, _) = quad(&ui, rect);
            let caption = ui.tree.find_by_key(button, "caption").unwrap();
            let caption_bounds = visual(&ui, caption);
            let ink = token(&ui, "$text.disabled");
            assert!(
                text_glyphs(&ui).any(|(color, glyph)| {
                    color == ink && caption_bounds.contains(glyph.x, glyph.y)
                }),
                "{theme}/{variant} disabled caption: {:?}, expected {ink:?}",
                ui.tree.style(caption).unwrap().text_color
            );
            assert!(linear_contrast(ink, fill) >= 3.0, "{theme}/{variant}");

            #[cfg(feature = "registry-goldens")]
            {
                let background = pixels::at(&image, [rect.x + 5.0, center(rect)[1]]);
                pixels::assert_color(background, pixels::srgb(fill));
                let ink = pixels::ink(&image, caption_bounds, background)
                    .expect("visible disabled caption");
                let ratio = pixels::region(&image, ink)
                    .map(|pixel| pixels::contrast_ratio(pixel, background))
                    .fold(0.0, f32::max);
                assert!(
                    ratio >= 3.0,
                    "{theme}/{variant} caption contrast {ratio:.2}:1"
                );
            }
        }
    }
}

#[test]
fn visual_qa_keyboard_and_gamepad_focus_rings() {
    let mut ui = mount(
        "app",
        "high-contrast",
        r#"
        box gap=24 {
            use Button label="First" variant=outline
            use Button label="Second" variant=outline
        }
    "#,
        DataStore::new(),
    );
    settle(&mut ui);
    let find = |ui: &FretTester, label| {
        only(
            ui,
            Finder::Label(label).and(Finder::Role(SemanticsRole::Button)),
        )
    };
    let buttons = [find(&ui, "First"), find(&ui, "Second")];
    let focus_color = token(&ui, "$border.focus");
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for (focus, ring) in [(0, None), (1, Some(1)), (0, Some(0))] {
        match ring {
            None => ui
                .click(
                    &Finder::Label("First").and(Finder::Role(SemanticsRole::Button)),
                    true,
                )
                .unwrap(),
            Some(1) => key(&mut ui, KeyCode::Tab, Modifiers::default()),
            Some(_) => assert!(
                ui.dispatch(InputEvent::Navigate {
                    direction: NavDirection::Left,
                    device: ActiveInputDevice::Gamepad,
                    seat: SeatId::PRIMARY,
                })
                .consumed
            ),
        }
        settle(&mut ui);
        assert_eq!(ui.tree.focused(), Some(buttons[focus]));
        #[cfg(feature = "registry-goldens")]
        let image = pixels::capture(&mut gpu, &ui);
        for (index, button) in buttons.into_iter().enumerate() {
            let visible = ring == Some(index);
            assert_eq!(
                ui.tree
                    .pseudo_state(button)
                    .contains(PseudoState::FOCUS_VISIBLE),
                visible
            );
            let rect = visual(&ui, button);
            let decoration = quad(&ui, rect)
                .2
                .and_then(|paint| paint.decoration)
                .and_then(|id| ui.draw_list().decoration(id));
            assert_eq!(
                decoration.map_or(0.0, |decoration| decoration.ring_width),
                if visible { 2.0 } else { 0.0 }
            );
            if visible {
                let decoration = decoration.unwrap();
                assert_eq!(decoration.ring_offset, 1.0);
                assert_eq!(decoration.ring_color, focus_color);
            }
            #[cfg(feature = "registry-goldens")]
            {
                let y = center(rect)[1];
                let outside = pixels::at(&image, [rect.x - 5.0, y]);
                let band = Rect::new(rect.x - 3.0, y - 4.0, 2.0, 8.0);
                if visible {
                    let ring = pixels::at(&image, [rect.x - 2.0, y]);
                    pixels::assert_color(ring, pixels::srgb(focus_color));
                    assert!(pixels::contrast_ratio(ring, outside) >= 3.0);
                    assert!(pixels::ink(&image, band, outside).is_some());
                } else {
                    assert!(
                        image
                            .image
                            .ink_bounds(pixels::physical(band), outside, 0)
                            .is_none()
                    );
                }
            }
        }
    }
}

#[test]
fn visual_qa_deterministic_motion_clock_and_work_budget() {
    let mut store = DataStore::new();
    let open = store.path("open");
    let checked = store.path("checked");
    assert!(store.set(open, false.into()));
    assert!(store.set(checked, false.into()));
    let mut ui = mount(
        "app",
        "dark",
        r#"
        use Switch checked="{checked}"
        use Dialog open="{open}" title="Build settings"
        text_input id=edited value="A" width=150 height=32 color=$text.primary bg=$surface.raised
        text_input id=sibling value="Neighbor" width=150 height=32 color=$text.primary bg=$surface.raised
    "#,
        store,
    );
    settle(&mut ui);
    let panel = ui.tree.find_by_key(ui.root(), "dialog-panel").unwrap();
    let thumb = |ui: &FretTester| bounds(ui, "switch-thumb");
    let opacity = |ui: &FretTester| ui.tree.style(panel).unwrap().opacity;
    let start = thumb(&ui).x;
    let initial_nodes = ui.tree.len();
    assert!(!ui.tree.layers().contains(panel));

    assert!(ui.store.set(open, true.into()));
    assert!(ui.store.set(checked, true.into()));
    assert!(ui.pump(Duration::ZERO).unwrap().motion_busy);
    assert!(ui.pump(Duration::from_millis(32)).unwrap().motion_busy);
    let middle = thumb(&ui);
    assert!(start < middle.x);
    assert!(opacity(&ui) > 0.0 && opacity(&ui) < 1.0);
    let mid_bounds = visual(&ui, panel);
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    #[cfg(feature = "registry-goldens")]
    let mid_image = pixels::capture(&mut gpu, &ui);

    settle(&mut ui);
    assert_eq!(opacity(&ui), 1.0);
    let full_panel = visual(&ui, panel);
    assert!(full_panel.width > mid_bounds.width);
    let terminal = thumb(&ui);
    assert!(middle.x < terminal.x);
    #[cfg(feature = "registry-goldens")]
    let terminal_image = pixels::capture(&mut gpu, &ui);

    assert!(ui.store.set(open, false.into()));
    assert!(ui.pump(Duration::ZERO).unwrap().motion_busy);
    assert!(ui.pump(Duration::from_millis(32)).unwrap().motion_busy);
    let exiting = opacity(&ui);
    assert!(exiting > 0.0 && exiting < 1.0);
    assert!(ui.tree.layers().contains(panel));
    let exit_bounds = visual(&ui, panel);
    #[cfg(feature = "registry-goldens")]
    let exit_image = pixels::capture(&mut gpu, &ui);
    assert!(ui.store.set(open, true.into()));
    assert!(ui.pump(Duration::ZERO).unwrap().motion_busy);
    assert_eq!(opacity(&ui), exiting);
    assert_eq!(visual(&ui, panel), exit_bounds);
    assert!(ui.tree.layers().contains(panel));
    #[cfg(feature = "registry-goldens")]
    let reopening = pixels::capture(&mut gpu, &ui);
    settle(&mut ui);
    assert_eq!(opacity(&ui), 1.0);
    assert_eq!(visual(&ui, panel), full_panel);
    assert_eq!(ui.tree.surface_layers(ui.root()).count(), 1);
    assert_eq!(ui.tree.len(), initial_nodes);
    #[cfg(feature = "registry-goldens")]
    {
        let reopened = pixels::capture(&mut gpu, &ui);
        let point = [center(full_panel)[0], full_panel.y + 16.0];
        let fully_open = pixels::at(&terminal_image, point);
        assert_ne!(pixels::at(&mid_image, point), fully_open);
        assert_ne!(pixels::at(&exit_image, point), fully_open);
        assert_eq!(pixels::at(&reopened, point), fully_open);
        // The interactive modal owns the scrim again once it reopens. Compare
        // the same panel sample over each frame's actual composited backdrop.
        let fading_fill = pixels::linear(fully_open).modulate_alpha(exiting);
        for image in [&exit_image, &reopening] {
            let backdrop = pixels::linear(pixels::at(image, [5.0, point[1]]));
            pixels::assert_color(
                pixels::at(image, point),
                pixels::srgb(composite_over(fading_fill, backdrop)),
            );
        }
        let track = bounds(&ui, "switch-track");
        assert!(!pixels::region(&mid_image, track).eq(pixels::region(&terminal_image, track)));
    }

    assert!(ui.store.set(open, false.into()));
    assert!(ui.store.set(checked, false.into()));
    assert!(ui.pump(Duration::ZERO).unwrap().motion_busy);
    assert!(ui.pump(Duration::from_millis(32)).unwrap().motion_busy);
    assert!((start..terminal.x).contains(&thumb(&ui).x));
    assert!(ui.tree.layers().contains(panel));
    let clock = ui.elapsed();
    ui.tree.set_reduced_motion(true);
    let snapped = ui.pump(Duration::ZERO).unwrap();
    assert_eq!(snapped.elapsed, clock);
    assert!(!snapped.motion_busy && snapped.repainted);
    assert_eq!(thumb(&ui).x, start);
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.len(), initial_nodes);
    let viewport = bounds(&ui, "canvas");
    let canvas = quad(&ui, viewport).0;
    assert!(ui.draw_list().commands().iter().all(|cmd| {
        !matches!(cmd, DrawCmd::SdfQuad { bounds, fill, .. } if *bounds == viewport && *fill != canvas)
    }));
    #[cfg(feature = "registry-goldens")]
    {
        let fresh = pixels::capture(&mut gpu, &ui);
        pixels::assert_color(pixels::at(&fresh, center(full_panel)), pixels::srgb(canvas));
    }
    assert_work_budget(
        &mut ui,
        #[cfg(feature = "registry-goldens")]
        &mut gpu,
    );
}

fn assert_work_budget(
    ui: &mut FretTester,
    #[cfg(feature = "registry-goldens")] gpu: &mut fret_test::golden::GoldenRenderer,
) {
    ui.track_text_reshapes(16);
    let commands = ui.draw_list().commands().len();
    assert!(commands > 0);
    #[cfg(feature = "registry-goldens")]
    let draws = pixels::capture(gpu, ui).stats.draw_calls;
    #[cfg(feature = "registry-goldens")]
    assert!(draws > 0);
    for frame in 0..10 {
        let idle = ui.pump(TICK).unwrap();
        assert!(!idle.motion_busy && !idle.repainted, "idle frame {frame}");
        assert_eq!(idle.stats.layout_passes, 0);
        assert!(!ui.reshape_tracking_overflowed());
        assert!(ui.reshaped_nodes().is_empty());
        assert_eq!(ui.draw_list().commands().len(), commands);
        #[cfg(feature = "registry-goldens")]
        {
            let stats = pixels::capture(gpu, ui).stats;
            assert_eq!(stats.atlas_rasterizations, 0, "idle frame {frame}");
            assert_eq!(stats.atlas_upload_bytes, 0, "idle frame {frame}");
            assert_eq!(stats.instance_upload_bytes, 0, "idle frame {frame}");
            assert_eq!(stats.draw_calls, draws, "idle frame {frame}");
        }
    }
    let edited = keyed(ui, "edited");
    let sibling = keyed(ui, "sibling");
    let before = glyphs_in(ui, visual(ui, sibling)).collect::<Vec<_>>();
    assert!(!before.is_empty());
    click(ui, "edited");
    ui.pump(Duration::ZERO).unwrap();
    assert!(!ui.reshape_tracking_overflowed());
    assert!(ui.reshaped_nodes().is_empty());
    assert!(ui.dispatch(InputEvent::TextCommit("Z".into())).consumed);
    let frame = ui.pump(Duration::ZERO).unwrap();
    assert!(frame.repainted);
    assert!(!ui.reshape_tracking_overflowed());
    assert_eq!(ui.reshaped_nodes(), [edited]);
    assert_eq!(
        glyphs_in(ui, visual(ui, sibling)).collect::<Vec<_>>(),
        before
    );
    #[cfg(feature = "registry-goldens")]
    {
        let changed = pixels::capture(gpu, ui).stats;
        assert!(changed.atlas_rasterizations > 0);
        assert!(changed.atlas_upload_bytes > 0);
    }
}

#[test]
fn visual_qa_rtl_presentation_and_mirroring() {
    let mut store = DataStore::new();
    let checked = store.path("checked");
    let chosen = store.path("chosen");
    assert!(store.set(checked, true.into()));
    assert!(store.set(chosen, "mesh".into()));
    set_list(
        &mut store,
        "options",
        [record([("id", text("mesh")), ("label", text("Mesh"))])],
    );
    let mut app = mount(
        "app",
        "light",
        r#"
        use Switch checked="{checked}" width=148
        box width=220 { use Select items="{options}" value="{chosen}"; }
    "#,
        store,
    );
    app.tree
        .set_root_language(Direction::Rtl, Some("ar".into()));
    settle(&mut app);
    let track = bounds(&app, "switch-track");
    let thumb = bounds(&app, "switch-thumb");
    assert!(thumb.x > track.x && thumb.x + thumb.width < center(track)[0] + 1.0);
    assert_eq!(track.intersection(thumb), Some(thumb));
    assert_eq!(center(thumb)[1], center(track)[1]);
    let trigger = keyed(&app, "select-trigger");
    let icon = app
        .tree
        .children(trigger)
        .iter()
        .copied()
        .find(|&node| matches!(app.tree.kind(node), Some(NodeKind::Icon(_))))
        .unwrap();
    let arrow = visual(&app, icon);
    let label = bounds(&app, "select-value");
    let trigger_bounds = visual(&app, trigger);
    assert!(arrow.x + arrow.width <= label.x);
    assert_eq!(center(arrow)[1], center(trigger_bounds)[1]);
    assert!(glyphs_in(&app, label).count() > 0);

    let mut store = super::gallery_data();
    let path = store.path("breadcrumbs");
    assert!(store.set(
        path,
        named_records([("home", "Assets"), ("meshes", "Meshes")])
    ));
    let mut studio = mount(
        "studio",
        "light",
        r#"
        use TreeOutliner width=240 rows="{gallery.outliner}" selection="{gallery.outliner_selection}" expanded="{gallery.outliner_expanded}"
        use Breadcrumb items="{breadcrumbs}"
    "#,
        store,
    );
    studio
        .tree
        .set_root_language(Direction::Rtl, Some("ar".into()));
    settle(&mut studio);
    let row = studio
        .widgets
        .tree_row(keyed(&studio, "outline"), "camera")
        .unwrap();
    assert!(
        studio
            .tree
            .semantic_flags(row)
            .contains(SemanticsFlags::SELECTED)
    );
    let row_bounds = visual(&studio, row);
    let (_, border, paint) = quad(&studio, row_bounds);
    assert_eq!(border, BorderWidths([0.0, 2.0, 0.0, 0.0]));
    let accent = token(&studio, "$accent.primary");
    assert_eq!(paint.unwrap().border_color, accent);
    let separator = keyed(&studio, "separator");
    assert!(studio.tree.world_affine(separator).unwrap().to_cols_array()[0] < -0.99);
    let breadcrumb = visual(&studio, separator);
    let segments = Finder::Key("current").find(&studio.snapshot());
    let [first, last]: [_; 2] = segments.try_into().unwrap();
    assert!(center(visual(&studio, last))[0] < center(breadcrumb)[0]);
    assert!(center(breadcrumb)[0] < center(visual(&studio, first))[0]);

    #[cfg(feature = "registry-goldens")]
    {
        let mut gpu = pixels::renderer();
        let image = pixels::capture(&mut gpu, &app);
        let fill = pixels::at(&image, [track.x + track.width - 5.0, center(track)[1]]);
        let inset = Rect::new(
            track.x + 2.0,
            center(track)[1] - 2.0,
            track.width - 4.0,
            4.0,
        );
        let thumb_ink = pixels::ink(&image, inset, fill).expect("RTL Switch thumb ink");
        assert!(thumb_ink.width >= 10.0 && thumb_ink.x + thumb_ink.width <= center(track)[0] + 0.5);
        pixels::assert_color(
            pixels::at(&image, center(thumb)),
            pixels::srgb(token(&app, "$text.on-accent")),
        );
        let ground = pixels::at(&image, [trigger_bounds.x + 4.0, center(trigger_bounds)[1]]);
        let arrow_ink = pixels::ink(&image, arrow, ground).expect("Select chevron ink");
        let label_ink = pixels::ink(&image, label, ground).expect("Select label ink");
        assert!(arrow_ink.x + arrow_ink.width < label_ink.x);
        assert!((center(arrow_ink)[1] - center(label_ink)[1]).abs() < 3.0);

        let image = pixels::capture(&mut gpu, &studio);
        let y = center(row_bounds)[1];
        let right = pixels::at(&image, [row_bounds.x + row_bounds.width - 1.0, y]);
        pixels::assert_color(right, pixels::srgb(accent));
        assert_ne!(pixels::at(&image, [row_bounds.x + 1.0, y]), right);
        let ground = pixels::at(&image, [breadcrumb.x, breadcrumb.y]);
        let ink = pixels::ink(&image, breadcrumb, ground).expect("mirrored Breadcrumb chevron ink");
        let middle = Rect::new(ink.x, center(ink)[1] - 0.5, ink.width, 1.0);
        let tip = pixels::ink(&image, middle, ground).expect("chevron tip");
        assert!(
            center(tip)[0] < center(ink)[0],
            "RTL chevron must point left"
        );
    }
}

#[test]
fn visual_qa_open_overlays_visible_above_backdrop() {
    let cases = [
        (
            "app",
            "dialog-panel",
            "dialog-title",
            LayerKind::Modal,
            r#"
            use Dialog open="{open}" title="Export settings" on_open="open.overlay"
        "#,
        ),
        (
            "app",
            "menu-panel",
            "menu-option-label",
            LayerKind::Menu,
            r#"
            use Menu items="{commands}"
        "#,
        ),
        (
            "app",
            "select-options",
            "select-option-label",
            LayerKind::Menu,
            r#"
            box width=220 { use Select label="Profiles" items="{options}" value="{chosen}" max_popup_height=112; }
        "#,
        ),
        (
            "studio",
            "context-panel",
            "label",
            LayerKind::Menu,
            r#"
            use ContextMenu open="{open}" items="{commands}" on_open="open.overlay" {
                slot target { button id=context-source label="Scene" width=80 height=28; }
            }
        "#,
        ),
        (
            "app",
            "",
            "",
            LayerKind::Tooltip,
            r#"
            use Tooltip message="Export this scene"
        "#,
        ),
        (
            "studio",
            "color-picker-panel",
            "hex-label",
            LayerKind::Popover,
            r#"
            use ColorPickerPopover open="{open}" sv_material="{sv_material}" on_open="open.overlay"
        "#,
        ),
    ];
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    #[cfg(feature = "registry-goldens")]
    let material = gpu
        .register_quad_material(
            "@fret-ui/studio/color-picker-sv",
            include_str!("../../../../crates/fret-host/examples/editor/color_picker.wgsl"),
        )
        .0;
    #[cfg(not(feature = "registry-goldens"))]
    let material = 1;

    for (registry, panel_key, label_key, kind, body) in cases {
        let mut store = DataStore::new();
        let open = store.path("open");
        let commands = store.path("commands");
        let chosen = store.path("chosen");
        let sv_material = store.path("sv_material");
        assert!(store.set(open, false.into()));
        assert!(store.set(commands, named_records([("rename", "Rename scene")])));
        assert!(store.set(chosen, "p0".into()));
        assert!(store.set(sv_material, UiValue::I64(i64::from(material))));
        set_list(
            &mut store,
            "options",
            (0..16).map(|index| {
                record([
                    ("id", text(&format!("p{index}"))),
                    ("label", text(&format!("Profile {index}"))),
                ])
            }),
        );
        let mut ui = mount(registry, "dark", body, store);
        settle(&mut ui);
        assert_eq!(ui.tree.surface_layers(ui.root()).count(), 0);
        #[cfg(feature = "registry-goldens")]
        let before = pixels::capture(&mut gpu, &ui);
        match panel_key {
            "dialog-panel" => click(&mut ui, "dialog-trigger"),
            "menu-panel" => click(&mut ui, "menu-trigger"),
            "select-options" => click(&mut ui, "select-trigger"),
            "context-panel" => {
                click(&mut ui, "context-source");
                key(
                    &mut ui,
                    KeyCode::Function(10),
                    Modifiers {
                        shift: true,
                        ..Default::default()
                    },
                );
            }
            "color-picker-panel" => ui
                .click(
                    &Finder::Label("Color").and(Finder::Role(SemanticsRole::Button)),
                    true,
                )
                .unwrap(),
            _ => {
                ui.hover(&Finder::Key("tooltip-trigger"), true).unwrap();
                ui.pump(Duration::from_millis(200)).unwrap();
                assert_eq!(ui.tree.surface_layers(ui.root()).count(), 0);
                ui.pump(Duration::from_millis(300)).unwrap();
            }
        }
        let context_point = if matches!(
            panel_key,
            "dialog-panel" | "context-panel" | "color-picker-panel"
        ) {
            let output = ui.take_output();
            let [UiAction::Trigger { action, point, .. }] = output.actions.as_slice() else {
                panic!("{panel_key} did not emit its opening intent: {output:?}");
            };
            assert_eq!(
                ui.store.action_interner().resolve(*action),
                Some("open.overlay")
            );
            assert!(ui.store.set(open, true.into()));
            *point
        } else {
            None
        };
        settle(&mut ui);
        let [layer]: [Layer; 1] = ui
            .tree
            .surface_layers(ui.root())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        assert_eq!(layer.kind, kind, "{panel_key}");
        if !panel_key.is_empty() {
            assert_eq!(layer.root, keyed(&ui, panel_key));
        }
        let label = match panel_key {
            "select-options" => {
                let option = only(
                    &ui,
                    Finder::Label("Profile 0").and(Finder::Role(SemanticsRole::Option)),
                );
                ui.tree.find_by_key(option, label_key).unwrap()
            }
            "" => layer.root,
            _ => keyed(&ui, label_key),
        };
        let panel = visual(&ui, layer.root);
        let label_bounds = content(&ui, label);
        let glyphs = glyphs_in(&ui, label_bounds).collect::<Vec<_>>();
        assert!(!glyphs.is_empty(), "{panel_key} has no DrawList text");
        assert!(
            glyphs
                .iter()
                .all(|g| g.key.glyph_id != 0 && panel.contains(g.x, g.y)),
            "{panel_key} has invalid overlay glyph positions"
        );
        let fill = quad(&ui, panel).0;
        assert_eq!(fill.a, 1.0);
        let commands = || paint_commands(&ui);
        let canvas = bounds(&ui, "canvas");
        let command_index = |rect, color| {
            commands().position(|(command, world)| {
            matches!(command, DrawCmd::SdfQuad { bounds, fill, .. } if world.bounds(*bounds) == rect && *fill == color)
        }).expect("visible overlay quad")
        };
        let backdrop = command_index(canvas, token(&ui, "$surface.base"));
        let overlay = command_index(panel, fill);
        assert!(backdrop < overlay);
        match panel_key {
            "dialog-panel" => {
                assert_eq!(
                    layer.placement_target,
                    Some(PlacementTarget::ViewportCenter)
                );
                let [x, y] = center(panel);
                let [cx, cy] = center(canvas);
                assert!((x - cx).abs() <= 0.5 && (y - cy).abs() <= 0.5);
                let scrim = command_index(canvas, layer.scrim_color);
                assert!(backdrop < scrim && scrim < overlay);
                assert_eq!(ui.tree.focused(), Some(keyed(&ui, "dialog-cancel")));
            }
            "select-options" => {
                assert_eq!(panel.width, bounds(&ui, "select-trigger").width);
                let scroll = keyed(&ui, "scroll-area-viewport");
                assert!(ui.tree.scroll_limit(scroll)[1] > 0.0);
            }
            "context-panel" => assert_eq!(
                layer.placement_target,
                context_point.map(PlacementTarget::Point)
            ),
            "color-picker-panel" => {
                let [sv, hue] = ["color-picker-sv-material", "color-picker-hue-material"]
                    .map(|name| bounds(&ui, name));
                let payload = |region| {
                    commands()
                        .skip(overlay + 1)
                        .find_map(|(cmd, world)| {
                            let DrawCmd::CustomMaterial {
                                bounds,
                                material: id,
                                payload,
                                ..
                            } = cmd
                            else {
                                return None;
                            };
                            (world.bounds(*bounds) == region && id.0 == material)
                                .then(|| ui.draw_list().material_payload(*payload).unwrap())
                        })
                        .unwrap_or_else(|| panic!("missing Studio color material at {region:?}"))
                };
                // The renderer zero-pads the SV payload's first vec4. Hue sets its second lane.
                assert_eq!(payload(sv), 0.0_f32.to_le_bytes());
                assert_eq!(payload(hue)[4..8], 1.0_f32.to_le_bytes());
            }
            _ => {}
        }
        check_a11y_invariants(&ui.snapshot()).unwrap();

        #[cfg(feature = "registry-goldens")]
        {
            let image = pixels::capture(&mut gpu, &ui);
            let background = pixels::at(&image, [label_bounds.x - 2.0, center(label_bounds)[1]]);
            let ink =
                pixels::ink(&image, label_bounds, background).expect("visible overlay label ink");
            assert_eq!(panel.intersection(ink), Some(ink));
            assert!(
                pixels::region(&image, ink)
                    .any(|pixel| pixels::contrast_ratio(pixel, background) >= 2.0)
            );
            assert!(!pixels::region(&image, ink).eq(pixels::region(&before, ink)));
            if kind == LayerKind::Modal {
                let point = [5.0, 5.0];
                let before = pixels::at(&before, point);
                let after = pixels::at(&image, point);
                assert!(after[0] < before[0]);
                pixels::assert_color(
                    after,
                    pixels::srgb(composite_over(layer.scrim_color, pixels::linear(before))),
                );
            }
            if panel_key == "color-picker-panel" {
                pixels::assert_color_picker(&ui, &image);
            }
        }
        if kind == LayerKind::Tooltip {
            let _ = ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [500.0, 370.0]));
            ui.pump(Duration::ZERO).unwrap();
            assert!(ui.tree.surface_layers(ui.root()).next().is_none());
            key(&mut ui, KeyCode::Tab, Modifiers::default());
            ui.pump(Duration::ZERO).unwrap();
            assert_eq!(ui.tree.focused(), Some(keyed(&ui, "tooltip-trigger")));
            assert!(
                ui.tree
                    .surface_layers(ui.root())
                    .any(|shown| shown.root == layer.root && shown.kind == LayerKind::Tooltip)
            );
        }
        if panel_key == "select-options" {
            let scroll = keyed(&ui, "scroll-area-viewport");
            assert!(
                ui.dispatch(InputEvent::Wheel {
                    id: PointerId::Mouse,
                    point: center(visual(&ui, scroll)),
                    delta: [0.0, 50.0],
                    modifiers: Modifiers::default(),
                })
                .consumed
            );
            ui.pump(Duration::ZERO).unwrap();
            assert!(ui.tree.scroll_offset(scroll)[1] > 0.0);
            assert!(ui.tree.layers().contains(layer.root));
        }
    }
}

#[test]
fn visual_qa_password_input_zero_plaintext_audit() {
    const SENTINEL: &str = "Hunter2!";
    let mask = "●".repeat(SENTINEL.chars().count());
    let (mut ui, input) = typed_password(SENTINEL);
    let root = ui.root();
    let edit_bounds = content(&ui, input);
    let masked_glyphs = glyphs_in(&ui, edit_bounds).collect::<Vec<_>>();
    assert_glyph_text(&ui, &masked_glyphs, &mask);

    #[cfg(feature = "registry-goldens")]
    {
        let mut gpu = pixels::renderer();
        let (mut other, other_input) = typed_password("Zebra9?%");
        let first = pixels::capture(&mut gpu, &ui);
        let second = pixels::capture(&mut gpu, &other);
        assert!(
            first.image == second.image,
            "the full frame depends on the secret"
        );

        // Advance the virtual clock to hide the caret before measuring each bullet's ink.
        let blink = other
            .tree
            .caret_redraw_after(other.root())
            .expect("active caret");
        other.pump(Duration::from_secs_f32(blink + 0.01)).unwrap();
        let glyphs = glyphs_in(&other, content(&other, other_input)).collect::<Vec<_>>();
        assert_glyph_text(&other, &glyphs, &mask);
        let bullets = pixels::capture(&mut gpu, &other);
        set_text_ink(&mut other, other_input, Color::TRANSPARENT);
        other.pump(Duration::ZERO).unwrap();
        let blank = pixels::capture(&mut gpu, &other);
        let mut outlines = ScaleContext::new();
        for glyph in glyphs {
            let ink = glyph_outline(&other, &mut outlines, glyph);
            assert!(
                pixels::region_changed(&bullets, &blank, ink),
                "missing bullet ink at {ink:?}"
            );
        }
    }

    assert!(ui.tree.set_text_selection_utf16(input, [0, SENTINEL.len()]));
    assert_eq!(ui.tree.copy_selection(root), None);
    assert_eq!(ui.tree.cut_selection(root, ChangeSource::Keyboard), None);
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), SENTINEL);
    let label = keyed(&ui, "field-label");
    let description = keyed(&ui, "field-hint");
    let public = ui.snapshot();
    let editor = public.nodes.iter().find(|node| node.id == input).unwrap();
    assert!(editor.semantics.flags.contains(SemanticsFlags::SECRET));
    assert_eq!(editor.semantics.labelled_by, Some(label));
    assert_eq!(editor.semantics.described_by, Some(description));
    assert!(!format!("{public:?}").contains(SENTINEL));
    assert!(!format!("{:?}", ui.tree.snapshot(SnapshotMode::Inspector)).contains(SENTINEL));
    check_a11y_invariants(&public).unwrap();
    #[cfg(not(target_arch = "wasm32"))]
    assert_password_accesskit(&ui, input, label, description, SENTINEL);

    assert!(ui.take_output().actions.is_empty());
    key(&mut ui, KeyCode::Enter, Modifiers::default());
    let actions = ui.take_output().actions;
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { source, action, payload: None, .. }]
        if *source == input && ui.store.action_interner().resolve(*action) == Some("login.submit"))
    );
    assert!(!format!("{actions:?}").contains(SENTINEL));
    let host_secret = ui.store.path("host.password");
    assert!(ui.store.set_privacy(host_secret, PathPrivacy::Secret));
    let draft = ui
        .tree
        .text_edit(input)
        .expect("host can read submitted draft")
        .draft();
    assert_eq!(draft, SENTINEL);
    assert!(ui.store.set(host_secret, text(draft)));
    assert_eq!(
        ui.store.get(host_secret).and_then(UiValue::as_str),
        Some(SENTINEL)
    );
    assert!(ui.store.public_value(host_secret).is_none());
    assert!(ui.store.inspect_paths(usize::MAX).all(|(_, name, value)| {
        !name.contains(SENTINEL) && !format!("{value:?}").contains(SENTINEL)
    }));
}

fn typed_password(password: &str) -> (FretTester, NodeId) {
    let mut ui = mount(
        "app",
        "light",
        r#"use PasswordInput label="Account password" description="Required to unlock" on_submit="login.submit""#,
        DataStore::new(),
    );
    settle(&mut ui);
    let input = only(&ui, Finder::Role(SemanticsRole::TextInput));
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, input));
    assert!(
        ui.dispatch(InputEvent::TextCommit(password.into()))
            .consumed
    );
    ui.pump(Duration::ZERO).unwrap();
    (ui, input)
}

#[cfg(not(target_arch = "wasm32"))]
fn assert_password_accesskit(
    ui: &FretTester,
    input: NodeId,
    label: NodeId,
    description: NodeId,
    sentinel: &str,
) {
    use super::accessibility::{access_id, bridge, project, published};
    use fret_host::a11y::accesskit::{Action, Role};

    let update = project(&mut bridge(), ui);
    let editor = published(&update, ui, input);
    assert_eq!(editor.role(), Role::PasswordInput);
    assert_eq!(editor.labelled_by(), [access_id(ui, label)]);
    assert_eq!(editor.described_by(), [access_id(ui, description)]);
    assert_eq!(
        published(&update, ui, label).value(),
        Some("Account password")
    );
    assert_eq!(
        published(&update, ui, description).value(),
        Some("Required to unlock")
    );
    assert!(
        editor.value().is_none()
            && editor.children().is_empty()
            && editor.text_selection().is_none()
    );
    assert!(!editor.supports_action(Action::SetValue));
    assert!(!format!("{update:?}").contains(sentinel));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn visual_qa_bad_reload_error_banner_and_recovery() {
    use fret_data::{asset::AssetUri, patch::MountOptions};
    use fret_host::hot_reload::{LiveBlueprint, ReloadError, ReloadOutcome};

    const URI: &str = "visual-qa-reload.fret";
    const GOOD: &str = r#"
        import "@fret-ui/app/themes/light.fret"
        template Fixture {
            box id=canvas width=512 height=384 bg=$surface.base padding=20 padding-top=210 gap=16 flex-direction=column {
                text_input id=editor value="Draft" width=200 height=32 bg=$surface.elevated color=$text.primary commit=enter
                text "Before" id=status color=$text.primary
            }
        }
    "#;
    const BAD_LINE: &str = r#"state "broken" 180ms"#;
    let mut assets = super::Pack::read("app");
    assets.replace(URI, GOOD.into());
    let blueprint = assets.load(URI);
    let mut live = LiveBlueprint::new(AssetUri::new(URI).unwrap(), &blueprint);
    let mut tree = fret_core::UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = blueprint
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Fixture", MountOptions::default())
        .unwrap();
    let root = mounted.root();
    let mut ui = configure(FretTester::new(tree, store, root, logical_size()));
    settle(&mut ui);
    let editor = keyed(&ui, "editor");
    let status = keyed(&ui, "status");
    assert!(ui.tree.set_focus_in(root, editor));
    assert!(ui.tree.set_text_selection_utf16(editor, [5, 5]));
    assert!(ui.dispatch(InputEvent::TextCommit("-live".into())).consumed);
    ui.pump(Duration::ZERO).unwrap();
    let before = ui.snapshot();
    let node_count = ui.tree.len();
    let retained = visual(&ui, editor);
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    #[cfg(feature = "registry-goldens")]
    let good_image = pixels::capture(&mut gpu, &ui);

    assets.replace(URI, format!("// bad save\n{BAD_LINE}\n"));
    let ReloadError::Blueprint(error) = live
        .reload(&mut assets, &mut ui.tree, root, &mut ui.store, &mut mounted)
        .unwrap_err()
    else {
        panic!("expected a syntax error");
    };
    let diagnostic = live.banner_diagnostic().unwrap();
    assert_eq!(diagnostic.message, error.diagnostics[0].message);
    assert_eq!(diagnostic.location().to_string(), format!("{URI}:2:16"));
    assert_eq!(diagnostic.snippet, BAD_LINE);
    assert_eq!(diagnostic.source().revision(), Some(2));
    ui.pump(Duration::ZERO).unwrap();
    let [banner]: [Layer; 1] = ui
        .tree
        .surface_layers(root)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(banner.kind, LayerKind::Persistent);
    let banner_bounds = visual(&ui, banner.root);
    let Some(NodeKind::Text(message)) = ui.tree.kind(banner.root) else {
        panic!("expected an error banner")
    };
    assert_eq!(
        message.as_str(),
        format!(
            "Hot reload failed\n{}: {}\n{BAD_LINE}",
            diagnostic.location(),
            diagnostic.message
        )
    );
    let fill = quad(&ui, banner_bounds).0;
    assert_eq!(fill, Color::from_srgb8(108, 25, 36, 255));
    assert!(glyphs_in(&ui, banner_bounds).count() > 0);
    assert_eq!(ui.snapshot(), before);
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Draft-live");
    assert_eq!(visual(&ui, editor), retained);
    assert_eq!(ui.tree.len(), node_count + 1);
    #[cfg(feature = "registry-goldens")]
    {
        let broken = pixels::capture(&mut gpu, &ui);
        let banner_fill = pixels::at(&broken, [banner_bounds.x + 2.0, banner_bounds.y + 2.0]);
        pixels::assert_color(banner_fill, pixels::srgb(fill));
        let text = content(&ui, banner.root);
        let ink = pixels::ink(&broken, text, banner_fill).expect("error diagnostic ink");
        assert!(
            ink.height > 30.0,
            "banner must display the diagnostic and its source line"
        );
        let live_region = Rect::new(0.0, retained.y, SIZE[0] as f32, SIZE[1] as f32 - retained.y);
        pixels::assert_same_region(&good_image, &broken, live_region);
    }

    assets.replace(URI, GOOD.replace("Before", "After"));
    assert_eq!(
        live.reload(&mut assets, &mut ui.tree, root, &mut ui.store, &mut mounted)
            .unwrap(),
        ReloadOutcome::Applied
    );
    ui.pump(Duration::ZERO).unwrap();
    assert!(live.banner_diagnostic().is_none());
    assert!(ui.tree.surface_layers(root).next().is_none());
    assert!(ui.tree.kind(banner.root).is_none());
    assert_eq!(ui.tree.len(), node_count);
    assert_eq!(keyed(&ui, "status"), status);
    assert_eq!(ui.tree.kind(status), Some(&NodeKind::Text("After".into())));
    let status_glyphs = glyphs_in(&ui, visual(&ui, status)).collect::<Vec<_>>();
    assert_glyph_text(&ui, &status_glyphs, "After");
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Draft-live");
    assert!(
        ui.draw_list()
            .commands()
            .iter()
            .all(|cmd| !matches!(cmd, DrawCmd::SdfQuad { fill: color, .. } if *color == fill))
    );
    #[cfg(feature = "registry-goldens")]
    {
        let recovered = pixels::capture(&mut gpu, &ui);
        pixels::assert_same_region(&good_image, &recovered, banner_bounds);
        pixels::assert_same_region(&good_image, &recovered, retained);
        set_text_ink(&mut ui, status, Color::TRANSPARENT);
        ui.pump(Duration::ZERO).unwrap();
        let blank = pixels::capture(&mut gpu, &ui);
        let mut outlines = ScaleContext::new();
        for glyph in status_glyphs {
            let ink = glyph_outline(&ui, &mut outlines, glyph);
            assert!(
                pixels::region_changed(&recovered, &blank, ink),
                "missing After ink at {ink:?}"
            );
        }
    }
}

#[cfg(feature = "registry-goldens")]
mod pixels {
    use super::{SCALE, SIZE};
    use fret_render::{Color, Rect};
    use fret_test::{
        FretTester,
        golden::{Capture, GoldenRenderer},
    };

    pub(super) use fret_test::golden::contrast_ratio;

    pub(super) fn renderer() -> GoldenRenderer {
        GoldenRenderer::new().expect("registry-goldens requires a GPU adapter")
    }

    pub(super) fn capture(gpu: &mut GoldenRenderer, ui: &FretTester) -> Capture {
        gpu.capture(ui, SIZE.map(|side| side * SCALE as u32))
            .unwrap()
    }

    pub(super) fn physical(rect: Rect) -> Rect {
        Rect::new(
            rect.x * SCALE,
            rect.y * SCALE,
            rect.width * SCALE,
            rect.height * SCALE,
        )
    }

    pub(super) fn at(image: &Capture, point: [f32; 2]) -> [u8; 4] {
        image
            .pixel_at_logical(point)
            .unwrap_or_else(|| panic!("probe outside image at {point:?}"))
    }

    pub(super) fn ink(image: &Capture, rect: Rect, background: [u8; 4]) -> Option<Rect> {
        image
            .image
            .ink_bounds(physical(rect), background, 2)
            .map(|bounds| {
                Rect::new(
                    bounds.x / SCALE,
                    bounds.y / SCALE,
                    bounds.width / SCALE,
                    bounds.height / SCALE,
                )
            })
    }

    pub(super) fn region(image: &Capture, rect: Rect) -> impl Iterator<Item = [u8; 4]> {
        let rect = physical(rect);
        let edge = |value: f32| (value - 0.5).ceil() as u32;
        (edge(rect.y)..edge(rect.y + rect.height)).flat_map(move |y| {
            (edge(rect.x)..edge(rect.x + rect.width)).map(move |x| image.image.pixel(x, y).unwrap())
        })
    }

    pub(super) fn region_changed(first: &Capture, second: &Capture, rect: Rect) -> bool {
        !region(first, rect).eq(region(second, rect))
    }

    pub(super) fn changed_pixels<'a>(
        frame: &'a Capture,
        blank: &'a Capture,
    ) -> impl Iterator<Item = (usize, &'a [u8; 4], &'a [u8; 4])> {
        assert_eq!(frame.image.size(), blank.image.size());
        let (pixels, _) = frame.image.bytes().as_chunks::<4>();
        let (background, _) = blank.image.bytes().as_chunks::<4>();
        pixels
            .iter()
            .zip(background)
            .enumerate()
            .filter_map(|(index, (pixel, background))| {
                (pixel != background).then_some((index, pixel, background))
            })
    }

    pub(super) fn assert_same_region(first: &Capture, second: &Capture, rect: Rect) {
        assert!(rect.width >= 1.0 && rect.height >= 1.0);
        assert!(
            !region_changed(first, second, rect),
            "pixels changed in {rect:?}"
        );
    }

    pub(super) fn linear([red, green, blue, alpha]: [u8; 4]) -> Color {
        Color::from_srgb8(red, green, blue, alpha)
    }

    pub(super) fn srgb(color: Color) -> [u8; 4] {
        let encode = |linear: f32| {
            let value = if linear <= 0.003_130_8 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            (255.0 * value).round() as u8
        };
        [
            encode(color.r),
            encode(color.g),
            encode(color.b),
            (255.0 * color.a).round() as u8,
        ]
    }

    pub(super) fn assert_color(actual: [u8; 4], expected: [u8; 4]) {
        assert_eq!(actual[3], expected[3]);
        assert!(
            actual[..3]
                .iter()
                .zip(expected)
                .all(|(&a, b)| a.abs_diff(b) <= 1),
            "{actual:?} != {expected:?}"
        );
    }

    pub(super) fn assert_color_picker(ui: &FretTester, image: &Capture) {
        use fret_widgets::color::Hsv;

        let plane = super::bounds(ui, "color-picker-sv-material");
        let hue = super::bounds(ui, "color-picker-hue-material");
        let physical_center = |point: [f32; 2]| point.map(|v| ((v * SCALE).floor() + 0.5) / SCALE);
        let point = physical_center(super::center(plane));
        let saturation = (point[0] - plane.x) / plane.width;
        let value = 1.0 - (point[1] - plane.y) / plane.height;
        assert_color(
            at(image, point),
            srgb(Hsv::new(0.0, saturation, value).to_color(1.0)),
        );
        let point = physical_center([hue.x + hue.width / 12.0, super::center(hue)[1]]);
        let degrees = (point[0] - hue.x) / hue.width * 360.0;
        assert_color(
            at(image, point),
            srgb(Hsv::new(degrees, 1.0, 1.0).to_color(1.0)),
        );
    }
}
