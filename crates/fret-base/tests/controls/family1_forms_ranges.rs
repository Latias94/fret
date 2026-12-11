use crate::fixture::{find_by_key, seed_externs};

use std::sync::{Arc, OnceLock};

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, ControlState, WriteOutcome,
    WriteRejection,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree,
    input::{PointerCapture, PointerPhase},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{CompiledModule, MountOptions, MountedBlueprint},
};

const FORM: &str = r#"
@fret(1)
extern off: Bool
extern locked: Bool
state title: String = "Origin"
action save() = "save"
export component Main() {
    form &form(key: "form") {
        on submit => emit save()
        col {
            fieldset &group(key: "group") {
                col {
                    field &field(key: "field", required: true) {
                        row as export part input {
                            text_input &title(
                                key: "title",
                                value <=> title using .blur,
                                w: 160px,
                                h: 32px,
                                select_all_on_focus: true,
                            )
                        }
                    }
                    field(key: "number-field", disabled: off) {
                        row as export part input {
                            drag_number &number(
                                key: "number",
                                default_value: 20,
                                min: 0,
                                max: 100,
                                allow_empty: true,
                                scrub_input: true,
                                read_only: locked,
                            ) {
                                row {
                                    text_input &entry(
                                        key: "entry",
                                        w: 100px,
                                        h: 32px,
                                        select_all_on_focus: true,
                                    ) as export part input
                                    row &grip(key: "grip", w: 30px, h: 32px, hit: .opaque) as export part handle
                                    button &less(key: "less", w: 24px, h: 32px) as export part decrease
                                    button &more(key: "more", w: 24px, h: 32px) as export part increase
                                }
                            }
                        }
                    }
                }
            }
            button &save(key: "save", value: "Save", w: 100px, h: 32px) as export part trigger
        }
    }
}
"#;

const RANGES: &str = r#"
@fret(1)
extern alternate: Bool
extern values: List<Number>?
component Split() wraps headless::SplitPane {
    row(key: "split", default_value: 0.6, w: 220px, h: 28px) {
        row as part first
        row(key: "divider", w: 8px, h: 28px) as part handle
        row as part second
    }
}
export component Main() {
    col(gap: 12px) {
        slider &slider(
            key: "slider",
            default_value: values,
            min: 0,
            max: 100,
            step: 1,
            large_step: 15,
            w: 240px,
            h: 28px,
        ) {
            row &track(key: "track", w: 240px, h: 24px) as export part track {
                row &low(key: "low", w: 10px, h: 12px, disabled: true) as export part thumb
                row &high(key: "high", w: 10px, h: 12px) as export part thumb
            }
        }
        Split()
        scroll_area &area(key: "area", w: 220px, h: 120px) {
            if !alternate {
                scroll_view(key: "old-view", axis: .both, w: 220px, h: 120px) as export part viewport {
                    row(w: 520px, h: 360px)
                }
            }
            if alternate {
                scroll_view(key: "new-view", axis: .both, w: 220px, h: 120px) as export part viewport {
                    row(w: 520px, h: 360px)
                }
            }
            row &horizontal(key: "horizontal", h: 10px) as export part horizontal_track {
                row &hthumb(key: "hthumb", h: 10px) as export part horizontal_thumb
            }
            row &vertical(key: "vertical", w: 12px) as export part vertical_track {
                row &vthumb(key: "vthumb", w: 12px) as export part vertical_thumb
            }
        }
    }
}
"#;

struct Ui {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

fn compiled_form() -> &'static Arc<CompiledModule> {
    static MODULE: OnceLock<Arc<CompiledModule>> = OnceLock::new();
    MODULE.get_or_init(|| {
        parse_blueprint(FORM)
            .unwrap()
            .compile(CONTROL_TAGS)
            .unwrap()
    })
}

impl Ui {
    fn new(source: &str) -> Self {
        Self::with_store(source, DataStore::new())
    }

    fn with_store(source: &str, mut store: DataStore) -> Self {
        seed_externs(
            &mut store,
            source,
            &[
                ("off", false.into()),
                ("locked", false.into()),
                ("alternate", false.into()),
                ("first_disabled", false.into()),
                ("later_disabled", true.into()),
                ("unit", "kg".into()),
                ("values", UiValue::Null),
                ("resized_width", UiValue::Null),
            ],
        );
        let mut base = BaseRuntime::default();
        let mut tree = UiTree::new();
        let program = if std::ptr::eq(source, FORM) {
            Arc::clone(compiled_form())
        } else {
            parse_blueprint(source)
                .unwrap()
                .compile(CONTROL_TAGS)
                .unwrap()
        };
        let options = MountOptions {
            track_changes: true,
            ..Default::default()
        };
        let mut mount = program
            .mount(&mut tree, &mut store, "Main", options)
            .unwrap();
        base.attach(&mut tree, &mut store, &mount).unwrap();
        let _ = mount.take_delta(&mut store);
        base.flush(&mut tree, &mut store, &mut mount).unwrap();
        let mut ui = Self {
            tree,
            store,
            base,
            mount,
            text: TextLayoutCache::new(),
        };
        ui.layout();
        ui
    }

    fn layout(&mut self) {
        for _ in 0..2 {
            self.tree.layout(
                LayoutPass::new(ViewportMetrics::new([320.0, 260.0]))
                    .with_text(&mut self.text, 1.0),
            );
            self.base.sync_range_layout(&mut self.tree);
        }
    }

    fn node(&self, key: &str) -> NodeId {
        find_by_key(&self.tree, &self.store, &self.mount, self.mount.root(), key).unwrap()
    }

    fn state(&self, key: &str) -> &ControlState {
        self.base
            .state(self.base.control(self.node(key)).unwrap())
            .unwrap()
    }

    fn set(&mut self, name: &str, value: UiValue) {
        let path = self.store.find_path(name).unwrap();
        self.set_path(path, value);
    }

    fn set_path(&mut self, path: fret_data::PathId, value: UiValue) {
        assert!(self.store.set(path, value));
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.layout();
    }

