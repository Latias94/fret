use std::time::Duration;

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlAttachErrorKind, ControlState, PartId, WriteOutcome,
};
use fret_core::{
    EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId,
    PointerButton, PointerId, PseudoState, ScrollPhase, SeatId, UiAction, UiTree,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{Orientation, SemanticActionRequest, SemanticsActions, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};

const SLIDER: &str = r#"
template Orrery {
    box id=case width=320 height=110 {
        slider id=beam class=calibrated bind:value="{channels}" min=0 max=100 step=5 collision=@COLLISION@ min-steps-between-values=2 width=300 height=40 {
            box id=bracket width=300 height=40 {
                box id=groove part=track width=300 height=24 {
                    box id=band part=fill pointer-filter=ignore-tree
                    box id=peg-a part=thumb width=12 height=18 aria-label="First collar"
                    box id=peg-b part=thumb width=12 height=18 aria-label="Second collar"
                    box id=peg-c part=thumb width=12 height=18 aria-label="Third collar"
                }
            }
        }
    }
}
"#;

const SPLIT: &str = r#"
template Orrery {
    box id=case width=320 height=110 {
        split_pane id=hinge default-value=0.5 reset-ratio=0.6 min-first=90 min-second=60 max-second=210 width=310 height=90 {
            box id=bay-west part=first { box id=wheel-set width=70 height=22; }
            box id=spindle part=handle class=divider width=10 aria-label="Resize bays"
            box id=bay-east part=second { box id=drive width=36 height=16; }
        }
    }
}
"#;

const SCROLL: &str = r#"
template Orrery {
    box id=case width=320 height=220 flex-direction=column {
        scroll_area id=porthole width=280 height=140 min-thumb-length=20 {
            scroll_view id=shelf part=viewport scroll-axis=both width=280 height=140 {
                box id=chart width=560 height=420 flex-shrink=0
            }
            box id=longitude part=horizontal-track height=12 {
                box id=longitude-grip part=horizontal-thumb height=8 aria-label="Longitude"
            }
            box id=latitude part=vertical-track width=12 {
                box id=latitude-grip part=vertical-thumb width=8 aria-label="Latitude"
            }
        }
        scroll_bar id=strip default-value=40 content-size=500 viewport-size=100 orientation=horizontal width=250 height=24 {
            box id=rail part=track width=250 height=16 {
                box id=carriage part=thumb height=12 aria-label="Virtual offset"
            }
        }
    }
}
"#;

const NUMBER: &str = r#"
action inspect_scale
template Orrery {
    scroll_view id=case scroll-axis=vertical width=320 height=180 {
        box id=panel flex-direction=column height=480 width=300 flex-shrink=0 {
            drag_number id=caliper @VALUE@ @LIMITS@ drag-speed=1 step=2 snap-step=5 width=280 height=44 {
                box id=bracket width=280 height=44 {
                    text_input id=dial part=input class=inscription width=100 height=40 aria-label="Caliper reading"
                    box id=knurl part=handle width=72 height=40 on-context-menu=inspect_scale
                }
            }
        }
    }
}
"#;

const BOUNDS: &str = "min=0 max=300 soft-min=10 soft-max=80";

struct Surface {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
}

impl Surface {
    fn new(source: &str, paths: &[(&str, UiValue)]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in paths {
            let path = store.path(name);
            let _ = store.set(path, value.clone());
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Orrery",
                Default::default(),
            )
            .unwrap();
        let mut surface = Self {
            tree,
            store,
            runtime,
            mount,
            text: TextLayoutCache::new(),
        };
        surface.layout();
        surface
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([320.0, 220.0])).with_text(&mut self.text, 1.0),
        );
        self.runtime.sync_range_layout(&mut self.tree);
    }

    fn node(&self, key: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| self.tree.key(node) == Some(key))
            .unwrap()
    }

    fn state(&self, key: &str) -> &ControlState {
        self.runtime
            .state(self.runtime.control(self.node(key)).unwrap())
            .unwrap()
    }

    fn focus(&mut self, key: &str) {
        let node = self.node(key);
        assert!(
            self.tree
                .set_focus_for_seat(self.mount.root(), SeatId::PRIMARY, node)
        );
    }

    fn dispatch(&mut self, event: InputEvent) -> bool {
        self.runtime
            .dispatch(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                event,
                Default::default(),
            )
            .consumed
    }

    fn pointer(&mut self, button: PointerButton, point: [f32; 2], down: bool) -> bool {
        let id = PointerId::Mouse;
        self.dispatch(if down {
            InputEvent::PointerDown { id, point, button }
        } else {
            InputEvent::PointerUp { id, point, button }
        })
    }

    fn motion(&mut self, from: [f32; 2], to: [f32; 2]) -> bool {
        self.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: to,
            delta: [to[0] - from[0], to[1] - from[1]],
        })
    }

    fn key(&mut self, key: KeyCode, modifiers: Modifiers) -> bool {
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        })
    }

    fn center(&self, key: &str) -> [f32; 2] {
        let bounds = self.tree.visual_bounds(self.node(key)).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    }

    fn type_number(&mut self, input: &str) {
        self.focus("dial");
        let editor = self.node("dial");
        if !self.tree.is_text_editing(editor) {
            self.tree.set_text_editing(editor, true);
        }
        let len = self
            .tree
            .text_edit(editor)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        let _ = self.tree.set_text_selection_utf16(editor, [0, len]);
        assert!(
            self.dispatch(InputEvent::TextCommit(input.into())),
            "{input}"
        );
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.tree.drain_actions().collect()
    }

    fn semantic(&mut self, key: &str, action: SemanticsActions, value: Option<f64>) -> bool {
        let target = self.node(key);
        let request = SemanticActionRequest::new(&self.tree, target, action, value);
        self.runtime
            .dispatch_semantic(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                SeatId::PRIMARY,
                request,
            )
            .is_some()
    }
}

