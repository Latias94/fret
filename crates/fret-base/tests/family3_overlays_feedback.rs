use std::time::Duration;

use fret_base::{BaseRuntime, ControlId, EditKey, PartId, Toast, WriteOutcome, WriteRejection};
use fret_core::{
    ChangeReason, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, PointerButton, PointerId,
    PseudoState, UiAction, UiTree,
    behaviors::DismissReason,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

struct Scene {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    frame: u64,
}

impl Scene {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut base = BaseRuntime::default();
        let mount = base
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let mut scene = Self {
            tree,
            store,
            base,
            mount,
            text: TextLayoutCache::new(),
            frame: 0,
        };
        scene.pump(0);
        scene
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree
            .find_by_key(self.mount.root(), key)
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn control(&self, key: &str) -> ControlId {
        self.base.control(self.node(key)).unwrap()
    }

    fn set(&mut self, path: &str, value: impl Into<UiValue>) {
        let path = self.store.path(path);
        let _ = self.store.set(path, value.into());
    }

    fn pump(&mut self, millis: u64) {
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.frame += 1;
        let elapsed = Duration::from_millis(millis);
        self.base
            .advance(&mut self.tree, &mut self.store, self.frame, elapsed);
        let _ = self
            .tree
            .tick_animations_for_frame(self.frame, elapsed.as_secs_f32());
        self.base
            .flush(&mut self.tree, &mut self.store, &mut self.mount)
            .unwrap();
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([480.0, 360.0])).with_text(&mut self.text, 1.0),
        );
        self.base
            .sync_overlay_layout(&mut self.tree, self.mount.root());
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([480.0, 360.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn input(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn key(&mut self, key: KeyCode) {
        let stroke = KeyStroke::logical(key, Default::default());
        self.input(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        self.input(InputEvent::KeyUp { stroke });
    }

    fn hover(&mut self, key: &str) {
        let bounds = self.tree.visual_bounds(self.node(key)).unwrap();
        self.input(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: [
                bounds.x + bounds.width / 2.0,
                bounds.y + bounds.height / 2.0,
            ],
            delta: [0.0; 2],
        });
    }

    fn presented(&self, control: ControlId) -> bool {
        self.base
            .overlay_state(&self.tree, control)
            .unwrap()
            .presented
    }

    fn pending(&mut self) -> EditKey {
        let actions = self
            .store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        actions
            .iter()
            .find_map(|action| self.base.edit_key_for_action(action))
            .unwrap_or_else(|| panic!("no pending edit in {actions:?}"))
    }

    fn ack(&mut self, key: EditKey, outcome: WriteOutcome) -> bool {
        self.base
            .acknowledge_write(&mut self.tree, &mut self.store, key, outcome)
    }
}

const NESTED: &str = r#"
@fret(1)

extern parent_open: Bool = "parent_open"
extern child_open: Bool = "child_open"
action request_parent(Bool) = "request_parent"
template Main {
    box {
        width: 480px
        height: 360px
        dialog &parent {
            key: "parent"
            open: parent_open
            on open-change(open) => emit request_parent(open)
            button @part(trigger) {
                value: "Parent"
            }
            box @part(content) {
                key: "parent-panel"
                width: 210px
                height: 130px
                button @part(close) {
                    key: "parent-cancel"
                    value: "Cancel"
                    autofocus: true
                }
                dialog &child {
                    key: "child"
                    open <=> child_open
                    button @part(trigger) {
                        value: "Child"
                    }
                    box @part(content) {
                        key: "child-panel"
                        width: 125px
                        height: 72px
                        button {
                            value: "Stay"
                        }
                    }
                }
            }
        }
    }
}
"#;

const DIALOG_WITH_POPOVER: &str = r#"
@fret(1)

template Main {
    box {
        width: 480px
        height: 360px
        dialog {
            key: "dialog"
            default-open: true
            box @part(content) {
                width: 240px
                height: 160px
                popover {
                    key: "popover"
                    dismiss-on-escape: false
                    button @part(trigger) { key: "trigger"; value: "Options"; width: 100px; height: 30px }
                    box @part(content) { width: 90px; height: 32px }
                }
            }
        }
    }
}
"#;

#[test]
fn escape_does_not_fall_through_a_protected_child_popover() {
    let mut scene = Scene::new(DIALOG_WITH_POPOVER);
    let dialog = scene.control("dialog");
    let popover = scene.control("popover");
    scene.hover("trigger");
    let trigger = scene.node("trigger");
    let bounds = scene.tree.visual_bounds(trigger).unwrap();
    let point = [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ];
    let (id, button) = (PointerId::Mouse, PointerButton::Primary);
    scene.input(InputEvent::PointerDown { id, button, point });
    scene.input(InputEvent::PointerUp { id, button, point });
    scene.pump(0);
    assert!(scene.presented(dialog));
    assert!(scene.presented(popover));
    scene.key(KeyCode::Escape);
    assert!(scene.presented(dialog));
    assert!(scene.presented(popover));
}

#[test]
fn escape_dismisses_a_core_tooltip_before_its_base_dialog() {
    let mut scene = Scene::new(DIALOG_WITH_POPOVER);
    let dialog = scene.control("dialog");
    let trigger = scene.node("trigger");
    let surface = scene.mount.root();
    scene
        .tree
        .set_tooltip_text(trigger, Some("Options tip"))
        .unwrap();
    scene.hover("trigger");
    let _ = scene.tree.tick_tooltips(surface, 1.0);
    let tooltip = scene
        .tree
        .surface_layers(surface)
        .find(|layer| {
            layer.kind == fret_core::behaviors::LayerKind::Tooltip && layer.anchor == Some(trigger)
        })
        .unwrap()
        .root;
    scene.key(KeyCode::Escape);
    assert!(!scene.tree.layers().contains(tooltip));
    assert!(scene.presented(dialog));
    scene.key(KeyCode::Escape);
    assert!(!scene.presented(dialog));
}

#[test]
fn stale_parent_dismiss_cannot_close_the_current_child_branch() {
    use ModalOp::*;
    let mut ops = vec![Dismiss, OpenChild, Accept, Accept];
    extend_ops(
        &mut ops,
        &[OpenParent, Dismiss, OpenChild, CloseChild, Accept, Idle],
    );
    check_ops(ops, run_modal);
}

#[derive(Clone, Copy, Debug)]
enum ModalOp {
    OpenParent,
    Dismiss,
    OpenChild,
    CloseChild,
    Accept,
    Idle,
}

fn run_modal(ops: &[ModalOp]) -> Result<(), &'static str> {
    let mut scene = Scene::new(NESTED);
    scene.set("parent_open", true);
    scene.set("child_open", false);
    scene.pump(0);
    let parent = scene.control("parent");
    let child = scene.control("child");
    let panel = scene.node("parent-panel");
    let mut pending = None;
    let mut settled = None;
    for (index, op) in ops.iter().enumerate() {
        match op {
            ModalOp::OpenParent => {
                if !scene.presented(parent) {
                    scene.set("parent_open", false);
                    scene.pump(0);
                    scene.set("parent_open", true);
                }
            }
            ModalOp::Dismiss
                if pending.is_none() && scene.presented(parent) && !scene.presented(child) =>
            {
                scene.key(KeyCode::Escape);
                pending = Some(scene.pending());
            }
            ModalOp::OpenChild if scene.presented(parent) => scene.set("child_open", true),
            ModalOp::CloseChild => scene.set("child_open", false),
            ModalOp::Accept => {
                let outcome = WriteOutcome::Accepted {
                    canonical: UiValue::Bool(false),
                    revision: 100 + index as u64,
                };
                if let Some(key) = pending.take() {
                    let child_open = scene.presented(child);
                    let focus = scene.tree.focused();
                    if !scene.ack(key, outcome)
                        && scene.base.state(parent).unwrap().issue().is_none()
                    {
                        return Err("first receipt was lost");
                    }
                    settled = Some(key);
                    if child_open
                        && (!scene.presented(child)
                            || !scene.presented(parent)
                            || scene.base.state(parent).unwrap().accepted_value()
                                != &UiValue::Bool(true)
                            || scene.tree.focused() != focus)
                    {
                        return Err("a stale dismissal modified the live modal branch");
                    }
                } else if let Some(key) = settled
                    && scene.ack(key, outcome)
                {
                    return Err("a duplicate receipt changed state");
                }
            }
            _ => {}
        }
        scene.pump(0);
        if scene.presented(child)
            && (!scene.presented(parent)
                || scene.tree.state_attr(panel, "data-nested-open") != Some("true"))
        {
            return Err("nested-open projection disagrees with the layer branch");
        }
    }
    Ok(())
}

#[test]
fn rejected_parent_dismiss_does_not_advance_the_port() {
    let mut scene = Scene::new(NESTED);
    scene.set("parent_open", true);
    scene.pump(0);
    let parent = scene.control("parent");
    let revision = scene.base.state(parent).unwrap().revision();
    scene.key(KeyCode::Escape);
    let close = scene.pending();
    scene.set("child_open", true);
    scene.pump(0);
    assert!(matches!(
        scene.base.state(parent).unwrap().issue(),
        Some(fret_base::WriteIssue::Rejected(_))
    ));
    assert!(!scene.ack(
        close,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(false),
            revision: revision + 100,
        }
    ));
    assert_eq!(scene.base.state(parent).unwrap().revision(), revision);
    scene.set("child_open", false);
    scene.pump(0);
    scene.set("parent_open", false);
    scene.pump(0);
    assert_eq!(
        scene.base.state(parent).unwrap().accepted_value(),
        &UiValue::Bool(false)
    );
    assert!(!scene.presented(parent));
}

#[test]
fn late_parent_receipt_cannot_replace_a_new_observation() {
    let mut scene = Scene::new(NESTED);
    scene.set("parent_open", true);
    scene.pump(0);
    scene.key(KeyCode::Escape);
    let close = scene.pending();
    scene.set("parent_open", false);
    scene.pump(0);
    scene.set("parent_open", true);
    scene.pump(0);
    let parent = scene.control("parent");
    let _ = scene.ack(
        close,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(false),
            revision: 0,
        },
    );
    assert!(scene.presented(parent));
    assert_eq!(
        scene.base.state(parent).unwrap().accepted_value(),
        &UiValue::Bool(true)
    );
}