    fn dispatch(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn pointer(&mut self, phase: PointerPhase, id: PointerId, point: [f32; 2]) {
        self.dispatch(phase.at(id, point));
    }

    fn key(&mut self, key: KeyCode, shift: bool) {
        self.modified_key(
            key,
            Modifiers {
                shift,
                ..Default::default()
            },
        );
    }

    fn modified_key(&mut self, key: KeyCode, modifiers: Modifiers) {
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        });
    }

    fn center(&self, key: &str) -> [f32; 2] {
        crate::common::center(&self.tree, self.node(key))
    }

    fn focus(&mut self, key: &str) {
        let node = self.node(key);
        assert!(
            self.tree.set_focus_in(self.mount.root(), node),
            "{key}: {:?}, {:?}",
            self.tree.visual_bounds(node),
            self.tree.semantic_node(node)
        );
    }

    fn replace_text(&mut self, key: &str, text: &str) {
        self.focus(key);
        let node = self.node(key);
        self.tree.set_text_editing(node, true);
        let len = self
            .tree
            .text_edit(node)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        assert!(self.tree.set_text_selection_utf16(node, [0, len]));
        if text.is_empty() {
            self.key(KeyCode::Backspace, false);
        } else {
            self.dispatch(InputEvent::TextCommit(text.into()));
        }
    }

    fn submit(&mut self) -> bool {
        let target = self.node("save");
        self.base.handle(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            ControlInput {
                target,
                source: ChangeSource::Programmatic,
                seat: SeatId::PRIMARY,
                event: ControlEvent::Activate,
            },
        );
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
            .iter()
            .any(|action| matches!(action, UiAction::Trigger { .. }))
    }

    fn click_submit(&mut self) -> bool {
        let point = self.center("save");
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            self.pointer(phase, PointerId::Mouse, point);
        }
        self.store.publish_frame(&mut self.tree, []).unwrap().into_actions().collect::<Vec<_>>().iter().any(|action| {
            matches!(action, UiAction::Trigger { action, .. } if self.store.action_interner().resolve(*action) == Some("save"))
        })
    }
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    Press,
    Move(u8),
    Release,
    Cancel,
}

fn check_scrub(pointer: PointerId, surface: &str, ops: &[UiOp]) -> Result<(), &'static str> {
    let mut ui = Ui::new(FORM);
    let origin = ui.center(surface);
    let mut position = 0.0;
    let mut pressed = false;
    let mut scrubbing = false;
    let mut accepted = 20.0;
    let mut travel = 0.0;
    for &op in ops {
        match op {
            UiOp::Press if !pressed => {
                ui.pointer(PointerPhase::Down(PointerButton::Primary), pointer, origin);
                pressed = true;
                position = 0.0;
                travel = 0.0;
            }
            UiOp::Move(next) if pressed => {
                let next = f32::from(next);
                ui.pointer(
                    PointerPhase::Move([next - position, 0.0]),
                    pointer,
                    [origin[0] + next, origin[1]],
                );
                if scrubbing {
                    travel += f64::from(next - position);
                } else if next > ui.tree.gesture_slop(pointer) {
                    scrubbing = true;
                    travel = f64::from(next);
                }
                position = next;
            }
            UiOp::Release if pressed => {
                ui.pointer(
                    PointerPhase::Up(PointerButton::Primary),
                    pointer,
                    [origin[0] + position, origin[1]],
                );
                if scrubbing {
                    accepted = (accepted + travel).clamp(0.0, 100.0);
                }
                pressed = false;
                scrubbing = false;
            }
            UiOp::Cancel => {
                ui.dispatch(InputEvent::PointerCancel { id: pointer });
                pressed = false;
                scrubbing = false;
            }
            _ => {}
        }
        if ui.state("number").edit_key().is_some() != scrubbing {
            return Err("numeric transaction disagrees with device slop");
        }
        if ui
            .tree
            .pointer_capture(pointer)
            .is_some_and(|capture| capture.pointer_lock)
            != (scrubbing && pointer == PointerId::Mouse)
        {
            return Err("pointer lock disagrees with scrub state or device");
        }
        if ui.state("number").accepted_value().as_f64().or_else(|| {
            ui.state("number")
                .accepted_value()
                .as_i64()
                .map(|value| value as f64)
        }) != Some(accepted)
        {
            return Err("accepted value disagrees with completed gesture");
        }
    }
    Ok(())
}

#[test]
fn scrub_sequences_shrink_to_the_failing_operations() {
    use UiOp::{Cancel, Move, Press, Release};
    for pointer in [PointerId::Mouse, PointerId::Pen(1), PointerId::Touch(2)] {
        for surface in ["grip", "entry"] {
            for distance in 0..24 {
                let mut ops = vec![
                    Press,
                    Move(1),
                    Release,
                    Press,
                    Move(distance),
                    Cancel,
                    Cancel,
                    Release,
                    Press,
                    Move(distance),
                    Move(distance + 5),
                    Release,
                ];
                if let Err(reason) = check_scrub(pointer, surface, &ops) {
                    let mut index = 0;
                    while index < ops.len() {
                        let mut smaller = ops.clone();
                        smaller.remove(index);
                        if check_scrub(pointer, surface, &smaller) == Err(reason) {
                            ops = smaller;
                            index = 0;
                        } else {
                            index += 1;
                        }
                    }
                    panic!("{pointer:?} {surface}: {reason}, {ops:?}");
                }
            }
        }
    }
}

#[test]
fn number_press_blocks_steps_and_leaves_a_replacement_capture_intact() {
    let source = FORM
        .replace("extern locked", "extern unit: String\nextern locked")
        .replace("scrub_input: true,", "scrub_input: true, unit: unit,");
    let mut ui = Ui::new(&source);
    let pointer = PointerId::Mouse;
    let point = ui.center("grip");
    ui.focus("entry");
    ui.pointer(PointerPhase::Down(PointerButton::Primary), pointer, point);
    let token = ui.tree.controller_capture_token(pointer).unwrap();
    ui.key(KeyCode::Arrow(NavDirection::Up), false);
    ui.pointer(
        PointerPhase::Wheel([0.0, -1.0], Modifiers::default()),
        pointer,
        point,
    );
    assert_eq!(ui.state("number").accepted_value(), &UiValue::I64(20));
    assert!(ui.state("number").edit_key().is_none());
    assert_eq!(ui.tree.controller_capture_token(pointer), Some(token));

    let grip = ui.node("grip");
    assert!(ui.tree.capture_controller_edit_pointer(PointerCapture {
        id: pointer,
        target: grip,
        button: PointerButton::Primary,
        pointer_lock: false,
        cancel_on_escape: false,
    }));
    let replacement = ui.tree.controller_capture_token(pointer).unwrap();
    assert_ne!(replacement, token);
    ui.set("unit", "m".into());
    assert_eq!(ui.tree.controller_capture_token(pointer), Some(replacement));
    assert!(ui.state("number").edit_key().is_none());
    ui.pointer(
        PointerPhase::Move([12.0, 0.0]),
        pointer,
        [point[0] + 12.0, point[1]],
    );
    assert_eq!(ui.tree.controller_capture_token(pointer), Some(replacement));
    ui.pointer(PointerPhase::Up(PointerButton::Primary), pointer, point);
    assert_eq!(ui.state("number").accepted_value(), &UiValue::I64(20));
}