fn values(numbers: &[f64]) -> UiValue {
    UiValue::List(numbers.iter().copied().map(UiValue::F64).collect())
}

fn near(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1.0e-5,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn slider_projects_the_canonical_receipt_before_store_readback() {
    let mut ui = Surface::new(
        &SLIDER.replace("@COLLISION@", "none"),
        &[("channels", values(&[20.0, 50.0, 80.0]))],
    );
    assert!(ui.semantic("peg-a", SemanticsActions::SET_VALUE, Some(30.0)));
    let edit = ui.state("beam").edit_key().unwrap();
    assert_eq!(
        ui.state("beam").displayed_value(),
        &values(&[30.0, 50.0, 80.0])
    );
    let canonical = values(&[25.0, 50.0, 80.0]);
    assert!(ui.runtime.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Accepted {
            canonical: canonical.clone(),
            revision: 7
        },
    ));
    ui.runtime.tick(&mut ui.tree, 1);
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.state("beam").displayed_value(), &canonical);
    assert_eq!(
        ui.tree
            .semantic_node(ui.node("peg-a"))
            .unwrap()
            .numeric
            .unwrap()
            .value,
        25.0
    );
    let _ = ui.runtime.take_delta();
    let channels = ui.store.path("channels");
    assert!(ui.store.set(channels, canonical));
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert!(ui.runtime.take_delta().ports.is_empty());
    assert_eq!(ui.state("beam").revision(), 7);
}

#[test]
fn slider_collision_modes_keep_the_gap_and_one_host_transaction() {
    for (mode, expected, active) in [
        ("none", [40.0, 50.0, 80.0], "peg-a"),
        ("push", [65.0, 75.0, 85.0], "peg-a"),
        ("swap", [50.0, 65.0, 80.0], "peg-b"),
    ] {
        let initial = values(&[20.0, 50.0, 80.0]);
        let mut ui = Surface::new(
            &SLIDER.replace("@COLLISION@", mode),
            &[("channels", initial.clone())],
        );
        let first = ui
            .tree
            .semantic_node(ui.node("peg-a"))
            .unwrap()
            .numeric
            .unwrap();
        assert_eq!(
            first.max,
            match mode {
                "none" => 40.0,
                "push" => 80.0,
                _ => 100.0,
            }
        );
        let from = ui.center("peg-a");
        let rail = ui.tree.bounds(ui.node("groove")).unwrap();
        let to = [rail.x + 6.0 + (rail.width - 12.0) * 0.65, from[1]];
        assert!(ui.pointer(PointerButton::Primary, from, true));
        let key = ui.state("beam").edit_key().unwrap();
        assert!(ui.motion(from, to));
        assert_eq!(
            ui.state("beam").draft_value(),
            Some(&values(&expected)),
            "{mode}"
        );
        assert_eq!(ui.state("beam").accepted_value(), &initial);
        assert_eq!(ui.tree.focused(), Some(ui.node(active)));
        assert_eq!(
            ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
            ui.node(active)
        );
        assert!(ui.pointer(PointerButton::Primary, to, false));
        let actions = ui.actions();
        assert!(
            matches!(actions.as_slice(), [
            UiAction::SetPath { phase: EditPhase::Begin, tx: begin, .. },
            UiAction::SetPath { phase: EditPhase::Commit, tx: commit, mode: EditMode::Absolute(value), .. },
        ] if begin.0 == key.tx && commit == begin && value == &values(&expected)),
            "{mode}: {actions:?}"
        );
        let canonical = values(&expected);
        assert!(
            ui.runtime.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                key,
                WriteOutcome::Accepted {
                    canonical: canonical.clone(),
                    revision: 7,
                }
            ),
            "{mode}"
        );
        assert_eq!(ui.state("beam").accepted_value(), &canonical);
    }
}

