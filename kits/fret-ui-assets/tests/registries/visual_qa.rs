use std::{borrow::Cow, time::Duration};

use fret_core::{
    ActiveInputDevice, ChangeSource, CommandDescriptor, CursorIcon, InputEvent, KeyCode, KeyStroke,
    Modifiers, NavDirection, NodeId, NodeKind, PseudoState, SeatId, UiAction,
    behaviors::{Layer, LayerKind, PlacementTarget},
    input::{PointerId, PointerPhase},
    layout::{Direction, OverscrollBehavior},
    observe::SnapshotMode,
    semantics::{SemanticsFlags, SemanticsRole},
    text::TextContent,
};
use fret_data::{DataStore, FieldKind, PathPrivacy, UiReflect, UiSchema, UiValue, fret_schema};
use fret_inspector::{
    DocumentId, InspectorController, InspectorParts, InspectorTargets, ModelInspectorParts,
    TargetId, TargetRef,
};
use fret_render::{
    Affine2d, BackgroundClip, BorderWidths, Color, DrawCmd, GlyphRunSource, PixelSnap,
    PositionedGlyph, QuadPaint, Rect,
};
use fret_test::{Finder, FretTester, check_a11y_invariants, golden::CpuGoldenRenderer};
use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    instance::{LocationRef, NormalizedCoord, Size},
    outline::{DrawSettings, OutlinePen},
};
use zeno::{Angle, Fill, Point, Transform, Verb, bounds as path_bounds};

#[derive(Default)]
struct ScaleContext {
    points: Vec<Point>,
    verbs: Vec<Verb>,
}

impl ScaleContext {
    fn new() -> Self {
        Self::default()
    }
}

impl OutlinePen for ScaleContext {
    fn move_to(&mut self, x: f32, y: f32) {
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::MoveTo);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::LineTo);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.points.push(Point::new(cx, cy));
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::QuadTo);
    }

    fn curve_to(&mut self, cx: f32, cy: f32, dx: f32, dy: f32, x: f32, y: f32) {
        self.points.push(Point::new(cx, cy));
        self.points.push(Point::new(dx, dy));
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::CurveTo);
    }

    fn close(&mut self) {
        self.verbs.push(Verb::Close);
    }
}

use super::{
    RegistryFixture, cpu_preview, keyed, mount_registry_fixture, record, registry_palette,
    set_list, tags, text,
};

const SIZE: [u32; 2] = [512, 384];
const SCALE: f32 = 2.0;
const TICK: Duration = Duration::from_millis(16);

fn mount(registry: &'static str, theme: &str, body: &str, store: DataStore) -> FretTester {
    mount_with_declarations(registry, theme, "", body, store)
}

fn mount_with_declarations(
    registry: &'static str,
    theme: &str,
    declarations: &str,
    body: &str,
    store: DataStore,
) -> FretTester {
    mount_with_materials(registry, theme, declarations, body, store, Vec::new())
}