#[test]
fn read_only_modal_requires_an_interactive_close_button() {
    for (close, expected) in [
        ("", true),
        ("disabled: true", false),
        ("display: \"none\"", false),
    ] {
        let mut scene = Scene::new(&format!(
            r#"
            @fret(1)
            extern shown: Bool = "shown"
            action done() = "done"
            template Main {{
                box {{
                    width: 480px; height: 360px
                    dialog {{
                        key: "dialog"; open: shown
                        dismiss-on-escape: false; dismiss-on-backdrop: false
                        box @part(content) {{
                            width: 200px; height: 100px
                            button @part(close) {{
                                value: "Close"; on click => emit done()
                                {close}
                            }}
                        }}
                    }}
                }}
            }}
            "#
        ));
        scene.set("shown", true);
        scene.pump(0);
        assert_eq!(
            scene.presented(scene.control("dialog")),
            expected,
            "{close}"
        );
    }
}

#[test]
fn read_only_modal_accepts_a_delegated_backdrop_as_its_only_exit() {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        extern shown: Bool = "shown"
        action dismiss() = "dismiss"
        template Main {
            box {
                width: 480px; height: 360px
                dialog {
                    key: "dialog"; open: shown
                    dismiss-on-escape: false; dismiss-on-backdrop: true
                    box @part(content) {
                        key: "panel"; width: 200px; height: 100px
                        on dismiss => emit dismiss()
                    }
                }
            }
        }
        "#,
    );
    scene.set("shown", true);
    scene.pump(0);
    let dialog = scene.control("dialog");
    let panel = scene.node("panel");
    assert!(scene.presented(dialog));
    scene.key(KeyCode::Escape);
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        scene.input(phase.at(PointerId::Mouse, [10.0, 10.0]));
    }
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == panel));
    assert!(scene.presented(dialog));
    scene.set("shown", false);
    scene.pump(0);
    assert!(!scene.presented(dialog));
}

#[test]
fn edge_overlays_hold_the_release_until_the_receipt() {
    for (tag, accept) in [("drawer", true), ("sheet", false)] {
        let mut scene = Scene::new(&format!(
            r#"
@fret(1)

extern shown: Bool = "shown"
action changes(Bool) = "changes"
style (.panel) {{
    opacity: 1
    @transition(opacity, 120.0ms, "linear")
}}
style (.panel:ending) {{
    opacity: 0
}}
template Main {{
    box {{
        width: 480px
        height: 360px
        {tag} &edge {{
            key: "edge"
            open: shown
            on open-change(open) => emit changes(open)
            swipe: true
            side: "bottom"
            box &panel @part(content) {{
                key: "panel"
                class: "panel"
                width: 200px
                height: 130px
                box &handle @part(handle) {{
                    key: "handle"
                    width: 180px
                    height: 30px
                }}
            }}
        }}
    }}
}}
        "#
        ));
        scene.set("shown", true);
        scene.pump(0);
        let panel = scene.node("panel");
        let handle = scene.tree.visual_bounds(scene.node("handle")).unwrap();
        let point = [handle.x + 10.0, handle.y + 10.0];
        let offset = 117.0;
        let released_at = [point[0], point[1] + offset];
        let scrim_opacity = |scene: &Scene| {
            scene
                .tree
                .surface_layers(scene.mount.root())
                .find(|layer| layer.root == panel)
                .unwrap()
                .scrim_opacity
        };
        let pointer = PointerId::Mouse;
        scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, point));
        scene.input(PointerPhase::Move([0.0, offset]).at(pointer, released_at));
        let dragged_opacity = scrim_opacity(&scene);
        assert!((dragged_opacity - 0.1).abs() < 0.001);
        scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, released_at));
        assert_eq!(scrim_opacity(&scene), dragged_opacity);
        let close = scene.pending();
        scene.pump(200);
        let released = scene.tree.visual_bounds(panel).unwrap();
        assert_eq!(
            scene.tree.state_attr(panel, "data-swipe-offset"),
            Some("117")
        );
        let outcome = if accept {
            WriteOutcome::Accepted {
                canonical: UiValue::Bool(false),
                revision: 100,
            }
        } else {
            WriteOutcome::Rejected(WriteRejection {
                code: "veto".into(),
                message: "Keep open".into(),
            })
        };
        assert!(scene.ack(close, outcome));
        scene.pump(0);
        assert_eq!(scene.tree.visual_bounds(panel).unwrap(), released);
        assert_eq!(scene.presented(scene.control("edge")), !accept);
        if !accept {
            assert_eq!(
                scene.tree.state_attr(panel, "data-swipe-recovering"),
                Some("true")
            );
            scene.pump(600);
            assert_eq!(scene.tree.state_attr(panel, "data-swipe-offset"), None);
        }
    }
}