#[test]
fn slider_keyboard_semantics_and_cancel_share_the_authored_thumbs() {
    let source = SLIDER
        .replace("@COLLISION@", "push")
        .replace("bind:value=\"{channels}\"", "");
    let mut ui = Surface::new(&source, &[]);
    assert_eq!(
        ui.state("beam").accepted_value(),
        &values(&[0.0, 50.0, 100.0])
    );
    for (thumb, value) in [("peg-a", 0.0), ("peg-b", 50.0), ("peg-c", 100.0)] {
        let node = ui.tree.semantic_node(ui.node(thumb)).unwrap();
        assert_eq!(node.role, SemanticsRole::Slider);
        assert_eq!(node.numeric.unwrap().value, value);
    }
    ui.focus("peg-b");
    assert!(ui.key(KeyCode::Arrow(NavDirection::Right), Modifiers::default()));
    assert!(ui.semantic("peg-b", SemanticsActions::INCREMENT, Some(60.0)));
    let accepted = values(&[0.0, 60.0, 100.0]);
    assert_eq!(ui.state("beam").accepted_value(), &accepted);
    let from = ui.center("peg-b");
    assert!(ui.pointer(PointerButton::Primary, from, true));
    assert!(ui.motion(from, [from[0] - 40.0, from[1]]));
    assert_ne!(ui.state("beam").draft_value(), Some(&accepted));
    assert!(ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse
    }));
    assert_eq!(ui.state("beam").accepted_value(), &accepted);
    assert!(ui.state("beam").draft_value().is_none());

    let from = ui.center("peg-b");
    assert!(ui.pointer(PointerButton::Primary, from, true));
    let to = [from[0] + 40.0, from[1]];
    assert!(ui.motion(from, to));
    let thumb = ui.node("peg-b");
    assert!(ui.tree.release_pointer_capture(PointerId::Mouse, thumb));
    assert!(ui.pointer(PointerButton::Primary, to, false));
    assert_eq!(ui.state("beam").accepted_value(), &accepted);
    assert!(ui.state("beam").draft_value().is_none());
}

#[test]
fn slider_requires_an_authored_thumb() {
    let source = "template Orrery { slider { box part=track; } }";
    let error = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap_err();
    let error = error.control_attachment().unwrap();
    assert_eq!(error.part, "thumb");
    assert!(matches!(
        error.kind,
        ControlAttachErrorKind::Missing {
            minimum: 1,
            actual: 0
        }
    ));
}

#[test]
fn split_pane_resizes_both_sides_and_publishes_the_constrained_range() {
    let mut ui = Surface::new(SPLIT, &[]);
    let divider = ui.node("spindle");
    let numeric = ui.tree.semantic_node(divider).unwrap();
    assert_eq!(numeric.role, SemanticsRole::Splitter);
    assert_eq!(numeric.orientation, Some(Orientation::Vertical));
    assert_eq!(numeric.controls, [ui.node("bay-west")]);
    let numeric = numeric.numeric.unwrap();
    near(numeric.min, 0.3);
    near(numeric.max, 0.8);
    near(
        f64::from(ui.tree.bounds(ui.node("bay-west")).unwrap().width),
        150.0,
    );
    let start = ui.center("spindle");
    let end = [start[0] + 120.0, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.8);
    ui.layout();
    near(
        f64::from(ui.tree.bounds(ui.node("bay-west")).unwrap().width),
        240.0,
    );
    near(
        f64::from(ui.tree.bounds(ui.node("bay-east")).unwrap().width),
        60.0,
    );
    assert!(ui.key(KeyCode::Home, Modifiers::default()));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.3);
    assert!(ui.semantic("spindle", SemanticsActions::SET_VALUE, Some(0.65)));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.65);
    ui.layout();
    let center = ui.center("spindle");
    assert!(ui.pointer(PointerButton::Primary, center, true));
    assert!(ui.pointer(PointerButton::Primary, center, false));
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.65);
    assert!(ui.pointer(PointerButton::Primary, center, true));
    let _ = ui.pointer(PointerButton::Primary, center, false);
    near(ui.state("hinge").accepted_value().as_f64().unwrap(), 0.6);
}