fn mount_with_materials(
    registry: &'static str,
    theme: &str,
    declarations: &str,
    body: &str,
    store: DataStore,
    materials: Vec<fret_data::runtime::BundleMaterialBinding>,
) -> FretTester {
    let [width, height] = SIZE;
    let theme = theme.replace('-', "_");
    let (theme_name, tokens) = match registry {
        "studio" => (
            match theme.as_str() {
                "light" => "studio_light",
                "dark" => "studio_dark",
                "high_contrast" => "studio_high_contrast",
                _ => &theme,
            },
            "StudioTokens",
        ),
        _ => (theme.as_str(), "AppTokens"),
    };
    let source = format!(
        r#"
        @fret(1)

        import "@fret_ui/{registry}"
        import {{ {theme_name} }} from "@fret_ui/{registry}/themes/{theme}.fret"
        import {{ {tokens} }} from "@fret_ui/{registry}/themes/{base_theme}.fret"
        {declarations}
        export component Fixture() {{
            col &canvas(key: "canvas", w: {width}px, h: {height}px, pad: 20px, gap: 12px, align_x: .start,
                bg: ${tokens}.surface.base) @theme(apply: {theme_name}) {{
                {body}
            }}
        }}
        "#,
        base_theme = if registry == "studio" {
            "dark"
        } else {
            "light"
        },
    );
    if materials.is_empty() {
        mount_fixture(registry, source, store)
    } else {
        let mut pack = RegistryFixture::read(registry);
        pack.replace("fixture.fret", source);
        let module = pack.load("fixture.fret").compile(&tags()).unwrap();
        let mut admission = fret_data::patch::MountAdmissionOptions::default();
        admission.mount.track_changes = true;
        admission.materials = materials;
        let ui = FretTester::mount_compiled_with_admission(
            module,
            "Fixture",
            logical_size(),
            store,
            admission,
        )
        .unwrap();
        configure(ui)
    }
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

#[track_caller]
fn only(ui: &FretTester, finder: Finder<'_>) -> NodeId {
    let found = finder.find(&ui.snapshot());
    assert_eq!(found.len(), 1, "{finder:?} matched {found:?}");
    found[0]
}

#[track_caller]
fn part_in(ui: &FretTester, root: NodeId, name: &str) -> NodeId {
    let mount = ui.mounted().unwrap();
    let mut pending = vec![root];
    let mut found = Vec::new();
    while let Some(node) = pending.pop() {
        if mount.part(node) == Some(name) {
            found.push(node);
        }
        pending.extend(ui.tree.children(node));
    }
    let [part] = found.as_slice() else {
        panic!("expected one {name} part under {root:?}, found {found:?}");
    };
    *part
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

pub(super) fn text_glyphs(ui: &FretTester) -> impl Iterator<Item = (Color, PositionedGlyph)> {
    text_glyphs_with_clip(ui).map(|(color, glyph, _)| (color, glyph))
}

fn text_glyphs_with_clip(
    ui: &FretTester,
) -> impl Iterator<Item = (Color, PositionedGlyph, Option<Rect>)> {
    let list = ui.draw_list();
    let mut clips = Vec::<Rect>::new();
    paint_commands(ui)
        .filter_map(move |(cmd, world)| {
            let (start, count, color) = match cmd {
                DrawCmd::PushClip(shape) => {
                    let bounds = list
                        .resolve_clip(*shape, PixelSnap::new(SCALE, world))
                        .unwrap()
                        .coarse_bounds(world);
                    clips.push(clips.last().map_or(bounds, |parent| {
                        parent.intersection(bounds).unwrap_or_default()
                    }));
                    return None;
                }
                DrawCmd::PopClip => {
                    clips.pop().unwrap();
                    return None;
                }
                DrawCmd::GlyphRun {
                    source:
                        GlyphRunSource::Text { start, count }
                        | GlyphRunSource::PrivateText { start, count },
                    color,
                    ..
                } => (*start as usize, *count as usize, *color),
                _ => return None,
            };
            let clip = clips.last().copied();
            Some(
                list.glyphs()[start..start + count]
                    .iter()
                    .copied()
                    .map(move |mut glyph| {
                        [glyph.x, glyph.y] = world.point([glyph.x, glyph.y]);
                        (color, glyph, clip)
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
        let face = FontRef::from_index(font.face.data.as_ref(), font.face.index).unwrap();
        let expected = face
            .charmap()
            .map(ch)
            .unwrap_or_else(|| panic!("missing fixture glyph for {ch:?}"));
        assert_eq!(
            u32::from(glyph.key.glyph_id),
            expected.to_u32(),
            "{ch:?} in {text:?}"
        );
    }
}

fn set_text_ink(ui: &mut FretTester, node: NodeId, color: Color) {
    ui.tree
        .node_mut(node)
        .unwrap()
        .set_text_color(color)
        .unwrap();
}

#[track_caller]
pub(super) fn quad(ui: &FretTester, rect: Rect) -> (Color, BorderWidths, Option<&QuadPaint>) {
    let list = ui.draw_list();
    let quad = paint_commands(ui).find_map(|(cmd, world)| match cmd {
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
    });
    let Some(quad) = quad else {
        panic!("missing DrawList quad at {rect:?}");
    };
    quad
}

fn glyph_outline(ui: &FretTester, context: &mut ScaleContext, glyph: PositionedGlyph) -> Rect {
    let font = ui.glyph_font(glyph.key.font_id).unwrap();
    let face = FontRef::from_index(font.face.data.as_ref(), font.face.index).unwrap();
    let size = f32::from(glyph.key.size_px_q4) / 16.0;
    let coords: Vec<_> = font
        .normalized_coords
        .iter()
        .copied()
        .map(NormalizedCoord::from_bits)
        .collect();
    context.points.clear();
    context.verbs.clear();
    face.outline_glyphs()
        .get(GlyphId::from(glyph.key.glyph_id))
        .expect("outline for fixture text")
        .draw(
            DrawSettings::unhinted(Size::new(size), LocationRef::new(&coords)),
            context,
        )
        .expect("draw outline for fixture text");
    let transform = font
        .synthesis
        .skew()
        .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO));
    let mut bounds = path_bounds(
        (context.points.as_slice(), context.verbs.as_slice()),
        Fill::NonZero,
        transform,
    );
    if font.synthesis.embolden() {
        let pad = size / 32.0;
        bounds.min.x -= pad;
        bounds.min.y -= pad;
        bounds.max.x += pad;
        bounds.max.y += pad;
    }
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

fn contains_ink(cell: Rect, ink: Rect) -> bool {
    cell.contains(ink.x, ink.y) && cell.contains(ink.x + ink.width, ink.y + ink.height)
}

#[test]
fn visual_qa_rounded_corner_clearance_data_table_and_grid() {
    const BODY: &str = r#"
DataTable(
    viewport_height: 30,
    columns: [{ id: 1u64, label: "File" }],
    rows: [{ id: 1u64, cells: [{ id: 1u64, label: "AtlasPreview" }] }],
    w: 264px,
) {
    fill header {
        text &table_title("Exports", key: "table_title", color: $AppTokens.text.primary, font_size: $AppTokens.font.size_md)
    }
}
DataGrid(key: "data_grid", viewport_height: 56, tile_width: 106, w: 264px) {
    fill tile {
        row(gap: $AppTokens.space.xs) {
            col &tile_a(key: "tile_a", skin: GridTileSkin, w: 106px, h: 54px, align_y: .center) {
                text &atlas("Atlas", key: "atlas", color: $AppTokens.text.primary, font_size: $AppTokens.font.size_md)
            }
            col &tile_b(key: "tile_b", skin: GridTileSkin, w: 106px, h: 54px, align_y: .center) {
                text &meshes("Meshes", key: "meshes", color: $AppTokens.text.primary, font_size: $AppTokens.font.size_md)
            }
        }
    }
}
"#;
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for theme in ["light", "dark"] {
        let mut ui = mount("app", theme, BODY, DataStore::new());
        settle(&mut ui);
        let table = bounds(&ui, "data_table");
        let grid = bounds(&ui, "data_grid");
        let panels = [table, grid].map(|panel| {
            let radius = quad(&ui, panel).2.unwrap().corners.top_left;
            assert_eq!(radius, 10.0, "{theme}");
            (panel, corners(panel, radius))
        });
        let labels = [
            (keyed(&ui, "table_title"), "Exports"),
            (
                only(
                    &ui,
                    Finder::Role(SemanticsRole::ColumnHeader).within(Finder::Key("data_table")),
                ),
                "File",
            ),
            (
                only(
                    &ui,
                    Finder::Role(SemanticsRole::Cell).within(Finder::Key("data_table")),
                ),
                "AtlasPreview",
            ),
            (keyed(&ui, "atlas"), "Atlas"),
            (keyed(&ui, "meshes"), "Meshes"),
        ];
        let mut outlines = ScaleContext::new();
        let glyph_ink = labels.map(|(node, expected)| {
            let glyphs = glyphs_in(&ui, visual(&ui, node)).collect::<Vec<_>>();
            assert_glyph_text(&ui, &glyphs, expected);
            (
                expected,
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
        for tile in ["tile_a", "tile_b"] {
            let tile = bounds(&ui, tile);
            assert!(tile.x >= grid.x + 9.0 && tile.y >= grid.y + 9.0);
            assert_eq!(grid.intersection(tile), Some(tile));
        }
        assert_eq!(
            ui.tree
                .semantic_node(keyed(&ui, "data_table"))
                .unwrap()
                .role,
            SemanticsRole::Table
        );
        check_a11y_invariants(&ui.snapshot()).unwrap();

        #[cfg(feature = "registry-goldens")]
        {
            let drawn = pixels::capture(&mut gpu, &ui);
            let set_labels_opacity = |ui: &mut FretTester, opacity| {
                for (node, _) in labels {
                    ui.tree
                        .node_mut(node)
                        .unwrap()
                        .set_opacity(opacity)
                        .unwrap();
                }
                settle(ui);
            };
            set_labels_opacity(&mut ui, 0.0);
            let clipped_blank = pixels::capture(&mut gpu, &ui);
            for key in [
                "data_table",
                "data_table_viewport",
                "data_grid",
                "data_grid_viewport",
                "tile_a",
                "tile_b",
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
            set_labels_opacity(&mut ui, 1.0);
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
fn visual_qa_straight_edge_border_contrast_across_themes() {
    const SURFACES: [&str; 3] = ["base", "raised", "elevated"];
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for (registry, theme) in [
        ("app", "light"),
        ("app", "dark"),
        ("app", "high-contrast"),
        ("studio", "light"),
        ("studio", "dark"),
        ("studio", "high-contrast"),
    ] {
        let (declarations, control) = if registry == "app" {
            ("", r#"Button(label: "Apply", variant: .Outline, w: 136px)"#)
        } else {
            (
                "state number: Number? = 12.0",
                r#"ScrubNumber(value <=> number, w: 136px)"#,
            )
        };
        let tokens = if registry == "app" {
            "AppTokens"
        } else {
            "StudioTokens"
        };
        let body = SURFACES
            .map(|surface| {
                format!(
                    "frame &{surface}(key: \"{surface}\", bg: ${tokens}.surface.{surface}, pad: 10px, w: 220px) {{ {control} }}"
                )
            })
            .join("\n");
        let mut ui =
            mount_with_declarations(registry, theme, declarations, &body, DataStore::new());
        settle(&mut ui);
        let palette = registry_palette(registry, theme);
        let border = palette(if registry == "studio" {
            "$border.control"
        } else {
            "$border.default"
        });
        let strong = palette("$border.strong");
        let focus = palette("$border.focus");
        let input = palette("$surface.input");
        let raised = palette("$surface.raised");
        let base = palette("$surface.base");
        let high_contrast = theme == "high-contrast";
        let app = registry == "app";
        let check_surrounding_contrast = registry == "studio" || high_contrast;
        let resting_minimum = if check_surrounding_contrast {
            3.0
        } else {
            1.15
        };
        assert!(
            linear_contrast(composite_over(border, input), input) >= resting_minimum,
            "{registry}/{theme}: resting border over input"
        );
        for (name, ground) in [("input", input), ("raised", raised)] {
            for (state, ink) in [("strong", strong), ("focus", focus)] {
                assert!(
                    linear_contrast(composite_over(ink, ground), ground) >= 3.0,
                    "{registry}/{theme}: {state} border over {name}"
                );
            }
        }
        if theme == "light" {
            assert_ne!(base, raised, "{registry}: canvas and raised surface");
        } else if theme == "dark" {
            assert!(
                linear_luminance(input) < linear_luminance(raised),
                "{registry}: dark inputs must be recessed"
            );
        }
        let control = |ui: &FretTester, surface| {
            let root = keyed(ui, surface);
            if app {
                only(
                    ui,
                    Finder::Role(SemanticsRole::Button).within(Finder::Id(root)),
                )
            } else {
                part_in(ui, root, "input")
            }
        };
        #[cfg(feature = "registry-goldens")]
        let image = pixels::capture(&mut gpu, &ui);
        for (surface, app_light_ground) in SURFACES.into_iter().zip([
            Color::from_srgb8(250, 250, 250, 255),
            Color::WHITE,
            Color::from_srgb8(245, 245, 245, 255),
        ]) {
            let ground = palette(&format!("$surface.{surface}"));
            let surrounding_minimum = match (registry, theme, surface) {
                ("studio", "light", "base") | ("studio", "dark", "elevated") => 2.7,
                _ => resting_minimum,
            };
            if (registry, theme) == ("app", "light") {
                assert_eq!(ground, app_light_ground, "{surface}");
            }
            let rect = visual(&ui, control(&ui, surface));
            let (fill, widths, paint) = quad(&ui, rect);
            assert_eq!(fill, input, "{registry}/{theme}/{surface} control fill");
            assert_eq!(widths, BorderWidths::all(1.0));
            let paint = paint.unwrap();
            assert_eq!(
                paint.border_color, border,
                "{registry}/{theme}/{surface} resting border"
            );
            let decoration = paint
                .decoration
                .and_then(|id| ui.draw_list().decoration(id));
            let background_clip =
                decoration.map_or(BackgroundClip::BorderBox, |paint| paint.background_clip);
            if app {
                assert_eq!(
                    background_clip,
                    if theme == "light" {
                        BackgroundClip::PaddingBox
                    } else {
                        BackgroundClip::BorderBox
                    }
                );
                if !high_contrast {
                    let ground = if theme == "light" { ground } else { input };
                    let edge = composite_over(border, ground);
                    assert!(
                        (1.15..=1.75).contains(&linear_contrast(edge, ground)),
                        "{theme}/{surface}"
                    );
                    if theme == "dark" {
                        assert!(edge.r <= Color::from_srgb8(56, 56, 56, 255).r);
                    }
                }
            }
            if check_surrounding_contrast {
                assert!(
                    linear_contrast(composite_over(border, ground), ground) >= surrounding_minimum,
                    "{registry}/{theme}/{surface}"
                );
            }

            #[cfg(feature = "registry-goldens")]
            {
                let has_outer_shadow = decoration.is_some_and(|data| {
                    data.shadows
                        .iter()
                        .any(|shadow| !shadow.inset && shadow.color.a > 0.0)
                });
                let [x, y] = center(rect);
                let right = rect.x + rect.width;
                let bottom = rect.y + rect.height;
                for (edge_name, on_edge, off_edge) in [
                    ("top", [x, rect.y + 0.5], [x, rect.y - 8.0]),
                    ("bottom", [x, bottom - 0.5], [x, bottom + 8.0]),
                    ("left", [rect.x + 0.5, y], [rect.x - 8.0, y]),
                    ("right", [right - 0.5, y], [right + 8.0, y]),
                ] {
                    if app && matches!(edge_name, "top" | "bottom") && !high_contrast {
                        continue;
                    }
                    let outside = pixels::at(&image, off_edge);
                    pixels::assert_color(outside, pixels::srgb(ground));
                    let edge = pixels::at(&image, on_edge);
                    let under = if background_clip == BackgroundClip::PaddingBox {
                        pixels::linear(outside)
                    } else {
                        composite_over(fill, pixels::linear(outside))
                    };
                    let expected_edge = pixels::srgb(composite_over(border, under));
                    if has_outer_shadow && background_clip == BackgroundClip::PaddingBox {
                        assert_eq!(edge[3], expected_edge[3]);
                        assert!(
                            edge[..3]
                                .iter()
                                .zip(expected_edge)
                                .all(|(&a, b)| a <= b && b - a <= 6),
                            "{registry}/{theme}/{surface}/{edge_name}: {edge:?} vs {expected_edge:?}"
                        );
                    } else {
                        pixels::assert_color(edge, expected_edge);
                    }
                    let reference = if check_surrounding_contrast {
                        outside
                    } else {
                        pixels::srgb(input)
                    };
                    let ratio = pixels::contrast_ratio(edge, reference);
                    assert!(
                        ratio >= surrounding_minimum,
                        "{registry}/{theme}/{surface}/{edge_name}: {ratio:.2}:1"
                    );
                    if app && !high_contrast {
                        assert!(
                            ratio <= 1.75,
                            "{registry}/{theme}/{surface}/{edge_name}: decorative border glare {ratio:.2}:1"
                        );
                    }
                }
            }
        }
        let hover = control(&ui, "raised");
        let rect = visual(&ui, hover);
        let _ = ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, center(rect)));
        settle(&mut ui);
        #[cfg_attr(not(feature = "registry-goldens"), allow(unused_variables))]
        let (hover_fill, widths, paint) = quad(&ui, rect);
        assert_eq!(widths, BorderWidths::all(1.0));
        let paint = paint.unwrap();
        assert_eq!(paint.border_color, strong, "{registry}/{theme} hover");
        #[cfg(feature = "registry-goldens")]
        {
            let hovered = pixels::capture(&mut gpu, &ui);
            let y = center(rect)[1];
            let edge = pixels::at(&hovered, [rect.x + 0.5, y]);
            let outside = pixels::at(&hovered, [rect.x - 8.0, y]);
            pixels::assert_color(outside, pixels::srgb(raised));
            let background_clip = paint
                .decoration
                .and_then(|id| ui.draw_list().decoration(id))
                .map_or(BackgroundClip::BorderBox, |paint| paint.background_clip);
            let under = if background_clip == BackgroundClip::PaddingBox {
                pixels::linear(outside)
            } else {
                composite_over(hover_fill, pixels::linear(outside))
            };
            pixels::assert_color(edge, pixels::srgb(composite_over(strong, under)));
            let ratio = pixels::contrast_ratio(edge, outside);
            assert!(ratio >= 3.0, "{registry}/{theme} hover: {ratio:.2}:1");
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

fn linear_luminance(color: Color) -> f32 {
    0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
}

fn linear_contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (linear_luminance(a), linear_luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn visual_qa_disabled_button_contrast() {
    const VARIANTS: [&str; 5] = ["Solid", "Secondary", "Outline", "Ghost", "Destructive"];
    let body = VARIANTS
        .map(|variant| {
            format!(
                r#"Button(label: "MMMM {variant}", variant: .{variant}, disabled: true, w: 172px)"#,
            )
        })
        .join("\n");
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for theme in ["light", "dark", "high-contrast"] {
        let mut ui = mount("app", theme, &body, DataStore::new());
        settle(&mut ui);
        assert!(
            !ui.draw_list()
                .commands()
                .iter()
                .any(|command| matches!(command, DrawCmd::PushLayer { .. }))
        );
        let surface = registry_palette("app", theme)("$surface.base");
        #[cfg(feature = "registry-goldens")]
        let image = pixels::capture(&mut gpu, &ui);
        let mut outlines = ScaleContext::new();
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
            let style = ui.tree.style(button).unwrap();
            let fill = composite_over(style.background, surface);
            let caption = part_in(&ui, button, "caption");
            let caption_bounds = visual(&ui, caption);
            let ink = ui.tree.style(caption).unwrap().text_color;
            if variant == "Ghost" {
                assert_eq!(style.background.a, 0.0);
                assert_eq!(style.border_color.a, 0.0);
            } else {
                assert_eq!(style.background.a, 1.0);
            }
            assert!(
                text_glyphs(&ui).any(|(color, glyph)| {
                    color == ink
                        && rect.contains(glyph.x, glyph.y)
                        && caption_bounds
                            .intersection(glyph_outline(&ui, &mut outlines, glyph))
                            .is_some()
                }),
                "{theme}/{variant} disabled caption: {:?}, expected {ink:?}",
                ui.tree.style(caption).unwrap().text_color
            );
            let minimum = if theme == "high-contrast" { 7.0 } else { 3.0 };
            assert!(
                linear_contrast(ink, fill) >= minimum,
                "{theme}/{variant} ink {ink:?}, fill {fill:?}, ratio {:.2}",
                linear_contrast(ink, fill)
            );

            #[cfg(feature = "registry-goldens")]
            {
                let background = pixels::at(&image, [rect.x + 5.0, center(rect)[1]]);
                pixels::assert_color(background, pixels::srgb(fill));
                let ink = pixels::ink(&image, rect, background).expect("visible disabled caption");
                let ratio = pixels::region(&image, ink)
                    .map(|pixel| pixels::contrast_ratio(pixel, background))
                    .fold(0.0, f32::max);
                assert!(
                    ratio >= minimum,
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
row(gap: 24px) {
    Button(label: "First", variant: .Outline)
    Button(label: "Second", variant: .Outline)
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
    let focus_color = registry_palette("app", "high-contrast")("$border.focus");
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
    let mut ui = mount_with_declarations(
        "app",
        "dark",
        r#"
extern overlay_open: Bool = "open"
extern checked: Bool
"#,
        r#"
Switch(checked <=> checked)
Dialog(open <=> overlay_open, title: "Build settings")
text_input &edited(key: "edited", value: "A", w: 150px, h: 32px, color: $AppTokens.text.primary, bg: $AppTokens.surface.raised)
text_input &sibling(
    key: "sibling",
    value: "Neighbor",
    w: 150px,
    h: 32px,
    color: $AppTokens.text.primary,
    bg: $AppTokens.surface.raised,
)
"#,
        store,
    );
    settle(&mut ui);
    let panel = ui.tree.find_by_key(ui.root(), "dialog_panel").unwrap();
    let thumb = |ui: &FretTester| visual(ui, super::package_fixtures::part(ui, "thumb"));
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
        let track = visual(&ui, super::package_fixtures::part(&ui, "track"));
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
    assert!(store.set(chosen, 1u64.into()));
    let mut app = mount_with_declarations(
        "app",
        "light",
        "extern checked: Bool\nextern chosen: RowKey?",
        r#"
Switch(checked <=> checked, w: 148px)
frame(w: 220px) {
    Select(options: [{ id: 1u64, label: "Mesh" }], value <=> chosen)
}
"#,
        store,
    );
    app.tree
        .set_root_language(Direction::Rtl, Some("ar".into()));
    settle(&mut app);
    let switch = keyed(&app, "switch");
    let track = visual(&app, part_in(&app, switch, "track"));
    let thumb = visual(&app, part_in(&app, switch, "thumb"));
    assert!(thumb.x > track.x && thumb.x + thumb.width < center(track)[0] + 1.0);
    assert_eq!(track.intersection(thumb), Some(thumb));
    assert_eq!(center(thumb)[1], center(track)[1]);
    let trigger = keyed(&app, "select_trigger");
    let icon = app
        .tree
        .children(trigger)
        .iter()
        .copied()
        .find(|&node| matches!(app.tree.kind(node), Some(NodeKind::Icon(_))))
        .unwrap();
    let arrow = visual(&app, icon);
    let label = bounds(&app, "select_value");
    let trigger_bounds = visual(&app, trigger);
    assert!(arrow.x + arrow.width <= label.x);
    let arrow_center = center(arrow)[1];
    let trigger_center = center(trigger_bounds)[1];
    assert!(
        (arrow_center - trigger_center).abs() <= f32::EPSILON * trigger_center.abs(),
        "arrow center {arrow_center} does not align with trigger center {trigger_center}"
    );
    assert!(glyphs_in(&app, label).count() > 0);

    let mut studio = mount_with_declarations(
        "studio",
        "light",
        r#"extern outliner_selection: List<RowKey> = "gallery.outliner_selection""#,
        r#"
TreeOutliner(selection <=> outliner_selection, w: 240px)
Breadcrumb(key: "breadcrumb", items: [{ id: 1u64, label: "Assets" }, { id: 2u64, label: "Meshes" }])
"#,
        super::gallery_data(),
    );
    studio
        .tree
        .set_root_language(Direction::Rtl, Some("ar".into()));
    super::attach_outliner(&mut studio);
    settle(&mut studio);
    let row = super::outliner(&studio)
        .row_node_by_key(&super::CAMERA_KEY.into())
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
    let palette = registry_palette("studio", "light");
    assert_eq!(paint.unwrap().border_color, palette("$override.bar"));
    assert!(studio.tree.set_accessibility_focus(studio.root(), row));
    settle(&mut studio);
    let (_, border, paint) = quad(&studio, row_bounds);
    assert_eq!(border, BorderWidths([0.0, 2.0, 0.0, 0.0]));
    let accent = palette("$accent.text");
    assert_eq!(paint.unwrap().border_color, accent);
    let breadcrumb_root = keyed(&studio, "breadcrumb");
    let separator = part_in(&studio, breadcrumb_root, "separator");
    assert!(studio.tree.world_affine(separator).unwrap().to_cols_array()[0] < -0.99);
    let breadcrumb = visual(&studio, separator);
    let first = part_in(&studio, breadcrumb_root, "segment");
    let last = part_in(&studio, breadcrumb_root, "current");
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
            pixels::srgb(registry_palette("app", "light")("$text.on_selection")),
        );
        let ground = pixels::at(&image, [trigger_bounds.x + 4.0, center(trigger_bounds)[1]]);
        let arrow_ink = pixels::ink(&image, arrow, ground).expect("Select chevron ink");
        let label_ink = pixels::ink(&image, label, ground).expect("Select label ink");
        assert!(arrow_ink.x + arrow_ink.width < label_ink.x);
        assert!((center(arrow_ink)[1] - center(label_ink)[1]).abs() < 3.0);

        let image = pixels::capture(&mut gpu, &studio);
        let y = center(row_bounds)[1];
        let right = pixels::at(&image, [row_bounds.x + row_bounds.width - 1.5, y]);
        pixels::assert_color(right, pixels::srgb(accent));
        assert_ne!(pixels::at(&image, [row_bounds.x + 1.5, y]), right);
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
fn breadcrumb_chevron_ink_points_toward_the_next_segment() {
    for (registry, role) in [
        ("app", SemanticsRole::Navigation),
        ("studio", SemanticsRole::Group),
    ] {
        let mut ui = mount(
            registry,
            "light",
            r#"Breadcrumb(items: [{ id: 1u64, label: "Assets" }, { id: 2u64, label: "Meshes" }])"#,
            DataStore::new(),
        );
        let mut cpu = CpuGoldenRenderer::default();
        for (direction, suffix, rtl) in [
            (Direction::Ltr, "ltr", false),
            (Direction::Rtl, "rtl", true),
        ] {
            ui.tree
                .set_root_language(direction, Some(if rtl { "ar" } else { "en" }.into()));
            settle(&mut ui);
            let nav = only(&ui, Finder::Role(role));
            let icon = ui
                .tree
                .children(nav)
                .iter()
                .copied()
                .find(|&node| matches!(ui.tree.kind(node), Some(NodeKind::Icon(_))))
                .unwrap();
            let bounds = visual(&ui, icon);
            let clip = Rect::new(
                bounds.x * SCALE,
                bounds.y * SCALE,
                bounds.width * SCALE,
                bounds.height * SCALE,
            );
            let image = cpu.capture(&ui).unwrap().image;
            let ground = image.pixel(2, 2).unwrap();
            let ink = image
                .ink_bounds(clip, ground, 2)
                .expect("visible breadcrumb chevron");
            let middle = Rect::new(ink.x, center(ink)[1] - 1.0, ink.width, 2.0);
            let tip = image.ink_bounds(middle, ground, 2).expect("chevron tip");
            let dx = center(tip)[0] - center(ink)[0];
            assert!(
                if rtl { dx < -1.0 } else { dx > 1.0 },
                "{registry} {suffix}: {ink:?}, {tip:?}"
            );
            cpu_preview::write(&ui, &format!("{registry}-breadcrumb-{suffix}"));
        }
    }
}

#[test]
fn app_static_tab_panel_has_a_visible_keyboard_focus_stroke() {
    for theme in ["light", "dark", "high-contrast"] {
        let mut ui = mount(
            "app",
            theme,
            r#"
Tabs(
    items: [{ id: 1u64, label: "Summary", content: "Static tab content" }],
    selected: 1u64,
    w: 280px,
)
"#,
            DataStore::new(),
        );
        settle(&mut ui);
        let panel = only(&ui, Finder::Role(SemanticsRole::TabPanel));
        let tab = only(&ui, Finder::Role(SemanticsRole::Tab));
        let rect = visual(&ui, panel);
        let sample = [
            (SCALE * (rect.x + 1.0)) as u32,
            (SCALE * center(rect)[1]) as u32,
        ];
        let mut cpu = CpuGoldenRenderer::default();
        let rest = cpu.capture(&ui).unwrap().image;
        super::key(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(tab), "{theme}");
        super::key(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(panel), "{theme}");
        settle(&mut ui);
        let focused = cpu.capture(&ui).unwrap().image;
        assert_ne!(
            rest.pixel(sample[0], sample[1]),
            focused.pixel(sample[0], sample[1]),
            "{theme}"
        );
        cpu_preview::write(&ui, &format!("app-tabs-focus-{theme}"));
    }
}

#[test]
fn app_input_group_grows_to_fit_text_affixes_at_double_text_scale() {
    let mut ui = mount(
        "app",
        "light",
        r#"
InputGroup(prefix_text: "Ågj", suffix_text: "Hg", w: 340px) {
    text_input &editor(key: "editor", value: "Name", w: 1fr, self_align_y: .stretch)
}
"#,
        DataStore::new(),
    );
    settle(&mut ui);
    let group = keyed(&ui, "input_group");
    let original_height = visual(&ui, group).height;
    let mut viewport =
        fret_core::layout::ViewportMetrics::new(SIZE.map(|dimension| dimension as f32));
    viewport.root_font_size *= 2.0;
    ui.set_viewport(viewport);
    settle(&mut ui);
    let frame = visual(&ui, group);
    assert!(
        frame.height > original_height,
        "{frame:?} vs {original_height}"
    );
    let editor = visual(&ui, keyed(&ui, "editor"));
    assert_eq!(editor.height, content(&ui, group).height);
    let affix_color = registry_palette("app", "light")("$text.secondary");
    let glyphs: Vec<_> = text_glyphs_with_clip(&ui)
        .filter(|(color, _, _)| *color == affix_color)
        .collect();
    assert_glyph_text(
        &ui,
        &glyphs
            .iter()
            .map(|(_, glyph, _)| *glyph)
            .collect::<Vec<_>>(),
        "ÅgjHg",
    );
    let mut outlines = ScaleContext::new();
    for (_, glyph, clip) in glyphs {
        let ink = glyph_outline(&ui, &mut outlines, glyph);
        let clip = clip.expect("affix lies inside the input frame clip");
        assert!(contains_ink(clip, ink), "ink {ink:?}, clip {clip:?}");
    }
    cpu_preview::write(&ui, "app-input-group-text-scale-2");
}

#[test]
fn avatar_scrub_handle_and_log_detail_scale_without_clipping_at_double_text_scale() {
    // 1. @fret_ui/app Avatar scales with root rem so two-letter initials do not truncate at 2x text scale.
    let mut app_ui = mount(
        "app",
        "dark",
        r#"Avatar(label: "Ada Lovelace", initials: "AL")"#,
        DataStore::new(),
    );
    settle(&mut app_ui);
    let avatar = only(
        &app_ui,
        Finder::Label("Ada Lovelace").and(Finder::Role(SemanticsRole::Image)),
    );
    assert_eq!(visual(&app_ui, avatar).width, 32.0);
    assert_eq!(visual(&app_ui, avatar).height, 32.0);

    let mut viewport =
        fret_core::layout::ViewportMetrics::new(SIZE.map(|dimension| dimension as f32));
    viewport.root_font_size *= 2.0;
    app_ui.set_viewport(viewport);
    settle(&mut app_ui);

    let scaled_avatar = visual(&app_ui, avatar);
    assert_eq!(scaled_avatar.width, 64.0);
    assert_eq!(scaled_avatar.height, 64.0);
    let avatar_glyphs: Vec<_> = text_glyphs_with_clip(&app_ui).collect();
    assert_glyph_text(
        &app_ui,
        &avatar_glyphs
            .iter()
            .map(|(_, glyph, _)| *glyph)
            .collect::<Vec<_>>(),
        "AL",
    );
    let mut outlines = ScaleContext::new();
    for (_, glyph, clip) in avatar_glyphs {
        let ink = glyph_outline(&app_ui, &mut outlines, glyph);
        let clip = clip.expect("avatar initials sit inside clipped avatar");
        assert!(contains_ink(clip, ink), "ink {ink:?}, clip {clip:?}");
    }

    // 2. @fret_ui/studio ScrubNumber handle and LogRow detail line-height scale proportionally at 2x text scale.
    let mut store = DataStore::new();
    let exposure = store.path("exposure");
    assert!(store.set(exposure, 0.8_f64.into()));
    let mut studio_ui = mount_fixture(
        "studio",
        format!(
            r#"@fret(1)

import {{ LogRow, ScrubNumber, StudioTokens }} from "@fret_ui/studio/index.fret"

extern exposure: Number?

export component Fixture() {{
    col &canvas(
        key: "canvas",
        w: {}px,
        h: {}px,
        pad: 20px,
        gap: 12px,
        align_x: .start,
        bg: $StudioTokens.surface.base,
    ) {{
        ScrubNumber(value <=> exposure, label: "EV", accessible_name: "Exposure", w: 220px)
        LogRow(entry: {{
            id: 1u64,
            time: "09:41:02",
            level: .Info,
            message: "Scene loaded",
            detail: "First line\nSecond line",
        }}, w: 420px)
    }}
}}
"#,
            SIZE[0], SIZE[1]
        ),
        store,
    );
    settle(&mut studio_ui);
    let handle = part_in(&studio_ui, studio_ui.root(), "handle");
    let detail = part_in(&studio_ui, studio_ui.root(), "detail");
    let handle_1x = visual(&studio_ui, handle);
    let detail_1x = visual(&studio_ui, detail);
    assert_eq!(handle_1x.width, 24.0);
    assert_eq!(detail_1x.height, 32.0);

    studio_ui.set_viewport(viewport);
    settle(&mut studio_ui);
    let handle_2x = visual(&studio_ui, handle);
    let detail_2x = visual(&studio_ui, detail);
    assert!(
        handle_2x.width >= 48.0,
        "scrub handle should scale with rem at 2x text scale: {handle_2x:?}"
    );
    assert!(
        detail_2x.height >= 63.0,
        "two-line detail line-height should scale from 32px to ~64px at 2x text scale: {detail_2x:?}"
    );
    let ev_glyphs: Vec<_> = text_glyphs_with_clip(&studio_ui)
        .filter(|(_, glyph, _)| {
            glyph.x >= handle_2x.x
                && glyph.x <= handle_2x.x + handle_2x.width
                && glyph.y >= handle_2x.y
                && glyph.y <= handle_2x.y + handle_2x.height
        })
        .collect();
    assert_glyph_text(
        &studio_ui,
        &ev_glyphs
            .iter()
            .map(|(_, glyph, _)| *glyph)
            .collect::<Vec<_>>(),
        "EV",
    );
    for (_, glyph, _) in ev_glyphs {
        let ink = glyph_outline(&studio_ui, &mut outlines, glyph);
        assert!(
            contains_ink(handle_2x, ink),
            "EV glyph ink {ink:?} must fit inside scrub handle {handle_2x:?}"
        );
    }
}

#[test]
fn registered_disabled_commands_keep_disabled_ink_and_cursor_while_hovered() {
    for (registry, body) in [
        ("app", "CommandPalette(open <=> overlay_open)"),
        (
            "studio",
            r#"CommandPalette(open <=> overlay_open, query: "")"#,
        ),
    ] {
        let mut store = DataStore::new();
        let open = store.path("open");
        assert!(store.set(open, false.into()));
        let command = store.action_interner_mut().intern("test.unavailable");
        let mut ui = mount_with_declarations(
            registry,
            "light",
            r#"extern overlay_open: Bool = "open""#,
            body,
            store,
        );
        ui.tree.commands_mut().register(
            CommandDescriptor::new(command, "Unavailable command").with_enablement(|_, _, _| false),
        );
        assert!(ui.store.set(open, true.into()));
        settle(&mut ui);
        let finder = Finder::Role(SemanticsRole::Option).and(Finder::Label("Unavailable command"));
        let row = only(&ui, finder);
        let ink = registry_palette(registry, "light")("$text.disabled");
        assert!(
            ui.tree
                .semantic_flags(row)
                .contains(SemanticsFlags::DISABLED)
        );
        assert!(!ui.tree.pseudo_state(row).contains(PseudoState::DISABLED));
        assert_eq!(ui.tree.state_attr(row, "data-disabled"), Some("true"));
        let style = ui.tree.style(row).unwrap();
        assert_eq!(style.text_color, ink);
        assert_eq!(style.background.a, 0.0);
        if registry == "app" {
            let [label, shortcut] = ui.tree.children(row) else {
                panic!("expected a label and shortcut on the App result");
            };
            for child in [*label, *shortcut] {
                assert_eq!(ui.tree.state_attr(child, "data-disabled"), Some("true"));
                assert_eq!(ui.tree.style(child).unwrap().text_color, ink);
            }
        }

        let point = center(visual(&ui, row));
        ui.dispatch(PointerPhase::Move([0.0, 0.0]).at(PointerId::Mouse, point));
        settle(&mut ui);
        assert_eq!(ui.tree.cursor_icon(PointerId::Mouse), CursorIcon::Default);
        assert_eq!(ui.tree.style(row).unwrap().background.a, 0.0);
        ui.dispatch(
            PointerPhase::Down(fret_core::PointerButton::Primary).at(PointerId::Mouse, point),
        );
        settle(&mut ui);
        assert_eq!(ui.tree.style(row).unwrap().background.a, 0.0);
        ui.dispatch(
            PointerPhase::Up(fret_core::PointerButton::Primary).at(PointerId::Mouse, point),
        );
        assert!(ui.take_output().actions.is_empty());
    }
}

#[test]
fn visual_qa_open_overlays_visible_above_backdrop() {
    let cases = [
        (
            "app",
            "dialog_panel",
            "dialog_title",
            LayerKind::Modal,
            r#"Dialog(open <=> overlay_open, title: "Export settings", show_cancel: true, request_open: true) {
    on open => emit open_overlay()
}"#,
        ),
        (
            "app",
            "menu_panel",
            "menu_option_label",
            LayerKind::Menu,
            r#"Menu(items: [{ id: 1u64, label: "Rename scene" }])"#,
        ),
        (
            "app",
            "select_options",
            "select_option_label",
            LayerKind::Popover,
            r#"
frame(w: 220px) {
    Select(label: "Profiles", options: options, value <=> chosen, max_popup_height: 112)
}
"#,
        ),
        (
            "studio",
            "context_panel",
            "label",
            LayerKind::Menu,
            r#"
ContextMenu(open: overlay_open, items: [{ id: 1u64, label: "Rename scene" }]) {
    on open => emit open_overlay()
    fill target {
        button &context_source(key: "context_source", a11y_label: "Scene", w: 80px, h: 28px)
    }
}
"#,
        ),
        (
            "app",
            "",
            "",
            LayerKind::Tooltip,
            r#"Tooltip(message: "Export this scene")"#,
        ),
        (
            "studio",
            "color-picker-panel",
            "hex_label",
            LayerKind::Popover,
            r#"ColorPickerPopover(open: overlay_open, hex <=> hex, request_open: true) {
    on open => emit open_overlay()
    fill plane {
        frame(w: 1fr, h: 1fr, hit: .none, a11y: .decorative)
            @material("@fret_ui/studio/color-picker-sv", params: { float_0: 0.0, float_4: 0.0 }) {}
    }
    fill hue_track {
        frame(key: "color_picker_hue_material", w: 1fr, h: 1fr, hit: .none)
            @material("@fret_ui/studio/color-picker-sv", params: { float_0: 2.0, float_4: 0.0 }) {}
    }
}"#,
        ),
    ];
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    #[cfg(feature = "registry-goldens")]
    let material = gpu
        .register_quad_material(
            "@fret_ui/studio/color-picker-sv",
            include_str!("../../../../crates/fret-host/examples/editor/color_picker.wgsl"),
        )
        .0;
    #[cfg(not(feature = "registry-goldens"))]
    let material = 1;

    for (registry, panel_key, label_key, kind, body) in cases {
        let mut store = DataStore::new();
        let open = store.path("open");
        assert!(store.set(open, false.into()));
        let mut materials = Vec::new();
        let declarations = match panel_key {
            "dialog_panel" | "context_panel" => {
                r#"
action open_overlay() = "open.overlay"
extern overlay_open: Bool = "open"
"#
            }
            "color-picker-panel" => {
                let sv_path = store.path("sv_material");
                let binding = fret_data::runtime::BundleMaterialBinding::new(
                    "@fret_ui/studio/color-picker-sv",
                    sv_path,
                    &[
                        fret_data::schema::UniformDescriptor {
                            name: "float_0".into(),
                            kind: fret_data::schema::UniformType::Float,
                            offset: 0,
                            required: true,
                            semantic: None,
                            default: None,
                        },
                        fret_data::schema::UniformDescriptor {
                            name: "float_4".into(),
                            kind: fret_data::schema::UniformType::Float,
                            offset: 4,
                            required: true,
                            semantic: None,
                            default: None,
                        },
                    ],
                )
                .unwrap();
                let material_id = fret_render::MaterialId(material);
                let generation = store
                    .material_registry_mut()
                    .register(material_id, binding.layout().clone())
                    .unwrap();
                assert!(
                    store
                        .set_registered_material(sv_path, material_id, generation)
                        .unwrap()
                );
                materials.push(binding);
                r#"
action open_overlay() = "open.overlay"
extern overlay_open: Bool = "open"
state hex: String = ""
"#
            }
            "select_options" => {
                let chosen = store.path("chosen");
                assert!(store.set(chosen, 1u64.into()));
                set_list(
                    &mut store,
                    "options",
                    (0u64..16).map(|index| {
                        record([
                            ("id", (index + 1).into()),
                            ("label", text(&format!("Profile {index}"))),
                            ("disabled", false.into()),
                        ])
                    }),
                );
                "extern readonly options: List<ChoiceItem>\nextern chosen: RowKey?"
            }
            _ => "",
        };
        let mut ui = mount_with_materials(registry, "dark", declarations, body, store, materials);
        settle(&mut ui);
        assert_eq!(ui.tree.surface_layers(ui.root()).count(), 0);
        #[cfg(feature = "registry-goldens")]
        let before = pixels::capture(&mut gpu, &ui);
        match panel_key {
            "dialog_panel" => click(&mut ui, "dialog_trigger"),
            "menu_panel" => click(&mut ui, "menu_trigger"),
            "select_options" => click(&mut ui, "select_trigger"),
            "context_panel" => {
                let source = keyed(&ui, "context_source");
                assert!(ui.tree.set_focus_in(ui.root(), source));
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
                ui.hover(&Finder::Key("tooltip_trigger"), true).unwrap();
                ui.pump(Duration::from_millis(200)).unwrap();
                assert_eq!(ui.tree.surface_layers(ui.root()).count(), 0);
                ui.pump(Duration::from_millis(300)).unwrap();
            }
        }
        let context_point = if matches!(
            panel_key,
            "dialog_panel" | "context_panel" | "color-picker-panel"
        ) {
            let output = ui.take_output();
            let [UiAction::Trigger { action, point, .. }] = output.actions.as_slice() else {
                panic!("{panel_key} did not emit its opening intent: {output:?}");
            };
            assert_eq!(
                ui.store.action_interner().resolve(*action),
                Some("open.overlay")
            );
            if panel_key == "context_panel" {
                point.expect("keyboard context menu placement");
            }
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
        if matches!(panel_key, "menu_panel" | "context_panel") {
            assert_eq!(ui.mounted().unwrap().part(layer.root), Some("content"));
        } else if !panel_key.is_empty() {
            assert_eq!(layer.root, keyed(&ui, panel_key));
        }
        let label = match panel_key {
            "menu_panel" | "context_panel" | "color-picker-panel" => {
                let expected = if panel_key == "color-picker-panel" {
                    "Hex"
                } else {
                    "Rename scene"
                };
                let [label] = ui.mounted().unwrap().live_nodes().filter(|&node| {
                    matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(text)) if text == expected)
                }).collect::<Vec<_>>().try_into().unwrap();
                label
            }
            "select_options" => {
                let option = only(
                    &ui,
                    Finder::Label("Profile 0").and(Finder::Role(SemanticsRole::Option)),
                );
                part_in(&ui, option, "option_label")
            }
            "" => layer.root,
            _ => keyed(&ui, label_key),
        };
        let panel = visual(&ui, layer.root);
        let mut label_bounds = content(&ui, label);
        if registry == "studio" {
            // A cap-trimmed line ends at its baseline, which the renderer snaps to a pixel.
            label_bounds.height += 1.0 / SCALE;
        }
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
        let backdrop = command_index(canvas, registry_palette(registry, "dark")("$surface.base"));
        let overlay = command_index(panel, fill);
        assert!(backdrop < overlay);
        match panel_key {
            "dialog_panel" => {
                assert_eq!(
                    layer.placement_target,
                    Some(PlacementTarget::ViewportCenter)
                );
                let [x, y] = center(panel);
                let [cx, cy] = center(canvas);
                assert!((x - cx).abs() <= 0.5 && (y - cy).abs() <= 0.5);
                let scrim = command_index(canvas, layer.scrim_color);
                assert!(backdrop < scrim && scrim < overlay);
                assert_eq!(ui.tree.focused(), Some(keyed(&ui, "dialog_cancel")));
            }
            "select_options" => {
                assert_eq!(panel.width, bounds(&ui, "select_trigger").width);
                let scroll = keyed(&ui, "scroll_area_viewport");
                assert!(ui.tree.scroll_limit(scroll)[1] > 0.0);
            }
            "context_panel" => assert_eq!(
                layer.placement_target,
                context_point.map(PlacementTarget::Point)
            ),
            "color-picker-panel" => {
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
                // The renderer packs the SV payload's first vec4. Hue sets its second lane.
                let sv = bounds(&ui, "color-picker-sv");
                let sv_payload = payload(sv);
                assert_eq!(&sv_payload[0..4], &0.0_f32.to_le_bytes());
                assert_eq!(&sv_payload[4..8], &0.0_f32.to_le_bytes());
                let hue = bounds(&ui, "color_picker_hue_material");
                let hue_payload = payload(hue);
                assert_eq!(&hue_payload[0..4], &2.0_f32.to_le_bytes());
                assert_eq!(&hue_payload[4..8], &0.0_f32.to_le_bytes());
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
            if panel_key == "color-picker-panel" {
                pixels::assert_color_picker(&ui, &image);
            }
        }
        if kind == LayerKind::Tooltip {
            let _ = ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [500.0, 370.0]));
            ui.pump(Duration::ZERO).unwrap();
            ui.pump(Duration::from_millis(120)).unwrap();
            assert!(ui.tree.surface_layers(ui.root()).next().is_none());
            key(&mut ui, KeyCode::Tab, Modifiers::default());
            ui.pump(Duration::ZERO).unwrap();
            let trigger = keyed(&ui, "tooltip_trigger");
            assert_eq!(ui.mounted().unwrap().part(trigger), Some("trigger"));
            assert_eq!(ui.tree.focused(), Some(trigger));
            assert!(
                ui.tree
                    .surface_layers(ui.root())
                    .any(|shown| shown.root == layer.root && shown.kind == LayerKind::Tooltip)
            );
        }
        if panel_key == "select_options" {
            let scroll = keyed(&ui, "scroll_area_viewport");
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

#[cfg(feature = "registry-goldens")]
#[test]
fn gpu_app_modal_scrim_composites_in_linear_light() {
    let mut gpu = pixels::renderer();
    for theme in ["light", "dark", "high-contrast"] {
        let mut store = DataStore::new();
        let open = store.path("open");
        assert!(store.set(open, false.into()));
        let mut ui = mount_with_declarations(
            "app",
            theme,
            r#"extern overlay_open: Bool = "open""#,
            r#"
frame(w: 128px, h: 128px, bg: #A0A0A0)
Dialog(open <=> overlay_open, title: "Export settings")
"#,
            store,
        );
        settle(&mut ui);
        // A flat, nonblack patch stays measurable in every palette, even with backdrop blur.
        let point = [64.0, 64.0];
        let before = pixels::at(&pixels::capture(&mut gpu, &ui), point);
        pixels::assert_color(before, [160, 160, 160, 255]);
        assert!(ui.store.set(open, true.into()));
        settle(&mut ui);
        let layer = ui.tree.surface_layers(ui.root()).next().unwrap();
        assert_eq!(layer.kind, LayerKind::Modal);
        assert_eq!(
            layer.scrim_color,
            registry_palette("app", theme)("$scrim.modal")
        );
        let after = pixels::at(&pixels::capture(&mut gpu, &ui), point);
        assert!(after[0] < before[0], "{theme}: {before:?} -> {after:?}");
        pixels::assert_color(
            after,
            pixels::srgb(composite_over(layer.scrim_color, pixels::linear(before))),
        );
    }
}

#[cfg(feature = "registry-goldens")]
#[test]
fn gpu_app_empty_input_placeholder_glyphs_meet_contrast_targets() {
    let mut gpu = pixels::renderer();
    for (theme, minimum) in [("light", 4.5), ("dark", 4.5), ("high-contrast", 7.0)] {
        let mut store = DataStore::new();
        let value = store.path("empty_value");
        let placeholder = store.path("hint");
        assert!(store.set(value, text("")));
        assert!(store.set(placeholder, text("")));
        let mut ui = mount_with_declarations(
            "app",
            theme,
            "extern readonly empty_value: String\nextern readonly hint: String",
            r#"
Input(value: empty_value, placeholder: hint, w: 260px)
SearchInput(query: empty_value, placeholder: hint, w: 260px)
"#,
            store,
        );
        settle(&mut ui);
        let keys = ["input", "search_input"];
        let areas = keys.map(|key| content(&ui, keyed(&ui, key)));
        let blank = pixels::capture(&mut gpu, &ui);
        assert!(ui.store.set(placeholder, text("Search previews")));
        settle(&mut ui);
        let painted = pixels::capture(&mut gpu, &ui);
        for (key, area) in keys.into_iter().zip(areas) {
            assert_eq!(content(&ui, keyed(&ui, key)), area);
            let peak = pixels::region(&painted, area)
                .zip(pixels::region(&blank, area))
                .map(|(ink, background)| pixels::contrast_ratio(ink, background))
                .fold(1.0, f32::max);
            assert!(
                peak >= minimum,
                "{theme} {key}: placeholder contrast {peak:.2}:1"
            );
        }
    }
}

#[test]
fn visual_qa_nested_scroll_area_isolated() {
    let mut ui = mount(
        "app",
        "light",
        r#"
scroll_view &outer(key: "outer", w: 240px, h: 192px, axis: .y, overscroll: .propagate) {
    col() {
        frame(h: 112px)
        frame(w: 200px, h: 80px) {
            ScrollArea(w: 200px, h: 80px, overscroll: "contain") {
                fill { frame(w: 200px, h: 240px, bg: $AppTokens.surface.elevated) }
            }
        }
        frame(h: 208px)
    }
}
"#,
        DataStore::new(),
    );
    settle(&mut ui);
    let outer = keyed(&ui, "outer");
    let inner = keyed(&ui, "scroll_area_viewport");
    assert_eq!(
        ui.tree.style(inner).unwrap().overscroll_behavior,
        OverscrollBehavior::Contain
    );
    let outer_end = ui.tree.scroll_limit(outer)[1];
    let inner_end = ui.tree.scroll_limit(inner)[1];
    let midpoint = outer_end * 0.5;
    let baseline = [0.0, midpoint];
    let step = 24.0;
    assert!(
        midpoint > step && inner_end > step,
        "scroll limits: {outer_end}, {inner_end}"
    );
    assert!(ui.tree.set_scroll_offset(outer, baseline));
    let wheel = |ui: &mut FretTester, point, delta| {
        assert!(
            ui.dispatch(InputEvent::Wheel {
                id: PointerId::Mouse,
                point,
                delta: [0.0, delta],
                modifiers: Modifiers::default(),
            })
            .consumed
        );
        settle(ui);
    };
    for (edge, delta) in [(0.0, -step), (inner_end, step)] {
        assert!(ui.tree.set_scroll_offset(inner, [0.0, edge - delta * 0.5]));
        settle(&mut ui);
        let point = center(visual(&ui, inner));
        let outside = visual(&ui, outer);
        assert!(outside.contains(point[0], point[1]));
        for _ in 0..2 {
            wheel(&mut ui, point, delta);
            assert_eq!(
                ui.tree.scroll_offset(inner),
                [0.0, edge],
                "hit {:?}; inner {:?}; outer {:?}; wheel at {point:?}; inner limit {inner_end}",
                ui.tree.hit_test(ui.root(), point),
                visual(&ui, inner),
                visual(&ui, outer)
            );
            assert_eq!(ui.tree.scroll_offset(outer), baseline);
        }
        wheel(&mut ui, [outside.x + outside.width - 8.0, point[1]], delta);
        assert_eq!(ui.tree.scroll_offset(outer), [0.0, midpoint + delta]);
        assert!(ui.tree.set_scroll_offset(outer, baseline));
    }
}

#[test]
fn visual_qa_password_input_symmetric_inset() {
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for theme in ["light", "dark", "high-contrast"] {
        let mut ui = mount_with_declarations(
            "app",
            theme,
            PASSWORD_DECLARATIONS,
            r#"PasswordInput(value <=> password, show_submit: true, w: 260px) {
    on submit => emit login_submit()
}"#,
            DataStore::new(),
        );
        settle(&mut ui);
        let password_frame = keyed(&ui, "password_frame");
        let frame = ui.tree.box_model(password_frame).unwrap().padding;
        let submit = only(
            &ui,
            Finder::Label("Submit")
                .and(Finder::Role(SemanticsRole::Button))
                .within(Finder::Id(password_frame)),
        );
        let caption = part_in(&ui, submit, "caption");
        let button = visual(&ui, submit);
        let insets = [
            button.y - frame.y,
            frame.y + frame.height - button.y - button.height,
            frame.x + frame.width - button.x - button.width,
        ];
        let smallest = insets.into_iter().fold(f32::INFINITY, f32::min);
        let largest = insets.into_iter().fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(button.height, 24.0, "{theme}");
        assert!(
            smallest > 0.0 && largest - smallest <= 1.5,
            "{theme}: top, bottom and right insets {insets:?}"
        );

        #[cfg(feature = "registry-goldens")]
        let painted = pixels::capture(&mut gpu, &ui);
        let marker = Color::from_srgb8(23, 161, 219, 255);
        set_text_ink(&mut ui, caption, marker);
        settle(&mut ui);
        let glyphs = text_glyphs(&ui)
            .filter_map(|(ink, glyph)| (ink == marker).then_some(glyph))
            .collect::<Vec<_>>();
        assert_glyph_text(&ui, &glyphs, "Submit");
        let mut outlines = ScaleContext::new();
        let mut top = f32::INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for glyph in glyphs {
            let ink = glyph_outline(&ui, &mut outlines, glyph);
            assert!(contains_ink(button, ink), "{theme}: submit glyph {ink:?}");
            top = top.min(ink.y);
            bottom = bottom.max(ink.y + ink.height);
        }
        let midpoint = center(button)[1];
        assert!(
            ((top + bottom) * 0.5 - midpoint).abs() <= 1.5,
            "{theme}: submit glyphs at {top}..{bottom}, center at {midpoint}"
        );

        #[cfg(feature = "registry-goldens")]
        {
            set_text_ink(&mut ui, caption, Color::TRANSPARENT);
            settle(&mut ui);
            let blank = pixels::capture(&mut gpu, &ui);
            let (top, bottom) = changed_points(&painted.image, &blank.image).fold(
                (f32::INFINITY, f32::NEG_INFINITY),
                |(top, bottom), ([x, y], _, _)| {
                    assert!(button.contains(x, y), "{theme}: submit pixels at {x}, {y}");
                    (top.min(y), bottom.max(y))
                },
            );
            assert!(
                top < bottom && ((top + bottom) * 0.5 - midpoint).abs() <= 1.5,
                "{theme}: submit pixels at {top}..{bottom}, center at {midpoint}"
            );
        }
    }
}

struct InspectorScene;

impl UiReflect for InspectorScene {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Scene Object";
            "name" => "Name", FieldKind::String, read_only = true;
            "position" => "Position", FieldKind::Vec3 { drag_speed: 0.012 }, category = "Transform";
            "size" => "Size", FieldKind::Float {
                min: Some(0.25), max: Some(2.0), drag_speed: 0.009,
            }, category = "Transform";
            "visible" => "Visible", FieldKind::Bool, category = "Rendering";
            "tint" => "Tint", FieldKind::Color, category = "Rendering";
        ))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        Some(match path {
            "name" => text("Sector 0001"),
            "position" => UiValue::Vec3([-1.25, 0.2, 2.75]),
            "size" => 1.4.into(),
            "visible" => UiValue::Bool(true),
            "tint" => UiValue::Color(Color::from_linear(0.179_137, 0.368_041, 0.694_331, 1.0)),
            _ => return None,
        })
    }

    fn set_field(&mut self, _: &str, _: UiValue) -> bool {
        false
    }
}

impl InspectorTargets for InspectorScene {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect> {
        (target.document == DocumentId(1) && target.target == TargetId(1)).then_some(self)
    }

    fn resolve_mut(&mut self, target: TargetRef) -> Option<&mut dyn UiReflect> {
        (target.document == DocumentId(1) && target.target == TargetId(1)).then_some(self)
    }
}

#[test]
fn visual_qa_studio_inspector_zero_overflow_and_visible_controls() {
    const MODEL_TYPES: &str =
        include_str!("../../../../crates/fret-inspector/tests/fixtures/inspector_model.fret");
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    let mut cpu = fret_test::golden::CpuGoldenRenderer::default();
    for theme in ["dark", "light"] {
        let mut store = DataStore::new();
        let selection = store.path("selection");
        let projection = store.path("projection");
        let targets = UiValue::from(vec![1u64.into()]);
        assert!(store.set(
            selection,
            record([("document", 1u64.into()), ("targets", targets.clone())]),
        ));
        assert!(store.set(
            projection,
            record([
                ("document", 1u64.into()),
                ("targets", targets),
                ("groups", UiValue::from(Vec::<UiValue>::new())),
            ]),
        ));
        set_list(&mut store, "rows", []);
        let mut ui = mount_fixture(
            "studio",
            format!(
                r#"@fret(1)

import {{ InspectorModel as StudioModel, PropertyInspector, StudioTokens }} from "@fret_ui/studio"
import {{ studio_{theme} }} from "@fret_ui/studio/themes/{theme}.fret"

{model_types}

extern readonly selection: InspectorModel
extern readonly rows: List<InspectorRow>
extern readonly projection: StudioModel

export component Fixture() {{
    frame(w: 100%, h: 100%, pad: 20px, align_y: .start, bg: $StudioTokens.surface.base)
        @theme(apply: studio_{theme}) {{
        reflection_inspector &inspector_host(model: selection, rows: rows, studio_model: projection) {{
            PropertyInspector(model: projection, w: 368px, h: 344px, key: "property-inspector")
        }}
    }}
}}
"#,
                model_types = MODEL_TYPES.strip_prefix("@fret(1)").unwrap(),
            ),
            store,
        );
        let inspector = keyed(&ui, "property-inspector");
        let host = ui.mounted().unwrap().named_node("inspector_host").unwrap();
        let mut controller = InspectorController::default();
        ui.with_mount(|tree, store, _, mount| {
            ModelInspectorParts::attach(tree, store, mount, host)
                .unwrap()
                .publish(&mut controller, &InspectorScene, tree, store, mount)
                .unwrap();
        })
        .unwrap();
        settle(&mut ui);
        let panel = visual(&ui, inspector);
        assert_eq!(panel.width, 368.0, "{theme}");

        #[cfg(feature = "registry-goldens")]
        let painted = pixels::capture(&mut gpu, &ui);
        let cpu_painted = cpu.capture(&ui).unwrap();
        let mut cells = Vec::new();
        let mut pending = vec![inspector];
        while let Some(node) = pending.pop() {
            pending.extend(ui.tree.children(node).iter().copied());
            let Some(TextContent::Plain(value)) = ui.tree.text_content(node) else {
                continue;
            };
            if value.is_empty()
                || ui
                    .tree
                    .semantic_flags(node)
                    .contains(SemanticsFlags::HIDDEN)
            {
                continue;
            }
            let mut cell = content(&ui, node);
            if !ui.tree.style(node).unwrap().clips_children() {
                // Cap trimming measures the line to the baseline. The containing row
                // supplies the vertical space for overshoot and descenders.
                let column = content(&ui, ui.tree.parent(node).unwrap());
                cell.y = column.y;
                cell.height = column.height;
            }
            assert!(
                contains_ink(panel, cell),
                "{theme}/{value}: cell {cell:?} outside inspector {panel:?}"
            );
            let mut ancestor = ui.tree.parent(node);
            while let Some(parent) = ancestor {
                if ui.mounted().unwrap().part(parent) == Some("property") {
                    let row = visual(&ui, parent);
                    assert!(
                        contains_ink(row, cell),
                        "{theme}/{value}: cell {cell:?} escaped property row {row:?}"
                    );
                    break;
                }
                ancestor = ui.tree.parent(parent);
            }
            let marker = Color::from_srgb8((cells.len() + 1).try_into().unwrap(), 71, 237, 255);
            cells.push((node, value.to_owned(), cell, marker));
        }
        for value in ["-1.25", "0.20", "2.75", "0.18", "0.37", "0.69", "1.00"] {
            assert!(
                cells.iter().any(|(_, text, _, _)| text.as_str() == value),
                "{theme}: missing numeric value {value}: {:?}",
                cells
                    .iter()
                    .map(|(_, text, _, _)| text.as_str())
                    .collect::<Vec<_>>()
            );
        }
        for reading in ["Sector 0001", "1.40"] {
            assert!(
                cells.iter().any(|(_, text, _, _)| text.as_str() == reading),
                "{theme}: missing scalar reading {reading}: {:?}",
                cells
                    .iter()
                    .map(|(_, text, _, _)| text.as_str())
                    .collect::<Vec<_>>()
            );
        }
        for label in ["Name", "Position", "Size", "Visible", "Tint"] {
            assert!(
                cells.iter().any(|(_, value, _, _)| value.as_str() == label),
                "{theme}: missing {label} label"
            );
        }
        for &(node, _, _, marker) in &cells {
            set_text_ink(&mut ui, node, marker);
        }
        settle(&mut ui);
        let mut outlines = ScaleContext::new();
        for (_, value, cell, marker) in &cells {
            let glyphs = text_glyphs_with_clip(&ui)
                .filter_map(|(ink, glyph, clip)| (ink == *marker).then_some((glyph, clip)))
                .collect::<Vec<_>>();
            assert_eq!(glyphs.len(), value.chars().count(), "{theme}/{value}");
            for ((glyph, clip), ch) in glyphs.into_iter().zip(value.chars()) {
                assert_ne!(glyph.key.glyph_id, 0, "{theme}/{value}: {ch:?}");
                if ch.is_whitespace() {
                    continue;
                }
                let ink = glyph_outline(&ui, &mut outlines, glyph);
                assert!(
                    contains_ink(*cell, ink),
                    "{theme}/{value}: glyph {ch:?} ink {ink:?} escaped cell {cell:?}"
                );
                if let Some(clip) = clip {
                    assert!(
                        contains_ink(clip, ink),
                        "{theme}/{value}: glyph {ch:?} ink {ink:?} intersects clip {clip:?}"
                    );
                }
            }
        }

        for &(node, _, _, _) in &cells {
            set_text_ink(&mut ui, node, Color::TRANSPARENT);
        }
        settle(&mut ui);
        let cpu_blank = cpu.capture(&ui).unwrap();
        let check_pixels = |renderer,
                            painted: &fret_test::golden::RgbaImage,
                            blank: &fret_test::golden::RgbaImage| {
            let mut ratios = vec![0.0_f32; cells.len()];
            for ([x, y], pixel, ground) in changed_points(painted, blank) {
                let ratio = fret_test::golden::contrast_ratio(pixel, ground);
                let index = cells
                    .iter()
                    .position(|(_, _, cell, _)| cell.contains(x, y))
                    .unwrap_or_else(|| panic!("{theme}/{renderer}: ink escaped cells at {x}, {y}"));
                ratios[index] = ratios[index].max(ratio);
            }
            for ((_, value, _, _), ratio) in cells.iter().zip(ratios) {
                assert!(
                    ratio >= 4.5,
                    "{theme}/{renderer}/{value}: ink at {ratio:.2}:1"
                );
            }
        };
        check_pixels("CPU", &cpu_painted.image, &cpu_blank.image);
        #[cfg(feature = "registry-goldens")]
        {
            let blank = pixels::capture(&mut gpu, &ui);
            check_pixels("GPU", &painted.image, &blank.image);
        }
    }
}

struct LegacyInspectorScene;

impl UiReflect for LegacyInspectorScene {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Scene Object";
            "name" => "Name", FieldKind::String, read_only = true;
            "x" => "X", FieldKind::Float { min: None, max: None, drag_speed: 0.012 }, category = "Transform";
            "y" => "Y", FieldKind::Float { min: None, max: None, drag_speed: 0.012 }, category = "Transform";
            "z" => "Z", FieldKind::Float { min: None, max: None, drag_speed: 0.012 }, category = "Transform";
            "size" => "Size", FieldKind::Float { min: None, max: None, drag_speed: 0.009 }, category = "Transform";
            "visible" => "Visible", FieldKind::Bool, category = "Rendering";
        ))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        match path {
            "x" => Some((-1.25).into()),
            "y" => Some(0.2.into()),
            "z" => Some(2.75.into()),
            _ => InspectorScene.get_field(path),
        }
    }

    fn set_field(&mut self, _: &str, _: UiValue) -> bool {
        false
    }
}

impl InspectorTargets for LegacyInspectorScene {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect> {
        (target.document == DocumentId(1) && target.target == TargetId(1)).then_some(self)
    }

    fn resolve_mut(&mut self, target: TargetRef) -> Option<&mut dyn UiReflect> {
        (target.document == DocumentId(1) && target.target == TargetId(1)).then_some(self)
    }
}

#[test]
fn legacy_inspector_projects_text_numeric_controls_and_a_checked_mark() {
    const ROW_TYPE: &str =
        include_str!("../../../../crates/fret-inspector/tests/fixtures/inspector_rows.fret");
    #[cfg(feature = "registry-goldens")]
    let mut gpu = pixels::renderer();
    for theme in ["dark", "light"] {
        let mut pack = RegistryFixture::read("studio");
        pack.replace(
            "legacy-inspector.fret",
            format!(
                r#"@fret(1)

import {{ ScrubNumber, StudioTokens }} from "@fret_ui/studio"
import {{ studio_{theme} }} from "@fret_ui/studio/themes/{theme}.fret"

{row_type}

extern rows: List<InspectorFieldRow>

export component Fixture() {{
    state query: String = ""
    reflection_inspector(rows: rows, key: "legacy-inspector", w: 368px, bg: $StudioTokens.surface.panel)
        @theme(apply: studio_{theme}) {{
        col(w: 100%, pad: 16px) {{
            text_input(value <=> query, a11y_label: "Filter properties") as part filter
            col(gap: 4px) as part sections {{
                for property in rows key property.id {{
                    if property.kind == "string" {{
                        text(property.editor, key: "property_text")
                    }}
                    if property.kind == "float" {{
                        ScrubNumber(value: property.number_value, accessible_name: property.label)
                    }}
                    if property.kind == "bool" {{
                        checkbox(value: property.bool_value) {{
                            frame(a11y_label: property.label, w: 24px, h: 24px) as part trigger {{
                                icon(
                                    key: "legacy-checked-mark",
                                    path: "M5 13l4 4L19 7",
                                    w: 20px,
                                    h: 20px,
                                    stroke_width: 2px,
                                    color: $StudioTokens.text.primary,
                                )
                            }}
                        }}
                    }}
                }}
            }}
        }}
    }}
}}
"#,
                row_type = ROW_TYPE.strip_prefix("@fret(1)").unwrap(),
            ),
        );
        let mut tags = tags();
        tags.retain(|tag| tag.tag != InspectorParts::TAG_SPEC.tag);
        tags.push(InspectorParts::TAG_SPEC);
        let mut store = DataStore::new();
        set_list(&mut store, "rows", []);
        let mut ui = configure(
            FretTester::mount_with_store(
                pack.load("legacy-inspector.fret"),
                "Fixture",
                logical_size(),
                &tags,
                store,
            )
            .unwrap(),
        );
        let inspector = keyed(&ui, "legacy-inspector");
        let mut controller = InspectorController::default();
        controller.set_selection(DocumentId(1), [TargetId(1)]);
        controller.refresh(&LegacyInspectorScene);
        ui.with_mount(|tree, store, _, mount| {
            InspectorParts::attach(tree, store, mount, inspector)
                .unwrap()
                .publish(&mut controller, tree, store, mount)
                .unwrap();
        })
        .unwrap();
        settle(&mut ui);
        assert_eq!(
            ui.tree
                .text_content(keyed(&ui, "property_text"))
                .map(|text| text.as_str()),
            Some("Sector 0001")
        );
        let values = Finder::Role(SemanticsRole::SpinButton).find(&ui.snapshot());
        assert_eq!(values.len(), 4, "{theme}");
        for value in ["-1.25", "0.20", "2.75", "1.40"] {
            let node = *values
                .iter()
                .find(|&&node| ui.tree.text_content(node).map(|text| text.as_str()) == Some(value))
                .unwrap_or_else(|| panic!("{theme}: missing numeric value {value}"));
            let bounds = visual(&ui, node);
            let glyphs = text_glyphs_with_clip(&ui)
                .filter(|(_, glyph, _)| bounds.contains(glyph.x, glyph.y))
                .collect::<Vec<_>>();
            assert_eq!(glyphs.len(), value.chars().count(), "{theme}/{value}");
            let mut outlines = ScaleContext::new();
            for (_, glyph, clip) in glyphs {
                let clip = clip.unwrap_or_else(|| panic!("{theme}/{value}: missing text clip"));
                assert!(contains_ink(clip, glyph_outline(&ui, &mut outlines, glyph)));
            }
        }
        let visible = only(
            &ui,
            Finder::Label("Visible").and(Finder::Role(SemanticsRole::CheckBox)),
        );
        assert!(
            ui.tree
                .semantic_flags(visible)
                .contains(SemanticsFlags::CHECKED)
        );
        #[cfg(feature = "registry-goldens")]
        {
            let painted = pixels::capture(&mut gpu, &ui);
            let mark = keyed(&ui, "legacy-checked-mark");
            set_text_ink(&mut ui, mark, Color::TRANSPARENT);
            settle(&mut ui);
            let blank = pixels::capture(&mut gpu, &ui);
            let checkbox = visual(&ui, visible);
            let ratio = changed_points(&painted.image, &blank.image)
                .map(|([x, y], pixel, ground)| {
                    assert!(checkbox.contains(x, y));
                    pixels::contrast_ratio(pixel, ground)
                })
                .fold(0.0_f32, f32::max);
            assert!(ratio >= 3.0, "{theme}: checkbox mark at {ratio:.2}:1");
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
    let label = keyed(&ui, "field_label");
    let description = keyed(&ui, "field_hint");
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

const PASSWORD_DECLARATIONS: &str = r#"
state password: Secret<String> = ""
action login_submit() = "login.submit"
"#;

fn typed_password(password: &str) -> (FretTester, NodeId) {
    let mut ui = mount_with_declarations(
        "app",
        "light",
        PASSWORD_DECLARATIONS,
        r#"PasswordInput(value <=> password, label: "Account password", description: "Required to unlock", show_submit: true) {
    on submit => emit login_submit()
}"#,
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
    use fret_a11y::accesskit::{Action, Role};

    let mut a11y = bridge();
    let update = project(&mut a11y, ui);
    let editor = published(&update, &a11y, input);
    assert_eq!(editor.role(), Role::PasswordInput);
    assert_eq!(editor.labelled_by(), [access_id(&a11y, label)]);
    assert_eq!(editor.described_by(), [access_id(&a11y, description)]);
    assert_eq!(
        published(&update, &a11y, label).value(),
        Some("Account password")
    );
    assert_eq!(
        published(&update, &a11y, description).value(),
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
    use fret_data::{
        asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
        hot_reload::{LiveBlueprint, ReloadError, ReloadOutcome},
        patch::MountOptions,
    };

    const URI: &str = "visual-qa-reload.fret";
    const GOOD: &str = r#"@fret(1)

extern readonly canvas_color: Color
extern readonly editor_color: Color
extern readonly text_color: Color

export component Fixture() {
    col &canvas(
        key: "canvas",
        w: 512px,
        h: 384px,
        bg: canvas_color,
        pad: 20px,
        pad_top: 210px,
        gap: 16px,
    ) {
        text_input &editor(
            key: "editor",
            value: "Draft",
            w: 200px,
            h: 32px,
            bg: editor_color,
            color: text_color,
            commit: "enter",
        )
        text &status("Before", key: "status", color: text_color)
    }
}
"#;
    const BAD_LINE: &str = "state : Bool = true";
    let mut assets = MemoryAssetProvider::default();
    assets
        .insert(URI, AssetBytes::Static(GOOD.as_bytes()))
        .unwrap();
    let uri = AssetUri::new(URI).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("expected the complete reload fixture");
    };
    let mut live = LiveBlueprint::new(uri, &blueprint);
    let mut tree = fret_core::UiTree::new();
    let mut store = DataStore::new();
    let palette = registry_palette("app", "light");
    for (name, token) in [
        ("canvas_color", "$surface.base"),
        ("editor_color", "$surface.elevated"),
        ("text_color", "$text.primary"),
    ] {
        let path = store.path(name);
        assert!(store.set(path, UiValue::Color(palette(token))));
    }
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

    let invalid = format!("@fret(1)\n{BAD_LINE}\n");
    assets
        .insert(URI, AssetBytes::Shared(invalid.into_bytes().into()))
        .unwrap();
    let ReloadError::Blueprint(error) = live
        .reload(&mut assets, &mut ui.tree, root, &mut ui.store, &mut mounted)
        .unwrap_err()
    else {
        panic!("expected a syntax error");
    };
    let diagnostic = live.banner_diagnostic().unwrap();
    assert_eq!(diagnostic.message, error.diagnostics[0].message);
    assert_eq!(diagnostic.location().to_string(), format!("{URI}:2:7"));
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

    let repaired = GOOD.replace("Before", "After");
    assets
        .insert(URI, AssetBytes::Shared(repaired.into_bytes().into()))
        .unwrap();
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
    assert_eq!(
        ui.tree.text_content(status).map(|text| text.as_str()),
        Some("After")
    );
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

#[test]
fn visual_qa_search_input_stretches_editor_without_clipping_descenders() {
    let mut store = DataStore::new();
    let query = store.path("query");
    assert!(store.set(query, "png".into()));
    let mut ui = mount_fixture(
        "app",
        r#"@fret(1)

import { AppTokens, SearchInput, light } from "@fret_ui/app/index.fret"

extern query: String = "query"

export component Fixture() {
    col(w: 320px, h: 120px, pad: 20px, bg: $AppTokens.surface.base) {
        SearchInput(query <=> query, label: "Search exports", match_count: 1)
    }
}
"#
        .into(),
        store,
    );
    settle(&mut ui);
    let input = ui.tree.find_by_key(ui.root(), "search_input").unwrap();
    let frame = ui.tree.parent(input).unwrap();
    let input_rect = visual(&ui, input);
    let frame_rect = visual(&ui, frame);
    assert!(
        input_rect.height >= frame_rect.height - 4.0,
        "search editor must stretch to frame height instead of collapsing to cap-height: input={input_rect:?}, frame={frame_rect:?}"
    );
    let mut outlines = ScaleContext::new();
    let mut found = 0usize;
    for (_, glyph) in text_glyphs(&ui) {
        let ink = glyph_outline(&ui, &mut outlines, glyph);
        if input_rect.intersection(ink).is_some() {
            found += 1;
            assert!(
                ink.y >= input_rect.y && ink.y + ink.height <= input_rect.y + input_rect.height,
                "search input descender clipped by editor bounds: ink={ink:?}, editor={input_rect:?}"
            );
        }
    }
    assert_eq!(found, 3, "expected all 3 glyphs of `png` inside editor");
}

fn changed_pixels<'a>(
    frame: &'a fret_test::golden::RgbaImage,
    blank: &'a fret_test::golden::RgbaImage,
) -> impl Iterator<Item = (usize, &'a [u8; 4], &'a [u8; 4])> {
    assert_eq!(frame.size(), blank.size());
    let (pixels, _) = frame.bytes().as_chunks::<4>();
    let (background, _) = blank.bytes().as_chunks::<4>();
    pixels
        .iter()
        .zip(background)
        .enumerate()
        .filter_map(|(index, (pixel, background))| {
            (pixel != background).then_some((index, pixel, background))
        })
}

fn changed_points<'a>(
    frame: &'a fret_test::golden::RgbaImage,
    blank: &'a fret_test::golden::RgbaImage,
) -> impl Iterator<Item = ([f32; 2], [u8; 4], [u8; 4])> + 'a {
    let width = frame.size()[0] as usize;
    changed_pixels(frame, blank).map(move |(index, pixel, background)| {
        let point = [(index % width) as f32, (index / width) as f32];
        (
            point.map(|coord| (coord + 0.5) / SCALE),
            *pixel,
            *background,
        )
    })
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
    ) -> impl Iterator<Item = (usize, &'a [u8; 4], &'a [u8; 4])> + 'a {
        super::changed_pixels(&frame.image, &blank.image)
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
        use fret_inspector::color::{ColorPicker, ColorPlane};

        let mut picker = ColorPicker::new(Color::from_linear(1.0, 0.0, 0.0, 1.0)).unwrap();
        picker.set_plane(ColorPlane::Sv);

        let plane = super::bounds(ui, "color-picker-sv");
        let hue = super::bounds(ui, "color_picker_hue_material");
        let physical_center = |point: [f32; 2]| point.map(|v| ((v * SCALE).floor() + 0.5) / SCALE);
        let point = physical_center(super::center(plane));
        let saturation = (point[0] - plane.x) / plane.width;
        let value = 1.0 - (point[1] - plane.y) / plane.height;
        picker
            .set_coordinates([0.0, saturation.into(), value.into()])
            .unwrap();
        assert_color(at(image, point), srgb(picker.linear()));
        let point = physical_center([hue.x + hue.width / 12.0, super::center(hue)[1]]);
        let degrees = (point[0] - hue.x) / hue.width * 360.0;
        picker.set_coordinates([degrees.into(), 1.0, 1.0]).unwrap();
        assert_color(at(image, point), srgb(picker.linear()));
    }
}
