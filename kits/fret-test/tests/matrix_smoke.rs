#![cfg(feature = "surface-audit")]

use fret_base::TreeRow;
use fret_core::{EditPhase, SeatId, UiAction, WakeDemand, WakeReason};
use fret_data::{DataStore, patch::CustomTagSpec};
use fret_render::Color;
use fret_test::matrix::{
    Locator, MatrixConfig, MatrixRunner, MatrixSession, MemoryFixtureAssets, Modality, OracleMask,
    Perturbation, SkinFixture, SkinVariant, StepError, StepOracles,
    drivers::MultiSeatDriver,
    suites::{app, game, studio},
};

#[test]
fn continuous_wake_fails_with_the_matrix_coordinates() {
    let fixture = SkinFixture::new(
        SkinVariant::MinimalAlt,
        "main.fret",
        "Main",
        (160.0, 120.0),
        MemoryFixtureAssets::new(&[("main.fret", "@fret(1)\ntemplate Main { box {} }\n")]),
        &[],
    );
    let runner = MatrixRunner::new(MatrixConfig {
        oracles: StepOracles {
            mask: OracleMask::QUIESCENCE,
            frame_budget: 2,
            ..Default::default()
        },
        ..Default::default()
    });
    let failure = runner
        .run("wake leak", &[fixture], |session| {
            session.step_and_audit("register continuous work", |ui| {
                ui.tree.acquire_wake_lease(
                    ui.root(),
                    None,
                    WakeReason::ExternalFrameRequest,
                    WakeDemand::ContinuousFrame,
                );
                Ok(())
            })
        })
        .unwrap_err();
    assert_eq!(failure.step_index, 1);
    let message = failure.to_string();
    for detail in [
        "wake leak",
        "MinimalAlt",
        "Mouse",
        "Baseline",
        "register continuous work",
        "ContinuousFrame",
        "2 frames",
    ] {
        assert!(message.contains(detail), "missing {detail:?} in {message}");
    }
}

const SURFACE: &str = "surface.fret";
const REVISION: &str = "revision.fret";
const ORIGINAL: &str = "@fret(1)\nexport style (.matrix-surface) { bg: #224466 }\n";
const UPDATED: &str = "@fret(1)\nexport style (.matrix-surface) { bg: #552288 }\n";
const RELOAD: &[(&str, &str)] = &[(REVISION, UPDATED)];
const SURFACE_LOCATOR: (&str, Locator<'_>) = ("fixture.surface", Locator::TestId("matrix-surface"));
const SIZE: (f32, f32) = (600.0, 420.0);
const PREFERENCES: &[Perturbation] = &[
    Perturbation::Baseline,
    Perturbation::Rtl,
    Perturbation::HighContrast,
    Perturbation::ReducedMotion,
    Perturbation::TextScale2x,
    Perturbation::WindowBlur,
    Perturbation::MidGestureHotReload,
];

macro_rules! app_asset {
    ($path:literal) => {
        (
            concat!("@fret-ui/app/", $path),
            include_str!(concat!("../../../registries/fret-ui-app/", $path)),
        )
    };
}

const OFFICIAL_APP: &str = r#"@fret(1)
import "revision.fret"
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/components/dialog.fret" as dialogs
import "@fret-ui/app/components/select.fret" as choices
import "@fret-ui/app/components/toggle.fret" as toggles

export template Main {
    state selected: RowKey? = "atlas"
    state dialog_open: Bool = false
    state select_open: Bool = false
    state on: Bool = false
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        dialogs::Dialog(open <=> dialog_open, title: "Settings")
        choices::Select(label: "Project", items: ["atlas", "birch"], value <=> selected, open <=> select_open)
        toggles::Toggle(checked <=> on, label: "Grid")
    }
}
"#;

const APP_FILES: &[(&str, &str)] = &[
    (SURFACE, OFFICIAL_APP),
    (REVISION, ORIGINAL),
    app_asset!("components/dialog.fret"),
    app_asset!("components/select.fret"),
    app_asset!("components/toggle.fret"),
    app_asset!("components/button.fret"),
    app_asset!("components/field.fret"),
    app_asset!("components/overlay_motion.fret"),
    app_asset!("components/progress.fret"),
    app_asset!("themes/light.fret"),
    (
        "@fret-ui/icons/index.fret",
        include_str!("../../../registries/fret-ui-icons/index.fret"),
    ),
];