#[test]
fn numeric_modifiers_match_across_keys_wheel_and_scrub() {
    let source = FORM.replace(
        "scrub_input: true,",
        "scrub_input: true, wheel_adjust: true,",
    );
    let coarse = Modifiers {
        alt: true,
        ..Default::default()
    };
    let fine = Modifiers {
        shift: true,
        ..Default::default()
    };
    for (modifiers, scale) in [(coarse, 10.0), (fine, 0.1)] {
        let mut ui = Ui::new(&source);
        ui.focus("entry");
        ui.modified_key(KeyCode::Arrow(NavDirection::Up), modifiers);
        assert_eq!(
            ui.state("number").accepted_value().as_f64(),
            Some(20.0 + scale)
        );

        let mut ui = Ui::new(&source);
        let point = ui.center("grip");
        ui.pointer(
            PointerPhase::Wheel([0.0, -1.0], modifiers),
            PointerId::Mouse,
            point,
        );
        assert_eq!(
            ui.state("number").accepted_value().as_f64(),
            Some(20.0 + scale)
        );

        let mut ui = Ui::new(&source);
        let point = ui.center("grip");
        let distance = ui.tree.gesture_slop(PointerId::Mouse) + 1.0;
        ui.tree.set_input_modifiers(modifiers);
        ui.pointer(
            PointerPhase::Down(PointerButton::Primary),
            PointerId::Mouse,
            point,
        );
        ui.pointer(
            PointerPhase::Move([distance, 0.0]),
            PointerId::Mouse,
            [point[0] + distance, point[1]],
        );
        assert_eq!(
            ui.state("number").displayed_value().as_f64(),
            Some(20.0 + f64::from(distance) * scale)
        );
    }
}

#[test]
fn closing_a_wheel_adjusted_overlay_blocks_momentum_on_the_background_number() {
    use fret_core::{
        ScrollPhase,
        behaviors::{Layer, LayerKind},
        layout::{Length, Position},
    };

    let source = FORM.replace(
        "scrub_input: true,",
        "scrub_input: true, wheel_adjust: true,",
    );
    let mut ui = Ui::new(&source);
    let point = ui.center("grip");
    let popup = ui.tree.spawn(
        fret_core::NodeKind::Box,
        fret_core::NodeStyle::default().with(|style| {
            style.position = Position::Absolute;
            style.width = Length::Px(100.0);
            style.height = Length::Px(60.0);
            style.inset.start = Length::Px(point[0] - 15.0);
            style.inset.top = Length::Px(point[1] - 15.0);
        }),
    );
    let number = ui.node("number");
    let grip = ui.node("grip");
    let control = ui.base.control(number).unwrap();
    let root = ui.mount.root();
    let original_parent = ui.tree.parent(number).unwrap();
    ui.tree.append_child(popup, number).unwrap();
    ui.tree
        .open_layer(
            root,
            Layer::new(popup, LayerKind::Popover).with(|layer| {
                layer.dismiss_on_escape = true;
            }),
        )
        .unwrap();
    ui.layout();
    let rect = ui.tree.visual_bounds(grip).unwrap();
    let popup_point = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    ui.pointer(
        PointerPhase::TrackpadScroll([0.0, -1.0], Modifiers::default(), ScrollPhase::Started),
        PointerId::Mouse,
        popup_point,
    );
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value().as_f64(),
        Some(21.0)
    );
    // The same retained number is now in the main surface again.
    ui.modified_key(KeyCode::Escape, Modifiers::default());
    assert!(!ui.tree.layers().contains(popup));
    ui.tree.append_child(original_parent, number).unwrap();
    ui.layout();
    assert!(ui.tree.has_retired_wheel_gesture(root, PointerId::Mouse));
    ui.pointer(
        PointerPhase::TrackpadScroll([0.0, -1.0], Modifiers::default(), ScrollPhase::Moved),
        PointerId::Mouse,
        ui.center("grip"),
    );
    assert_eq!(ui.state("number").accepted_value().as_f64(), Some(21.0));
}

#[test]
fn releasing_snap_reanchors_linear_and_logarithmic_curves() {
    for logarithmic in [false, true] {
        let source = FORM
            .replace("extern off", "extern reading: Number\nextern off")
            .replace("default_value: 20", "value <=> reading")
            .replace("min: 0", "min: 1")
            .replace(
                "scrub_input: true,",
                &format!("scrub_input: true, snap_step: 10, log_scale: {logarithmic},"),
            );
        let mut store = DataStore::new();
        let reading = store.path("reading");
        assert!(store.set(reading, UiValue::F64(20.0)));
        let mut ui = Ui::with_store(&source, store);
        let point = ui.center("grip");
        let pointer = PointerId::Mouse;
        let button = PointerButton::Primary;
        ui.tree.set_input_modifiers(Modifiers {
            ctrl: true,
            ..Default::default()
        });
        ui.pointer(PointerPhase::Down(button), pointer, point);
        let distance = 7.0;
        let moved = [point[0] + distance, point[1]];
        ui.pointer(PointerPhase::Move([distance, 0.0]), pointer, moved);
        let snapped = ui.state("number").displayed_value().as_f64().unwrap();
        assert_eq!(snapped, 30.0);
        ui.tree.set_input_modifiers(Modifiers::default());
        ui.pointer(PointerPhase::Move([0.0, 0.0]), pointer, moved);
        assert_eq!(ui.state("number").displayed_value().as_f64(), Some(snapped));
        let next = [moved[0] + 1.0, moved[1]];
        ui.pointer(PointerPhase::Move([1.0, 0.0]), pointer, next);
        let expected = if logarithmic {
            (snapped.ln() + 100.0_f64.ln() / 99.0).exp()
        } else {
            snapped + 1.0
        };
        assert!((ui.state("number").displayed_value().as_f64().unwrap() - expected).abs() < 1e-10);
        ui.pointer(PointerPhase::Up(button), pointer, next);
        assert!(ui.store.publish_frame(&mut ui.tree, []).unwrap().into_actions().collect::<Vec<_>>().iter().any(|action| matches!(
            action,
            UiAction::SetPath { path, phase: EditPhase::Commit, mode, .. }
                if *path == reading && match mode {
                    EditMode::ScaleRatio(ratio) if logarithmic => (*ratio - expected / 20.0).abs() < 1e-10,
                    EditMode::RelativeDelta(delta) if !logarithmic => (*delta - (expected - 20.0)).abs() < 1e-10,
                    _ => false,
                }
        )));
    }
}

