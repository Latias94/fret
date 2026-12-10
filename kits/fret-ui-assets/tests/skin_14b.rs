#![forbid(unsafe_code)]

use std::borrow::Cow;

use fret_base::{CONTROL_TAGS, PartId};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, NodeKind, PointerButton, PointerId,
    SeatId,
    input::PointerPhase,
    layout::{Direction, ViewportMetrics},
    semantics::{SemanticsFlags, SemanticsRole},
};
use fret_data::{
    FieldKind, UiReflect, UiSchema, UiValue,
    asset::{
        AssetBytes, AssetProvider, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    fret_schema,
};
use fret_inspector::{
    DocumentId, InspectorController, InspectorTargets, ModelInspectorParts, TargetId, TargetRef,
    color::ColorPickerParts,
};
use fret_render::{Affine2d, Color, DrawCmd, GlyphRunSource, PixelSnap, Rect};
use fret_test::{Finder, FretTester};
use fret_ui_assets::BuiltinAssetProvider;
use swash::{
    FontRef,
    scale::ScaleContext,
    zeno::{Angle, Transform},
};

fn story(path: &str, size: (f32, f32)) -> FretTester {
    let mut assets = BuiltinAssetProvider::new();
    let uri = assets.package_roots().resolve(path).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("embedded story {uri} must load synchronously");
    };
    let mut ui =
        FretTester::mount(blueprint, "Story", size, &fret_tooling::standard_tags()).unwrap();
    ui.pump_until_settled().unwrap();
    ui
}

