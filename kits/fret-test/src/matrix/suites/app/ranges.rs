use fret_a11y::accesskit::{Orientation, Role};

use crate::matrix::{
    MatrixSession, Modality, StepError,
    drivers::range::{RangeDriver, wheel_down},
    harness::require,
};

/// Adjusts `range.handle` and checks that the Slider's exposed value follows the edit.
pub fn run_slider_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = RangeDriver {
        handle: "range.handle",
        vertical: false,
    };
    let before = driver.value(session)?;
    driver.increase(session)?;
    check_increased(
        session,
        &driver,
        before,
        Role::Slider,
        Orientation::Horizontal,
    )
}

/// Resizes `range.first` through `range.handle`, verifying both geometry and native control.
pub fn run_split_pane_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = RangeDriver {
        handle: "range.handle",
        vertical: false,
    };
    let first = session.node("range.first")?;
    let width = |session: &MatrixSession<'_>| {
        session
            .tester()
            .tree
            .local_bounds(first)
            .map(|rect| rect.width)
            .ok_or_else(|| StepError::contract("primary split pane has no bounds"))
    };
    let initial_width = width(session)?;
    let before = driver.value(session)?;
    driver.increase(session)?;
    check_increased(
        session,
        &driver,
        before,
        Role::Splitter,
        Orientation::Vertical,
    )?;
    require(width(session)? > initial_width, || {
        "increasing split ratio did not widen the first pane".into()
    })?;
    if let Some(handle) = session.accesskit_node(session.node(driver.handle)?) {
        let primary = session
            .accesskit_node(first)
            .ok_or_else(|| StepError::contract("first pane has no native node"))?;
        require(handle.data().controls() == [primary.locate().0], || {
            "splitter does not control the first pane".into()
        })?;
    }
    Ok(())
}

/// Scrolls `range.viewport` through the wheel or `range.handle` and checks the exposed offset.
pub fn run_scroll_area_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let driver = RangeDriver {
        handle: "range.handle",
        vertical: true,
    };
    let viewport = session.node("range.viewport")?;
    let before = driver.value(session)?;
    let before_last_scroll = if session.modality() == Modality::Mouse {
        wheel_down(session, "range.viewport")?;
        let scrolled = driver.value(session)?;
        require(scrolled > before, || {
            "first wheel step did not scroll".into()
        })?;
        session.interrupt()?;
        require(driver.value(session)? == scrolled, || {
            "scroll offset changed at the checkpoint".into()
        })?;
        wheel_down(session, "range.viewport")?;
        scrolled
    } else {
        driver.increase(session)?;
        before
    };
    check_increased(
        session,
        &driver,
        before_last_scroll,
        Role::ScrollBar,
        Orientation::Vertical,
    )?;
    let [_, y] = session.tester().tree.scroll_offset(viewport);
    require((f64::from(y) - driver.value(session)?).abs() < 0.01, || {
        format!("vertical scrollbar does not track viewport offset {y}")
    })
}

fn check_increased(
    session: &MatrixSession<'_>,
    driver: &RangeDriver<'_>,
    before: f64,
    role: Role,
    orientation: Orientation,
) -> Result<(), StepError> {
    let value = driver.value(session)?;
    require(value > before, || {
        format!("{} did not increase: {before} -> {value}", driver.handle)
    })?;
    if session.accesskit().is_some() {
        let node = session.node(driver.handle)?;
        require(
            session.accesskit_node(node).is_some_and(|node| {
                node.role() == role
                    && node.numeric_value() == Some(value)
                    && node.data().orientation() == Some(orientation)
            }),
            || {
                format!(
                    "{} did not publish {role:?} {orientation:?} value {value}",
                    driver.handle
                )
            },
        )?;
    }
    Ok(())
}
