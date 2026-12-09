//! Interaction contracts for App, Studio, and Game surfaces.
//!
//! Pass a contract function to [`super::MatrixRunner::run`] with the fixture list and its
//! modality and perturbation axes. Each function describes the logical endpoints it expects.

pub mod app;
pub mod game;
pub mod studio;

use fret_core::UiAction;
use fret_data::UiValue;

use super::MatrixSession;

fn trigger_count(session: &MatrixSession<'_>, name: &str, payload: Option<&UiValue>) -> usize {
    let store = &session.tester().store;
    session
        .output()
        .actions
        .iter()
        .filter(|action| {
            matches!(action, UiAction::Trigger { action, payload: actual, .. }
            if store.action_interner().resolve(*action) == Some(name) && actual.as_ref() == payload)
        })
        .count()
}
