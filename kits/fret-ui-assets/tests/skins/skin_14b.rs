use std::borrow::Cow;

use fret_base::{CONTROL_TAGS, PartId};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, PointerButton, PointerId, SeatId,
    input::PointerPhase,
    layout::{Direction, ViewportMetrics},
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{FieldKind, UiReflect, UiSchema, UiValue, fret_schema};
use fret_inspector::{
    DocumentId, InspectorController, InspectorTargets, ModelInspectorParts, TargetId, TargetRef,
};
use fret_render::{Affine2d, Color, DrawCmd, GlyphRunSource, PixelSnap, Rect};
use fret_test::{Finder, FretTester};
use skrifa::{
    FontRef, MetadataProvider,
    instance::{LocationRef, NormalizedCoord, Size},
    outline::{DrawSettings, OutlinePen},
};
use zeno::{Angle, Fill, Point, Transform, Verb, bounds as path_bounds};

#[derive(Default)]
struct OutlinePath {
    points: Vec<Point>,
    verbs: Vec<Verb>,
}

impl OutlinePen for OutlinePath {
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

use super::common::{control_for_part, inspector_model_types, inspector_store, unique};
use crate::package_fixtures::{fixture, part};

fn story(path: &str, size: (f32, f32)) -> FretTester {
    let blueprint = crate::package_fixtures::load(path);
    let mut ui =
        FretTester::mount(blueprint, "Story", size, &fret_tooling::standard_tags()).unwrap();
    ui.pump_until_settled().unwrap();
    ui
}

fn high_contrast_story(path: &str, size: (f32, f32)) -> FretTester {
    let blueprint = fixture(&format!(
        r#"@fret(1)
import {{ Story as Sample }} from "{path}"
import {{ high_contrast }} from "@fret_ui/app/themes/high_contrast.fret"
export component Story() {{
    Sample() @theme(apply: high_contrast)
}}
"#
    ));
    let mut ui = FretTester::mount(blueprint, "Story", size, CONTROL_TAGS).unwrap();
    ui.pump_until_settled().unwrap();
    ui
}

#[track_caller]
fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing {key}"))
}

#[track_caller]
fn bounds(ui: &FretTester, node: NodeId) -> Rect {
    ui.tree.visual_bounds(node).unwrap()
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer.contains(inner.x, inner.y)
        && outer.contains(inner.x + inner.width, inner.y + inner.height)
}

fn focus(ui: &mut FretTester, node: NodeId) {
    assert!(ui.tree.set_focus_in(ui.root(), node));
    assert_eq!(ui.tree.focused(), Some(node));
    ui.pump_until_settled().unwrap();
}

fn key(ui: &mut FretTester, code: KeyCode) {
    let stroke = KeyStroke::logical(code, Default::default());
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false
        })
        .consumed
    );
    ui.dispatch(InputEvent::KeyUp { stroke });
    ui.pump_until_settled().unwrap();
}

