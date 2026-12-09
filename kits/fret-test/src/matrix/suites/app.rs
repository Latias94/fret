//! Contracts for dialog, collection, form, menu, tabs, and carousel semantics.

mod editors;
mod popups;
mod ranges;

pub use editors::{
    run_accordion_contract, run_form_contract, run_hold_button_contract, run_pin_input_contract,
};
pub use popups::{
    run_combobox_contract, run_command_palette_contract, run_context_menu_contract,
    run_hover_card_contract, run_menu_bar_contract, run_popover_contract,
    run_toast_viewport_contract, run_tooltip_contract,
};
pub use ranges::{run_scroll_area_contract, run_slider_contract, run_split_pane_contract};

use fret_a11y::accesskit::{Role, Toggled};
use fret_core::semantics::SemanticsFlags;

use crate::matrix::{
    MatrixSession, Modality, Perturbation, StepError,
    drivers::{
        CarouselDriver, CollectionDriver, FormDriver, MenuDriver, OverlayDriver, TabsDriver,
    },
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

/// Opens a menu popup, checks roving item activation and dismissal, and verifies focus return.
/// Maps `menu.trigger`, `menu.panel`, `menu.first`, and `menu.second`.
pub fn run_menu_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let menu = MenuDriver {
        trigger: "menu.trigger",
    };
    let trigger = session.node(menu.trigger)?;
    let panel_presented =
        |session: &MatrixSession<'_>| -> Result<Option<fret_core::NodeId>, StepError> {
            Ok(session
                .find("menu.panel")?
                .filter(|&panel| session.tester().tree.layers().contains(panel)))
        };
    require(panel_presented(session)?.is_none(), || {
        "menu starts open".into()
    })?;
    menu.open(session)?;
    let panel = panel_presented(session)?
        .ok_or_else(|| StepError::contract("menu did not present its popup panel"))?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(panel)
                .is_some_and(|node| node.role() == Role::Menu),
            || "menu panel has no native Menu role".into(),
        )?;
    }
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur {
        require(panel_presented(session)?.is_none(), || {
            "window blur did not light-dismiss the open menu".into()
        })?;
        menu.open(session)?;
    } else {
        require(panel_presented(session)? == Some(panel), || {
            "menu lost its panel across the checkpoint".into()
        })?;
    }
    menu.choose(session, "menu.second")?;
    require(panel_presented(session)?.is_none(), || {
        "menu stayed open after selecting an item".into()
    })?;
    require(
        focused(session, session.modality().seat()) == Some(trigger),
        || "menu did not return focus to its trigger after selection".into(),
    )?;
    menu.open(session)?;
    require(panel_presented(session)?.is_some(), || {
        "menu did not reopen".into()
    })?;
    menu.dismiss(session)?;
    require(panel_presented(session)?.is_none(), || {
        "menu stayed open after dismiss".into()
    })?;
    require(
        focused(session, session.modality().seat()) == Some(trigger),
        || "menu did not return focus to its trigger after dismiss".into(),
    )
}

/// Switches between two tabs and verifies exclusive selection, panel visibility, and AccessKit roles.
/// Maps `tabs.first`, `tabs.second`, `tabs.panel_first`, and `tabs.panel_second`.
pub fn run_tabs_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let tabs = TabsDriver;
    check_tab_state(session, "tabs.first", "tabs.panel_first", true)?;
    check_tab_state(session, "tabs.second", "tabs.panel_second", false)?;
    tabs.select_with_interrupt(session, "tabs.first", "tabs.second", true)?;
    if session.perturbation() == Perturbation::WindowBlur
        && matches!(session.modality(), Modality::Mouse | Modality::Touch)
    {
        check_tab_state(session, "tabs.first", "tabs.panel_first", true)?;
        tabs.select(session, "tabs.first", "tabs.second", true)?;
    }
    check_tab_state(session, "tabs.first", "tabs.panel_first", false)?;
    check_tab_state(session, "tabs.second", "tabs.panel_second", true)?;
    tabs.select(session, "tabs.second", "tabs.first", false)?;
    check_tab_state(session, "tabs.first", "tabs.panel_first", true)?;
    check_tab_state(session, "tabs.second", "tabs.panel_second", false)
}

fn check_tab_state(
    session: &MatrixSession<'_>,
    tab_endpoint: &str,
    panel_endpoint: &str,
    expected: bool,
) -> Result<(), StepError> {
    let tab = session.node(tab_endpoint)?;
    let panel = session.node(panel_endpoint)?;
    let tree = &session.tester().tree;
    let selected = tree
        .semantic_node(tab)
        .map(|node| node.flags.contains(SemanticsFlags::SELECTED));
    require(selected == Some(expected), || {
        format!("{tab_endpoint} selected={selected:?}, expected {expected}")
    })?;
    let painted = tree.eligibility(panel).is_painted();
    require(painted == expected, || {
        format!("{panel_endpoint} painted={painted}, expected {expected}")
    })?;
    if session.accesskit().is_some() {
        require(
            session.accesskit_node(tab).is_some_and(|node| {
                node.role() == Role::Tab && node.is_selected() == Some(expected)
            }),
            || format!("{tab_endpoint} has incorrect native Tab state; expected {expected}"),
        )?;
        if expected {
            require(
                session
                    .accesskit_node(panel)
                    .is_some_and(|node| node.role() == Role::TabPanel),
                || format!("{panel_endpoint} has no native TabPanel role"),
            )?;
        }
    }
    Ok(())
}

/// Steps a two-slide non-wrapping carousel forward and back, checking slide visibility and button states.
/// Maps `carousel.previous`, `carousel.next`, `carousel.slide_first`, and `carousel.slide_second`.
pub fn run_carousel_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let carousel = CarouselDriver {
        previous: "carousel.previous",
        next: "carousel.next",
    };
    check_carousel_page(session, 1)?;
    carousel.step_with_interrupt(session, carousel.next)?;
    if session.perturbation() == Perturbation::WindowBlur
        && matches!(session.modality(), Modality::Mouse | Modality::Touch)
    {
        check_carousel_page(session, 1)?;
        carousel.step(session, carousel.next)?;
    }
    check_carousel_page(session, 2)?;
    carousel.step(session, carousel.previous)?;
    check_carousel_page(session, 1)
}

fn check_carousel_page(session: &MatrixSession<'_>, page: usize) -> Result<(), StepError> {
    let first = session.node("carousel.slide_first")?;
    let second = session.node("carousel.slide_second")?;
    let previous = session.node("carousel.previous")?;
    let next = session.node("carousel.next")?;
    let tree = &session.tester().tree;
    let first_visible = tree.eligibility(first).is_painted();
    let second_visible = tree.eligibility(second).is_painted();
    require(
        first_visible == (page == 1) && second_visible == (page == 2),
        || {
            format!(
                "carousel page {page} slide visibility mismatch: first={first_visible}, second={second_visible}"
            )
        },
    )?;
    let prev_disabled = tree
        .semantic_node(previous)
        .is_some_and(|node| node.flags.contains(SemanticsFlags::DISABLED));
    let next_disabled = tree
        .semantic_node(next)
        .is_some_and(|node| node.flags.contains(SemanticsFlags::DISABLED));
    require(
        prev_disabled == (page == 1) && next_disabled == (page == 2),
        || {
            format!(
                "carousel page {page} button disabled mismatch: prev={prev_disabled}, next={next_disabled}"
            )
        },
    )?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(next)
                .is_some_and(|node| node.role() == Role::Button),
            || "carousel next control has no native Button role".into(),
        )?;
    }
    Ok(())
}