#[test]
fn drawer_hands_off_touch_scroll_only_at_its_dismiss_edge() {
    let mut scene = Scene::new(
        r#"
        @fret(1)

        template Main {
            box {
                width: 480px
                height: 360px
                drawer &drawer {
                    key: "drawer"
                    default-open: true
                    side: "bottom"
                    box &panel @part(content) {
                        key: "panel"
                        width: 220px
                        height: 170px
                        box @part(handle) {
                            width: 180px
                            height: 20px
                        }
                        scroll_view &scroll {
                            key: "scroll"
                            scroll-axis: "vertical"
                            width: 200px
                            height: 120px
                            box {
                                height: 420px
                                flex-shrink: 0
                                width: 200px
                            }
                        }
                    }
                }
            }
        }
    "#,
    );
    let panel = scene.node("panel");
    let scroll = scene.node("scroll");
    assert!(scene.tree.set_scroll_offset(scroll, [0.0, 12.0]));
    scene.pump(0);
    let bounds = scene.tree.visual_bounds(scroll).unwrap();
    let start = [bounds.x + 25.0, bounds.y + 10.0];
    let pointer = PointerId::Touch(1);
    scene.input(PointerPhase::Down(PointerButton::Primary).at(pointer, start));
    scene.input(PointerPhase::Move([0.0, 12.0]).at(pointer, [start[0], start[1] + 12.0]));
    assert_eq!(scene.tree.scroll_offset(scroll)[1], 0.0);
    assert_eq!(scene.tree.state_attr(panel, "data-swiping"), None);
    let mut previous = 12.0;
    for distance in [28.0, 54.0, 72.0] {
        scene.input(
            PointerPhase::Move([0.0, distance - previous])
                .at(pointer, [start[0], start[1] + distance]),
        );
        previous = distance;
    }
    assert_eq!(scene.tree.scroll_offset(scroll)[1], 0.0);
    assert_eq!(scene.tree.state_attr(panel, "data-swiping"), Some("true"));
    assert_eq!(
        scene.tree.state_attr(panel, "data-swipe-offset"),
        Some("60")
    );
    assert_eq!(
        scene
            .tree
            .pointer_capture(pointer)
            .map(|capture| capture.target),
        Some(panel)
    );
}

#[test]
fn pointer_up_can_be_the_only_fling_sample() {
    for tag in ["drawer", "sheet", "toast_viewport"] {
        let overlay = tag != "toast_viewport";
        let source = if overlay {
            format!(
                r#"{tag} &owner {{
                key: "owner";                 default-open: true; side: "bottom"; swipe: true;
                box @part(content) {{ width: 180px; height: 120px; box &grab @part(handle) {{ key: "grab"; width: 150px; height: 40px }} }}
            }}"#
            )
        } else {
            String::from(
                r#"toast_viewport &owner { key: "owner"; box &grab @part(item) { key: "grab"; width: 150px; height: 40px } }"#,
            )
        };
        let mut scene = Scene::new(&format!(
            r"
@fret(1)

template Main {{
    box {{
        width: 480px
        height: 360px
        {source}
    }}
}}
"
        ));
        let owner = scene.control("owner");
        if !overlay {
            scene
                .base
                .push_toast(&mut scene.tree, owner, Toast::new("Flick", None))
                .unwrap();
            scene.pump(0);
        }
        let grab = scene.tree.visual_bounds(scene.node("grab")).unwrap();
        let start = [grab.x + 5.0, grab.y + 5.0];
        let end = if overlay {
            [start[0], start[1] + 22.0]
        } else {
            [start[0] + 22.0, start[1]]
        };
        scene.input(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, start));
        scene.pump(16);
        scene.input(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
        if overlay {
            assert!(!scene.presented(owner), "{tag}");
        } else {
            assert_eq!(scene.base.toast_presentations(owner).count(), 0);
        }
    }
}

