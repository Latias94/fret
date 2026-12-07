//! Contracts for dialog, collection, and form semantics.

use fret_a11y::accesskit::{Role, Toggled};
use fret_core::semantics::SemanticsFlags;

use crate::matrix::{
    MatrixSession, Modality, Perturbation, StepError,
    drivers::{CollectionDriver, FormDriver, OverlayDriver},
    harness::{focused, require},
};

/// Opens a modal, checks input isolation, dismisses it, and observes focus return.
/// Maps `dialog.trigger`, `dialog.panel`, and `dialog.close`.
pub fn run_dialog_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let dialog = OverlayDriver {
        trigger: "dialog.trigger",
        panel: "dialog.panel",
        close: "dialog.close",
    };
    let opener = session.node(dialog.trigger)?;
    require(dialog.presented_panel(session)?.is_none(), || {
        "dialog starts open".into()
    })?;
    dialog.open(session)?;
    let panel = dialog
        .presented_panel(session)?
        .ok_or_else(|| StepError::contract("dialog did not present its panel"))?;
    check_dialog(session, opener, panel)?;
    session.interrupt()?;
    let presented = dialog.presented_panel(session)?;
    require(presented == Some(panel), || {
        format!("dialog presentation changed at the checkpoint: {panel:?} -> {presented:?}")
    })?;
    check_dialog(session, opener, panel)?;
    dialog.dismiss(session)?;
    require(dialog.presented_panel(session)?.is_none(), || {
        "dismissed dialog is still presented".into()
    })?;
    require(session.accesskit_node(panel).is_none(), || {
        "dismissed dialog is still published to AccessKit".into()
    })?;
    let focus = focused(session, session.modality().seat());
    require(focus == Some(opener), || {
        format!("dialog did not restore opener {opener:?}, focus is {focus:?}")
    })
}

fn check_dialog(
    session: &MatrixSession<'_>,
    opener: fret_core::NodeId,
    panel: fret_core::NodeId,
) -> Result<(), StepError> {
    let ui = session.tester();
    require(!ui.tree.modal_allows(ui.root(), opener), || {
        "modal dialog allows interaction with its opener".into()
    })?;
    let in_panel = focused(session, session.modality().seat()).is_some_and(|focus| {
        std::iter::successors(Some(focus), |&node| ui.tree.parent(node)).any(|node| node == panel)
    });
    require(in_panel, || "dialog focus is outside the panel".into())?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(panel)
                .is_some_and(|node| node.role() == Role::Dialog),
            || "dialog panel has no native Dialog role".into(),
        )?;
    }
    Ok(())
}

/// Selects the second option and verifies exclusive, persistent selection in a ListBox.
/// Maps `collection.list`, `collection.first`, `collection.second`, and optionally
/// `collection.trigger` for a popup select. The first option may start selected.
pub fn run_collection_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let collection = CollectionDriver {
        list: "collection.list",
        trigger: session
            .has_locator("collection.trigger")
            .then_some("collection.trigger"),
    };
    let first = "collection.first";
    let second = "collection.second";
    collection.enter(session)?;
    let list = session.node(collection.list)?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(list)
                .is_some_and(|node| node.role() == Role::ListBox),
            || "collection has no native ListBox role".into(),
        )?;
    }
    check_selected(session, second, false)?;
    session.interrupt()?;
    require(session.node(collection.list)? == list, || {
        "collection lost the listbox at the checkpoint".into()
    })?;
    collection.choose(session, second)?;
    if let Some(trigger) = collection.trigger {
        require(
            session.find(collection.list)?.is_none()
                || !session.tester().tree.layers().contains(list),
            || "select popup remained open after selection".into(),
        )?;
        require(
            focused(session, session.modality().seat()) == Some(session.node(trigger)?),
            || "select did not return focus to its trigger".into(),
        )?;
        collection.enter(session)?;
    }
    check_selected(session, first, false)?;
    check_selected(session, second, true)?;
    collection.choose(session, first)?;
    if collection.trigger.is_some() {
        require(!session.tester().tree.layers().contains(list), || {
            "select popup did not close on the second selection".into()
        })
    } else {
        check_selected(session, first, true)?;
        check_selected(session, second, false)
    }
}

fn check_selected(
    session: &MatrixSession<'_>,
    endpoint: &str,
    expected: bool,
) -> Result<(), StepError> {
    let option = session.node(endpoint)?;
    let selected = session
        .tester()
        .tree
        .semantic_node(option)
        .map(|node| node.flags.contains(SemanticsFlags::SELECTED));
    require(selected == Some(expected), || {
        format!("{endpoint} selected={selected:?}, expected {expected}")
    })?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(option)
                .is_some_and(|node| node.is_selected() == Some(expected)),
            || format!("{endpoint} has incorrect native selection; expected {expected}"),
        )?;
    }
    Ok(())
}

/// Checks both transitions of an initially unpressed `toggle.trigger`.
/// A pointer press interrupted by window blur must require a fresh activation.
pub fn run_toggle_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let toggle = FormDriver {
        trigger: "toggle.trigger",
    };
    check_pressed(session, toggle, false)?;
    toggle.activate_with_interrupt(session)?;
    if session.perturbation() == Perturbation::WindowBlur
        && matches!(session.modality(), Modality::Mouse | Modality::Touch)
    {
        check_pressed(session, toggle, false)?;
        toggle.activate(session)?;
    }
    check_pressed(session, toggle, true)?;
    toggle.activate(session)?;
    check_pressed(session, toggle, false)
}

fn check_pressed(
    session: &MatrixSession<'_>,
    toggle: FormDriver<'_>,
    expected: bool,
) -> Result<(), StepError> {
    let pressed = toggle.pressed(session)?;
    require(pressed == expected, || {
        format!("toggle pressed={pressed}, expected {expected}")
    })?;
    if session.accesskit().is_some() {
        let trigger = session.node(toggle.trigger)?;
        let toggled = if expected {
            Toggled::True
        } else {
            Toggled::False
        };
        require(
            session.accesskit_node(trigger).is_some_and(|node| {
                node.role() == Role::Button && node.data().toggled() == Some(toggled)
            }),
            || format!("toggle has incorrect native pressed state; expected {toggled:?}"),
        )?;
    }
    Ok(())
}