const OFFICIAL_LOCATORS: &[(&str, Locator<'_>)] = &[
    SURFACE_LOCATOR,
    (
        "dialog.trigger",
        Locator::Part {
            owner_key: "dialog",
            part: "trigger",
        },
    ),
    (
        "dialog.panel",
        Locator::Part {
            owner_key: "dialog",
            part: "content",
        },
    ),
    ("dialog.close", Locator::Key("dialog_close")),
    (
        "collection.trigger",
        Locator::Part {
            owner_key: "select",
            part: "trigger",
        },
    ),
    (
        "collection.list",
        Locator::Part {
            owner_key: "select",
            part: "content",
        },
    ),
    (
        "collection.first",
        Locator::ItemPart {
            owner_key: "select",
            part: "option",
            item_key: "atlas",
        },
    ),
    (
        "collection.second",
        Locator::ItemPart {
            owner_key: "select",
            part: "option",
            item_key: "birch",
        },
    ),
    ("toggle.trigger", Locator::Key("toggle_trigger")),
];

const VENDOR_APP: &str = r#"@fret(1)
import "revision.fret"

template Sheet {
    dialog &controller {
        flex-direction: "column"
        col {
            button @part(trigger) {
                test-id: "show-sheet"
                value: "Open"
                width: 100px
                height: 34px
            }
        }
        vendor_frame @part(content) {
            test-id: "sheet"
            role: "dialog"
            aria-label: "Settings"
            width: 260px
            height: 112px
            padding: 12px
            col {
                text("Settings")
                button @part(close) {
                    test-id: "leave-sheet"
                    autofocus: true
                    value: "Done"
                    width: 80px
                    height: 32px
                }
            }
        }
    }
}

template Picker {
    state picked: RowKey? = "atlas"
    select {
        value <=> picked
        box @part(trigger) {
            test-id: "show-picker"
            aria-label: "Project"
            width: 140px
            height: 34px
            text("Project")
        }
        vendor_frame @part(content) {
            test-id: "picker-list"
            width: 140px
            col {
                box @part(option) {
                    item-key: "atlas"
                    test-id: "tile-alpha"
                    aria-label: "Atlas"
                    height: 34px
                    text("Atlas")
                }
                box @part(option) {
                    item-key: "birch"
                    test-id: "tile-beta"
                    aria-label: "Birch"
                    height: 34px
                    text("Birch")
                }
            }
        }
    }
}

template Latch {
    state pressed: Bool = false
    toggle {
        value <=> pressed
        vendor_frame @part(trigger) {
            test-id: "latch"
            aria-label: "Grid"
            width: 88px
            height: 34px
            text("Grid")
        }
    }
}

export template Main {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        Sheet
        Picker
        Latch
    }
}
"#;

const VENDOR_LOCATORS: &[(&str, Locator<'_>)] = &[
    SURFACE_LOCATOR,
    ("dialog.trigger", Locator::TestId("show-sheet")),
    ("dialog.panel", Locator::TestId("sheet")),
    ("dialog.close", Locator::TestId("leave-sheet")),
    ("collection.trigger", Locator::TestId("show-picker")),
    ("collection.list", Locator::TestId("picker-list")),
    ("collection.first", Locator::TestId("tile-alpha")),
    ("collection.second", Locator::TestId("tile-beta")),
    ("toggle.trigger", Locator::TestId("latch")),
];
const VENDOR_TAGS: &[CustomTagSpec] = &[CustomTagSpec::new("vendor_frame", &[])];

fn app_fixtures() -> [SkinFixture<'static>; 2] {
    [
        SkinFixture::new(
            SkinVariant::Official,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(APP_FILES).with_libraries(&["@fret-ui/app", "@fret-ui/icons"]),
            OFFICIAL_LOCATORS,
        ),
        SkinFixture::new(
            SkinVariant::RenamedThirdParty,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&[(SURFACE, VENDOR_APP), (REVISION, ORIGINAL)]),
            VENDOR_LOCATORS,
        )
        .with_custom_tags(VENDOR_TAGS),
    ]
    .map(|fixture| fixture.with_reload(RELOAD))
}

const OFFICIAL_STUDIO: &str = r#"@fret(1)
import "revision.fret"
import "@fret-ui/studio/themes/light.fret"
import "@fret-ui/studio/components/scrub_number.fret" as studio
extern amount: Number
export template Main {
    col {
        width: 280px
        height: 120px
        class: "matrix-surface"
        test-id: "matrix-surface"
        padding: 10px
        studio::ScrubNumber(target <=> amount, min: 0, max: 100, step: 1, drag_speed: 1)
    }
}
"#;

const VENDOR_STUDIO: &str = r#"@fret(1)
import "revision.fret"
extern amount: Number

template Dial {
    drag_number {
        value <=> amount
        min: 0
        max: 100
        step: 1
        drag-speed: 1
        col {
            row {
                vendor_frame @part(handle) {
                    test-id: "dial-face"
                    width: 80px
                    height: 32px
                    text("Scrub")
                }
                text_input @part(input) {
                    test-id: "dial-number"
                    aria-label: "Amount"
                    width: 100px
                    height: 32px
                    caret-blink-ms: 0
                }
            }
        }
    }
}

export template Main {
    col {
        width: 280px
        height: 120px
        class: "matrix-surface"
        test-id: "matrix-surface"
        padding: 10px
        Dial
    }
}
"#;

fn amount_store() -> DataStore {
    let mut store = DataStore::new();
    let path = store.path("amount");
    let _ = store.set(path, 10.0.into());
    store
}