fn keyed(ui: &FretTester, key: &str) -> NodeId {
    ui.tree.find_by_key(ui.root(), key).unwrap()
}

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
    let mut ui = story("@fret-ui/stories/app/pin_input.fret", (560.0, 544.0));
    ui.tree.set_root_language(Direction::Rtl, None);
    let mut viewport = ViewportMetrics::new([560.0, 544.0]);
    viewport.root_font_size *= 2.0;
    ui.set_viewport(viewport);
    ui.with_mount(|tree, store, _, mount| mount.set_themes(tree, store, ["high_contrast".into()]))
        .unwrap()
        .unwrap();
    let sample = keyed(&ui, "sample-code");
    let pin = ui.tree.find_by_key(sample, "pin").unwrap();
    let editor = ui.tree.find_by_key(pin, "pin_editor").unwrap();
    let control = ui.base.control(pin).unwrap();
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
    let separator = ui.tree.find_by_key(pin, "pin_separator").unwrap();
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
    let frame = ui.tree.style(pin).unwrap().decoration.unwrap();
    assert!(frame.ring_width > 0.0 && frame.ring_color.a > 0.0);
    let surface = Rect::new(0.0, 0.0, viewport.size[0], viewport.size[1]);
    for key in ["sample-code", "invalid-code", "disabled-code"] {
        assert!(
            contains(surface, bounds(&ui, keyed(&ui, key))),
            "{key} should fit at 2×"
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
    let invalid = ui
        .tree
        .find_by_key(keyed(&ui, "invalid-code"), "pin_editor")
        .unwrap();
    let disabled = ui
        .tree
        .find_by_key(keyed(&ui, "disabled-code"), "pin_editor")
        .unwrap();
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
    let mut ui = story("@fret-ui/stories/app/tag_input.fret", (560.0, 420.0));
    let control = ui.base.control(keyed(&ui, "tags")).unwrap();
    let editor = keyed(&ui, "tag_query");
    let design = Finder::Label("Remove Design").and(Finder::Role(SemanticsRole::Button));
    let qa = Finder::Label("Remove QA").and(Finder::Role(SemanticsRole::Button));
    assert_eq!(design.find(&ui.snapshot()).len(), 1);
    assert_eq!(qa.find(&ui.snapshot()).len(), 1);
    focus(&mut ui, editor);
    key(&mut ui, KeyCode::Backspace);
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value().as_list(),
        Some(&[UiValue::from("Design")][..])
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
    let mut ui = story("@fret-ui/stories/app/tag_input.fret", (560.0, 420.0));
    let mut viewport = ViewportMetrics::new([560.0, 420.0]);
    viewport.root_font_size *= 2.0;
    ui.set_viewport(viewport);
    ui.tree.set_root_language(Direction::Rtl, None);
    ui.with_mount(|tree, store, _, mount| mount.set_themes(tree, store, ["high_contrast".into()]))
        .unwrap()
        .unwrap();
    let editor = keyed(&ui, "tag_query");
    focus(&mut ui, editor);
    key(&mut ui, KeyCode::Arrow(NavDirection::Down));

    let popup = keyed(&ui, "tag_results");
    assert!(ui.tree.is_painted(popup));
    let viewport = bounds(&ui, ui.tree.children(popup)[0]);
    let control = ui.base.control(keyed(&ui, "tags")).unwrap();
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
    let mut ui = story("@fret-ui/stories/studio/vector_scrub.fret", (640.0, 320.0));
    let axes = keyed(&ui, "axes");
    let [x, y, z] = ui.tree.children(axes) else {
        panic!("expected three sibling scrub controls");
    };
    let controls = [*x, *y, *z].map(|node| ui.base.control(node).unwrap());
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
    let mut ui = story("@fret-ui/stories/game/pause_menu.fret", (960.0, 360.0));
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
    assert_eq!(bounds(&ui, pause), bounds(&ui, pane));
}

#[test]
fn game_pause_host_dimensions_limit_the_modal_input_scope() {
    let source = br#"@fret(1)
import "@fret-ui/game/components/pause_menu_shell.fret"
action outside()
export template Scene {
    box {
        width: 100%
        height: 100%
        button { key: "outside"; width: 80px; height: 30px; position: "absolute"; inset-left: 360px; label: "Outside"; on click => emit outside() }
        PauseMenuShell(host_width: 300px, host_height: 180px) {
            slot content { button { key: "covered"; width: 80px; height: 30px; label: "Covered" } }
            slot actions { button { key: "resume"; width: 100px; height: 26px; label: "Resume" } }
        }
    }
}
"#;
    let mut memory = MemoryAssetProvider::default();
    memory
        .insert("pause.fret", AssetBytes::Static(source))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, BuiltinAssetProvider::new()).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(
        &mut assets,
        &fret_data::asset::AssetUri::new("pause.fret").unwrap(),
    )
    .unwrap() else {
        panic!("expected the pause fixture to load");
    };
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
        "@fret-ui/stories/game/transition_curtain.fret",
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

const INSPECTOR: &[u8] = br#"@fret(1)
import "@fret-ui/studio/components/workbench_inspector.fret"
import "@fret-ui/studio/themes/dark.fret"
action edit(InspectorEditRequest) = "test.inspector-edit"

template Fixture {
    col {
        width: 100vw
        height: 100vh
        padding: 12px
        PropertyInspector(model: { document: 1u64, targets: [1u64] }, edit_request: edit)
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
    let builtin = BuiltinAssetProvider::new();
    let uri = builtin
        .package_roots()
        .resolve("inspector-scale.fret")
        .unwrap();
    let mut memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    memory
        .insert(uri.as_str(), AssetBytes::Static(INSPECTOR))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, builtin).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("inspector fixture must load synchronously");
    };
    let mut viewport = ViewportMetrics::new([440.0, 320.0]);
    let tags = [
        CONTROL_TAGS,
        &[
            ModelInspectorParts::TAG_SPEC,
            ColorPickerParts::tag("hdr_color_picker"),
        ],
    ]
    .concat();
    let mut ui = FretTester::mount(blueprint, "Fixture", viewport.size.into(), &tags).unwrap();
    ui.set_screen_overlay(true);
    let inspector = keyed(&ui, "property-inspector");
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
    let editor = keyed(&ui, "inspector-text");
    let original_height = bounds(&ui, editor).height;

    viewport.root_font_size *= 2.0;
    ui.set_viewport(viewport);
    focus(&mut ui, editor);
    assert!(bounds(&ui, editor).height > original_height);
    assert!(contains(
        bounds(&ui, keyed(&ui, "property")),
        bounds(&ui, editor)
    ));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Ắg");
    assert_editor_ink(&mut ui, editor, Color::from_srgb8(233, 61, 137, 255));

    let filter = keyed(&ui, "inspector-filter");
    focus(&mut ui, filter);
    assert!(ui.dispatch(InputEvent::TextCommit("Ắg".into())).consumed);
    ui.pump_until_settled().unwrap();
    assert!(matches!(ui.tree.kind(filter), Some(NodeKind::Text(text)) if text.as_str() == "Ắg"));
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
    let mut outlines = ScaleContext::new();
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
                        FontRef::from_index(font.face.data.as_ref(), font.face.index as usize)
                            .unwrap();
                    let id = face.charmap().map(ch);
                    assert_ne!(id, 0, "missing glyph for {ch}");
                    assert_eq!(id, glyph.key.glyph_id, "glyph for {ch}");
                    let size = f32::from(glyph.key.size_px_q4) / 16.0;
                    let mut outline = outlines
                        .builder(face)
                        .size(size)
                        .normalized_coords(font.normalized_coords.iter())
                        .build()
                        .scale_outline(id)
                        .unwrap();
                    if font.synthesis.embolden() {
                        outline.embolden(size / 32.0, size / 32.0);
                    }
                    if let Some(skew) = font.synthesis.skew() {
                        outline.transform(&Transform::skew(Angle::from_degrees(skew), Angle::ZERO));
                    }
                    let extent = outline.bounds();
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