#[test]
fn attached_layers_observe_the_primary_and_route_only_secondary_activation() {
    const STACK: &str = r#"
        @fret(1)
        action save() = "save"
        template Main {
            box {
                width: 480px
                height: 360px
                box {
                    key: "stack"
                    display: "contents"
                    base_button &save {
                        on press => emit save()
                        box @part(trigger) {
                            key: "save-trigger"
                            width: 90px
                            height: 32px
                        }
                    }
                    box { key: "sibling"; width: 40px; height: 14px; }
                    tooltip @attach-to(&save) {
                        key: "tip"
                        delay-ms: 20
                        text @part(content) { key: "tip-content"; value: "Save"; }
                    }
                    hover_card @attach-to(&save) {
                        key: "card"
                        delay-ms: 20
                        box @part(content) { width: 90px; height: 30px; }
                    }
                    popover @attach-to(&save, route: context) {
                        key: "context"
                        box @part(content) { width: 90px; height: 30px; }
                    }
                }
            }
        }
    "#;
    let grid = STACK.replace(
        "width: 480px",
        "width: 480px\n                display: \"grid\"\n                grid-template-columns: \"160px 100px\"",
    );
    use fret_core::layout::Display;
    for (source, layout) in [(STACK, Display::Flex), (grid.as_str(), Display::Grid)] {
        let mut scene = Scene::new(source);
        let stack = scene.node("stack");
        assert_eq!(scene.tree.style(stack).unwrap().display, Display::Contents);
        let parent = scene.tree.parent(stack).unwrap();
        assert_eq!(scene.tree.style(parent).unwrap().display, layout);
        let trigger = scene.node("save-trigger");
        let tip = scene.control("tip");
        let card = scene.control("card");
        let context = scene.control("context");
        assert_eq!(scene.base.part_decorators(trigger).len(), 3);
        let bounds = scene.tree.visual_bounds(trigger).unwrap();
        assert_eq!([bounds.width, bounds.height], [90.0, 32.0]);
        let sibling = scene.tree.visual_bounds(scene.node("sibling")).unwrap();
        assert_eq!(
            sibling.x - bounds.x,
            if layout == Display::Grid { 160.0 } else { 90.0 }
        );

        scene.hover("save-trigger");
        scene.pump(20);
        assert!(scene.presented(tip));
        assert!(scene.presented(card));
        assert!(!scene.presented(context));
        let semantics = scene.tree.semantic_node(trigger).unwrap();
        assert_eq!(semantics.role, fret_core::semantics::SemanticsRole::Button);
        assert!(
            semantics
                .described_by_targets()
                .eq([scene.node("tip-content")])
        );

        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        for button in [PointerButton::Primary, PointerButton::Secondary] {
            scene.input(InputEvent::PointerDown {
                id: PointerId::Mouse,
                point,
                button,
            });
            scene.input(InputEvent::PointerUp {
                id: PointerId::Mouse,
                point,
                button,
            });
            scene.pump(0);
            assert_eq!(scene.presented(context), button == PointerButton::Secondary);
            let actions = scene
                .store
                .publish_frame(&mut scene.tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>();
            assert_eq!(actions.len(), usize::from(button == PointerButton::Primary));
            if button == PointerButton::Primary {
                let save = scene.store.action_interner_mut().intern("save");
                assert!(
                    matches!(actions.as_slice(), [fret_core::UiAction::Trigger { action, payload: None, .. }] if *action == save)
                );
            }
        }
    }
}

#[test]
fn nearest_tooltip_owns_dwell_and_does_not_warm_a_hover_card() {
    let mut scene = Scene::new(
        r#"
        @fret(1)

        template Main {
            box {
                width: 480px
                height: 360px
                flex-direction: "column"
                gap: 60px
                tooltip &outer {
                    key: "outer"
                    warm-group: "help"
                    delay-ms: 70
                    box @part(trigger) {
                        key: "outer-trigger"
                        width: 160px
                        height: 50px
                        tooltip &inner {
                            key: "inner"
                            warm-group: "help"
                            delay-ms: 70
                            box @part(trigger) {
                                key: "inner-trigger"
                                width: 90px
                                height: 32px
                            }
                            text @part(content) {
                                value: "Inner help"
                            }
                        }
                    }
                    text @part(content) {
                        value: "Outer help"
                    }
                }
                hover_card &card {
                    key: "card"
                    warm-group: "help"
                    delay-ms: 70
                    box @part(trigger) {
                        key: "card-trigger"
                        width: 90px
                        height: 45px
                    }
                    box @part(content) {
                        width: 160px
                        height: 80px
                    }
                }
            }
        }
    "#,
    );
    scene.hover("inner-trigger");
    scene.pump(69);
    assert!(!scene.presented(scene.control("inner")));
    scene.pump(1);
    assert!(scene.presented(scene.control("inner")));
    assert!(!scene.presented(scene.control("outer")));
    scene.hover("card-trigger");
    scene.pump(69);
    assert!(!scene.presented(scene.control("card")));
    scene.pump(1);
    assert!(scene.presented(scene.control("card")));
}

const POPOVER: &str = r#"
@fret(1)

extern shown: Bool = "shown"
action request_open(Bool) = "request_open"
template Main {
    box {
        width: 480px
        height: 360px
        flex-direction: "column"
        scroll_view &scroll {
            key: "scroll"
            width: 180px
            height: 68px
            box {
                height: 240px
                flex-shrink: 0
                flex-direction: "column"
                popover &pop {
                    key: "pop"
                    open: shown
                    on open-change(open) => emit request_open(open)
                    width: 100px
                    height: 30px
                    button &anchor @part(trigger) {
                        key: "anchor"
                        value: "Launch"
                        width: 90px
                        height: 28px
                    }
                    box &panel @part(content) {
                        key: "panel"
                        width: 120px
                        height: 40px
                        button {
                            value: "Internal"
                            autofocus: true
                        }
                    }
                }
            }
        }
        button &outside {
            key: "outside"
            value: "Outside"
        }
    }
}
"#;

const DELEGATED_POPOVER: &str = r#"
@fret(1)
extern shown: Bool = "shown"
action dismiss() = "dismiss"
template Main {
    box {
        width: 480px; height: 360px; flex-direction: "column"
        popover {
            key: "pop"; open: shown
            button @part(trigger) { key: "trigger"; value: "Launch"; width: 90px; height: 28px }
            box @part(content) {
                key: "panel"; width: 120px; height: 40px
                on dismiss => emit dismiss()
                button { key: "inside"; value: "Inside"; autofocus: true }
            }
        }
        button {
            key: "outside"; value: "Outside"; width: 100px; height: 30px
            position: "absolute"; inset-bottom: 10px
        }
    }
}
"#;

#[test]
fn read_only_popover_delegates_focus_leave_to_its_content() {
    let mut scene = Scene::new(DELEGATED_POPOVER);
    scene.set("shown", true);
    scene.pump(0);
    let panel = scene.node("panel");
    let popover = scene.control("pop");
    let inside = scene.node("inside");
    assert!(scene.tree.set_focus_in(scene.mount.root(), inside));
    scene.key(KeyCode::Tab);
    assert_eq!(scene.tree.focused(), Some(scene.node("outside")));
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == panel));
    assert!(scene.presented(popover));
}

