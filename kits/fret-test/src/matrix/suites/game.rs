//! Seat-isolation, radial menu, inventory transfer, keybind capture, and typewriter contracts.

use fret_a11y::accesskit::Role;
use fret_core::{NavDirection, UiAction};
use fret_data::UiValue;

use crate::matrix::{
    MatrixSession, Modality, Perturbation, StepError,
    drivers::{
        InputCaptureDriver, MultiSeatDriver, RadialDriver, SlotTransferDriver, TypewriterDriver,
    },
    harness::require,
    suites::trigger_count,
};

/// Aims east on a two-sector wheel, checks blur cancellation and confirms `matrix.selected("east")`.
/// Maps `radial.root` and `radial.east`.
pub fn run_radial_menu_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = RadialDriver {
        root: "radial.root",
        item: "radial.east",
    };
    let root = session.node(driver.root)?;
    let item = session.node(driver.item)?;
    let select_count = |session: &MatrixSession<'_>| {
        trigger_count(session, "matrix.selected", Some(&"east".into()))
    };
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(root)
                .is_some_and(|node| node.role() == Role::Menu)
                && session
                    .accesskit_node(item)
                    .is_some_and(|node| node.role() == Role::MenuItem),
            || "radial wheel did not publish Menu and MenuItem roles".into(),
        )?;
    }
    let aimed = |session: &MatrixSession<'_>| {
        session
            .tester()
            .tree
            .pseudo_state(item)
            .contains(fret_core::PseudoState::SELECTED)
    };
    let mut contact = driver.aim(session)?;
    if session.modality() != Modality::AccessKit {
        require(aimed(session), || "east sector was not highlighted".into())?;
    }
    require(select_count(session) == 0, || {
        "aiming activated a command before confirmation".into()
    })?;
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur {
        require(!aimed(session), || {
            "window blur did not clear radial aim".into()
        })?;
        if contact.is_some() {
            driver.select(session, contact)?;
            require(select_count(session) == 0, || {
                "stale release selected a radial item after blur".into()
            })?;
        }
        contact = driver.aim(session)?;
    }
    require(session.node(driver.root)? == root, || {
        "radial menu lost its retained root".into()
    })?;
    driver.select(session, contact)?;
    require(select_count(session) == 1, || {
        "radial menu did not select east exactly once".into()
    })
}

/// Moves two gamepad seats independently through `seat.first` and `seat.next`.
/// `seat.first` is the first focus candidate and `seat.next` is its down neighbor.
pub fn run_seat_focus_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = MultiSeatDriver::for_session(session)?;
    let first = session.node("seat.first")?;
    let next = session.node("seat.next")?;
    driver.navigate(session, driver.primary, NavDirection::Down)?;
    check_focus(session, driver, [Some(first), None])?;
    driver.navigate(session, driver.secondary, NavDirection::Down)?;
    check_focus(session, driver, [Some(first), Some(first)])?;
    driver.navigate(session, driver.primary, NavDirection::Down)?;
    check_focus(session, driver, [Some(next), Some(first)])?;
    session.interrupt()?;
    check_focus(session, driver, [Some(next), Some(first)])?;
    driver.navigate(session, driver.secondary, NavDirection::Down)?;
    check_focus(session, driver, [Some(next), Some(next)])
}

fn check_focus(
    session: &MatrixSession<'_>,
    driver: MultiSeatDriver,
    expected: [Option<fret_core::NodeId>; 2],
) -> Result<(), StepError> {
    let actual = driver.focus(session);
    require(actual == expected, || {
        format!("expected seat focus {expected:?}, got {actual:?}")
    })
}

/// Transfers an item from `transfer.source` to `transfer.dest` via pointer drag or keyboard/gamepad
/// pick-move-drop, verifying mid-transfer state, window-blur cancellation, and transfer payload.
/// Maps `transfer.root`, `transfer.source`, and `transfer.dest`.
pub fn run_slot_transfer_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = SlotTransferDriver {
        source: "transfer.source",
        dest: "transfer.dest",
    };
    let root = session.node("transfer.root")?;
    let source = session.node("transfer.source")?;
    let mut drag = driver.begin_transfer(session)?;
    require(
        session
            .tester()
            .tree
            .state_attr(root, "data-transfer-active")
            == Some("true"),
        || "slot_transfer did not activate on pickup".into(),
    )?;
    require(
        session.tester().tree.state_attr(source, "data-picked") == Some("true"),
        || "slot_transfer source slot did not project data-picked=true".into(),
    )?;
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur {
        require(
            session
                .tester()
                .tree
                .state_attr(root, "data-transfer-active")
                .is_none(),
            || "window blur did not cancel active slot_transfer".into(),
        )?;
        drag = driver.begin_transfer(session)?;
    }
    let actions_before = session.output().actions.len();
    driver.complete_transfer(session, drag)?;
    require(
        session
            .tester()
            .tree
            .state_attr(root, "data-transfer-active")
            .is_none(),
        || "slot_transfer stayed active after completion".into(),
    )?;
    let transferred = session.output().actions[actions_before..]
        .iter()
        .any(|action| {
            matches!(
                action,
                UiAction::Trigger {
                    payload: Some(UiValue::Object(fields)),
                    ..
                } if fields.get("from").and_then(UiValue::as_str) == Some("sword")
                    && fields.get("to").and_then(UiValue::as_str) == Some("shield")
            )
        });
    require(transferred, || {
        format!(
            "slot_transfer did not publish expected transfer payload: {:?}",
            &session.output().actions[actions_before..]
        )
    })
}