fn with_revision_check(
    session: &mut MatrixSession<'_>,
    contract: impl FnOnce(&mut MatrixSession<'_>) -> Result<(), StepError>,
) -> Result<(), StepError> {
    let surface = session.node(SURFACE_LOCATOR.0)?;
    let background = |session: &MatrixSession<'_>| {
        session
            .tester()
            .tree
            .style(surface)
            .map(|style| style.background)
    };
    let original = Color::from_srgb8(0x22, 0x44, 0x66, 0xff);
    assert_eq!(
        background(session),
        Some(original),
        "initial fixture background"
    );
    contract(session)?;
    let expected = if session.perturbation() == Perturbation::MidGestureHotReload {
        Color::from_srgb8(0x55, 0x22, 0x88, 0xff)
    } else {
        original
    };
    assert_eq!(
        session.node(SURFACE_LOCATOR.0)?,
        surface,
        "retained fixture surface"
    );
    assert_eq!(
        background(session),
        Some(expected),
        "final fixture background"
    );
    Ok(())
}

fn check_environment(session: &MatrixSession<'_>) {
    let ui = session.tester();
    let preference = |name| {
        ui.store
            .surface_environment_path(ui.tree.id(), ui.root(), name)
            .and_then(|path| ui.store.get(path))
    };
    let perturbation = session.perturbation();
    assert_eq!(
        ui.tree.root_direction().is_rtl(),
        perturbation == Perturbation::Rtl
    );
    assert_eq!(
        ui.tree.reduced_motion(),
        perturbation == Perturbation::ReducedMotion
    );
    assert_eq!(
        preference("$env.high-contrast"),
        Some(&(perturbation == Perturbation::HighContrast).into()),
    );
    let font_scale = if perturbation == Perturbation::TextScale2x {
        2.0
    } else {
        1.0
    };
    assert_eq!(preference("$env.font-scale"), Some(&font_scale.into()));
}

#[test]
fn app_contracts_run_on_both_skins() {
    let runner = MatrixRunner::new(MatrixConfig {
        perturbations: PREFERENCES,
        ..Default::default()
    });
    let fixtures = app_fixtures();
    for (case, contract) in [
        (
            "Dialog",
            app::run_dialog_contract as fn(&mut MatrixSession<'_>) -> _,
        ),
        ("Select", app::run_collection_contract),
        ("Toggle", app::run_toggle_contract),
    ] {
        let passed = runner
            .run(case, &fixtures, |session| {
                check_environment(session);
                with_revision_check(session, contract)
            })
            .unwrap_or_else(|failure| panic!("{failure}"));
        assert_eq!(passed, fixtures.len() * 3 * PREFERENCES.len());
    }
}

#[test]
fn scrubber_contract_runs_on_both_skins_and_tracks_host_edits() {
    // The fixture parks the caret timer so this test can require a fully parked surface.
    let official = include_str!("../../../registries/fret-ui-studio/components/scrub_number.fret")
        .replace(
            "key: \"input\"",
            "key: \"input\"\n                caret-blink-ms: 0",
        );
    let files = [
        (SURFACE, OFFICIAL_STUDIO),
        (REVISION, ORIGINAL),
        ("@fret-ui/studio/components/scrub_number.fret", &official),
        (
            "@fret-ui/studio/themes/light.fret",
            include_str!("../../../registries/fret-ui-studio/themes/light.fret"),
        ),
    ];
    let fixtures = [
        SkinFixture::new(
            SkinVariant::Official,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&files).with_libraries(&["@fret-ui/studio"]),
            &[
                SURFACE_LOCATOR,
                ("scrubber.handle", Locator::Key("scrub-handle")),
                ("scrubber.input", Locator::Key("input")),
            ],
        ),
        SkinFixture::new(
            SkinVariant::RenamedThirdParty,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&[(SURFACE, VENDOR_STUDIO), (REVISION, ORIGINAL)]),
            &[
                SURFACE_LOCATOR,
                ("scrubber.handle", Locator::TestId("dial-face")),
                ("scrubber.input", Locator::TestId("dial-number")),
            ],
        )
        .with_custom_tags(VENDOR_TAGS),
    ]
    .map(|fixture| fixture.with_reload(RELOAD).with_store(amount_store));
    let runner = MatrixRunner::new(MatrixConfig {
        perturbations: PREFERENCES,
        ..Default::default()
    });
    let passed = runner
        .run("Scrubber", &fixtures, |session| {
            with_revision_check(session, studio::run_scrubber_contract)?;
            let phases: Vec<_> = session
                .output()
                .actions
                .iter()
                .filter_map(|action| match action {
                    UiAction::SetPath { phase, .. } => Some(*phase),
                    _ => None,
                })
                .collect();
            assert_eq!(phases.last(), Some(&EditPhase::Commit));
            assert_eq!(
                phases
                    .iter()
                    .filter(|&&phase| phase == EditPhase::Commit)
                    .count(),
                1
            );
            if session.modality() == Modality::Mouse {
                assert_eq!(phases.first(), Some(&EditPhase::Begin));
                assert!(phases.contains(&EditPhase::Live));
                assert_eq!(
                    phases.contains(&EditPhase::Cancel),
                    session.perturbation() == Perturbation::WindowBlur
                );
            }
            Ok(())
        })
        .unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(passed, fixtures.len() * 3 * PREFERENCES.len());
}