#[test]
fn only_a_short_handle_press_enters_edit_and_selects_all() {
    let source = FORM.replace("select_all_on_focus: true", "select_all_on_focus: false");
    let mut ui = Ui::new(&source);
    let point = ui.center("grip");
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let vertical = ui.tree.gesture_slop(pointer) + 1.0;
    ui.pointer(PointerPhase::Down(button), pointer, point);
    ui.pointer(
        PointerPhase::Move([0.0, vertical]),
        pointer,
        [point[0], point[1] + vertical],
    );
    assert!(ui.state("number").edit_key().is_none());
    assert!(!ui.tree.pointer_capture(pointer).unwrap().pointer_lock);
    ui.pointer(PointerPhase::Move([0.0, -vertical]), pointer, point);
    ui.pointer(PointerPhase::Up(button), pointer, point);
    let entry = ui.node("entry");
    assert!(!ui.tree.is_text_editing(entry));

    ui.pointer(PointerPhase::Down(button), pointer, point);
    ui.pointer(
        PointerPhase::Up(button),
        pointer,
        [point[0], point[1] + vertical],
    );
    assert!(!ui.tree.is_text_editing(entry));

    ui.pointer(PointerPhase::Down(button), pointer, point);
    ui.pointer(PointerPhase::Up(button), pointer, point);
    assert!(ui.tree.is_text_editing(entry));
    ui.dispatch(InputEvent::TextCommit("7".into()));
    ui.key(KeyCode::Enter, false);
    assert_eq!(ui.state("number").accepted_value().as_f64(), Some(7.0));
}