/// Arms `input_capture`, verifies window-blur disarm/retry and mid-capture reload, and intercepts
/// the next device-appropriate chord/button/navigation input without leaking it.
/// Maps `capture.root` and `capture.trigger`.
pub fn run_input_capture_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = InputCaptureDriver {
        trigger: "capture.trigger",
    };
    let trigger = session.node(driver.trigger)?;
    driver.arm(session)?;
    require(
        session.tester().tree.state_attr(trigger, "data-capturing") == Some("true"),
        || "input_capture did not arm on activation".into(),
    )?;
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur {
        require(
            session
                .tester()
                .tree
                .state_attr(trigger, "data-capturing")
                .is_none(),
            || "window blur did not disarm input_capture".into(),
        )?;
        driver.arm(session)?;
    } else {
        require(
            session.tester().tree.state_attr(trigger, "data-capturing") == Some("true"),
            || "input_capture lost armed state across checkpoint".into(),
        )?;
    }
    let actions_before = session.output().actions.len();
    let expected = driver.send_binding(session)?;
    require(
        session
            .tester()
            .tree
            .state_attr(trigger, "data-capturing")
            .is_none(),
        || "input_capture stayed armed after capturing input".into(),
    )?;
    let rebound = session.output().actions[actions_before..]
        .iter()
        .any(|action| {
            matches!(
                action,
                UiAction::Trigger {
                    action: id,
                    payload: Some(UiValue::Str(binding)),
                    ..
                } if session.tester().store.action_interner().resolve(*id) == Some("matrix.rebound")
                    && binding.as_ref() == expected
            )
        });
    require(rebound, || {
        format!(
            "input_capture did not publish rebound payload {expected:?}: {:?}",
            &session.output().actions[actions_before..]
        )
    })
}

/// Exercises `typewriter` reduced-motion instant reveal, zero-reflow fast-complete, and dialogue advance.
/// Maps `typewriter.root`, `typewriter.text`, and `typewriter.advance`.
pub fn run_typewriter_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = TypewriterDriver {
        advance: "typewriter.advance",
    };
    let root = session.node("typewriter.root")?;
    let text_node = session.node("typewriter.text")?;
    let initial_bounds = session
        .tester()
        .tree
        .local_bounds(text_node)
        .ok_or_else(|| StepError::contract("typewriter.text has no layout bounds"))?;

    if session.perturbation() == Perturbation::ReducedMotion {
        require(
            session.tester().tree.state_attr(root, "data-state") == Some("complete"),
            || "reduced-motion typewriter did not complete immediately".into(),
        )?;
        require(
            session
                .tester()
                .tree
                .text_style(text_node)
                .and_then(|style| style.visible_chars)
                .is_none(),
            || "reduced-motion typewriter kept a visible_chars cap".into(),
        )?;
    } else {
        require(
            session.tester().tree.state_attr(root, "data-state") == Some("revealing"),
            || "typewriter did not start in revealing state".into(),
        )?;
        let before_complete = session.output().actions.len();
        driver.trigger(session)?;
        require(
            session.tester().tree.state_attr(root, "data-state") == Some("complete"),
            || "first typewriter trigger did not fast-complete".into(),
        )?;
        let after_bounds = session
            .tester()
            .tree
            .local_bounds(text_node)
            .ok_or_else(|| StepError::contract("typewriter.text lost bounds after complete"))?;
        require(
            (after_bounds.width - initial_bounds.width).abs() < 0.01
                && (after_bounds.height - initial_bounds.height).abs() < 0.01,
            || {
                format!(
                    "typewriter text reflowed on complete: {initial_bounds:?} -> {after_bounds:?}"
                )
            },
        )?;
        let completed = session.output().actions[before_complete..]
            .iter()
            .any(|action| {
                matches!(action, UiAction::Trigger { action: id, .. }
                    if session.tester().store.action_interner().resolve(*id) == Some("matrix.tw-complete"))
            });
        require(completed, || {
            format!(
                "typewriter did not emit complete action: {:?}",
                &session.output().actions[before_complete..]
            )
        })?;
    }

    session.interrupt()?;
    let before_advance = session.output().actions.len();
    driver.trigger(session)?;
    let advanced = session.output().actions[before_advance..]
        .iter()
        .any(|action| {
            matches!(action, UiAction::Trigger { action: id, .. }
                if session.tester().store.action_interner().resolve(*id) == Some("matrix.tw-advance"))
        });
    require(advanced, || {
        format!(
            "second typewriter trigger did not emit advance action: {:?}",
            &session.output().actions[before_advance..]
        )
    })
}