const HUD: &str = r#"@fret(1)
import "revision.fret"
action show_map() = "matrix.show-map"
export template Main {
    col {
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 10px
        button &first {
            test-id: "upper"
            value: "Inventory"
            width: 100px
            height: 30px
            @focus { down: &next }
        }
        button &next {
            test-id: "lower"
            value: "Map"
            width: 100px
            height: 30px
            @focus { up: &first }
            on click => emit show_map()
        }
    }
}
"#;

#[test]
fn routed_gamepad_navigation_keeps_seat_focus_independent() {
    let fixture = SkinFixture::new(
        SkinVariant::MinimalAlt,
        SURFACE,
        "Main",
        SIZE,
        MemoryFixtureAssets::new(&[(SURFACE, HUD), (REVISION, ORIGINAL)]),
        &[
            SURFACE_LOCATOR,
            ("seat.first", Locator::TestId("upper")),
            ("seat.next", Locator::TestId("lower")),
        ],
    )
    .with_reload(RELOAD);
    let runner = MatrixRunner::new(MatrixConfig {
        modalities: &[Modality::MultiSeat {
            primary: SeatId::PRIMARY,
            secondary: SeatId(7),
        }],
        perturbations: PREFERENCES,
        ..Default::default()
    });
    let passed = runner
        .run("Seat focus", &[fixture], |session| {
            with_revision_check(session, game::run_seat_focus_contract)?;
            let driver = MultiSeatDriver::for_session(session)?;
            driver.confirm(session, driver.secondary)?;
            let next = session.node("seat.next")?;
            let interner = session.tester().store.action_interner();
            assert!(
                matches!(
                    session.output().actions.as_slice(),
                    [UiAction::Trigger { action, source, seat, .. }]
                        if *source == next && *seat == driver.secondary
                            && interner.resolve(*action) == Some("matrix.show-map")
                ),
                "secondary seat did not publish its activation: {:?}",
                session.output().actions
            );
            Ok(())
        })
        .unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(passed, PREFERENCES.len());
}

const OFFICIAL_APP_EXTRA: &str = r#"@fret(1)
import "revision.fret"
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/components/menu.fret" as menus
import "@fret-ui/app/components/tabs.fret" as tabs
import "@fret-ui/app/components/carousel.fret" as carousels

export template Main {
    state menu_open: Bool = false
    state active_tab: RowKey? = "general"
    state slide_page: Int = 1
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        menus::Menu(
            open <=> menu_open,
            trigger_label: "Actions",
            items: [
                { id: "copy", label: "Copy" },
                { id: "rename", label: "Rename" },
            ],
        )
        tabs::Tabs(
            selected <=> active_tab,
            indicator_duration: 0,
            items: [
                { id: "general", label: "General", content: "General pane" },
                { id: "advanced", label: "Advanced", content: "Advanced pane" },
            ],
        )
        carousels::Carousel(
            page <=> slide_page,
            slides: [
                { id: "one", label: "First slide" },
                { id: "two", label: "Second slide" },
            ],
        )
    }
}
"#;

const APP_EXTRA_FILES: &[(&str, &str)] = &[
    (SURFACE, OFFICIAL_APP_EXTRA),
    (REVISION, ORIGINAL),
    app_asset!("components/menu.fret"),
    app_asset!("components/tabs.fret"),
    app_asset!("components/carousel.fret"),
    app_asset!("components/button.fret"),
    app_asset!("components/progress.fret"),
    app_asset!("components/overlay_motion.fret"),
    app_asset!("themes/light.fret"),
    (
        "@fret-ui/icons/index.fret",
        include_str!("../../../registries/fret-ui-icons/index.fret"),
    ),
];