#[test]
fn pin_entry_tracks_the_active_slot_and_completes_in_rtl() {
    let mut ui = high_contrast_story("@fret_ui/stories/app/pin_input.fret", (560.0, 544.0));
    ui.tree.set_root_language(Direction::Rtl, None);
    let mut viewport = ViewportMetrics::new([560.0, 544.0]);
    viewport.root_font_size *= 2.0;
    ui.set_viewport(viewport);
    let editor = unique(
        &ui,
        Finder::Role(SemanticsRole::TextInput).within(Finder::TestId("sample-code")),
    );
    let control = control_for_part(&ui, editor);
    assert!(
        ui.tree
            .navigate_focus_for_seat(ui.root(), SeatId::PRIMARY, editor)
    );
    ui.pump_until_settled().unwrap();
    key(&mut ui, KeyCode::End);

    let slots: Vec<_> = ui
        .base
        .state(control)
        .unwrap()
        .parts()
        .iter()
        .filter(|binding| binding.owner.part == PartId("slot"))
        .map(|binding| binding.node)
        .collect();
    assert_eq!(slots.len(), 6);
    assert!(
        slots
            .windows(2)
            .all(|pair| bounds(&ui, pair[0]).x < bounds(&ui, pair[1]).x)
    );
    let row = ui.tree.parent(slots[2]).unwrap();
    let separator = ui
        .tree
        .children(row)
        .iter()
        .copied()
        .find(|&node| {
            ui.tree
                .text_content(node)
                .is_some_and(|text| text.as_str() == "–")
        })
        .expect("PIN separator");
    assert!(ui.tree.is_painted(separator));
    let divider = bounds(&ui, separator);
    let left = bounds(&ui, slots[2]);
    assert!(divider.x >= left.x + left.width);
    assert!(divider.x + divider.width <= bounds(&ui, slots[3]).x);
    assert_eq!(ui.tree.state_attr(slots[2], "data-active"), Some("true"));
    assert_eq!(ui.tree.state_attr(slots[2], "data-filled"), Some("false"));
    assert_ne!(
        ui.tree.style(slots[2]).unwrap().border_color,
        ui.tree.style(slots[3]).unwrap().border_color
    );
    let frame = ui
        .tree
        .style(ui.tree.parent(editor).unwrap())
        .unwrap()
        .decoration
        .unwrap();
    assert!(frame.ring_width > 0.0 && frame.ring_color.a > 0.0);
    let surface = Rect::new(0.0, 0.0, viewport.size[0], viewport.size[1]);
    for id in ["sample-code", "invalid-code", "disabled-code"] {
        assert!(
            contains(surface, bounds(&ui, unique(&ui, Finder::TestId(id)))),
            "{id} should fit at 2×"
        );
    }

    assert!(ui.dispatch(InputEvent::TextCommit("1357".into())).consumed);
    ui.pump_until_settled().unwrap();
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value().as_str(),
        Some("281357")
    );
    assert_eq!(
        Finder::Label("Code entered")
            .and(Finder::Role(SemanticsRole::Status))
            .find(&ui.snapshot())
            .len(),
        1
    );
    let [invalid, disabled] = ["invalid-code", "disabled-code"].map(|id| {
        let control = ui.base.control(unique(&ui, Finder::TestId(id))).unwrap();
        ui.base
            .state(control)
            .unwrap()
            .part(PartId("input"))
            .unwrap()
    });
    assert!(
        ui.tree
            .semantic_flags(invalid)
            .contains(SemanticsFlags::INVALID)
    );
    assert!(
        ui.tree
            .semantic_flags(disabled)
            .contains(SemanticsFlags::DISABLED)
    );
}

#[test]
fn tag_input_removes_chips_with_backspace_and_pointer() {
    let mut ui = story("@fret_ui/stories/src/app/tag_input.fret", (560.0, 420.0));
    let editor = part(&ui, "input");
    let control = control_for_part(&ui, editor);
    let design = Finder::Label("Remove Design").and(Finder::Role(SemanticsRole::Button));
    let qa = Finder::Label("Remove QA").and(Finder::Role(SemanticsRole::Button));
    assert_eq!(design.find(&ui.snapshot()).len(), 1);
    assert_eq!(qa.find(&ui.snapshot()).len(), 1);
    focus(&mut ui, editor);
    key(&mut ui, KeyCode::Backspace);
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value().as_list(),
        Some(&[UiValue::U64(1)][..])
    );
    assert!(qa.find(&ui.snapshot()).is_empty());
    ui.click(&design, true).unwrap();
    ui.pump_until_settled().unwrap();
    assert!(
        ui.base
            .state(control)
            .unwrap()
            .accepted_value()
            .as_list()
            .unwrap()
            .is_empty()
    );
    assert!(design.find(&ui.snapshot()).is_empty());
}

#[test]
fn tag_input_shows_selected_marks_and_all_story_results_at_double_text_scale() {
    let mut ui = high_contrast_story("@fret_ui/stories/app/tag_input.fret", (560.0, 420.0));
    let mut viewport = ViewportMetrics::new([560.0, 420.0]);
    viewport.root_font_size *= 2.0;
    ui.set_viewport(viewport);
    ui.tree.set_root_language(Direction::Rtl, None);
    let editor = part(&ui, "input");
    focus(&mut ui, editor);
    key(&mut ui, KeyCode::Arrow(NavDirection::Down));

    let control = control_for_part(&ui, editor);
    let popup = ui
        .base
        .state(control)
        .unwrap()
        .part(PartId("content"))
        .unwrap();
    assert!(ui.tree.is_painted(popup));
    let viewport = bounds(&ui, ui.tree.children(popup)[0]);
    let options: Vec<_> = ui
        .base
        .state(control)
        .unwrap()
        .parts()
        .iter()
        .filter(|binding| binding.owner.part == PartId("option"))
        .map(|binding| binding.node)
        .collect();
    assert_eq!(options.len(), 6);
    let mut marks = 0;
    for option in options {
        let semantics = ui.tree.semantic_node(option).unwrap();
        let caption = semantics.label.as_deref().unwrap();
        let selected = matches!(caption, "Design" | "QA");
        let [label, mark] = ui.tree.children(option) else {
            panic!("expected a caption and selection mark for {caption}");
        };
        assert_eq!(semantics.flags.contains(SemanticsFlags::SELECTED), selected);
        assert_eq!(
            ui.tree.style(*mark).unwrap().opacity,
            if selected { 1.0 } else { 0.0 },
            "checkmark for {caption}"
        );
        if selected {
            assert!(ui.tree.is_painted(*mark));
            marks += 1;
        }
        let row = bounds(&ui, option);
        assert!(contains(viewport, row), "result {caption} is clipped");
        assert!(contains(row, bounds(&ui, *label)), "{caption} is clipped");
    }
    assert_eq!(marks, 2);
}