#[test]
fn immediate_outside_press_defers_popover_blur_to_the_host() {
    for (pointer, policy) in [
        (PointerId::Touch(1), ""),
        (PointerId::Mouse, "sloppy-outside-press: true"),
    ] {
        let source = DELEGATED_POPOVER.replace("open: shown", &format!("open: shown; {policy}"));
        let mut scene = Scene::new(&source);
        scene.set("shown", true);
        scene.pump(0);
        let root = scene.mount.root();
        let popover = scene.control("pop");
        let panel = scene.node("panel");
        let outside = scene.node("outside");
        let inside = scene.node("inside");
        assert!(scene.tree.set_focus_in(root, inside));
        let bounds = scene.tree.visual_bounds(outside).unwrap();
        let point = [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ];
        let event = PointerPhase::Down(PointerButton::Primary).at(pointer, point);
        let snapshot = scene.base.capture_input(&scene.tree, &event);
        let mut response = scene.tree.dispatch(root, event.clone(), Default::default());
        assert_eq!(scene.tree.focused(), Some(outside));
        assert!(scene.tree.has_pending_outside_press(panel));
        let attempts: Vec<_> = scene.tree.drain_dismiss_attempts().collect();
        scene.base.route_host_input(
            &mut scene.tree,
            &mut scene.store,
            root,
            &event,
            snapshot,
            &mut response,
        );
        assert!(
            scene
                .store
                .publish_frame(&mut scene.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        let [attempt] = attempts.as_slice() else {
            panic!("expected one immediate dismissal receipt, got {attempts:?}");
        };
        assert_eq!(attempt.root, panel);
        assert_eq!(attempt.reason, DismissReason::PointerDownOutside);
        assert!(
            scene
                .base
                .dismiss_attempt(&mut scene.tree, &mut scene.store, *attempt)
        );
        let actions = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == panel)
        );
        scene.input(PointerPhase::Up(PointerButton::Primary).at(pointer, point));
        scene.pump(0);
        assert!(scene.presented(popover));
        assert!(
            scene
                .store
                .publish_frame(&mut scene.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn anchor_clip_restores_but_recycling_retires_the_opening() {
    use AnchorOp::*;
    let mut ops = vec![Clip, Reveal, Recycle, Clip, Reveal];
    extend_ops(&mut ops, &[Clip, Reveal, Recycle, Idle]);
    check_ops(ops, run_anchor);
}

#[test]
fn layout_only_viewport_resize_restores_an_open_popover_anchor() {
    let mut scene = Scene::new(
        r#"
        @fret(1)

        template Main {
            box {
                width: 100%
                height: 100%
                flex-direction: "column"
                box {
                    height: 130px
                    flex-shrink: 0
                }
                popover &pop {
                    key: "pop"
                    open: true
                    height: 30px
                    flex-shrink: 0
                    button @part(trigger) {
                        value: "Launch"
                        width: 80px
                        height: 28px
                    }
                    box @part(content) {
                        width: 100px
                        height: 36px
                        text {
                            value: "Details"
                        }
                    }
                }
            }
        }
    "#,
    );
    let popover = scene.control("pop");
    assert!(scene.presented(popover));
    for (height, presented) in [(100.0, false), (360.0, true)] {
        scene.tree.layout(
            LayoutPass::new(ViewportMetrics::new([480.0, height])).with_text(&mut scene.text, 1.0),
        );
        scene.base.sync_layout(&mut scene.tree);
        assert_eq!(scene.presented(popover), presented);
        assert_eq!(
            scene.base.state(popover).unwrap().accepted_value(),
            &UiValue::Bool(true)
        );
    }
}

#[test]
fn an_anchored_callout_restores_to_a_reattached_anchor_with_the_same_identity() {
    let mut scene = Scene::new(POPOVER);
    scene.set("shown", true);
    scene.pump(0);
    let surface = scene.mount.root();
    let popover = scene.control("pop");
    let anchor = scene.node("anchor");
    let parent = scene.tree.parent(anchor).unwrap();
    assert!(scene.presented(popover));

    scene.tree.detach_subtree(anchor).unwrap();
    scene.base.sync_overlay_layout(&mut scene.tree, surface);
    assert!(!scene.presented(popover));
    assert_eq!(
        scene
            .tree
            .state_attr(scene.node("panel"), "data-anchor-hidden"),
        Some("true")
    );

    let other_surface = scene.tree.spawn(NodeKind::Box, Default::default());
    scene.tree.append_child(other_surface, anchor).unwrap();
    scene.base.sync_overlay_layout(&mut scene.tree, surface);
    assert_eq!(scene.tree.interaction_root(anchor), other_surface);
    assert!(!scene.presented(popover));

    scene.tree.append_child(parent, anchor).unwrap();
    scene.pump(0);
    assert!(scene.presented(popover));

    scene.tree.detach_subtree(anchor).unwrap();
    scene.base.sync_overlay_layout(&mut scene.tree, surface);
    scene.tree.retire_occupant(anchor).unwrap();
    scene.tree.append_child(parent, anchor).unwrap();
    scene.pump(0);
    assert!(!scene.presented(popover));
    assert_eq!(
        scene
            .tree
            .state_attr(scene.node("panel"), "data-anchor-hidden"),
        None
    );

    scene.set("shown", false);
    scene.pump(0);
    scene.set("shown", true);
    scene.pump(0);
    assert!(scene.presented(popover));
}

#[test]
fn a_callout_hides_when_its_anchor_scrolls_behind_the_scrollport_border() {
    let mut scene = Scene::new(
        r#"
        @fret(1)

        template Main {
            scroll_view {
                key: "scroll"
                width: 160px
                height: 100px
                border-top-width: 40px
                border-color: #000000
                box {
                    height: 240px
                    flex-shrink: 0
                    popover {
                        key: "pop"
                        open: true
                        button @part(trigger) {
                            key: "trigger"
                            value: "Launch"
                            width: 90px
                            height: 28px
                        }
                        box @part(content) { key: "panel"; width: 120px; height: 40px }
                    }
                }
            }
        }
        "#,
    );
    let surface = scene.mount.root();
    let scroll = scene.node("scroll");
    let trigger = scene.node("trigger");
    let popover = scene.control("pop");
    let panel = scene.node("panel");
    assert!(scene.presented(popover));

    assert!(scene.tree.set_scroll_offset(scroll, [0.0, 40.0]));
    assert!(
        scene
            .tree
            .visual_bounds(trigger)
            .unwrap()
            .intersection(scene.tree.visual_bounds(scroll).unwrap())
            .is_some()
    );
    scene.base.sync_overlay_layout(&mut scene.tree, surface);
    assert!(!scene.presented(popover));
    assert_eq!(
        scene.tree.state_attr(panel, "data-anchor-hidden"),
        Some("true")
    );

    assert!(scene.tree.set_scroll_offset(scroll, [0.0, 0.0]));
    scene.base.sync_overlay_layout(&mut scene.tree, surface);
    assert!(scene.presented(popover));
    assert_eq!(scene.tree.state_attr(panel, "data-anchor-hidden"), None);
}

#[derive(Clone, Copy, Debug)]
enum AnchorOp {
    Clip,
    Reveal,
    Recycle,
    Idle,
}

fn run_anchor(ops: &[AnchorOp]) -> Result<(), &'static str> {
    let mut scene = Scene::new(POPOVER);
    scene.set("shown", true);
    scene.pump(0);
    let pop = scene.control("pop");
    if !scene.presented(pop) {
        return Err("anchor starts visible");
    }
    let outside = scene.node("outside");
    assert!(scene.tree.set_focus_in(scene.mount.root(), outside));
    let scroll = scene.node("scroll");
    let anchor = scene.node("anchor");
    let panel = scene.node("panel");
    let mut clipped = false;
    let mut recycled = false;
    for op in ops {
        match op {
            AnchorOp::Clip | AnchorOp::Reveal => {
                clipped = matches!(op, AnchorOp::Clip);
                let _ = scene
                    .tree
                    .set_scroll_offset(scroll, [0.0, if clipped { 110.0 } else { 0.0 }]);
            }
            AnchorOp::Recycle => {
                scene.tree.retire_occupant(anchor).unwrap();
                recycled = true;
            }
            AnchorOp::Idle => {}
        }
        scene.pump(0);
        if scene.presented(pop) != !(clipped || recycled) {
            return Err("a clipped anchor restores, but a recycled identity must not");
        }
        if (scene.tree.state_attr(panel, "data-anchor-hidden") == Some("true"))
            != (clipped && !recycled)
        {
            return Err("clip projection must distinguish a recycled opening");
        }
    }
    Ok(())
}

#[test]
fn clipping_retires_the_close_receipt_before_restoring_the_opening() {
    let mut scene = Scene::new(POPOVER);
    scene.set("shown", true);
    scene.pump(0);
    let popover = scene.control("pop");
    let scroll = scene.node("scroll");
    scene.key(KeyCode::Escape);
    let close = scene.pending();
    assert!(
        scene
            .tree
            .set_focus_in(scene.mount.root(), scene.node("outside"))
    );
    assert!(scene.tree.set_scroll_offset(scroll, [0.0, 110.0]));
    scene.pump(0);
    assert!(!scene.presented(popover));
    assert!(scene.base.state(popover).unwrap().edit_key().is_none());
    assert!(scene.tree.set_scroll_offset(scroll, [0.0, 0.0]));
    scene.pump(0);
    assert!(scene.presented(popover));
    assert!(!scene.ack(
        close,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(false),
            revision: 100,
        }
    ));
    assert!(scene.presented(popover));
}

#[test]
fn replacing_a_core_opening_retires_its_pending_close() {
    let mut scene = Scene::new(POPOVER);
    scene.set("shown", true);
    scene.pump(0);
    let popover = scene.control("pop");
    let panel = scene.node("panel");
    let surface = scene.mount.root();
    let layer = scene
        .tree
        .surface_layers(surface)
        .find(|layer| layer.root == panel)
        .unwrap();
    assert!(
        scene
            .tree
            .layer_command_context(panel, fret_core::SeatId::PRIMARY)
            .is_some()
    );
    scene.key(KeyCode::Escape);
    let close = scene.pending();
    assert!(scene.tree.close_layer(panel));
    scene.tree.open_layer(surface, layer).unwrap();
    scene.base.sync_overlay_layout(&mut scene.tree, surface);
    assert!(!scene.ack(
        close,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(false),
            revision: 100,
        }
    ));
    assert!(scene.presented(popover));
}

#[test]
fn keyboard_blur_does_not_steal_the_new_focus() {
    let mut scene = Scene::new(&POPOVER.replace("open: shown", "open <=> shown"));
    scene.set("shown", true);
    scene.pump(0);
    let pop = scene.control("pop");
    let outside = scene.node("outside");
    for _ in 0..3 {
        if scene.tree.focused() == Some(outside) {
            break;
        }
        scene.key(KeyCode::Tab);
    }
    assert_eq!(scene.tree.focused(), Some(outside));
    let key = scene.pending();
    assert!(scene.ack(
        key,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(false),
            revision: 100
        }
    ));
    assert!(!scene.presented(pop));
    assert_eq!(scene.tree.focused(), Some(outside));
    assert_eq!(scene.base.state(pop).unwrap().reason(), ChangeReason::Blur);
}