const OFFICIAL_APP_EXTRA_LOCATORS: &[(&str, Locator<'_>)] = &[
    SURFACE_LOCATOR,
    ("menu.trigger", Locator::Key("menu_trigger")),
    (
        "menu.panel",
        Locator::Part {
            owner_key: "menu",
            part: "content",
        },
    ),
    (
        "menu.first",
        Locator::ItemPart {
            owner_key: "menu",
            part: "entry",
            item_key: "copy",
        },
    ),
    (
        "menu.second",
        Locator::ItemPart {
            owner_key: "menu",
            part: "entry",
            item_key: "rename",
        },
    ),
    (
        "tabs.first",
        Locator::ItemPart {
            owner_key: "tabs",
            part: "tab",
            item_key: "general",
        },
    ),
    (
        "tabs.second",
        Locator::ItemPart {
            owner_key: "tabs",
            part: "tab",
            item_key: "advanced",
        },
    ),
    (
        "tabs.panel_first",
        Locator::ItemPart {
            owner_key: "tabs",
            part: "panel",
            item_key: "general",
        },
    ),
    (
        "tabs.panel_second",
        Locator::ItemPart {
            owner_key: "tabs",
            part: "panel",
            item_key: "advanced",
        },
    ),
    ("carousel.previous", Locator::Key("carousel_previous")),
    ("carousel.next", Locator::Key("carousel_next")),
    (
        "carousel.slide_first",
        Locator::NthPart {
            owner_key: "carousel",
            part: "slide",
            index: 0,
        },
    ),
    (
        "carousel.slide_second",
        Locator::NthPart {
            owner_key: "carousel",
            part: "slide",
            index: 1,
        },
    ),
];

const VENDOR_APP_EXTRA: &str = r#"@fret(1)
import "revision.fret"

template VendorMenu {
    state open: Bool = false
    menu {
        open <=> open
        button @part(trigger) {
            test-id: "v-menu-trigger"
            value: "Actions"
            width: 100px
            height: 32px
        }
        vendor_frame @part(content) {
            test-id: "v-menu-panel"
            width: 160px
            col {
                menu_item @part(entry) {
                    item-key: "copy"
                    test-id: "v-menu-first"
                    aria-label: "Copy"
                    height: 30px
                    text("Copy")
                }
                menu_item @part(entry) {
                    item-key: "rename"
                    test-id: "v-menu-second"
                    aria-label: "Rename"
                    height: 30px
                    text("Rename")
                }
            }
        }
    }
}

template VendorTabs {
    state tab: RowKey? = "general"
    tabs {
        value <=> tab
        indicator-duration: 0
        row @part(strip) {
            gap: 6px
            vendor_frame @part(tab) {
                item-key: "general"
                test-id: "v-tab-first"
                aria-label: "General"
                width: 90px
                height: 30px
                text("General")
            }
            vendor_frame @part(tab) {
                item-key: "advanced"
                test-id: "v-tab-second"
                aria-label: "Advanced"
                width: 90px
                height: 30px
                text("Advanced")
            }
        }
        vendor_frame @part(panel) {
            item-key: "general"
            test-id: "v-panel-first"
            text("General pane")
        }
        vendor_frame @part(panel) {
            item-key: "advanced"
            test-id: "v-panel-second"
            text("Advanced pane")
        }
    }
}

template VendorCarousel {
    state page: Int = 1
    carousel {
        page <=> page
        col {
            gap: 6px
            vendor_frame @part(slide) {
                test-id: "v-slide-first"
                aria-label: "Slide one"
                text("First")
            }
            vendor_frame @part(slide) {
                test-id: "v-slide-second"
                aria-label: "Slide two"
                text("Second")
            }
            row {
                gap: 6px
                button @part(previous) {
                    test-id: "v-carousel-prev"
                    value: "Prev"
                    width: 64px
                    height: 30px
                }
                button @part(next) {
                    test-id: "v-carousel-next"
                    value: "Next"
                    width: 64px
                    height: 30px
                }
            }
        }
    }
}

export template Main {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        VendorMenu
        VendorTabs
        VendorCarousel
    }
}
"#;