#[test]
fn studio_vector_scrub_sweeps_vertically_across_channels() {
    let mut ui = story(
        "@fret_ui/stories/src/studio/vector_scrub.fret",
        (640.0, 320.0),
    );
    let controls = ["Position X", "Position Y", "Position Z"]
        .map(|label| control_for_part(&ui, unique(&ui, Finder::Label(label))));
    let handles = controls.map(|control| {
        let handle = ui
            .base
            .state(control)
            .unwrap()
            .part(PartId("handle"))
            .unwrap();
        bounds(&ui, handle)
    });
    let center = |rect: Rect| [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    let [start, middle, last] = handles.map(center);
    assert!(start[1] < middle[1] && middle[1] < last[1], "{handles:?}");
    let accepted = |ui: &FretTester| {
        controls.map(|control| {
            ui.base
                .state(control)
                .unwrap()
                .accepted_value()
                .as_f64()
                .unwrap()
        })
    };
    let before = accepted(&ui);
    let mouse = PointerId::Mouse;
    let primary = PointerButton::Primary;
    let x = start[0] + 10.0;
    ui.dispatch(PointerPhase::Down(primary).at(mouse, start));
    ui.dispatch(PointerPhase::Move([10.0, 0.0]).at(mouse, [x, start[1]]));
    ui.dispatch(PointerPhase::Move([0.0, last[1] - start[1]]).at(mouse, [x, last[1]]));
    ui.dispatch(PointerPhase::Up(primary).at(mouse, [x, last[1]]));
    ui.pump_until_settled().unwrap();
    let after = accepted(&ui);
    for (previous, updated) in before.into_iter().zip(after) {
        assert!(
            (updated - previous - 1.0).abs() < 1e-6,
            "{before:?} -> {after:?}"
        );
    }
}

#[test]
fn game_pause_modal_stays_inside_the_play_pane() {
    let mut ui = story("@fret_ui/stories/src/game/pause_menu.fret", (960.0, 360.0));
    let pane = keyed(&ui, "play-pane");
    let pause = keyed(&ui, "game-pause");
    let resume = keyed(&ui, "pause-resume");
    let opener = keyed(&ui, "pause-open");
    let adjacent = keyed(&ui, "adjacent-action");

    assert_eq!(
        ui.tree.portal_host(pause).unwrap().panel(),
        keyed(&ui, "game-pause-host")
    );
    assert_eq!(bounds(&ui, pause), bounds(&ui, pane));
    assert!(contains(bounds(&ui, pane), bounds(&ui, resume)));
    assert!(!ui.tree.set_focus_in(ui.root(), opener));
    ui.click(&Finder::Key("adjacent-action"), true).unwrap();
    ui.pump_until_settled().unwrap();
    assert_eq!(
        ui.tree.semantic_node(adjacent).unwrap().label.as_deref(),
        Some("Show guides")
    );
    ui.click(&Finder::Key("pause-resume"), true).unwrap();
    ui.pump_until_settled().unwrap();
    assert!(ui.tree.portal_host(pause).is_none());
    ui.click(&Finder::Key("pause-open"), true).unwrap();
    ui.pump_until_settled().unwrap();
    assert_eq!(bounds(&ui, keyed(&ui, "game-pause")), bounds(&ui, pane));
}

#[test]
fn game_pause_host_dimensions_limit_the_modal_input_scope() {
    let source = br#"@fret(1)

import { PauseMenuShell } from "@fret_ui/game/components/pause_menu_shell.fret"

action outside()

export component Scene() {
    stack(w: 100%, h: 100%) {
        button(key: "outside", w: 80px, h: 30px, offset_x: 360px, label: "Outside", anchor: .top_start) {
            on click => emit outside()
        }
        PauseMenuShell(host_width: 300px, host_height: 180px) {
            fill content {
                button(key: "covered", w: 80px, h: 30px, label: "Covered")
            }
            fill actions {
                button(key: "resume", w: 100px, h: 26px, label: "Resume")
            }
        }
    }
}
"#;
    let blueprint = crate::package_fixtures::fixture(std::str::from_utf8(source).unwrap());
    let mut ui = FretTester::mount(blueprint, "Scene", (480.0, 300.0), CONTROL_TAGS).unwrap();
    ui.pump_until_settled().unwrap();
    let host = keyed(&ui, "game-pause-host");
    let pause = keyed(&ui, "game-pause");
    assert_eq!(bounds(&ui, host), Rect::new(0.0, 0.0, 300.0, 180.0));
    assert_eq!(bounds(&ui, pause), bounds(&ui, host));
    assert!(contains(
        bounds(&ui, host),
        bounds(&ui, keyed(&ui, "game-pause-panel"))
    ));
    assert!(!ui.tree.set_focus_in(ui.root(), keyed(&ui, "covered")));
    ui.click(&Finder::Key("outside"), true).unwrap();
    assert!(
        matches!(ui.take_output().actions.as_slice(), [fret_core::UiAction::Trigger { action, .. }]
        if ui.store.action_interner().resolve(*action) == Some("outside"))
    );
}

#[test]
fn curtain_default_loading_text_meets_contrast() {
    let ui = story(
        "@fret_ui/stories/src/game/transition_curtain.fret",
        (640.0, 360.0),
    );
    let curtain = keyed(&ui, "game-curtain");
    let label = keyed(&ui, "game-curtain-loading");
    assert!(ui.tree.eligibility(label).is_painted());
    assert_eq!(bounds(&ui, curtain), Rect::new(0.0, 0.0, 640.0, 360.0));
    let text = ui.tree.style(label).unwrap().text_color;
    let surface = ui.tree.style(curtain).unwrap().background;
    let luminance = |color: Color| color.r * 0.2126 + color.g * 0.7152 + color.b * 0.0722;
    assert_eq!(surface, Color::from_srgb8(6, 11, 18, 255));
    assert_eq!(text.a, 1.0);
    assert!((luminance(text) + 0.05) / (luminance(surface) + 0.05) >= 4.5);
}

const INSPECTOR: &str = r#"

extern readonly selection: InspectorModel
extern readonly rows: List<InspectorRow>
extern readonly studio_model: StudioModel

action edit(StudioEditRequest) = "test.inspector-edit"

export component Fixture() {
    col(w: 100vw, h: 100vh, pad: 12px) {
        reflection_inspector &panel(model: selection, rows: rows, studio_model: studio_model, edit_request: "test.inspector-edit") {
            PropertyInspector(model: studio_model) @theme(apply: studio_dark) {
                on edit(value) => emit edit(value)
            }
        }
    }
}
"#;

struct SceneName;

impl UiReflect for SceneName {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Object"; "name" => "Name", FieldKind::String;))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        (path == "name").then(|| "Ắg".into())
    }

    fn set_field(&mut self, _: &str, _: UiValue) -> bool {
        false
    }
}

