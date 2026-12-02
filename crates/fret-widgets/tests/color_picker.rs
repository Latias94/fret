use std::{borrow::Cow, collections::HashMap};

use fret_core::{
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, PseudoState, UiTree, UiValue,
    input::{KeyCode, KeyStroke, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, FieldKind, UiBlueprint, UiReflect, UiSchema,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    fret_schema,
    patch::{MountOptions, MountedBlueprint},
};
use fret_render::{Color, DrawCmd, DrawList, MaterialId};
use fret_widgets::{
    BuiltInspector, EditHistory, InspectTarget, InspectorEdit, TargetId, WIDGET_TAGS, Widgets,
    color::{ColorPickerController, Hsv, format_hex, parse_hex},
};

const A: TargetId = TargetId(11);
const B: TargetId = TargetId(27);
const C: TargetId = TargetId(39);
const FIELD: &str = "tint";
const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 0.25);
const BLUE: Color = Color::from_linear(0.0, 0.0, 1.0, 0.75);

struct Object {
    tint: Color,
    writes: usize,
}

impl UiReflect for Object {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Object"; "tint" => "Tint", FieldKind::Color;))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        (path == FIELD).then_some(UiValue::Color(self.tint))
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        let UiValue::Color(color) = value else {
            return false;
        };
        if path != FIELD {
            return false;
        }
        self.writes += 1;
        self.tint = color;
        true
    }
}

struct Document(HashMap<TargetId, Object>);

impl InspectTarget for Document {
    fn resolve(&self, id: TargetId) -> Option<&dyn UiReflect> {
        self.0.get(&id).map(|object| object as &dyn UiReflect)
    }

    fn resolve_mut(&mut self, id: TargetId) -> Option<&mut dyn UiReflect> {
        self.0
            .get_mut(&id)
            .map(|object| object as &mut dyn UiReflect)
    }
}

fn studio() -> UiBlueprint {
    let mut roots = PackageRoots::new();
    roots.insert("@fret-ui/studio").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    let entry = "@fret-ui/studio/color-test.fret";
    for (uri, source) in [
        (
            "@fret-ui/studio/components/property_row.fret",
            &include_bytes!("../../../registries/fret-ui-studio/components/property_row.fret")[..],
        ),
        (
            "@fret-ui/studio/components/color_picker_popover.fret",
            &include_bytes!("../../../registries/fret-ui-studio/components/color_picker_popover.fret")[..],
        ),
        (
            "@fret-ui/studio/components/scrub_number.fret",
            &include_bytes!("../../../registries/fret-ui-studio/components/scrub_number.fret")[..],
        ),
        (
            "@fret-ui/studio/themes/light.fret",
            &include_bytes!("../../../registries/fret-ui-studio/themes/light.fret")[..],
        ),
        (
            entry,
            br##"import "components/color_picker_popover.fret"
                import "components/property_row.fret"
                import "themes/light.fret"
                template Main {
                    use ColorPickerPopover id=picker open="{picker_open}" sv_material="{picker_material}" {
                        slot trigger { button id=caller-trigger "Tint" width=60 height=24; }
                    }
                }
            "##.as_slice(),
        ),
    ] {
        provider.insert(uri, AssetBytes::Static(source)).unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new(entry).unwrap()).unwrap()
    else {
        panic!("the Studio picker should load from memory");
    };
    blueprint
}

struct Picker {
    tree: UiTree,
    store: DataStore,
    widgets: Widgets,
    mount: MountedBlueprint,
    controller: ColorPickerController,
    inspector: BuiltInspector,
    document: Document,
    history: EditHistory<InspectorEdit>,
}