#[test]
fn scroll_area_uses_the_viewport_offset_for_wheel_drag_keys_and_semantics() {
    let mut ui = Surface::new(SCROLL, &[]);
    let viewport = ui.node("shelf");
    let area = ui.node("porthole");
    let horizontal = ui.node("longitude-grip");
    let vertical = ui.node("latitude-grip");
    let limit = ui.tree.scroll_limit(viewport);
    assert!(limit[0] > 0.0 && limit[1] > 0.0);
    let pinned = ui.tree.visual_bounds(ui.node("latitude")).unwrap();
    assert_eq!(ui.tree.state_attr(area, "data-overflow-start"), None);
    assert_eq!(ui.tree.state_attr(area, "data-overflow-end"), Some("true"));
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point: [40.0, 45.0],
        delta: [20.0, 30.0],
        modifiers: Modifiers::default()
    }));
    assert_eq!(ui.tree.scroll_offset(viewport), [20.0, 30.0]);
    assert_eq!(
        ui.tree.state_attr(area, "data-overflow-start"),
        Some("true")
    );
    assert_eq!(ui.tree.visual_bounds(ui.node("latitude")), Some(pinned));
    let from = ui.center("latitude-grip");
    let to = [from[0], from[1] + pinned.height];
    assert!(ui.pointer(PointerButton::Primary, from, true));
    assert!(ui.motion(from, to));
    assert!(ui.pointer(PointerButton::Primary, to, false));
    assert_eq!(ui.tree.scroll_offset(viewport), [20.0, limit[1]]);
    let numeric = ui.tree.semantic_node(vertical).unwrap();
    assert_eq!(numeric.role, SemanticsRole::ScrollBar);
    assert_eq!(numeric.controls, [viewport]);
    near(numeric.numeric.unwrap().value, f64::from(limit[1]));
    assert_eq!(ui.tree.state_attr(vertical, "data-overflow-end"), None);
    ui.focus("longitude-grip");
    assert!(ui.key(KeyCode::End, Modifiers::default()));
    assert_eq!(ui.tree.scroll_offset(viewport), limit);
    assert_eq!(ui.tree.state_attr(area, "data-overflow-end"), None);
    assert!(ui.semantic("longitude-grip", SemanticsActions::SET_VALUE, Some(0.0)));
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, limit[1]]);
    assert_eq!(ui.tree.state_attr(horizontal, "data-overflow-start"), None);
    assert!(ui.actions().is_empty());
}

#[test]
fn scroll_area_overlay_visibility_preserves_native_scrolling_and_fades() {
    for visibility in ["always", "hover", "scrolling"] {
        let source = SCROLL.replace(
            "id=porthole",
            &format!("id=porthole visibility={visibility}"),
        );
        let mut ui = Surface::new(&source, &[]);
        let track = ui.node("latitude");
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );
        ui.motion([40.0, 175.0], [40.0, 45.0]);
        ui.layout();
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility != "scrolling")
        );
        assert!(ui.dispatch(InputEvent::Wheel {
            id: PointerId::Mouse,
            point: [40.0, 45.0],
            delta: [0.0, 30.0],
            modifiers: Modifiers::default(),
        }));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 1.0);
        ui.motion([40.0, 45.0], [40.0, 215.0]);
        ui.layout();
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 1, Duration::from_millis(700));
        near(
            f64::from(ui.tree.style(track).unwrap().opacity),
            if visibility == "always" { 1.0 } else { 0.5 },
        );
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 2, Duration::from_millis(100));
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );
    }
}