impl InspectorTargets for SceneName {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect> {
        (target.document == DocumentId(1) && target.target == TargetId(1)).then_some(self)
    }

    fn resolve_mut(&mut self, _: TargetRef) -> Option<&mut dyn UiReflect> {
        None
    }
}

#[test]
fn workbench_editors_preserve_full_glyph_ink_at_double_text_scale() {
    let blueprint = fixture(&format!(
        "@fret(1)\nimport {{ PropertyInspector, InspectorModel as StudioModel, InspectorEditRequest as StudioEditRequest, studio_dark }} from \"@fret_ui/studio\"\n{}{INSPECTOR}",
        inspector_model_types()
    ));
    let mut viewport = ViewportMetrics::new([440.0, 320.0]);
    let tags = [CONTROL_TAGS, &[ModelInspectorParts::TAG_SPEC]].concat();
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Fixture",
        viewport.size.into(),
        &tags,
        inspector_store(DocumentId(1), vec![TargetId(1)]),
    )
    .unwrap();
    ui.set_screen_overlay(true);
    let inspector = ui.mounted().unwrap().named_node("panel").unwrap();
    ui.with_mount(|tree, store, _, mount| {
        ModelInspectorParts::attach(tree, store, mount, inspector)
            .unwrap()
            .publish(
                &mut InspectorController::default(),
                &SceneName,
                tree,
                store,
                mount,
            )
            .unwrap();
    })
    .unwrap();
    ui.pump_until_settled().unwrap();
    let editor = unique(
        &ui,
        Finder::Role(SemanticsRole::TextInput).and(Finder::Label("Name")),
    );
    let original_height = bounds(&ui, editor).height;

    viewport.root_font_size *= 2.0;
    ui.set_viewport(viewport);
    focus(&mut ui, editor);
    assert!(bounds(&ui, editor).height > original_height);
    assert!(contains(
        bounds(&ui, part(&ui, "property")),
        bounds(&ui, editor)
    ));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Ắg");
    assert_editor_ink(&mut ui, editor, Color::from_srgb8(233, 61, 137, 255));

    let filter = part(&ui, "filter");
    focus(&mut ui, filter);
    assert!(ui.dispatch(InputEvent::TextCommit("Ắg".into())).consumed);
    ui.pump_until_settled().unwrap();
    assert!(
        matches!(ui.tree.text_content(filter), Some(fret_core::text::TextContent::Plain(text)) if text == "Ắg")
    );
    assert_editor_ink(&mut ui, filter, Color::from_srgb8(61, 137, 233, 255));
}