const VENDOR_APP_EXTRA_LOCATORS: &[(&str, Locator<'_>)] = &[
    SURFACE_LOCATOR,
    ("menu.trigger", Locator::TestId("v-menu-trigger")),
    ("menu.panel", Locator::TestId("v-menu-panel")),
    ("menu.first", Locator::TestId("v-menu-first")),
    ("menu.second", Locator::TestId("v-menu-second")),
    ("tabs.first", Locator::TestId("v-tab-first")),
    ("tabs.second", Locator::TestId("v-tab-second")),
    (
        "tabs.panel_first",
        Locator::ItemPart {
            owner_key: "tabs",
            part: "panel",
            item_key: "general",
        },
    ),
    (
        "tabs.panel_second",
        Locator::ItemPart {
            owner_key: "tabs",
            part: "panel",
            item_key: "advanced",
        },
    ),
    ("carousel.previous", Locator::TestId("v-carousel-prev")),
    ("carousel.next", Locator::TestId("v-carousel-next")),
    (
        "carousel.slide_first",
        Locator::NthPart {
            owner_key: "carousel",
            part: "slide",
            index: 0,
        },
    ),
    (
        "carousel.slide_second",
        Locator::NthPart {
            owner_key: "carousel",
            part: "slide",
            index: 1,
        },
    ),
];

#[test]
fn app_menu_tabs_and_carousel_contracts_run_on_both_skins() {
    let fixtures = [
        SkinFixture::new(
            SkinVariant::Official,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(APP_EXTRA_FILES)
                .with_libraries(&["@fret-ui/app", "@fret-ui/icons"]),
            OFFICIAL_APP_EXTRA_LOCATORS,
        ),
        SkinFixture::new(
            SkinVariant::RenamedThirdParty,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&[(SURFACE, VENDOR_APP_EXTRA), (REVISION, ORIGINAL)]),
            VENDOR_APP_EXTRA_LOCATORS,
        )
        .with_custom_tags(VENDOR_TAGS),
    ]
    .map(|fixture| fixture.with_reload(RELOAD));
    let runner = MatrixRunner::new(MatrixConfig {
        perturbations: PREFERENCES,
        ..Default::default()
    });
    for (case, contract) in [
        (
            "Menu",
            app::run_menu_contract as fn(&mut MatrixSession<'_>) -> _,
        ),
        ("Tabs", app::run_tabs_contract),
        ("Carousel", app::run_carousel_contract),
    ] {
        let passed = runner
            .run(case, &fixtures, |session| {
                check_environment(session);
                with_revision_check(session, contract)
            })
            .unwrap_or_else(|failure| panic!("{failure}"));
        assert_eq!(passed, fixtures.len() * 3 * PREFERENCES.len());
    }
}

const OFFICIAL_TREE: &str = r#"@fret(1)
import "revision.fret"
import "@fret-ui/studio/themes/light.fret"
import "@fret-ui/studio/components/tree_outliner.fret" as studio

export template Main {
    state selected: Value = null
    col {
        width: 320px
        height: 220px
        class: "matrix-surface"
        test-id: "matrix-surface"
        padding: 10px
        studio::TreeOutliner(
            label: "Scene",
            selection <=> selected,
            selection_mode: "single",
            view_height: 140,
        )
    }
}
"#;

const VENDOR_TREE: &str = r#"@fret(1)
import "revision.fret"

export template VendorTreeRow {
    state row_key: RowKey = ""
    state label: String = ""
    vendor_frame @part(item) {
        width: 240px
        height: 24px
        focus-mode: "accessibility"
        text(label) { pointer-filter: "ignore-tree" }
    }
}

export template Main {
    state selected: Value = null
    col {
        width: 320px
        height: 220px
        class: "matrix-surface"
        test-id: "matrix-surface"
        padding: 10px
        tree_view &outline {
            key: "outline"
            width: 240px
            height: 140px
            row-height: 24
            selection-mode: "single"
            row-template: "VendorTreeRow"
            value <=> selected
            scroll_view {
                width: 240px
                height: 140px
                focusable: false
                host_slot @part(content) {
                    key: "v-content"
                    width: 240px
                }
            }
        }
    }
}
"#;

#[test]
fn studio_tree_view_and_relative_scrubber_contracts_run_on_both_skins() {
    let tree_files = [
        (SURFACE, OFFICIAL_TREE),
        (REVISION, ORIGINAL),
        (
            "@fret-ui/studio/themes/light.fret",
            include_str!("../../../registries/fret-ui-studio/themes/light.fret"),
        ),
        (
            "@fret-ui/studio/components/tree_outliner.fret",
            include_str!("../../../registries/fret-ui-studio/components/tree_outliner.fret"),
        ),
        (
            "@fret-ui/studio/components/inspector_section.fret",
            include_str!("../../../registries/fret-ui-studio/components/inspector_section.fret"),
        ),
        (
            "@fret-ui/studio/components/outliner_row.fret",
            include_str!("../../../registries/fret-ui-studio/components/outliner_row.fret"),
        ),
        (
            "@fret-ui/icons/index.fret",
            include_str!("../../../registries/fret-ui-icons/index.fret"),
        ),
    ];
    let tree_locators: &[(&str, Locator<'_>)] = &[
        SURFACE_LOCATOR,
        ("tree.root", Locator::Key("outline")),
        (
            "tree.first",
            Locator::TreeRow {
                owner_key: "outline",
                row_key: "scene",
            },
        ),
        (
            "tree.second",
            Locator::TreeRow {
                owner_key: "outline",
                row_key: "camera",
            },
        ),
    ];
    let tree_fixtures = [
        SkinFixture::new(
            SkinVariant::Official,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&tree_files)
                .with_libraries(&["@fret-ui/studio", "@fret-ui/icons"]),
            tree_locators,
        ),
        SkinFixture::new(
            SkinVariant::RenamedThirdParty,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&[(SURFACE, VENDOR_TREE), (REVISION, ORIGINAL)]),
            tree_locators,
        )
        .with_custom_tags(VENDOR_TAGS),
    ]
    .map(|fixture| fixture.with_reload(RELOAD));
    let runner = MatrixRunner::new(MatrixConfig {
        perturbations: PREFERENCES,
        ..Default::default()
    });
    let passed = runner
        .run("TreeView", &tree_fixtures, |session| {
            let outline = session.node("tree.root")?;
            session.step_and_audit("populate tree rows", |ui| {
                let control = ui
                    .base
                    .control(outline)
                    .ok_or_else(|| StepError::contract("missing tree_view control"))?;
                ui.base
                    .set_tree_view_rows(
                        &mut ui.tree,
                        &mut ui.store,
                        control,
                        [
                            TreeRow::new("scene", "Scene Root"),
                            TreeRow::new("camera", "Main Camera"),
                            TreeRow::new("light", "Key Light"),
                        ],
                    )
                    .map_err(|err| StepError::contract(err.to_string()))?;
                Ok(())
            })?;
            with_revision_check(session, studio::run_tree_view_contract)
        })
        .unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(passed, tree_fixtures.len() * 3 * PREFERENCES.len());

    let official = include_str!("../../../registries/fret-ui-studio/components/scrub_number.fret")
        .replace(
            "key: \"input\"",
            "key: \"input\"\n                caret-blink-ms: 0",
        );
    let scrub_files = [
        (SURFACE, OFFICIAL_STUDIO),
        (REVISION, ORIGINAL),
        ("@fret-ui/studio/components/scrub_number.fret", &official),
        (
            "@fret-ui/studio/themes/light.fret",
            include_str!("../../../registries/fret-ui-studio/themes/light.fret"),
        ),
    ];
    let scrub_fixtures = [
        SkinFixture::new(
            SkinVariant::Official,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&scrub_files).with_libraries(&["@fret-ui/studio"]),
            &[
                SURFACE_LOCATOR,
                ("scrubber.handle", Locator::Key("scrub-handle")),
                ("scrubber.input", Locator::Key("input")),
            ],
        ),
        SkinFixture::new(
            SkinVariant::RenamedThirdParty,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&[(SURFACE, VENDOR_STUDIO), (REVISION, ORIGINAL)]),
            &[
                SURFACE_LOCATOR,
                ("scrubber.handle", Locator::TestId("dial-face")),
                ("scrubber.input", Locator::TestId("dial-number")),
            ],
        )
        .with_custom_tags(VENDOR_TAGS),
    ]
    .map(|fixture| fixture.with_reload(RELOAD).with_store(amount_store));
    let passed = runner
        .run("RelativeScrubber", &scrub_fixtures, |session| {
            with_revision_check(session, studio::run_relative_scrubber_contract)
        })
        .unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(passed, scrub_fixtures.len() * 3 * PREFERENCES.len());
}