#[test]
fn viewport_scrollbar_overlays_the_viewport_and_shares_visibility_behavior() {
    for visibility in ["always", "hover", "scrolling"] {
        let source = format!(
            r#"
template Orrery {{
    box width=320 height=220 {{
        scroll_bar visibility={visibility} width=280 height=140 {{
            scroll_view id=shelf part=viewport scroll-axis=vertical width=280 height=140 {{
                box id=chart width=280 height=420 flex-shrink=0
            }}
            box id=latitude part=track width=12 {{
                box id=latitude-grip part=thumb width=8
            }}
        }}
    }}
}}
"#
        );
        let mut ui = Surface::new(&source, &[]);
        let viewport = ui.node("shelf");
        let track = ui.node("latitude");
        let thumb = ui.node("latitude-grip");
        let bounds = ui.tree.bounds(viewport).unwrap();
        let rail = ui.tree.bounds(track).unwrap();
        near(
            f64::from(rail.x + rail.width),
            f64::from(bounds.x + bounds.width),
        );
        near(f64::from(rail.height), f64::from(bounds.height));
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );

        ui.motion([40.0, 175.0], [40.0, 45.0]);
        ui.layout();
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility != "scrolling")
        );
        let wheel = |point| InputEvent::Wheel {
            id: PointerId::Mouse,
            point,
            delta: [0.0, 30.0],
            modifiers: Modifiers::default(),
        };
        assert!(ui.dispatch(wheel([40.0, 45.0])));
        assert_eq!(ui.tree.style(track).unwrap().opacity, 1.0);
        assert!(ui.dispatch(wheel(ui.center("latitude-grip"))));
        assert_eq!(ui.tree.scroll_offset(viewport)[1], 60.0);
        assert!(ui.semantic("latitude-grip", SemanticsActions::SET_VALUE, Some(100.0)));
        assert_eq!(ui.tree.scroll_offset(viewport)[1], 100.0);
        assert!(ui.actions().is_empty());

        ui.motion([40.0, 45.0], [40.0, 215.0]);
        ui.layout();
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 1, Duration::from_millis(700));
        near(
            f64::from(ui.tree.style(track).unwrap().opacity),
            if visibility == "always" { 1.0 } else { 0.5 },
        );
        ui.runtime
            .advance(&mut ui.tree, &mut ui.store, 2, Duration::from_millis(100));
        assert_eq!(
            ui.tree.style(track).unwrap().opacity,
            f32::from(visibility == "always")
        );

        let _ = ui
            .tree
            .node_mut(ui.node("chart"))
            .unwrap()
            .edit_style(|style| {
                style.height = fret_core::layout::Length::Px(70.0);
            });
        ui.layout();
        assert_eq!(ui.tree.scroll_limit(viewport)[1], 0.0);
        assert_eq!(ui.tree.style(track).unwrap().opacity, 0.0);
        assert_eq!(ui.tree.focus_mode(thumb), fret_core::FocusMode::None);
    }
}

#[test]
fn standalone_scrollbar_uses_virtual_metrics_and_nonoverflowing_axes_are_not_tabbable() {
    let source = SCROLL.replace("width=560 height=420", "width=560 height=70");
    let mut ui = Surface::new(&source, &[]);
    let track = ui.tree.bounds(ui.node("rail")).unwrap();
    let thumb = ui.tree.bounds(ui.node("carriage")).unwrap();
    near(f64::from(thumb.width / track.width), 0.2);
    assert!(
        !ui.tree
            .semantic_node(ui.node("latitude-grip"))
            .unwrap()
            .actions
            .contains(SemanticsActions::SET_VALUE)
    );
    assert_eq!(
        ui.tree.focus_mode(ui.node("latitude-grip")),
        fret_core::FocusMode::None
    );
    ui.focus("carriage");
    assert!(ui.key(KeyCode::PageDown, Modifiers::default()));
    assert_eq!(ui.state("strip").accepted_value(), &UiValue::F64(140.0));
    assert!(ui.semantic("carriage", SemanticsActions::DECREMENT, None));
    assert_eq!(ui.state("strip").accepted_value(), &UiValue::F64(100.0));
}

#[test]
fn scroll_area_without_authored_bars_retains_its_core_scrolling() {
    let mut ui = Surface::new(
        r#"
template Orrery {
    scroll_area id=porthole width=160 height=80 {
        scroll_view id=shelf part=viewport scroll-axis=vertical width=160 height=80 {
            box id=chart width=160 height=200 flex-shrink=0
        }
    }
}
"#,
        &[],
    );
    let viewport = ui.node("shelf");
    let area = ui.node("porthole");
    assert_eq!(ui.tree.state_attr(area, "data-overflow-end"), Some("true"));
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point: [30.0, 30.0],
        delta: [0.0, 50.0],
        modifiers: Modifiers::default()
    }));
    assert_eq!(ui.tree.scroll_offset(viewport), [0.0, 50.0]);
    assert_eq!(
        ui.tree.state_attr(area, "data-overflow-start"),
        Some("true")
    );
}

fn number_source(value: &str, limits: &str) -> String {
    NUMBER.replace("@VALUE@", value).replace("@LIMITS@", limits)
}

#[test]
fn number_scrub_respects_soft_bounds_and_text_arithmetic_uses_hard_bounds() {
    let mut ui = Surface::new(&number_source("default-value=20", BOUNDS), &[]);
    let start = ui.center("knurl");
    let end = [start[0] + 100.0, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    assert_eq!(ui.state("caliper").draft_value(), Some(&UiValue::F64(80.0)));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(80.0));
    ui.type_number("128*2");
    assert!(ui.key(KeyCode::Enter, Modifiers::default()));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(256.0));
    ui.type_number("(2e2+1.5e2) / +1");
    assert!(ui.key(KeyCode::Enter, Modifiers::default()));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(300.0));
    ui.type_number("12/0");
    let _ = ui.key(KeyCode::Enter, Modifiers::default());
    assert!(
        ui.tree
            .pseudo_state(ui.node("dial"))
            .contains(PseudoState::INVALID)
    );
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(300.0));
}

