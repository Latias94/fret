use fret_base::CONTROL_TAGS;
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, PseudoState, UiAction,
    WakeDemand, WakeReason, input::PointerPhase,
};
use fret_data::parse_blueprint;

use super::{
    FretTester, Observations, node,
    runner::{FrameAudit, STEP},
};

fn mount(source: &str, frames: &mut FrameAudit<'_>) -> FretTester {
    let mut ui = FretTester::mount(
        parse_blueprint(source).unwrap(),
        "Main",
        (220.0, 100.0),
        CONTROL_TAGS,
    )
    .unwrap();
    frames.settle(&mut ui);
    ui
}

fn trigger_count(ui: &mut FretTester, name: &str, target: NodeId) -> usize {
    ui.take_output()
        .actions
        .iter()
        .filter(|action| {
            matches!(action, UiAction::Trigger { action, source, .. }
                if *source == target && ui.store.action_interner().resolve(*action) == Some(name))
        })
        .count()
}

pub(super) fn pin_input(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    let mut ui = mount(
        r#"@fret(1)
action submit() = "pin.submit"
template Main {
    pin_input {
        length: 3
        pattern: "numeric"
        default-value: "12"
        text_input @part(input) {
            key: "input"
            width: 120px; height: 24px
            on submit => emit submit()
        }
    }
}
"#,
        frames,
    );
    let input = node(&ui, "input");
    assert!(ui.tree.set_focus_in(ui.root(), input));
    let text = ["あ", "ß"][usize::from(mode & 1)];
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: text.into(),
            selection_utf16: None,
        })
        .consumed
    );
    if mode & 2 != 0 {
        ui.dispatch(InputEvent::ImePreedit {
            text: "".into(),
            selection_utf16: None,
        });
    }
    frames.settle(&mut ui);
    let commit = ui.dispatch(InputEvent::TextCommit(text.into()));
    assert!(commit.consumed && commit.ime_owned);
    frames.settle(&mut ui);
    assert!(ui.tree.marked_range_utf16(input).is_none());
    assert_eq!(ui.tree.text_edit(input).unwrap().draft(), "12");

    let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
    for event in [
        InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        },
        InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: true,
        },
        InputEvent::KeyUp {
            stroke: stroke.clone(),
        },
    ] {
        assert!(ui.dispatch(event).ime_owned);
        frames.present(&mut ui, STEP, "PinInput composition key");
        assert_eq!(trigger_count(&mut ui, "pin.submit", input), 0);
    }
    assert!(
        !ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false
        })
        .ime_owned
    );
    ui.dispatch(InputEvent::KeyUp { stroke });
    frames.settle(&mut ui);
    assert_eq!(trigger_count(&mut ui, "pin.submit", input), 1);
    observed.pin_submissions += 1;
}

pub(super) fn tabs(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    let mut ui = mount(
        r#"@fret(1)
state selected: String = "one"
template Main {
    tabs {
        key: "tabs"
        value <=> selected
        row @part(strip) {
            box @part(tab) { key: "one"; item-key: "one"; width: 50px; height: 26px; }
            box @part(tab) { key: "two"; item-key: "two"; width: 50px; height: 26px; }
        }
        box @part(panel) { item-key: "one"; text("First panel") }
        box @part(panel) { item-key: "two"; text("Second panel") }
    }
}
"#,
        frames,
    );
    let first = node(&ui, "one");
    let last = node(&ui, "two");
    assert!(ui.tree.set_focus_in(ui.root(), first));
    if mode & 1 == 0 {
        let stroke = KeyStroke::logical(KeyCode::End, Default::default());
        ui.dispatch(InputEvent::KeyDown {
            stroke: stroke.clone(),
            repeat: false,
        });
        ui.dispatch(InputEvent::KeyUp { stroke });
    } else {
        let point = center(&ui, last);
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            ui.dispatch(phase.at(PointerId::Mouse, point));
            frames.settle(&mut ui);
        }
    }
    frames.settle(&mut ui);
    let tabs = ui.base.control(node(&ui, "tabs")).unwrap();
    assert_eq!(
        ui.base.state(tabs).unwrap().accepted_value().as_str(),
        Some("two")
    );
    assert!(ui.tree.pseudo_state(last).contains(PseudoState::SELECTED));
    assert!(!ui.tree.pseudo_state(first).contains(PseudoState::SELECTED));
    assert_eq!(ui.tree.focused(), Some(last));
    observed.tab_selections += 1;
}

pub(super) fn hold_button(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    let mut ui = mount(
        r#"@fret(1)
action held() = "hold.complete"
template Main {
    col {
        hold_button {
            hold-duration: 300ms
            on press => emit held()
            box @part(trigger) { key: "hold"; width: 120px; height: 24px; }
        }
    }
}
"#,
        frames,
    );
    let target = node(&ui, "hold");
    let point = center(&ui, target);
    let pointer = if mode & 2 == 0 {
        PointerId::Mouse
    } else {
        PointerId::Touch(3)
    };
    let cancel = mode & 1 != 0;
    let button = PointerButton::Primary;
    ui.dispatch(PointerPhase::Down(button).at(pointer, point));
    let has_timer = |ui: &FretTester| {
        ui.tree.wake_leases(ui.root()).any(|lease| {
            lease.lease.reason == WakeReason::Controller
                && lease.lease.demand == WakeDemand::ContinuousFrame
        })
    };
    for step in 1..=21 {
        frames.settle(&mut ui);
        let expected = usize::from(!cancel && step == 19);
        assert_eq!(
            trigger_count(&mut ui, "hold.complete", target),
            expected,
            "HoldButton step {step}"
        );
        if step == 1 {
            assert!(has_timer(&ui));
        }
        if cancel && step == 5 {
            ui.dispatch(InputEvent::PointerCancel { id: pointer });
            assert!(!has_timer(&ui));
            assert!(ui.tree.pointer_capture(pointer).is_none());
        }
    }
    ui.dispatch(PointerPhase::Up(button).at(pointer, point));
    frames.settle(&mut ui);
    assert_eq!(trigger_count(&mut ui, "hold.complete", target), 0);
    assert!(!has_timer(&ui));
    assert!(ui.tree.pointer_capture(pointer).is_none());
    observed.hold_completions += usize::from(!cancel);
    observed.hold_cancellations += usize::from(cancel);
}

fn center(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let rect = ui.tree.visual_bounds(node).unwrap();
    [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
}