const OFFICIAL_HUD_CONTROLS: &str = r#"@fret(1)
import "revision.fret"
import "@fret-ui/hud/inventory_transfer.fret" as transfer
import "@fret-ui/hud/keybind_capture.fret" as capture
import "@fret-ui/hud/typewriter_dialog.fret" as dialogue

action transferred(Object) = "matrix.transferred"
action rebound(String) = "matrix.rebound"
action tw_complete() = "matrix.tw-complete"
action tw_advance() = "matrix.tw-advance"

export template MainTransfer {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        transfer::InventoryTransfer(
            slots: [
                { id: "sword", label: "Sword" },
                { id: "shield", label: "Shield" },
            ],
        ) {
            on transfer(payload) => emit transferred(payload)
        }
    }
}

export template MainCapture {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        capture::KeybindCapture(action_label: "Interact", binding: "Key(E)") {
            on change(next) => emit rebound(next)
        }
    }
}

export template MainTypewriter {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        dialogue::TypewriterDialog(
            speaker: "Pilot",
            line: "Systems online. Ready for launch.",
            speed: 35,
            paused: true,
            advance_label: "Continue",
        ) {
            on complete => emit tw_complete()
            on advance => emit tw_advance()
        }
    }
}
"#;

const VENDOR_HUD_CONTROLS: &str = r#"@fret(1)
import "revision.fret"

action transferred(Object) = "matrix.transferred"
action rebound(String) = "matrix.rebound"
action tw_complete() = "matrix.tw-complete"
action tw_advance() = "matrix.tw-advance"

export template MainTransfer {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        slot_transfer {
            test-id: "v-transfer"
            flex-direction: "row"
            gap: 8px
            on transfer(payload) => emit transferred(payload)
            vendor_frame @part(slot) {
                item-key: "sword"
                test-id: "v-slot-sword"
                width: 68px
                height: 68px
                text("Sword") { pointer-filter: "ignore-tree" }
            }
            vendor_frame @part(slot) {
                item-key: "shield"
                test-id: "v-slot-shield"
                width: 68px
                height: 68px
                text("Shield") { pointer-filter: "ignore-tree" }
            }
        }
    }
}

export template MainCapture {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        input_capture {
            test-id: "v-capture"
            value: "Key(E)"
            on change(next) => emit rebound(next)
            vendor_frame @part(trigger) {
                test-id: "v-capture-trigger"
                aria-label: "Interact: Key(E)"
                width: 110px
                height: 34px
                text("Key(E)") { pointer-filter: "ignore-tree" }
            }
        }
    }
}