#[test]
fn touch_scrub_handle_and_shared_input_yield_vertical_pan() {
    let source =
        FORM.replace(
            "export component Main() {",
            r#"export component Main() {
    scroll_view &scroll(key: "scroll", axis: .y, w: 240px, h: 70px) {"#,
        )
        .replace(
            r#"form &form(key: "form")"#,
            r#"form &form(key: "form", h: 300px)"#,
        ) + "}\n";
    let mut ui = Ui::new(&source);
    let pointer = PointerId::Touch(1);
    let button = PointerButton::Primary;
    let scroll = ui.node("scroll");
    let entry = ui.node("entry");
    for part in ["grip", "entry"] {
        let point = ui.center(part);
        let moved = [point[0], point[1] - ui.tree.gesture_slop(pointer) - 6.0];
        ui.pointer(PointerPhase::Down(button), pointer, point);
        let editing_after_press = ui.tree.is_text_editing(entry);
        ui.pointer(
            PointerPhase::Move([0.0, moved[1] - point[1]]),
            pointer,
            moved,
        );
        assert!(ui.tree.scroll_offset(scroll)[1] > 0.0, "{part}");
        ui.pointer(PointerPhase::Up(button), pointer, moved);
        assert!(ui.state("number").edit_key().is_none());
        assert_eq!(ui.tree.is_text_editing(entry), editing_after_press);
        assert!(ui.tree.set_scroll_offset(scroll, [0.0; 2]));
        ui.layout();
    }
    let point = ui.center("grip");
    let distance = ui.tree.gesture_slop(pointer) + 1.0;
    ui.pointer(PointerPhase::Down(button), pointer, point);
    ui.pointer(
        PointerPhase::Move([2.0, 0.0]),
        pointer,
        [point[0] + 2.0, point[1]],
    );
    assert!(ui.state("number").edit_key().is_none());
    let moved = [point[0] + distance, point[1]];
    ui.pointer(PointerPhase::Move([distance - 2.0, 0.0]), pointer, moved);
    assert_eq!(
        ui.state("number").displayed_value().as_f64(),
        Some(20.0 + f64::from(distance))
    );
    ui.pointer(PointerPhase::Up(button), pointer, moved);
    assert_eq!(
        ui.state("number").accepted_value().as_f64(),
        Some(20.0 + f64::from(distance))
    );
    assert!(ui.state("number").edit_key().is_none());
}

#[test]
fn scrub_with_overflowing_travel_reaches_the_bound() {
    let speed = format!("{:.1}", 1e308_f64);
    let source = FORM.replace(
        "scrub_input: true,",
        &format!("scrub_input: true, drag_speed: {speed},"),
    );
    let mut ui = Ui::new(&source);
    let point = ui.center("grip");
    let pointer = PointerId::Mouse;
    let button = PointerButton::Primary;
    let distance = ui.tree.gesture_slop(pointer) + 1.0;
    ui.pointer(PointerPhase::Down(button), pointer, point);
    ui.pointer(
        PointerPhase::Move([distance, 0.0]),
        pointer,
        [point[0] + distance, point[1]],
    );
    assert_eq!(ui.state("number").displayed_value().as_f64(), Some(100.0));
    ui.pointer(PointerPhase::Move([-distance, 0.0]), pointer, point);
    assert_eq!(ui.state("number").displayed_value().as_f64(), Some(20.0));
}

#[test]
fn bound_steppers_do_not_offer_or_submit_an_edit() {
    for (value, blocked, arrow) in [
        (0, "less", NavDirection::Down),
        (100, "more", NavDirection::Up),
    ] {
        let mut ui =
            Ui::new(&FORM.replace("default_value: 20", &format!("default_value: {value}")));
        let node = ui.node(blocked);
        assert!(ui.tree.pseudo_state(node).contains(PseudoState::DISABLED));
        assert!(!ui.tree.semantic_action_allowed(
            ui.mount.root(),
            node,
            SemanticsActions::ACTIVATE
        ));
        let point = ui.center(blocked);
        ui.pointer(
            PointerPhase::Down(PointerButton::Primary),
            PointerId::Mouse,
            point,
        );
        ui.pointer(
            PointerPhase::Up(PointerButton::Primary),
            PointerId::Mouse,
            point,
        );
        ui.focus("entry");
        ui.key(KeyCode::Arrow(arrow), false);
        assert!(ui.state("number").edit_key().is_none());
        assert!(
            ui.store
                .publish_frame(&mut ui.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

fn controlled_number(value: i64) -> String {
    FORM.replace(
        "export component Main()",
        r#"action request(Number?) = "request"
component ControlledNumber() wraps headless::DragNumber {
    event change(Number?)
    drag_number(key: "number", value: CONTROLLED_VALUE,
        min: 0, max: 100, allow_empty: true, scrub_input: true, read_only: locked) {
        slot
    }
}
export component Main()"#,
    )
    .replace("CONTROLLED_VALUE", &value.to_string())
    .replace(
        r#"drag_number &number(
                                key: "number",
                                default_value: 20,
                                min: 0,
                                max: 100,
                                allow_empty: true,
                                scrub_input: true,
                                read_only: locked,
                            ) {"#,
        "ControlledNumber &number {\n                                on change(value) => emit request(value)",
    )
}

#[test]
fn click_and_arrow_submit_one_step_from_a_valid_text_draft() {
    let source = controlled_number(100);
    for click in [true, false] {
        let mut ui = Ui::new(&source);
        ui.replace_text("entry", "24");
        let key = ui.state("number").edit_key().unwrap();
        let [begin, live] = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap()
            .actions
            .try_into()
            .unwrap();
        assert_eq!(begin.edit_phase(), Some(EditPhase::Begin));
        assert_eq!(live.edit_phase(), Some(EditPhase::Live));
        assert_eq!(ui.base.edit_key_for_action(&begin.action), Some(key));
        assert_eq!(ui.base.edit_key_for_action(&live.action), Some(key));
        let actions = if click {
            let point = ui.center("more");
            ui.pointer(
                PointerPhase::Down(PointerButton::Primary),
                PointerId::Mouse,
                point,
            );
            let actions = ui
                .store
                .publish_frame(&mut ui.tree, [&mut ui.mount])
                .unwrap()
                .actions;
            ui.pointer(
                PointerPhase::Up(PointerButton::Primary),
                PointerId::Mouse,
                point,
            );
            assert!(
                ui.store
                    .publish_frame(&mut ui.tree, [])
                    .unwrap()
                    .actions
                    .is_empty()
            );
            actions
        } else {
            ui.key(KeyCode::Arrow(NavDirection::Up), false);
            ui.store
                .publish_frame(&mut ui.tree, [&mut ui.mount])
                .unwrap()
                .actions
        };
        let [commit] = actions.as_slice() else {
            panic!("expected one step commit, click={click}, got {actions:?}");
        };
        assert_eq!(commit.edit_phase(), Some(EditPhase::Commit));
        assert!(
            matches!(&commit.action, UiAction::Trigger { payload: Some(value), .. } if value.as_f64() == Some(25.0)),
            "click={click}, got {commit:?}"
        );
        assert_eq!(ui.state("number").edit_key(), Some(key));
    }
}

#[test]
fn mixed_number_exposes_numeric_actions_and_accepts_precomputed_results() {
    let mut ui = Ui::new(&FORM.replace("default_value: 20", "default_value: null"));
    let target = ui.node("entry");
    let surface = ui.mount.root();
    let sem = ui.tree.semantic_node(target).unwrap();
    let numeric = sem.numeric.unwrap();
    assert!(numeric.is_valid());
    assert_eq!([numeric.min, numeric.max], [0.0, 100.0]);
    assert_eq!(sem.properties.unwrap().valuetext.as_deref(), Some("Mixed"));
    for (action, numeric, expected) in [
        (SemanticsActions::INCREMENT, None, 1.0),
        (SemanticsActions::INCREMENT, Some(6.0), 6.0),
        (SemanticsActions::DECREMENT, Some(2.0), 2.0),
    ] {
        let semantics_id = ui.tree.semantics_id(target);
        assert!(
            ui.base
                .dispatch_semantic(
                    &mut ui.tree,
                    &mut ui.store,
                    surface,
                    SeatId::PRIMARY,
                    SemanticActionRequest {
                        target,
                        semantics_id,
                        action,
                        numeric
                    },
                )
                .is_some()
        );
        assert_eq!(ui.state("number").accepted_value().as_f64(), Some(expected));
    }
}

#[test]
fn form_blur_reset_and_disabled_draft_use_current_membership() {
    let mut ui = Ui::new(FORM);
    ui.replace_text("title", "Changed");
    ui.key(KeyCode::Enter, false);
    let title = ui
        .mount
        .write_binding(ui.node("title"), "value")
        .unwrap()
        .path;
    assert_eq!(ui.store.get(title), Some(&UiValue::from("Origin")));
    assert!(ui.tree.pending_actions().is_empty());
    ui.replace_text("title", "Origin");
    assert_eq!(ui.tree.state_attr(ui.node("field"), "data-dirty"), None);

    ui.replace_text("entry", "2 * pI");
    ui.key(KeyCode::Tab, false);
    assert_eq!(
        ui.state("number").accepted_value(),
        &UiValue::F64(std::f64::consts::TAU)
    );
    ui.replace_text("entry", "");
    ui.key(KeyCode::Enter, false);
    assert_eq!(ui.state("number").accepted_value(), &UiValue::Null);
    ui.replace_text("entry", "1 / 0");
    ui.set("locked", true.into());
    assert!(ui.state("number").edit_key().is_none());
    ui.set("locked", false.into());
    ui.replace_text("entry", "17");
    ui.set("off", true.into());
    assert!(ui.submit());

    let field = ui.base.control(ui.node("field")).unwrap();
    let validation = ui.base.begin_field_validation(&mut ui.tree, field).unwrap();
    let form = ui.base.control(ui.node("form")).unwrap();
    assert!(ui.base.reset_form(&mut ui.tree, form));
    assert!(!ui.base.resolve_field_validation(
        &mut ui.tree,
        validation,
        Err(WriteRejection {
            code: "late".into(),
            message: "Late result".into()
        })
    ));
    for key in ["field", "group", "form"] {
        for attr in ["data-dirty", "data-touched", "data-validating"] {
            assert_eq!(ui.tree.state_attr(ui.node(key), attr), None);
        }
    }
}

#[test]
fn blurred_invalid_number_blocks_submit_and_recovers_focus() {
    let mut ui = Ui::new(FORM);
    ui.replace_text("entry", "1 / 0");
    ui.key(KeyCode::Tab, false);
    assert_ne!(ui.tree.focused(), Some(ui.node("entry")));
    assert!(!ui.tree.is_text_editing(ui.node("entry")));
    assert!(ui.state("number").edit_key().is_none());
    assert_eq!(
        ui.tree
            .state_attr(ui.node("number-field"), "data-error-code"),
        Some("invalid-number")
    );
    assert!(!ui.click_submit());
    assert_eq!(ui.tree.focused(), Some(ui.node("entry")));
    assert_eq!(
        ui.tree
            .state_attr(ui.node("number-field"), "data-error-code"),
        Some("invalid-number")
    );
}

#[test]
fn host_rejection_after_number_blur_blocks_submit_and_recovers_focus() {
    let source = controlled_number(20);
    let mut ui = Ui::new(&source);
    ui.replace_text("entry", "24");
    ui.key(KeyCode::Tab, false);
    assert_ne!(ui.tree.focused(), Some(ui.node("entry")));
    let key = ui.state("number").edit_key().unwrap();
    assert!(!ui.click_submit());
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Rejected(WriteRejection {
            code: "locked".into(),
            message: "The number is locked".into(),
        })
    ));
    assert!(!ui.tree.is_text_editing(ui.node("entry")));
    assert!(ui.state("number").edit_key().is_none());
    assert!(!ui.click_submit());
    assert_eq!(ui.tree.focused(), Some(ui.node("entry")));
    assert_eq!(
        ui.tree
            .state_attr(ui.node("number-field"), "data-error-code"),
        Some("locked")
    );
}

#[test]
fn wrapped_field_text_owns_its_port_and_rebaselines_a_pristine_read() {
    let source = r#"
@fret(1)
state title: String = ""
action save() = "save"
export component Main() {
    form &form(key: "form") {
        on submit => emit save()
        field &field(key: "field", value <=> title using .change, required: true) {
            row as export part input {
                text_input &title(key: "title", w: 160px, h: 32px)
            }
        }
        button &save(key: "save", value: "Save", w: 100px, h: 32px) as export part trigger
    }
}
"#;
    let mut ui = Ui::new(source);
    let title = ui
        .mount
        .write_binding(ui.node("field"), "value")
        .unwrap()
        .path;
    ui.set_path(title, "Loaded".into());
    assert_eq!(ui.tree.state_attr(ui.node("field"), "data-dirty"), None);
    assert_eq!(
        ui.tree.text_edit(ui.node("title")).unwrap().draft(),
        "Loaded"
    );
    ui.replace_text("title", "Edited");
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.state("field").accepted_value(), &UiValue::from("Edited"));
    assert_eq!(
        ui.tree.state_attr(ui.node("field"), "data-dirty"),
        Some("true")
    );
    ui.replace_text("title", "Loaded");
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.tree.state_attr(ui.node("field"), "data-dirty"), None);
    ui.replace_text("title", "");
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert!(!ui.click_submit());
    assert_eq!(ui.tree.focused(), Some(ui.node("title")));
    assert_eq!(
        ui.tree.state_attr(ui.node("field"), "data-error-code"),
        Some("valueMissing")
    );
}

#[test]
fn disabling_a_wrapped_editor_rebinds_the_field_to_the_second_editor() {
    let source = r#"
@fret(1)
extern title: String = "title"
extern first_disabled: Bool
action save() = "save"
export component Main() {
    form {
        on submit => emit save()
        field &field(key: "field", required: true, value <=> title using .enter) {
            row as export part input {
                text_input &first(key: "first", w: 100px, h: 28px, disabled: first_disabled)
            }
            row as export part input {
                text_input &second(key: "second", w: 100px, h: 28px)
            }
        }
        button &save(key: "save", w: 100px, h: 28px) as export part trigger
    }
}
"#;
    let mut store = DataStore::new();
    let title = store.path("title");
    assert!(store.set(title, "Initial".into()));
    let mut ui = Ui::with_store(source, store);
    let first = ui.node("first");
    let second = ui.node("second");
    assert_eq!(ui.tree.text_edit(first).unwrap().draft(), "Initial");
    assert_eq!(ui.tree.text_edit(second).unwrap().draft(), "");
    let field = ui.base.control(ui.node("field")).unwrap();
    let validation = ui.base.begin_field_validation(&mut ui.tree, field).unwrap();

    ui.set("first_disabled", true.into());
    assert!(ui.tree.pseudo_state(first).contains(PseudoState::DISABLED));
    let rebound_text = ui.tree.text_edit(second).unwrap().draft().to_owned();
    let rebound_target = ui.tree.semantic_node(ui.node("field")).unwrap().controls;
    let validation_is_stale = !ui
        .base
        .resolve_field_validation(&mut ui.tree, validation, Ok(()));
    ui.replace_text("second", "Updated");
    ui.key(KeyCode::Enter, false);
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            tx,
            ..
        },
        UiAction::SetPath {
            phase: EditPhase::Live,
            tx: live_tx,
            ..
        },
        UiAction::SetPath {
            path,
            source,
            phase: EditPhase::Commit,
            tx: commit_tx,
            mode: EditMode::Absolute(value),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected a host write from the second editor, got {actions:?}");
    };
    assert_eq!(live_tx, tx);
    assert_eq!((*path, *source, *commit_tx), (title, ui.node("field"), *tx));
    assert_eq!(value.as_str(), Some("Updated"));
    assert!(ui.store.set(*path, value.clone()));
    assert_eq!(
        ui.store.get(title).and_then(UiValue::as_str),
        Some("Updated")
    );
    assert_eq!(rebound_text, "Initial");
    assert_eq!(rebound_target, [second]);
    assert!(validation_is_stale);
    let edit = ui.base.edit_key_for_action(&actions[2]).unwrap();
    let revision = ui.store.revision(title).unwrap();
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Accepted {
            canonical: value.clone(),
            revision
        },
    ));
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.state("field").accepted_value().as_str(), Some("Updated"));
    assert!(ui.submit());
}