fn assert_editor_ink(ui: &mut FretTester, editor: NodeId, marker: Color) {
    ui.tree
        .node_mut(editor)
        .unwrap()
        .set_text_color(marker)
        .unwrap();
    ui.pump_until_settled().unwrap();
    let cell = bounds(ui, editor);
    let scale = ui.scale_factor();
    let list = ui.draw_list();
    let mut transforms = vec![Affine2d::IDENTITY];
    let mut clips = Vec::<Rect>::new();
    let mut outline = OutlinePath::default();
    let mut expected = "Ắg".chars();

    for cmd in list.commands() {
        let world = *transforms.last().unwrap();
        match cmd {
            DrawCmd::PushTransform(id) => {
                let [x, y, _, offset] = *list.transform(*id).unwrap();
                let local = Affine2d::from_cols([x[0], x[1]], [y[0], y[1]], [offset[0], offset[1]]);
                transforms.push(world.compose(local));
            }
            DrawCmd::PopTransform => {
                transforms.pop().unwrap();
            }
            DrawCmd::PushClip(shape) => {
                let clip = list
                    .resolve_clip(*shape, PixelSnap::new(scale, world))
                    .unwrap();
                clips.push(clip.coarse_bounds(world));
            }
            DrawCmd::PopClip => {
                clips.pop().unwrap();
            }
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start, count },
                color,
                offset,
                ..
            } if *color == marker => {
                assert!(!clips.is_empty(), "the input draws through a clip");
                for glyph in &list.glyphs()[*start as usize..(*start + *count) as usize] {
                    let ch = expected.next().expect("two editor glyphs");
                    let font = ui.glyph_font(glyph.key.font_id).unwrap();
                    let face =
                        FontRef::from_index(font.face.data.as_ref(), font.face.index).unwrap();
                    let id = face.charmap().map(ch).expect("missing glyph for char");
                    assert_eq!(id.to_u32(), u32::from(glyph.key.glyph_id), "glyph for {ch}");
                    let size = f32::from(glyph.key.size_px_q4) / 16.0;
                    let coords: Vec<_> = font
                        .normalized_coords
                        .iter()
                        .copied()
                        .map(NormalizedCoord::from_bits)
                        .collect();
                    outline.points.clear();
                    outline.verbs.clear();
                    face.outline_glyphs()
                        .get(id)
                        .unwrap()
                        .draw(
                            DrawSettings::unhinted(Size::new(size), LocationRef::new(&coords)),
                            &mut outline,
                        )
                        .unwrap();
                    let transform = font
                        .synthesis
                        .skew()
                        .map(|skew| Transform::skew(Angle::from_degrees(skew), Angle::ZERO));
                    let mut extent = path_bounds(
                        (outline.points.as_slice(), outline.verbs.as_slice()),
                        Fill::NonZero,
                        transform,
                    );
                    if font.synthesis.embolden() {
                        let pad = size / 32.0;
                        extent.min.x -= pad;
                        extent.min.y -= pad;
                        extent.max.x += pad;
                        extent.max.y += pad;
                    }
                    let ink = world.bounds(Rect::new(
                        glyph.x + offset[0] + extent.min.x / scale,
                        glyph.y + offset[1] - extent.max.y / scale,
                        extent.width() / scale,
                        extent.height() / scale,
                    ));
                    assert!(
                        contains(cell, ink),
                        "glyph {ch} ink {ink:?} escaped {cell:?}"
                    );
                    for clip in &clips {
                        assert!(
                            contains(*clip, ink),
                            "glyph {ch} ink {ink:?} intersects clip {clip:?}"
                        );
                    }
                }
            }
            _ => {}
        }
    }
    assert!(expected.next().is_none(), "editor must paint both glyphs");
}