export template MainTypewriter {
    col {
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        gap: 12px
        padding: 16px
        align-items: "start"
        typewriter {
            test-id: "v-tw"
            text: "Systems online. Ready for launch."
            speed: 35
            paused: true
            reduced-motion: $(env.reduced-motion) == true
            on complete => emit tw_complete()
            on advance => emit tw_advance()
            col {
                gap: 6px
                text("Systems online. Ready for launch.") @part(text) {
                    test-id: "v-tw-text"
                }
                button @part(advance) {
                    test-id: "v-tw-advance"
                    value: "Continue"
                    width: 100px
                    height: 32px
                }
            }
        }
    }
}
"#;

#[test]
fn game_hud_contracts_run_on_both_skins() {
    let hud_files = [
        (SURFACE, OFFICIAL_HUD_CONTROLS),
        (REVISION, ORIGINAL),
        (
            "@fret-ui/game/tokens.fret",
            include_str!("../../../registries/fret-ui-game/tokens.fret"),
        ),
        (
            "@fret-ui/hud/inventory_transfer.fret",
            include_str!("../../../registries/recipes/hud/inventory_transfer.fret"),
        ),
        (
            "@fret-ui/hud/keybind_capture.fret",
            include_str!("../../../registries/recipes/hud/keybind_capture.fret"),
        ),
        (
            "@fret-ui/hud/typewriter_dialog.fret",
            include_str!("../../../registries/recipes/hud/typewriter_dialog.fret"),
        ),
    ];
    let official_locators: &[(&str, Locator<'_>)] = &[
        SURFACE_LOCATOR,
        ("transfer.root", Locator::Control("slot_transfer")),
        (
            "transfer.source",
            Locator::ItemPart {
                owner_key: "slot_transfer",
                part: "slot",
                item_key: "sword",
            },
        ),
        (
            "transfer.dest",
            Locator::ItemPart {
                owner_key: "slot_transfer",
                part: "slot",
                item_key: "shield",
            },
        ),
        ("capture.root", Locator::Control("input_capture")),
        (
            "capture.trigger",
            Locator::Part {
                owner_key: "input_capture",
                part: "trigger",
            },
        ),
        ("typewriter.root", Locator::Control("typewriter")),
        ("typewriter.text", Locator::Key("tw-text")),
        ("typewriter.advance", Locator::Key("tw-advance")),
    ];
    let vendor_locators: &[(&str, Locator<'_>)] = &[
        SURFACE_LOCATOR,
        ("transfer.root", Locator::TestId("v-transfer")),
        ("transfer.source", Locator::TestId("v-slot-sword")),
        ("transfer.dest", Locator::TestId("v-slot-shield")),
        ("capture.root", Locator::TestId("v-capture")),
        ("capture.trigger", Locator::TestId("v-capture-trigger")),
        ("typewriter.root", Locator::TestId("v-tw")),
        ("typewriter.text", Locator::TestId("v-tw-text")),
        ("typewriter.advance", Locator::TestId("v-tw-advance")),
    ];
    let hud_fixtures = |template: &'static str| {
        [
            SkinFixture::new(
                SkinVariant::Official,
                SURFACE,
                template,
                SIZE,
                MemoryFixtureAssets::new(&hud_files)
                    .with_libraries(&["@fret-ui/game", "@fret-ui/hud"]),
                official_locators,
            ),
            SkinFixture::new(
                SkinVariant::RenamedThirdParty,
                SURFACE,
                template,
                SIZE,
                MemoryFixtureAssets::new(&[(SURFACE, VENDOR_HUD_CONTROLS), (REVISION, ORIGINAL)]),
                vendor_locators,
            )
            .with_custom_tags(VENDOR_TAGS),
        ]
        .map(|fixture| fixture.with_reload(RELOAD))
    };

    let game_modalities = &[
        Modality::Mouse,
        Modality::Keyboard,
        Modality::Gamepad(SeatId(2)),
    ];
    let game_runner = MatrixRunner::new(MatrixConfig {
        modalities: game_modalities,
        perturbations: PREFERENCES,
        ..Default::default()
    });
    for (case, template, contract) in [
        (
            "SlotTransfer",
            "MainTransfer",
            game::run_slot_transfer_contract as fn(&mut MatrixSession<'_>) -> _,
        ),
        (
            "InputCapture",
            "MainCapture",
            game::run_input_capture_contract,
        ),
    ] {
        let fixtures = hud_fixtures(template);
        let passed = game_runner
            .run(case, &fixtures, |session| {
                with_revision_check(session, contract)
            })
            .unwrap_or_else(|failure| panic!("{failure}"));
        assert_eq!(
            passed,
            fixtures.len() * game_modalities.len() * PREFERENCES.len()
        );
    }

    let tw_runner = MatrixRunner::new(MatrixConfig {
        perturbations: PREFERENCES,
        ..Default::default()
    });
    let tw_fixtures = hud_fixtures("MainTypewriter");
    let passed = tw_runner
        .run("Typewriter", &tw_fixtures, |session| {
            with_revision_check(session, game::run_typewriter_contract)
        })
        .unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(passed, tw_fixtures.len() * 3 * PREFERENCES.len());
}