#[test]
fn required_field_searches_every_input_wrapper_before_submitting() {
    let source = r#"
@fret(1)
action save() = "save"
export component Main() {
    form {
        on submit => emit save()
        field &field(key: "field", required: true) {
            row as export part input { FIRST_INPUT }
            row as export part input {
                text_input &editor(key: "editor", w: 100px, h: 28px)
            }
        }
        button &save(key: "save", w: 100px, h: 28px) as export part trigger
    }
}
"#;
    for first in [
        r#"text("Title")"#,
        r#"text_input(value: "Disabled", disabled: true, h: 28px)"#,
        r#"row(disabled: true) { text_input(value: "Disabled", h: 28px) }"#,
    ] {
        let mut ui = Ui::new(&source.replace("FIRST_INPUT", first));
        assert!(!ui.click_submit());
        assert_eq!(ui.tree.focused(), Some(ui.node("editor")));
        assert_eq!(
            ui.tree.state_attr(ui.node("field"), "data-error-code"),
            Some("valueMissing")
        );
    }
}

#[test]
fn deeply_nested_fields_find_the_first_disabled_and_enabled_targets() {
    use std::fmt::Write;
    use std::{sync::mpsc, thread, time::Duration};

    let (finished, result) = mpsc::channel();
    let worker = thread::spawn(move || {
        let depth = 28;
        let mut source = String::from(
            r#"
@fret(1)
extern later_disabled: Bool
action save() = "save"
export component Main() {
    form {
        on submit => emit save()
        field &owner(key: "field", required: true) {
            row as export part input { NestedFields0 }
            row as export part input {
                text_input(key: "enabled", disabled: later_disabled)
                text_input(key: "later-enabled", disabled: later_disabled)
            }
        }
        button(key: "save") as export part trigger
    }
}
"#,
        );
        // Component calls keep each source block within the nesting limit.
        for first in (0..depth).step_by(7) {
            writeln!(source, "component NestedFields{first}() {{").unwrap();
            let end = (first + 7).min(depth);
            source.push_str("field {\n");
            source.push_str(&"field as export part input {\n".repeat(end - first - 1));
            if end == depth {
                source.push_str(
                    r#"text_input(key: "disabled-leaf", disabled: true) as export part input
text_input(key: "later-disabled", disabled: true) as export part input
"#,
                );
            } else {
                writeln!(source, "row as export part input {{ NestedFields{end} }}").unwrap();
            }
            source.push_str(&"}\n".repeat(end - first + 1));
        }
        let mut ui = Ui::new(&source);
        let field = ui.node("field");
        assert_eq!(
            ui.tree.semantic_node(field).unwrap().controls,
            [ui.node("disabled-leaf")]
        );
        assert!(ui.submit());

        ui.set("later_disabled", false.into());
        assert_eq!(
            ui.tree.semantic_node(field).unwrap().controls,
            [ui.node("enabled")]
        );
        assert!(!ui.submit());
        assert_eq!(ui.tree.focused(), Some(ui.node("enabled")));
        assert_eq!(
            ui.tree.state_attr(field, "data-error-code"),
            Some("valueMissing")
        );
        finished.send(()).unwrap();
    });
    // Bound the exponential failure without tying the test to a microbenchmark.
    let result = result.recv_timeout(Duration::from_secs(5));
    if result == Err(mpsc::RecvTimeoutError::Timeout) {
        panic!("nested Field target resolution did not finish within 5 seconds");
    }
    worker.join().unwrap();
    result.unwrap();
}

