//! Seat-isolation contracts for HUD skins.

use fret_core::NavDirection;

use crate::matrix::{MatrixSession, StepError, drivers::MultiSeatDriver, harness::require};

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