const HOVER: &str = r#"
@fret(1)

extern shown: Bool = "shown"
action request_hover(Bool) = "request_hover"
template Main {
    box {
        width: 480px
        height: 360px
        flex-direction: "column"
        hover_card &hover {
            key: "hover"
            open: shown
            on open-change(open) => emit request_hover(open)
            delay-ms: 0
            side: "right"
            box &trigger @part(trigger) {
                key: "trigger"
                width: 80px
                height: 35px
            }
            box &panel @part(content) {
                key: "panel"
                width: 120px
                height: 60px
                hover_card &middle {
                    key: "middle"
                    delay-ms: 0
                    side: "right"
                    box @part(trigger) {
                        key: "middle-trigger"
                        width: 50px
                        height: 35px
                    }
                    box @part(content) {
                        width: 110px
                        height: 65px
                        hover_card &leaf {
                            key: "leaf"
                            delay-ms: 0
                            side: "right"
                            box @part(trigger) {
                                key: "leaf-trigger"
                                width: 50px
                                height: 35px
                            }
                            box @part(content) {
                                key: "leaf-panel"
                                width: 100px
                                height: 70px
                            }
                        }
                    }
                }
            }
        }
        box &outside {
            key: "outside"
            position: "absolute"
            inset-bottom: 0px
            width: 120px
            height: 30px
        }
    }
}
"#;

#[test]
fn hover_close_veto_only_suppresses_the_current_leave() {
    use HoverOp::*;
    let mut ops = vec![
        Enter, Accept, Middle, Leaf, LeafPanel, Leave, Reject, Idle, Enter, Leave, Accept,
    ];
    extend_ops(
        &mut ops,
        &[Enter, Accept, Middle, Leaf, LeafPanel, Leave, Reject, Idle],
    );
    check_ops(ops, run_hover);
}