#[test]
fn required_portaled_field_blocks_submit_under_a_disabled_structural_parent() {
    use fret_core::behaviors::{Layer, LayerKind, PortalClip, PortalModal};

    let mut ui = Ui::new(
        r#"
@fret(1)
action save() = "save"
export component Main() {
    form {
        on submit => emit save()
        row(key: "panel", w: 120px, h: 40px)
        row(key: "disabled-parent", disabled: true) {
            row(key: "popup") {
                field(key: "field", required: true) {
                    text_input(key: "editor", w: 100px, h: 28px) as export part input
                }
            }
        }
        button(key: "save", w: 100px, h: 28px) as export part trigger
    }
}
"#,
    );
    let surface = ui.mount.root();
    let popup = ui.node("popup");
    let disabled_parent = ui.node("disabled-parent");
    let editor = ui.node("editor");
    assert!(ui.tree.pseudo_state(editor).contains(PseudoState::DISABLED));
    let host = ui
        .tree
        .capture_portal_host(
            surface,
            ui.node("panel"),
            PortalClip::Surface,
            PortalModal::Local,
        )
        .unwrap();
    ui.tree
        .open_portal(
            host,
            Layer::new(popup, LayerKind::Persistent),
            None,
            None,
            SeatId::PRIMARY,
        )
        .unwrap();
    ui.layout();

    assert_eq!(ui.tree.parent(popup), Some(disabled_parent));
    assert!(
        ui.tree
            .pseudo_state(disabled_parent)
            .contains(PseudoState::DISABLED)
    );
    assert!(!ui.tree.pseudo_state(editor).contains(PseudoState::DISABLED));
    assert!(
        !ui.submit(),
        "an empty portaled required Field must block submit"
    );
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.tree.state_attr(ui.node("field"), "data-error-code"),
        Some("valueMissing")
    );
    ui.replace_text("editor", "Ready");
    assert!(ui.submit());
}

#[test]
fn split_with_no_measured_travel_exposes_a_fixed_domain_until_resized() {
    let mut ui = Ui::new(
        r#"
@fret(1)
state split_width: Int = 8
extern resized_width: Int?
export component Main() {
    split_pane &split(key: "split", w: (resized_width ?? split_width) * 1px, h: 28px, default_value: 0.6) {
        row as export part first
        row &divider(key: "divider", w: 8px) as export part handle
        row as export part second
    }
}
"#,
    );
    let divider = ui.node("divider");
    let semantic = ui.tree.semantic_node(divider).unwrap();
    let numeric = semantic.numeric.unwrap();
    assert_eq!(numeric.min, numeric.max);
    assert!(!semantic.actions.contains(SemanticsActions::SET_VALUE));
    ui.set("resized_width", 100.into());
    let semantic = ui.tree.semantic_node(divider).unwrap();
    let numeric = semantic.numeric.unwrap();
    assert_eq!([numeric.min, numeric.max, numeric.value], [0.0, 1.0, 0.6]);
    assert!(semantic.actions.contains(SemanticsActions::SET_VALUE));
}

#[test]
fn split_stays_collapsed_at_the_resized_minimum_and_restores_its_ratio() {
    let source = r#"
@fret(1)
state split_width: Int = 220
extern resized_width: Int?
export component Main() {
    split_pane &split(key: "split", w: (resized_width ?? split_width) * 1px, h: 28px, min_first: 44, default_value: 0.6) {
        row &first(key: "first") as export part first
        row &divider(key: "divider", w: 8px) as export part handle
        row as export part second
    }
}
"#;
    let mut ui = Ui::new(source);
    ui.focus("divider");
    ui.key(KeyCode::NumpadEnter, false);
    let collapsed = 44.0 / 212.0;
    assert_eq!(ui.state("split").accepted_value(), &UiValue::F64(collapsed));
    ui.set("resized_width", 310.into());
    ui.layout();
    let first = ui.tree.bounds(ui.node("first")).unwrap();
    assert!((first.width - 44.0).abs() < 0.1, "{first:?}");
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::NumpadEnter, Modifiers::default()),
        repeat: true,
    });
    assert_eq!(ui.state("split").accepted_value(), &UiValue::F64(collapsed));
    ui.key(KeyCode::NumpadEnter, false);
    assert_eq!(ui.state("split").accepted_value(), &UiValue::F64(0.6));
}