#[test]
fn number_modified_scrub_and_secondary_cancel_preserve_the_context_menu_contract() {
    let source = number_source("bind:value=\"{calibration}\"", BOUNDS);
    let mut ui = Surface::new(&source, &[("calibration", UiValue::F64(20.0))]);
    let start = ui.center("knurl");
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.state("caliper").edit_key().is_none());
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let _ = ui.key(KeyCode::Modifier, shift);
    let fine = [start[0] + 24.0, start[1]];
    assert!(ui.motion(start, fine));
    let key = ui.state("caliper").edit_key().unwrap();
    near(
        ui.state("caliper").draft_value().unwrap().as_f64().unwrap(),
        22.4,
    );
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    let _ = ui.key(KeyCode::Modifier, ctrl);
    let snapped = [fine[0] + 4.0, fine[1]];
    assert!(ui.motion(fine, snapped));
    assert_eq!(ui.state("caliper").draft_value(), Some(&UiValue::F64(25.0)));
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, tx: begin, mode: EditMode::RelativeDelta(0.0), .. },
        UiAction::SetPath { phase: EditPhase::Live, tx: fine, .. },
        UiAction::SetPath { phase: EditPhase::Live, tx: snapped, mode: EditMode::RelativeDelta(5.0), .. },
    ] if begin.0 == key.tx && [fine, snapped].into_iter().all(|tx| tx == begin)),
        "{actions:?}"
    );
    assert!(ui.pointer(PointerButton::Secondary, snapped, true));
    let _ = ui.pointer(PointerButton::Secondary, snapped, false);
    let _ = ui.pointer(PointerButton::Primary, snapped, false);
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::SetPath { phase: EditPhase::Cancel, tx, reason: fret_core::ChangeReason::Programmatic, .. }] if tx.0 == key.tx),
        "{actions:?}"
    );
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::F64(20.0));
    let _ = ui.pointer(PointerButton::Secondary, start, true);
    let _ = ui.pointer(PointerButton::Secondary, start, false);
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { .. }]),
        "{actions:?}"
    );
}

#[test]
fn number_release_cancels_when_the_domain_becomes_invalid() {
    let source = number_source(
        "bind:value=\"{calibration}\"",
        "min=\"{lower}\" max=300 log-scale=#true",
    );
    let mut ui = Surface::new(
        &source,
        &[
            ("calibration", UiValue::F64(20.0)),
            ("lower", UiValue::F64(1.0)),
        ],
    );
    let start = ui.center("knurl");
    assert!(ui.pointer(PointerButton::Primary, start, true));
    let end = [start[0] + 12.0, start[1]];
    assert!(ui.motion(start, end));
    let key = ui.state("caliper").edit_key().unwrap();
    let _ = ui.actions();
    let lower = ui.store.path("lower");
    assert!(ui.store.set(lower, UiValue::F64(0.0)));
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.state("caliper").edit_key(), Some(key));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    assert_eq!(ui.state("caliper").edit_key(), None);
    assert!(
        matches!(ui.actions().as_slice(), [UiAction::SetPath { phase: EditPhase::Cancel, tx, .. }] if tx.0 == key.tx)
    );
}

#[test]
fn number_wheel_guard_preserves_passive_scroll_and_supports_focus_or_modifier() {
    let mut ui = Surface::new(&number_source("default-value=20", BOUNDS), &[]);
    let scroller = ui.node("case");
    let point = ui.center("knurl");
    assert!(ui.dispatch(InputEvent::TrackpadScroll {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 10.0],
        modifiers: Modifiers::default(),
        phase: ScrollPhase::Started
    }));
    assert!(ui.dispatch(InputEvent::TrackpadScroll {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 15.0],
        modifiers: Modifiers::default(),
        phase: ScrollPhase::Moved
    }));
    assert_eq!(ui.state("caliper").accepted_value(), &UiValue::I64(20));
    assert!(ui.tree.scroll_offset(scroller)[1] > 0.0);
    let _ = ui.dispatch(InputEvent::TrackpadScroll {
        id: PointerId::Mouse,
        point,
        delta: [0.0; 2],
        modifiers: Modifiers::default(),
        phase: ScrollPhase::Cancelled,
    });
    let _ = ui.tree.set_scroll_offset(scroller, [0.0; 2]);
    let point = ui.center("knurl");
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, -20.0],
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        }
    }));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 20.2);
    assert_eq!(ui.tree.scroll_offset(scroller), [0.0; 2]);
    ui.focus("dial");
    assert!(ui.dispatch(InputEvent::Wheel {
        id: PointerId::Mouse,
        point,
        delta: [0.0, -20.0],
        modifiers: Modifiers::default()
    }));
    near(ui.state("caliper").accepted_value().as_f64().unwrap(), 22.2);
}