#[test]
fn vetoed_hover_click_keeps_hover_ownership() {
    let mut scene = Scene::new(HOVER);
    scene.set("shown", false);
    scene.pump(0);
    scene.hover("trigger");
    let open = scene.pending();
    assert!(scene.ack(
        open,
        WriteOutcome::Accepted {
            canonical: UiValue::Bool(true),
            revision: 100
        }
    ));
    scene.pump(600);
    let bounds = scene.tree.visual_bounds(scene.node("trigger")).unwrap();
    let point = [bounds.x + 5.0, bounds.y + 5.0];
    scene.input(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    scene.input(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point));
    let close = scene.pending();
    assert!(scene.ack(
        close,
        WriteOutcome::Rejected(WriteRejection {
            code: "veto".into(),
            message: "Keep open".into(),
        })
    ));
    scene.tree.clear_focus_for_seat(fret_core::SeatId::PRIMARY);
    scene.input(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    let hover_close = scene.pending();
    assert_ne!(hover_close, close);
}

#[derive(Clone, Copy, Debug)]
enum HoverOp {
    Enter,
    Accept,
    Middle,
    Leaf,
    LeafPanel,
    Leave,
    Reject,
    Idle,
}

fn run_hover(ops: &[HoverOp]) -> Result<(), &'static str> {
    let mut scene = Scene::new(HOVER);
    scene.set("shown", false);
    scene.pump(0);
    let root = scene.control("hover");
    let middle = scene.control("middle");
    let leaf = scene.control("leaf");
    let mut pending = None;
    let mut vetoed_leave = false;
    for (index, op) in ops.iter().enumerate() {
        let was_open = scene.presented(root);
        let target = match op {
            HoverOp::Enter => Some("trigger"),
            HoverOp::Middle if was_open => Some("middle-trigger"),
            HoverOp::Leaf if scene.presented(middle) => Some("leaf-trigger"),
            HoverOp::LeafPanel if scene.presented(leaf) => Some("leaf-panel"),
            HoverOp::Leave => Some("outside"),
            _ => None,
        };
        if let Some(target) = target {
            scene.hover(target);
        }
        if target.is_some_and(|target| target != "outside") {
            vetoed_leave = false;
        }
        if matches!(op, HoverOp::Accept | HoverOp::Reject)
            && let Some((key, open)) = pending.take()
        {
            let outcome = if matches!(op, HoverOp::Accept) {
                WriteOutcome::Accepted {
                    canonical: UiValue::Bool(open),
                    revision: 100 + index as u64,
                }
            } else {
                vetoed_leave = !open;
                WriteOutcome::Rejected(WriteRejection {
                    code: "veto".into(),
                    message: "Keep preview".into(),
                })
            };
            let expected = if matches!(op, HoverOp::Accept) {
                open
            } else {
                was_open
            };
            if !scene.ack(key, outcome) || scene.presented(root) != expected {
                return Err("hover receipt did not settle the requested opening");
            }
        }
        scene.pump(750);
        let actions = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        for key in actions
            .iter()
            .filter_map(|action| scene.base.edit_key_for_action(action))
        {
            let open = !scene.presented(root);
            if pending.replace((key, open)).is_some()
                || vetoed_leave && !open
                || !open && target == Some("leaf-panel")
            {
                return Err("a live grandchild or a vetoed leave requested another close");
            }
        }
        if target == Some("leaf-panel")
            && ![root, middle, leaf]
                .into_iter()
                .all(|id| scene.presented(id))
        {
            return Err("hovering the grandchild retired its ancestors");
        }
        if matches!(op, HoverOp::Leave)
            && was_open
            && !vetoed_leave
            && pending.is_none()
            && !scene.presented(middle)
            && !scene.presented(leaf)
        {
            return Err("leaving a hover-owned opening did not request close");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum ToastOp {
    Push,
    Urgent,
    Expand,
    Collapse,
    Dismiss,
    Tick,
}

#[test]
fn shrinkable_toast_sequences_preserve_order_and_retire_slot_identity() {
    use ToastOp::*;
    let mut ops = vec![Push, Urgent, Push, Expand, Dismiss, Tick, Collapse, Push];
    extend_ops(&mut ops, &[Push, Urgent, Expand, Collapse, Dismiss, Tick]);
    check_ops(ops, run_toasts);
}

fn run_toasts(ops: &[ToastOp]) -> Result<(), &'static str> {
    let mut scene = Scene::new(
        r#"
        @fret(1)

        extern expanded: Bool = "expanded"
        style (.card) {
            opacity: 1
            @transition(opacity, 120.0ms, "linear")
        }
        style (.card:ending) {
            opacity: 0
        }
        template Main {
            toast_viewport &toast {
                key: "toast"
                queue-capacity: 4
                expanded: expanded
                flex-direction: "column"
                box @part(item) {
                    class: "card"
                    text @part(message) {
                        value: ""
                    }
                }
                box @part(item) {
                    class: "card"
                    text @part(message) {
                        value: ""
                    }
                }
            }
        }
    "#,
    );
    let toast = scene.control("toast");
    let mut queue = Vec::new();
    let mut retired = Vec::new();
    let mut expanded = false;
    for (index, op) in ops.iter().enumerate() {
        match op {
            ToastOp::Push | ToastOp::Urgent => {
                let message = format!("Notification {index}");
                let urgent = matches!(op, ToastOp::Urgent);
                let mut item = Toast::new(message.as_str(), None);
                item.urgent = urgent;
                let id = scene.base.push_toast(&mut scene.tree, toast, item);
                if (queue.len() < 4) != id.is_some() {
                    return Err("queue capacity disagrees with the number of accepted toasts");
                }
                if let Some(id) = id {
                    queue.push(id);
                }
                let announced = scene
                    .tree
                    .children(scene.node("toast"))
                    .iter()
                    .filter_map(|&node| scene.tree.semantic_node(node))
                    .filter(|node| {
                        node.live == Some(fret_core::semantics::LiveRegion::Assertive)
                            && node.label.as_deref() == Some(message.as_str())
                    })
                    .count();
                if announced != usize::from(urgent && id.is_some()) {
                    return Err("urgent notifications must bypass visible slots");
                }
            }
            ToastOp::Expand | ToastOp::Collapse => {
                expanded = matches!(op, ToastOp::Expand);
                scene.set("expanded", expanded);
            }
            ToastOp::Dismiss if !queue.is_empty() => {
                let id = queue.remove(0);
                let node = scene
                    .base
                    .toast_presentations(toast)
                    .find(|card| card.id == id)
                    .and_then(|card| card.node);
                if let Some(node) = node {
                    retired.push(scene.tree.semantics_id(node));
                }
                if !scene.base.dismiss_toast(&mut scene.tree, toast, id)
                    || scene.base.dismiss_toast(&mut scene.tree, toast, id)
                {
                    return Err("each toast must dismiss exactly once");
                }
            }
            _ => {}
        }
        scene.pump(if matches!(op, ToastOp::Tick) { 160 } else { 0 });
        let mut cards = scene.base.toast_presentations(toast);
        for (depth, id) in queue.iter().enumerate() {
            let card = cards.next().ok_or("accepted toast disappeared")?;
            if card.id != *id
                || card.interactive != (card.node.is_some() && (expanded || depth == 0))
            {
                return Err("queue order and interactive card projections diverged");
            }
            if card
                .node
                .is_some_and(|node| retired.contains(&scene.tree.semantics_id(node)))
            {
                return Err("a newly assigned slot reused a retired semantic identity");
            }
        }
        if cards.next().is_some() {
            return Err("dismissed card remained in the queue");
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum UiOp {
    Open,
    CloseAndClear,
    Tick(u64),
    FinishExit,
    DeliverExit,
}

fn run_presence(operations: &[UiOp]) -> Result<(), &'static str> {
    let mut scene = Scene::new(
        r#"
        @fret(1)

        extern shown: Bool = "shown"
        extern payload: String = "payload"
        action completed() = "completed"
        keyframes leave {
            from {
                opacity: 1
            }
            to {
                opacity: 0
            }
        }
        style (.panel) {
            @animation(track: "leave", frames: "leave", duration: 120.0ms, curve: "linear", phase: "exit")
        }
        template Main {
            dialog &dialog {
                key: "dialog"
                open <=> shown
                box &panel @part(content) {
                    key: "panel"
                    class: "panel"
                    width: 120px
                    height: 40px
                    text &message {
                        key: "message"
                        value: payload
                    }
                    on animation-end => {
                        emit completed()
                    }
                }
            }
        }
    "#,
    );
    let control = scene.control("dialog");
    let panel = scene.node("panel");
    let message = scene.node("message");
    let mut obsolete = None;
    for (index, op) in operations.iter().enumerate() {
        match *op {
            UiOp::Open => {
                scene.set("shown", true);
                let payload = format!("Payload {index}");
                scene.set("payload", payload.as_str());
                scene.pump(0);
                if !scene.presented(control)
                    || !matches!(scene.tree.kind(message), Some(NodeKind::Text(text)) if text == &payload)
                {
                    return Err("opening must replace the previous payload");
                }
                if obsolete.is_some_and(|epoch| scene.tree.has_transition_completion(panel, epoch))
                {
                    return Err("completion from the previous exit is still current");
                }
                if !scene
                    .store
                    .publish_frame(&mut scene.tree, [])
                    .unwrap()
                    .actions
                    .is_empty()
                {
                    return Err("completion from the previous exit was dispatched after reversal");
                }
            }
            UiOp::CloseAndClear => {
                let was_live = scene.presented(control);
                let payload = scene.tree.kind(message).cloned();
                scene.set("shown", false);
                scene.set("payload", "");
                scene.pump(0);
                if was_live {
                    obsolete = scene.tree.transition_epoch(panel);
                    if scene.tree.kind(message) != payload.as_ref()
                        || obsolete.is_none()
                        || !scene
                            .tree
                            .pseudo_state(panel)
                            .contains(PseudoState::EXITING)
                        || scene.tree.eligibility(panel).is_a11y_projected()
                    {
                        return Err("first exit frame must freeze paint and retire interaction");
                    }
                }
            }
            UiOp::Tick(millis) => {
                scene.pump(millis);
                let _ = scene
                    .store
                    .publish_frame(&mut scene.tree, [])
                    .unwrap()
                    .into_actions()
                    .collect::<Vec<_>>();
            }
            UiOp::FinishExit if scene.tree.animation_running(panel) => {
                let _ = scene.tree.tick_animations(0.2);
                if !obsolete.is_some_and(|epoch| scene.tree.has_transition_completion(panel, epoch))
                {
                    return Err("completed exit did not queue its authored handler");
                }
            }
            UiOp::FinishExit => {}
            UiOp::DeliverExit => {
                if scene
                    .store
                    .publish_frame(&mut scene.tree, [])
                    .unwrap()
                    .actions
                    .len()
                    != 1
                {
                    return Err("an unreversed exit did not dispatch its handler");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn shrinkable_presence_sequences_freeze_and_reverse() {
    use UiOp::*;
    check_ops(
        vec![Open, CloseAndClear, FinishExit, DeliverExit],
        run_presence,
    );
    let mut ops = vec![
        Open,
        CloseAndClear,
        Tick(1),
        Open,
        Tick(150),
        CloseAndClear,
        FinishExit,
        Open,
    ];
    let mut seed = 0xa135_u32;
    for _ in 0..56 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ops.push(match (seed >> 16) % 5 {
            0 | 1 => Open,
            2 | 3 => CloseAndClear,
            _ => Tick(u64::from(seed % 160)),
        });
    }
    check_ops(ops, run_presence);
}

fn extend_ops<Op: Copy>(ops: &mut Vec<Op>, alphabet: &[Op]) {
    let mut seed = 0x4b81_u32;
    for _ in 0..64 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ops.push(alphabet[(seed >> 16) as usize % alphabet.len()]);
    }
}

fn check_ops<Op: Copy + std::fmt::Debug>(
    mut ops: Vec<Op>,
    run: impl Fn(&[Op]) -> Result<(), &'static str>,
) {
    let Err(signature) = run(&ops) else { return };
    let mut granularity = 2;
    while !ops.is_empty() {
        let chunk = ops.len().div_ceil(granularity);
        if let Some(shorter) = (0..ops.len()).step_by(chunk).find_map(|start| {
            let mut shorter = ops.clone();
            shorter.drain(start..(start + chunk).min(ops.len()));
            (run(&shorter) == Err(signature)).then_some(shorter)
        }) {
            ops = shorter;
            granularity = granularity.saturating_sub(1).max(2);
        } else if granularity >= ops.len() {
            break;
        } else {
            granularity = (granularity * 2).min(ops.len());
        }
    }
    panic!("{signature}: {ops:?}");
}

#[test]
fn reducing_capacity_never_evicts_accepted_toasts() {
    let mut scene = Scene::new(
        r#"
        @fret(1)

        extern capacity: Int = "capacity"
        template Main {
            toast_viewport &deck {
                key: "deck"
                queue-capacity: capacity
                box @part(item) {
                    text @part(message) {
                        value: ""
                    }
                }
            }
        }
    "#,
    );
    let deck = scene.control("deck");
    scene.set("capacity", 4_i64);
    scene.pump(0);
    let first = scene
        .base
        .push_toast(&mut scene.tree, deck, Toast::new("Persistent", None))
        .unwrap();
    let mut urgent = Toast::new("Urgent after persistent", None);
    urgent.urgent = true;
    let second = scene
        .base
        .push_toast(&mut scene.tree, deck, urgent)
        .unwrap();
    scene.set("capacity", 1_i64);
    scene.pump(0);
    assert_eq!(
        scene
            .base
            .toast_presentations(deck)
            .map(|card| card.id)
            .collect::<Vec<_>>(),
        [first, second]
    );
    assert!(
        scene
            .base
            .push_toast(&mut scene.tree, deck, Toast::new("No room", None))
            .is_none()
    );
    let item = scene
        .base
        .state(deck)
        .unwrap()
        .part(PartId("item"))
        .unwrap();
    assert_eq!(
        scene.tree.state_attr(item, "data-toast-id"),
        Some(first.to_string().as_str())
    );
}

#[test]
fn tooltip_duration_drives_hover_dwell() {
    let mut scene = Scene::new(
        r#"@fret(1)
template Main {
    tooltip { key: "tip"; delay: 250ms
        box @part(trigger) { key: "trigger"; width: 100px; height: 32px; }
        text("Help") @part(content)
    }
}
"#,
    );
    let tip = scene.control("tip");
    scene.hover("trigger");
    scene.pump(249);
    assert!(!scene.presented(tip));
    scene.pump(1);
    assert!(scene.presented(tip));
}

#[test]
fn stationary_scroll_clears_tooltip_dwell_and_visible_hover() {
    for shown in [false, true] {
        let mut scene = Scene::new(
            r#"@fret(1)
template Main {
    scroll_view {
        key: "scroll"; width: 180px; height: 100px;
        box {
            height: 280px; flex-shrink: 0;
            tooltip { key: "tip"; delay: 250ms;
                box @part(trigger) { key: "trigger"; width: 100px; height: 32px; }
                text("Help") @part(content)
            }
        }
    }
}
"#,
        );
        let tip = scene.control("tip");
        scene.hover("trigger");
        scene.pump(if shown { 250 } else { 200 });
        assert_eq!(scene.presented(tip), shown);
        let scroll = scene.node("scroll");
        assert!(scene.tree.set_scroll_offset(scroll, [0.0, 25.0]));
        scene.pump(250);
        assert!(!scene.presented(tip));
    }
}