#[test]
fn ranges_pick_editable_thumb_restore_split_and_retire_old_viewport() {
    let mut ui = Ui::new(RANGES);
    ui.set("values", UiValue::List([20.0.into(), 80.0.into()].into()));
    let track = ui.tree.bounds(ui.node("track")).unwrap();
    let point = [track.x + track.width * 0.3, track.y + track.height / 2.0];
    ui.pointer(
        PointerPhase::Down(PointerButton::Primary),
        PointerId::Mouse,
        point,
    );
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        ui.node("high")
    );
    ui.pointer(
        PointerPhase::Up(PointerButton::Primary),
        PointerId::Mouse,
        point,
    );
    let before = ui.state("slider").accepted_value().as_list().unwrap()[1]
        .as_f64()
        .unwrap();
    ui.key(KeyCode::Arrow(NavDirection::Right), true);
    assert_eq!(
        ui.state("slider").accepted_value().as_list().unwrap()[1],
        UiValue::F64(before + 15.0)
    );

    ui.focus("divider");
    ui.key(KeyCode::Enter, false);
    assert_eq!(ui.state("split").accepted_value(), &UiValue::F64(0.0));
    ui.key(KeyCode::Enter, false);
    assert_eq!(ui.state("split").accepted_value(), &UiValue::F64(0.6));

    let horizontal = ui.tree.bounds(ui.node("horizontal")).unwrap();
    let vertical = ui.tree.bounds(ui.node("vertical")).unwrap();
    assert!(horizontal.x + horizontal.width <= vertical.x);
    assert!(vertical.y + vertical.height <= horizontal.y);
    let old = ui.node("old-view");
    assert!(ui.tree.set_scroll_offset(old, [0.0, 30.0]));
    ui.base.sync_range_layout(&mut ui.tree);
    let thumb = ui.node("vthumb");
    let point = ui.center("vthumb");
    ui.pointer(
        PointerPhase::Down(PointerButton::Primary),
        PointerId::Mouse,
        point,
    );
    ui.pointer(
        PointerPhase::Move([0.0, 15.0]),
        PointerId::Mouse,
        [point[0], point[1] + 15.0],
    );
    assert!(ui.tree.scroll_offset(old)[1] > 30.0);
    ui.set("alternate", true.into());
    assert_eq!(ui.node("vthumb"), thumb);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    let new = ui.node("new-view");
    assert!(ui.tree.set_scroll_offset(new, [5.0, 11.0]));
    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    ui.pointer(
        PointerPhase::Up(PointerButton::Primary),
        PointerId::Mouse,
        point,
    );
    assert_eq!(ui.tree.scroll_offset(new), [5.0, 11.0]);
}

#[test]
fn slider_swap_checks_the_solved_thumb_and_hands_off_focus_on_applied_receipt() {
    let source = r#"
@fret(1)
extern values: List<Number>?
action request(List<Number>?) = "request"
component ControlledSlider() wraps headless::Slider {
    event change(List<Number>?)
    slider(
        key: "slider",
        value: values,
        min: 0,
        max: 100,
        step: 1,
        collision: "swap",
        w: 240px,
        h: 28px,
    ) {
        row &track(key: "track", w: 240px, h: 24px) as export part track {
            row &low(key: "low", w: 10px, h: 12px) as export part thumb
            row &high(key: "high", w: 10px, h: 12px) as export part thumb
        }
    }
}
export component Main() {
    ControlledSlider &slider {
        on change(value) => emit request(value)
    }
}
"#;
    let initial = UiValue::List([UiValue::F64(30.0), UiValue::F64(40.0)].into());
    let set_value = |ui: &mut Ui| {
        let request = SemanticActionRequest::new(
            &ui.tree,
            ui.node("low"),
            SemanticsActions::SET_VALUE,
            Some(46.0),
        );
        ui.base.dispatch_semantic(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            SeatId::PRIMARY,
            request,
        )
    };

    let mut ui = Ui::new(&source.replace(r#"key: "high","#, r#"key: "high", disabled: true,"#));
    ui.set("values", initial.clone());
    ui.focus("low");
    assert!(set_value(&mut ui).is_none());
    assert_eq!(ui.state("slider").accepted_value(), &initial);

    let mut ui = Ui::new(source);
    ui.set("values", initial.clone());
    ui.focus("low");
    let key = set_value(&mut ui).unwrap();
    assert_eq!(ui.tree.focused(), Some(ui.node("low")));
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        key,
        WriteOutcome::Rejected(WriteRejection {
            code: "locked".into(),
            message: "The range is locked".into(),
        }),
    ));
    assert_eq!(ui.tree.focused(), Some(ui.node("low")));
    assert_eq!(ui.state("slider").accepted_value(), &initial);
    let point = ui.center("low");
    ui.pointer(
        PointerPhase::Down(PointerButton::Primary),
        PointerId::Mouse,
        point,
    );
    assert!(ui.tree.controller_capture_token(PointerId::Mouse).is_some());
    assert_ne!(ui.state("slider").edit_key(), Some(key));
    assert_eq!(ui.state("slider").draft_value(), Some(&initial));
    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });

    let canonical = UiValue::List([UiValue::F64(40.0), UiValue::F64(46.0)].into());
    for (focus_changed, focused) in [(false, "high"), (true, "low")] {
        let mut ui = Ui::new(source);
        ui.set("values", initial.clone());
        ui.focus("low");
        let key = set_value(&mut ui).unwrap();
        assert_eq!(ui.state("slider").draft_value(), Some(&canonical));
        if focus_changed {
            ui.focus("high");
            ui.focus("low");
        }
        assert_eq!(ui.tree.focused(), Some(ui.node("low")));
        assert!(ui.base.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            key,
            WriteOutcome::Accepted {
                canonical: canonical.clone(),
                revision: 20,
            }
        ));
        assert_eq!(ui.state("slider").accepted_value(), &canonical);
        assert_eq!(ui.tree.focused(), Some(ui.node(focused)));
    }

    let local = source
        .replace("value: values,", "default_value: values,")
        .replace("on change(value) => emit request(value)", "");
    let mut ui = Ui::new(&local);
    ui.set("values", initial.clone());
    ui.layout();
    let point = ui.center("low");
    ui.pointer(
        PointerPhase::Down(PointerButton::Primary),
        PointerId::Mouse,
        point,
    );
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        ui.node("low")
    );
    ui.pointer(
        PointerPhase::Move([75.0, 0.0]),
        PointerId::Mouse,
        [point[0] + 75.0, point[1]],
    );
    assert_eq!(ui.tree.focused(), Some(ui.node("low")));
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        ui.node("high")
    );
    assert!(ui.state("slider").edit_key().is_some());
    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    assert_eq!(ui.tree.focused(), Some(ui.node("low")));
    assert_eq!(ui.state("slider").accepted_value(), &initial);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
}