impl Picker {
    fn new(ids: &[TargetId]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut widgets = Widgets::default();
        let document = Document(
            [(A, RED), (B, BLUE), (C, Color::WHITE)]
                .into_iter()
                .map(|(id, tint)| (id, Object { tint, writes: 0 }))
                .collect(),
        );
        let blueprint = studio();
        let inspector = BuiltInspector::from_targets(
            &mut tree,
            &mut store,
            &mut widgets,
            &document,
            ids,
            blueprint.clone(),
        )
        .unwrap();
        let open = store.path("picker_open");
        let material = store.path("picker_material");
        assert!(store.set(open, UiValue::Bool(false)));
        assert!(store.set(material, UiValue::I64(81)));
        let mount = blueprint
            .compile(WIDGET_TAGS)
            .unwrap()
            .mount(
                &mut tree,
                &mut store,
                "Main",
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let sv = tree.find_by_key(mount.root(), "color-picker-sv").unwrap();
        let controller = ColorPickerController::attach(&tree, &mount, sv).unwrap();
        let mut picker = Self {
            tree,
            store,
            widgets,
            mount,
            controller,
            inspector,
            document,
            history: EditHistory::default(),
        };
        assert!(picker.controller.refresh(
            &mut picker.store,
            &picker.inspector,
            &picker.document,
            FIELD
        ));
        assert!(picker.store.set(open, UiValue::Bool(true)));
        picker.flush();
        picker
    }

    fn flush(&mut self) {
        self.mount.flush(&mut self.tree, &mut self.store).unwrap();
        let delta = self.mount.take_delta(&mut self.store);
        self.widgets
            .sync_mount(&mut self.tree, &self.store, &self.mount, &delta);
        self.widgets.sync_store(&mut self.tree, &self.store);
        let layout = || LayoutPass::new(ViewportMetrics::new([640.0, 480.0]));
        self.tree.layout(layout());
        let _ = self.widgets.sync_layout(&mut self.tree);
        self.tree.layout(layout());
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        let mut response = self.widgets.dispatch(
            &mut self.tree,
            self.mount.root(),
            event.clone(),
            Default::default(),
        );
        self.controller
            .input(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.inspector,
                &mut self.document,
                &mut self.history,
                FIELD,
                &event,
                &mut response,
            )
            .unwrap();
        self.controller
            .drain_actions(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.inspector,
                &mut self.document,
                &mut self.history,
                FIELD,
            )
            .unwrap();
        let _ = self.store.drain_actions(&mut self.tree);
        self.flush();
        response
    }

    fn key(&mut self, key: KeyCode) {
        self.send(InputEvent::KeyDown {
            stroke: KeyStroke {
                physical_key: None,
                key,
                modifiers: Default::default(),
            },
            repeat: false,
        });
    }

    fn pointer(&mut self, phase: PointerPhase, xy: [f32; 2]) -> InputResponse {
        self.send(phase.at(PointerId::Mouse, xy))
    }

    fn center(&self) -> [f32; 2] {
        let rect = self.tree.visual_bounds(self.controller.sv()).unwrap();
        [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
    }

    fn tint_swatch(&self, shown: Color) -> NodeId {
        let mut nodes = vec![self.inspector.field_nodes[0].1];
        while let Some(node) = nodes.pop() {
            if self.tree.style(node).unwrap().background == shown {
                return node;
            }
            nodes.extend(self.tree.children(node));
        }
        panic!("expected a Tint swatch showing {shown:?}");
    }

    fn assert_tint_row(&self, swatch: NodeId, color: Color) {
        assert_eq!(self.tree.style(swatch).unwrap().background, color);
        assert_eq!(
            self.store.get(self.inspector.field_path(FIELD).unwrap()),
            Some(&UiValue::Color(color))
        );
        for (axis, value) in color.to_array().into_iter().enumerate() {
            assert_eq!(
                self.store
                    .get(self.inspector.axis_path(FIELD, axis).unwrap()),
                Some(&UiValue::F64(value.into()))
            );
        }
    }

    fn assert_alpha(&self, id: TargetId, baseline: Color, alpha: f32) {
        let color = self.document.0[&id].tint;
        assert_eq!(
            Color {
                a: baseline.a,
                ..color
            },
            baseline
        );
        assert!(
            (color.a - alpha).abs() < 1e-6,
            "alpha {} != {alpha}",
            color.a
        );
    }

    fn hex(&self) -> NodeId {
        self.tree
            .find_by_key(self.controller.panel(), "color-picker-hex")
            .unwrap()
    }

    fn draft_hex(&mut self, draft: &str) {
        let input = self.hex();
        self.tree.set_focus(None);
        self.tree.set_focus(Some(input));
        assert!(self.tree.is_text_editing(input));
        let length = self
            .tree
            .text_edit(input)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        let _ = self.tree.set_text_selection_utf16(input, [0, length]);
        self.send(InputEvent::TextCommit(draft.into()));
    }

    fn select(&mut self, ids: &[TargetId]) {
        self.inspector
            .set_selection(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
                &mut self.history,
                ids,
            )
            .unwrap();
        assert!(
            self.controller
                .refresh(&mut self.store, &self.inspector, &self.document, FIELD)
        );
        self.flush();
    }

    fn number_input(&self, channel: &str) -> NodeId {
        let instance = self.mount.instance(self.controller.sv()).unwrap();
        let path = self.mount.local_path(instance, channel).unwrap();
        let mut nodes = vec![self.controller.panel()];
        while let Some(node) = nodes.pop() {
            if self.mount.tag(node) == Some("drag_number")
                && self
                    .mount
                    .write_binding(node, "value")
                    .is_some_and(|binding| binding.path == path)
            {
                return self.tree.find_by_key(node, "input").unwrap();
            }
            nodes.extend(self.tree.children(node));
        }
        panic!("expected a number input for {channel}");
    }

    fn start_scrub(&mut self, channel: &str, travel: f32) -> [f32; 2] {
        let input = self.number_input(channel);
        let bounds = self.tree.visual_bounds(input).unwrap();
        let [x, y] = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        let dx = self.tree.gesture_slop(PointerId::Mouse) + travel;
        self.pointer(PointerPhase::Down(PointerButton::Primary), [x, y]);
        self.pointer(PointerPhase::Move([dx, 0.0]), [x + dx, y]);
        assert_eq!(
            self.tree.pointer_capture(PointerId::Mouse).unwrap().target,
            input
        );
        [x + dx, y]
    }
}

#[test]
fn converts_bounded_perceptual_hsv_and_srgb_hex() {
    assert_eq!(format_hex(Hsv::new(0.0, 0.5, 0.5).to_color(1.0)), "#804040");
    let green = parse_hex("#00800080").unwrap();
    assert!((green.g - 0.215_860_5).abs() < 1e-6);
    assert!((green.a - 128.0 / 255.0).abs() < 1e-6);
    assert_eq!(format_hex(green), "#00800080");
    assert_eq!(
        format_hex(Hsv::from_color(green).to_color(green.a)),
        "#00800080"
    );
    assert_eq!(
        Hsv::new(f32::NAN, -0.25, 1.25).components(),
        [0.0, 0.0, 1.0]
    );
    assert_eq!(
        Hsv::new(360.0, 1.0, 1.0).to_color(1.0),
        Color::from_srgb8(255, 0, 0, 255)
    );
    for text in ["#12GG45", "#0080008", "#❤fff", "invalid"] {
        assert_eq!(parse_hex(text), None, "{text}");
    }
}

#[test]
fn authored_sv_plane_has_integer_geometry_and_dynamic_material_hue() {
    let mut picker = Picker::new(&[B]);
    let material = picker
        .tree
        .find_by_key(picker.controller.sv(), "color-picker-sv-material")
        .unwrap();
    let box_ = picker.tree.visual_bounds(material).unwrap();
    assert!(box_.width > 0.0);
    assert_eq!(box_.width, box_.height);
    assert_eq!(
        [box_.x.fract(), box_.y.fract(), box_.width.fract()],
        [0.0; 3]
    );
    assert!(
        picker
            .tree
            .find_by_key(picker.mount.root(), "caller-trigger")
            .is_some()
    );

    let mut list = DrawList::new();
    extract_draw_list(
        &picker.tree,
        picker.mount.root(),
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.commands().iter().any(|command| matches!(command,
        DrawCmd::CustomMaterial { material: MaterialId(81), vertex_count: 4, payload, .. }
            if list.material_payload(*payload) == Some(240.0f32.to_le_bytes().as_slice())
    )));

    let track = picker
        .tree
        .find_by_key(picker.controller.panel(), "hue-track")
        .unwrap();
    let bounds = picker.tree.visual_bounds(track).unwrap();
    let point = [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ];
    picker.pointer(PointerPhase::Down(PointerButton::Primary), point);
    assert_eq!(picker.tree.visual_bounds(track), Some(bounds));
    picker.pointer(PointerPhase::Up(PointerButton::Primary), point);
    assert_eq!(
        picker.document.0[&B].tint,
        Color {
            r: 0.0,
            g: 1.0,
            ..BLUE
        }
    );
    assert_eq!(picker.history.undo_len(), 1);

    let path = picker.store.find_path("picker_material").unwrap();
    assert!(picker.store.set(path, UiValue::I64(82)));
    picker.flush();
    list.clear();
    extract_draw_list(
        &picker.tree,
        picker.mount.root(),
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert!(list.commands().iter().any(|command| matches!(command,
        DrawCmd::CustomMaterial { material: MaterialId(82), payload, .. }
            if list.material_payload(*payload) == Some(180.0f32.to_le_bytes().as_slice())
    )));
}

#[test]
fn sv_captures_outside_and_commits_one_document_edit() {
    let mut picker = Picker::new(&[A]);
    let swatch = picker.tint_swatch(RED);
    let point = picker.center();
    assert!(
        picker
            .pointer(PointerPhase::Down(PointerButton::Primary), point)
            .consumed
    );
    let preview = picker.document.0[&A].tint;
    assert_eq!(format_hex(Color { a: 1.0, ..preview }), "#804040");
    assert_eq!(preview.a, RED.a);
    picker.assert_tint_row(swatch, preview);
    let cursor = picker
        .tree
        .find_by_key(picker.controller.sv(), "color-picker-cursor")
        .unwrap();
    let cursor = picker.tree.visual_bounds(cursor).unwrap();
    assert_eq!(
        [
            cursor.x + cursor.width * 0.5,
            cursor.y + cursor.height * 0.5
        ],
        point
    );
    assert_eq!(picker.history.undo_len(), 0);
    assert_eq!(
        picker
            .tree
            .pointer_capture(PointerId::Mouse)
            .unwrap()
            .target,
        picker.controller.sv()
    );

    assert!(
        picker
            .pointer(PointerPhase::Up(PointerButton::Primary), [800.0, -10.0])
            .consumed
    );
    assert_eq!(picker.document.0[&A].tint, RED);
    picker.assert_tint_row(swatch, RED);
    assert_eq!(
        picker.history.undo_len(),
        0,
        "returning to the baseline is a no-op"
    );

    picker.pointer(PointerPhase::Down(PointerButton::Primary), point);
    picker.key(KeyCode::Escape);
    picker.assert_tint_row(swatch, RED);
    assert_eq!(picker.history.undo_len(), 0);

    picker.pointer(PointerPhase::Down(PointerButton::Primary), point);
    picker.pointer(PointerPhase::Up(PointerButton::Primary), [-10.0, point[1]]);
    let final_color = picker.document.0[&A].tint;
    assert_eq!(format_hex(final_color), "#80808040");
    picker.assert_tint_row(swatch, final_color);
    assert_eq!(picker.history.undo_len(), 1);
    assert!(picker.tree.pointer_capture(PointerId::Mouse).is_none());
    picker.select(&[C]);
    picker
        .inspector
        .close_targets(
            &mut picker.tree,
            &mut picker.store,
            &mut picker.widgets,
            &mut picker.document,
        )
        .unwrap();
    assert!(
        picker
            .history
            .undo(|edits| InspectorEdit::undo(edits, &mut picker.document))
    );
    assert_eq!(picker.document.0[&A].tint, RED);
    assert!(
        picker
            .history
            .redo(|edits| InspectorEdit::redo(edits, &mut picker.document))
    );
    assert_eq!(picker.document.0[&A].tint, final_color);
    assert_eq!(picker.document.0[&C].writes, 0);
}

#[test]
fn escape_and_reselection_restore_each_sv_baseline() {
    let mut picker = Picker::new(&[A, B]);
    let point = picker.center();
    picker.pointer(PointerPhase::Down(PointerButton::Primary), point);
    assert_ne!(picker.document.0[&B].tint, BLUE);
    picker.key(KeyCode::Escape);
    assert_eq!(
        (picker.document.0[&A].tint, picker.document.0[&B].tint),
        (RED, BLUE)
    );
    assert!(picker.tree.pointer_capture(PointerId::Mouse).is_none());

    picker.pointer(PointerPhase::Down(PointerButton::Primary), point);
    assert_ne!(picker.document.0[&A].tint, RED);
    picker.select(&[C]);
    assert_eq!(
        (picker.document.0[&A].tint, picker.document.0[&B].tint),
        (RED, BLUE)
    );
    picker.pointer(PointerPhase::Up(PointerButton::Primary), point);
    assert_eq!(picker.document.0[&C].writes, 0);
    assert_eq!(picker.history.undo_len(), 0);
}

#[test]
fn alpha_and_rgb_channels_preserve_each_targets_untouched_components() {
    let mut picker = Picker::new(&[A, B]);
    let alpha = picker.number_input("a");
    picker.tree.set_focus(Some(alpha));
    picker.key(KeyCode::Home);
    assert_eq!(picker.document.0[&A].tint, Color { a: 0.0, ..RED });
    assert_eq!(picker.document.0[&B].tint, Color { a: 0.0, ..BLUE });
    assert_eq!(picker.history.undo_len(), 1);

    let green = picker.number_input("g");
    picker.tree.set_focus(Some(green));
    picker.key(KeyCode::End);
    assert_eq!(
        picker.document.0[&A].tint,
        Color {
            g: 1.0,
            a: 0.0,
            ..RED
        }
    );
    assert_eq!(
        picker.document.0[&B].tint,
        Color {
            g: 1.0,
            a: 0.0,
            ..BLUE
        }
    );
    assert_eq!(picker.history.undo_len(), 2);

    picker.document.0.get_mut(&B).unwrap().tint.b = 0.5;
    assert!(
        picker
            .history
            .undo(|edits| InspectorEdit::undo(edits, &mut picker.document))
    );
    assert_eq!(
        picker.document.0[&B].tint,
        Color {
            a: 0.0,
            b: 0.5,
            ..BLUE
        }
    );
    assert!(
        picker
            .history
            .undo(|edits| InspectorEdit::undo(edits, &mut picker.document))
    );
    assert_eq!(picker.document.0[&B].tint, Color { b: 0.5, ..BLUE });
}

#[test]
fn mixed_alpha_pointer_scrub_clamps_each_baseline_and_commits_once() {
    let mut picker = Picker::new(&[A, B]);
    let path = picker.inspector.axis_path(FIELD, 3).unwrap();
    assert_eq!(picker.store.get(path), Some(&UiValue::Null));

    let [x, y] = picker.start_scrub("a", 35.0);
    picker.assert_alpha(A, RED, 0.6);
    assert_eq!(picker.document.0[&B].tint, Color { a: 1.0, ..BLUE });
    assert_eq!(picker.history.undo_len(), 0);

    picker.pointer(PointerPhase::Move([-20.0, 0.0]), [x - 20.0, y]);
    picker.assert_alpha(A, RED, 0.4);
    picker.assert_alpha(B, BLUE, 0.9);
    assert!(
        picker
            .pointer(PointerPhase::Up(PointerButton::Primary), [800.0, y])
            .consumed
    );
    picker.assert_alpha(A, RED, 0.4);
    picker.assert_alpha(B, BLUE, 0.9);
    assert_eq!(picker.history.undo_len(), 1);
    assert_eq!(picker.store.get(path), Some(&UiValue::Null));
    assert!(
        picker
            .history
            .undo(|edits| InspectorEdit::undo(edits, &mut picker.document))
    );
    assert_eq!(
        [picker.document.0[&A].tint, picker.document.0[&B].tint],
        [RED, BLUE]
    );
}

#[test]
fn tint_row_clears_its_preview_swatch_when_cancel_restores_mixed_alpha() {
    let mut picker = Picker::new(&[A, B]);
    let second = Color { a: BLUE.a, ..RED };
    picker.document.0.get_mut(&B).unwrap().tint = second;
    picker.select(&[A, B]);
    let row = picker.inspector.field_nodes[0].1;
    assert!(picker.tree.find_by_key(row, "mixed").is_some());

    picker.start_scrub("a", 85.0);
    let preview = Color { a: 1.0, ..RED };
    let swatch = picker.tint_swatch(preview);
    picker.assert_tint_row(swatch, preview);
    assert!(picker.tree.find_by_key(row, "mixed").is_none());

    picker.key(KeyCode::Escape);
    assert_eq!(
        [picker.document.0[&A].tint, picker.document.0[&B].tint],
        [RED, second]
    );
    assert_eq!(
        picker.tree.style(swatch).unwrap().background,
        Color::TRANSPARENT
    );
    let alpha = picker.inspector.axis_path(FIELD, 3).unwrap();
    assert_eq!(picker.store.get(alpha), Some(&UiValue::Null));
    assert!(picker.tree.find_by_key(row, "mixed").is_some());
    assert_eq!(picker.history.undo_len(), 0);
}

#[test]
fn hsv_hints_survive_reselection_and_a_cancelled_hue_preview() {
    let mut picker = Picker::new(&[A, B]);
    picker.tree.set_focus(Some(picker.number_input("s")));
    picker.key(KeyCode::Home);
    assert_eq!(
        picker.document.0[&A].tint,
        Color {
            a: RED.a,
            ..Color::WHITE
        }
    );
    assert_eq!(
        picker.document.0[&B].tint,
        Color {
            a: BLUE.a,
            ..Color::WHITE
        }
    );

    picker.select(&[C]);
    picker.select(&[B, A]);
    let instance = picker.mount.instance(picker.controller.sv()).unwrap();
    let plane_hue = picker.mount.local_path(instance, "plane_hue").unwrap();
    assert_eq!(picker.store.get(plane_hue), Some(&UiValue::F64(240.0)));
    picker.start_scrub("h", 30.0);
    assert_eq!(picker.store.get(plane_hue), Some(&UiValue::F64(270.0)));
    picker.key(KeyCode::Escape);
    assert_eq!(picker.store.get(plane_hue), Some(&UiValue::F64(240.0)));
    assert_eq!(picker.history.undo_len(), 1);

    picker.tree.set_focus(Some(picker.number_input("s")));
    picker.key(KeyCode::End);
    assert_eq!(
        [picker.document.0[&A].tint, picker.document.0[&B].tint],
        [RED, BLUE]
    );
    assert_eq!(picker.history.undo_len(), 2);
    assert_eq!(picker.document.0[&C].writes, 0);
}

#[test]
fn hsv_edits_remember_each_targets_saturation_at_zero_value() {
    let mut picker = Picker::new(&[A, B]);
    let red = Hsv::new(0.0, 0.375, 1.0).to_color(RED.a);
    let blue = Hsv::new(240.0, 0.875, 1.0).to_color(BLUE.a);
    picker.document.0.get_mut(&A).unwrap().tint = red;
    picker.document.0.get_mut(&B).unwrap().tint = blue;
    picker.select(&[A, B]);

    let value = picker.number_input("v");
    picker.tree.set_focus(Some(value));
    picker.key(KeyCode::Home);
    assert_eq!(
        picker.document.0[&A].tint,
        Color {
            a: RED.a,
            ..Color::BLACK
        }
    );
    assert_eq!(
        picker.document.0[&B].tint,
        Color {
            a: BLUE.a,
            ..Color::BLACK
        }
    );
    picker.key(KeyCode::End);
    assert_eq!(format_hex(picker.document.0[&A].tint), format_hex(red));
    assert_eq!(format_hex(picker.document.0[&B].tint), format_hex(blue));
    assert_eq!(picker.history.undo_len(), 2);
}

#[test]
fn typed_channel_preview_and_commit_agree_at_f32_precision() {
    let mut picker = Picker::new(&[A, B]);
    let green = picker.number_input("g");
    picker.tree.set_focus(Some(green));
    picker.key(KeyCode::Enter);
    assert!(picker.tree.is_text_editing(green));
    let length = picker.tree.text_edit(green).unwrap().draft().len();
    let _ = picker.tree.set_text_selection_utf16(green, [0, length]);
    picker.send(InputEvent::TextCommit("0.37".into()));
    assert_eq!(picker.history.undo_len(), 0);
    let expected = Color::from_srgb(0.0, 0.37, 0.0, 1.0).g;
    assert_eq!(picker.document.0[&A].tint, Color { g: expected, ..RED });
    assert!(
        !picker
            .tree
            .pseudo_state(green)
            .contains(PseudoState::INVALID)
    );
    picker.key(KeyCode::Enter);
    assert_eq!(
        picker.document.0[&B].tint,
        Color {
            g: expected,
            ..BLUE
        }
    );
    assert_eq!(picker.history.undo_len(), 1);
}

#[test]
fn hex_is_a_non_destructive_draft_until_valid_enter() {
    let mut picker = Picker::new(&[A, B]);
    let row = picker.inspector.field_nodes[0].1;
    assert!(picker.tree.find_by_key(row, "mixed").is_some());
    picker.draft_hex("#GGGGGG");
    assert!(
        picker
            .tree
            .pseudo_state(picker.hex())
            .contains(PseudoState::INVALID)
    );
    assert_eq!(
        picker.tree.text_edit(picker.hex()).unwrap().draft(),
        "#GGGGGG"
    );
    picker.key(KeyCode::Escape);
    assert_eq!(
        (picker.document.0[&A].writes, picker.document.0[&B].writes),
        (0, 0)
    );
    assert_eq!(picker.history.undo_len(), 0);
    assert!(
        !picker
            .tree
            .pseudo_state(picker.hex())
            .contains(PseudoState::INVALID)
    );

    picker.draft_hex("#12345");
    picker.key(KeyCode::Enter);
    assert!(
        picker
            .tree
            .pseudo_state(picker.hex())
            .contains(PseudoState::INVALID)
    );
    assert_eq!(
        picker.tree.text_edit(picker.hex()).unwrap().draft(),
        "#12345"
    );
    assert_eq!(
        (picker.document.0[&A].writes, picker.document.0[&B].writes),
        (0, 0)
    );

    picker.draft_hex("#00800080");
    picker.key(KeyCode::Enter);
    for id in [A, B] {
        assert_eq!(format_hex(picker.document.0[&id].tint), "#00800080");
        assert_eq!(picker.document.0[&id].writes, 1);
    }
    assert_eq!(picker.history.undo_len(), 1);
    assert!(picker.tree.find_by_key(row, "mixed").is_none());
    picker.assert_tint_row(
        picker.tint_swatch(parse_hex("#00800080").unwrap()),
        parse_hex("#00800080").unwrap(),
    );
}