#[test]
fn number_logarithmic_scrub_is_multiplicative_and_requires_positive_bounds() {
    let mut ui = Surface::new(
        &number_source("default-value=10", "min=1 max=100 log-scale=#true"),
        &[],
    );
    let start = ui.center("knurl");
    let end = [start[0] + 24.75, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    near(
        ui.state("caliper").draft_value().unwrap().as_f64().unwrap(),
        10.0 * 100_f64.powf(0.25),
    );
    assert!(ui.pointer(PointerButton::Primary, end, false));
    ui.type_number("0");
    let _ = ui.key(KeyCode::Enter, Modifiers::default());
    assert!(
        ui.tree
            .pseudo_state(ui.node("dial"))
            .contains(PseudoState::INVALID)
    );

    for min in [-10, 0] {
        let mut ui = Surface::new(
            &number_source(
                "default-value=10",
                &format!("min={min} max=100 log-scale=#true"),
            ),
            &[],
        );
        let editor = ui.node("dial");
        assert!(ui.tree.pseudo_state(editor).contains(PseudoState::INVALID));
        let semantics = ui.tree.semantic_node(editor).unwrap();
        assert!(semantics.numeric.is_none());
        assert!(!semantics.actions.contains(SemanticsActions::INCREMENT));
        assert!(!ui.semantic("dial", SemanticsActions::SET_VALUE, Some(50.0)));
        let start = ui.center("knurl");
        let _ = ui.pointer(PointerButton::Primary, start, true);
        assert!(ui.state("caliper").draft_value().is_none());
    }
}

#[test]
fn mixed_number_scrub_applies_one_delta_to_each_selected_baseline() {
    let source = number_source("bind:value=\"{calibration}\"", BOUNDS);
    let mut ui = Surface::new(&source, &[("calibration", UiValue::Null)]);
    let start = ui.center("knurl");
    let end = [start[0] + 12.0, start[1]];
    assert!(ui.pointer(PointerButton::Primary, start, true));
    assert!(ui.motion(start, end));
    assert!(ui.pointer(PointerButton::Primary, end, false));
    let actions = ui.actions();
    let [
        UiAction::SetPath {
            phase: EditPhase::Begin,
            tx: begin,
            ..
        },
        UiAction::SetPath {
            phase: EditPhase::Live,
            tx: live,
            mode: live_mode,
            ..
        },
        UiAction::SetPath {
            phase: EditPhase::Commit,
            tx: commit,
            mode,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one edit transaction, got {actions:?}");
    };
    assert_eq!(begin, commit);
    assert_eq!(live, commit);
    assert_eq!(live_mode, mode);
    assert_eq!(mode, &EditMode::RelativeDelta(12.0));
    assert_eq!(mode.apply_to(&UiValue::F64(25.0)), Some(UiValue::F64(37.0)));
    assert_eq!(mode.apply_to(&UiValue::F64(62.0)), Some(UiValue::F64(74.0)));
}

#[test]
fn number_scrub_can_use_an_absolute_host_transaction() {
    let source = number_source("bind:value=\"{calibration}\" relative=#false", BOUNDS);
    let mut ui = Surface::new(&source, &[("calibration", UiValue::F64(20.0))]);
    let from = ui.center("knurl");
    let to = [from[0] + 12.0, from[1]];
    assert!(ui.pointer(PointerButton::Primary, from, true));
    assert!(ui.motion(from, to));
    assert!(ui.pointer(PointerButton::Primary, to, false));
    let actions = ui.actions();
    assert!(
        matches!(actions.as_slice(), [
        UiAction::SetPath { phase: EditPhase::Begin, tx: begin, mode: EditMode::Absolute(UiValue::F64(20.0)), .. },
        UiAction::SetPath { phase: EditPhase::Live, tx: live, mode: EditMode::Absolute(UiValue::F64(32.0)), .. },
        UiAction::SetPath { phase: EditPhase::Commit, tx: commit, mode: EditMode::Absolute(UiValue::F64(32.0)), .. },
    ] if begin == live && live == commit),
        "{actions:?}"
    );
}

#[test]
fn slider_projects_horizontal_rtl_and_vertical_single_thumb_geometry() {
    let rtl = SLIDER
        .replace("@COLLISION@", "none")
        .replace("id=beam class", "id=beam direction=rtl class");
    let ui = Surface::new(&rtl, &[("channels", values(&[20.0, 50.0, 80.0]))]);
    let rail = ui.tree.bounds(ui.node("groove")).unwrap();
    let band = ui.tree.bounds(ui.node("band")).unwrap();
    assert!(ui.center("peg-a")[0] > ui.center("peg-b")[0]);
    assert!(ui.center("peg-b")[0] > ui.center("peg-c")[0]);
    near(f64::from(band.x - rail.x), 60.0);
    near(f64::from(band.width), 180.0);

    let vertical = r#"
        template Orrery {
            slider id=beam orientation=vertical default-value=75 min=0 max=100 step=5 width=24 height=100 {
                box id=groove part=track width=10 height=100 {
                    box id=band part=fill pointer-filter=ignore-tree
                }
                box id=peg-a part=thumb width=12 height=10 position=absolute
            }
        }
    "#;
    let mut ui = Surface::new(vertical, &[]);
    let rail = ui.tree.bounds(ui.node("groove")).unwrap();
    let band = ui.tree.bounds(ui.node("band")).unwrap();
    near(f64::from(band.y - rail.y), 25.0);
    near(f64::from(band.height), 75.0);
    assert_eq!(
        ui.tree.semantic_node(ui.node("peg-a")).unwrap().orientation,
        Some(Orientation::Vertical)
    );
    ui.focus("peg-a");
    assert!(ui.key(KeyCode::Arrow(NavDirection::Up), Modifiers::default()));
    near(ui.state("beam").accepted_value().as_f64().unwrap(), 80.0);
}

#[test]
fn a_failed_dynamic_part_reload_keeps_the_slider_dragging() {
    let source = r#"
        template Track {
            box part=track width=100 height=24 { slot thumb; }
        }
        template Main {
            slider id=volume width=100 height=24 bind:value="{volume}" {
                use Track {
                    slot thumb { box id=grip part="{thumb_part}" width=12 height=24; }
                }
                slider id=nested display=none { box part=track; box part=thumb; }
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("volume");
    let valid_part = store.path("thumb_part");
    let invalid_part = store.path("replacement_part");
    assert!(store.set(value, UiValue::F64(0.25)));
    assert!(store.set(valid_part, "thumb".into()));
    assert!(store.set(invalid_part, "handle".into()));
    let mut mounted = parse_blueprint(source)
        .unwrap()
        .compile(CONTROL_TAGS)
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
    let root = mounted.root();
    let slider = tree.find_by_key(root, "volume").unwrap();
    let grip = tree.find_by_key(slider, "grip").unwrap();
    let mut controls = BaseRuntime::default();
    controls.attach(&mut tree, &mut store, &mounted).unwrap();
    let _ = mounted.take_delta(&mut store);
    let id = controls.control(slider).unwrap();
    assert_eq!(
        controls.state(id).unwrap().part(PartId("thumb")),
        Some(grip)
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 240.0])));
    controls.sync_range_layout(&mut tree);
    let bounds = tree.visual_bounds(grip).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    assert!(
        controls
            .dispatch(
                &mut tree,
                &mut store,
                root,
                InputEvent::PointerDown {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point,
                },
                Default::default(),
            )
            .consumed
    );
    let candidate = source.replace("{thumb_part}", "{replacement_part}");
    let candidate = parse_blueprint(&format!("state discarded: int = 1\n{candidate}")).unwrap();
    let error = controls
        .reload(&mut tree, &mut store, &mut mounted, candidate)
        .unwrap_err();
    assert!(error.message.contains("requires part `thumb`"), "{error}");
    assert_eq!(tree.find_by_key(slider, "grip"), Some(grip));
    assert_eq!(mounted.part(grip), Some("thumb"));
    assert!(
        store
            .find_path(&mounted.namespace().qualify("discarded"))
            .is_none()
    );
    assert!(mounted.take_delta(&mut store).sessions_reset.is_empty());

    let end = [point[0] + 35.0, point[1]];
    for event in [
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: end,
            delta: [35.0, 0.0],
        },
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: end,
        },
    ] {
        assert!(
            controls
                .dispatch(&mut tree, &mut store, root, event, Default::default())
                .consumed
        );
    }
    assert!(tree.drain_actions().any(|action| matches!(
        action,
        UiAction::SetPath { source, path, phase: EditPhase::Commit, .. }
            if source == slider && path == value
    )));
}
