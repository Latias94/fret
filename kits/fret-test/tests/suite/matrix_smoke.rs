#![cfg(feature = "surface-audit")]

use std::borrow::Cow;

use fret_base::TreeRow;
use fret_core::{EditPhase, SeatId, UiAction, WakeDemand, WakeReason};
use fret_data::{
    DataStore,
    asset::{AssetBytes, AssetProvider, AssetStatus},
    patch::CustomTagSpec,
};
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
            include_str!(concat!("../../../../registries/fret-ui-app/", $path)),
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
        include_str!("../../../../registries/fret-ui-icons/index.fret"),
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
    let official =
        include_str!("../../../../registries/fret-ui-studio/components/scrub_number.fret").replace(
            "key: \"input\"",
            "key: \"input\"\n                caret-blink-ms: 0",
        );
    let files = [
        (SURFACE, OFFICIAL_STUDIO),
        (REVISION, ORIGINAL),
        ("@fret-ui/studio/components/scrub_number.fret", &official),
        (
            "@fret-ui/studio/themes/light.fret",
            include_str!("../../../../registries/fret-ui-studio/themes/light.fret"),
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
        include_str!("../../../../registries/fret-ui-icons/index.fret"),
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
            include_str!("../../../../registries/fret-ui-studio/themes/light.fret"),
        ),
        (
            "@fret-ui/studio/components/tree_outliner.fret",
            include_str!("../../../../registries/fret-ui-studio/components/tree_outliner.fret"),
        ),
        (
            "@fret-ui/studio/components/inspector_section.fret",
            include_str!("../../../../registries/fret-ui-studio/components/inspector_section.fret"),
        ),
        (
            "@fret-ui/studio/components/outliner_row.fret",
            include_str!("../../../../registries/fret-ui-studio/components/outliner_row.fret"),
        ),
        (
            "@fret-ui/icons/index.fret",
            include_str!("../../../../registries/fret-ui-icons/index.fret"),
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

    let official =
        include_str!("../../../../registries/fret-ui-studio/components/scrub_number.fret").replace(
            "key: \"input\"",
            "key: \"input\"\n                caret-blink-ms: 0",
        );
    let scrub_files = [
        (SURFACE, OFFICIAL_STUDIO),
        (REVISION, ORIGINAL),
        ("@fret-ui/studio/components/scrub_number.fret", &official),
        (
            "@fret-ui/studio/themes/light.fret",
            include_str!("../../../../registries/fret-ui-studio/themes/light.fret"),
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
            include_str!("../../../../registries/fret-ui-game/tokens.fret"),
        ),
        (
            "@fret-ui/hud/inventory_transfer.fret",
            include_str!("../../../../registries/recipes/hud/inventory_transfer.fret"),
        ),
        (
            "@fret-ui/hud/keybind_capture.fret",
            include_str!("../../../../registries/recipes/hud/keybind_capture.fret"),
        ),
        (
            "@fret-ui/hud/typewriter_dialog.fret",
            include_str!("../../../../registries/recipes/hud/typewriter_dialog.fret"),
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

const STANDARD_INPUTS: &[Modality] = &[
    Modality::Mouse,
    Modality::Keyboard,
    Modality::Touch,
    Modality::AccessKit,
];
const HOVER_INPUTS: &[Modality] = &[Modality::Mouse, Modality::Keyboard, Modality::AccessKit];
const APP_THEME: &str = "@fret-ui/app/themes/light.fret";
const STUDIO_THEME: &str = "@fret-ui/studio/themes/light.fret";
const ICONS: &str = "@fret-ui/icons/index.fret";
const BUTTON: &str = "@fret-ui/app/components/button.fret";
const PROGRESS: &str = "@fret-ui/app/components/progress.fret";
const FIELD: &str = "@fret-ui/app/components/field.fret";
const OVERLAY_MOTION: &str = "@fret-ui/app/components/overlay_motion.fret";

struct OfficialSkin<'a> {
    component: &'a str,
    theme: Option<&'a str>,
    imports: &'a [&'a str],
    specimen: &'a str,
    parked_editor: Option<&'a str>,
    extra_import: Option<(&'a str, &'a str)>,
}

impl<'a> OfficialSkin<'a> {
    fn app(component: &'a str, imports: &'a [&'a str], specimen: &'a str) -> Self {
        Self {
            component,
            theme: Some(APP_THEME),
            imports,
            specimen,
            parked_editor: None,
            extra_import: None,
        }
    }

    fn park_editor(mut self, key: &'a str) -> Self {
        self.parked_editor = Some(key);
        self
    }
}

fn fixture_source(imports: &str, specimen: &str) -> String {
    format!(
        r#"@fret(1)
import "revision.fret"
{imports}

action selected(RowKey) = "matrix.selected"
action submitted() = "matrix.submit"
action complete(String) = "matrix.complete"
action held() = "matrix.held"

template Specimen {{
{specimen}
}}

export template Main {{
    col {{
        width: 100%
        height: 100%
        class: "matrix-surface"
        test-id: "matrix-surface"
        padding: 24px
        Specimen
    }}
}}
"#
    )
}

fn run_expanded_case(
    case: &str,
    official: OfficialSkin<'_>,
    minimal: &str,
    locators: &[(&str, Locator<'_>)],
    config: MatrixConfig<'_>,
    contract: fn(&mut MatrixSession<'_>) -> Result<(), StepError>,
) {
    let mut imports = format!("import \"{}\" as official\n", official.component);
    if let Some(theme) = official.theme {
        imports.push_str(&format!("import \"{theme}\"\n"));
    }
    if let Some((component, alias)) = official.extra_import {
        imports.push_str(&format!("import \"{component}\" as {alias}\n"));
    }
    let official_source = fixture_source(&imports, official.specimen);
    let minimal_source = fixture_source("", minimal);
    let mut provider = fret_ui_assets::BuiltinAssetProvider::new();
    let assets: Vec<_> = std::iter::once(official.component)
        .chain(official.theme)
        .chain(official.imports.iter().copied())
        .chain(official.extra_import.map(|(uri, _)| uri))
        .map(|uri| {
            let AssetStatus::Ready {
                bytes: AssetBytes::Static(bytes),
                ..
            } = provider.fetch(uri)
            else {
                panic!("missing official fixture asset {uri}");
            };
            let source = std::str::from_utf8(bytes).expect("embedded Fret source is UTF-8");
            // The editor fixtures exercise input while the caret stays steady at rest.
            let source = match official.parked_editor.filter(|_| uri == official.component) {
                Some(key) => {
                    let attribute = format!("key: \"{key}\"");
                    assert_eq!(source.matches(&attribute).count(), 1);
                    Cow::Owned(source.replace(
                        &attribute,
                        &format!("{attribute}\n                caret-blink-ms: 0"),
                    ))
                }
                None => Cow::Borrowed(source),
            };
            (uri, source)
        })
        .collect();
    let locators: Vec<_> = std::iter::once(SURFACE_LOCATOR)
        .chain(locators.iter().copied())
        .collect();
    let official_files: Vec<_> = [(SURFACE, official_source.as_str()), (REVISION, ORIGINAL)]
        .into_iter()
        .chain(assets.iter().map(|(uri, source)| (*uri, source.as_ref())))
        .collect();
    let minimal_files = [(SURFACE, minimal_source.as_str()), (REVISION, ORIGINAL)];
    let libraries = [
        "@fret-ui/app",
        "@fret-ui/icons",
        "@fret-ui/studio",
        "@fret-ui/game",
        "@fret-ui/hud",
    ];
    let fixtures = [
        SkinFixture::new(
            SkinVariant::Official,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&official_files).with_libraries(&libraries),
            &locators,
        ),
        SkinFixture::new(
            SkinVariant::MinimalAlt,
            SURFACE,
            "Main",
            SIZE,
            MemoryFixtureAssets::new(&minimal_files),
            &locators,
        ),
    ]
    .map(|fixture| fixture.with_reload(RELOAD));
    let runner = MatrixRunner::new(config);
    let results = fixtures.map(|fixture| {
        runner.run(case, &[fixture], |session| {
            check_environment(session);
            with_revision_check(session, contract)
        })
    });
    let failures: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().err().map(ToString::to_string))
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let passed: usize = results.into_iter().map(Result::unwrap).sum();
    assert_eq!(
        passed,
        fixtures.len() * config.modalities.len() * config.perturbations.len()
    );
}

fn expanded_axes(modalities: &[Modality]) -> MatrixConfig<'_> {
    MatrixConfig {
        modalities,
        perturbations: PREFERENCES,
        ..Default::default()
    }
}

const fn part(owner_key: &'static str, part: &'static str) -> Locator<'static> {
    Locator::Part { owner_key, part }
}

const fn item(
    owner_key: &'static str,
    part: &'static str,
    item_key: &'static str,
) -> Locator<'static> {
    Locator::ItemPart {
        owner_key,
        part,
        item_key,
    }
}

const fn first_part(owner_key: &'static str, part: &'static str) -> Locator<'static> {
    Locator::NthPart {
        owner_key,
        part,
        index: 0,
    }
}

#[test]
fn slider_mouse_contract_on_official_and_minimal_skins() {
    run_slider_matrix(&[Modality::Mouse]);
}

#[test]
fn slider_touch_keyboard_and_accesskit_contract_on_official_and_minimal_skins() {
    run_slider_matrix(&[Modality::Touch, Modality::Keyboard, Modality::AccessKit]);
}

fn run_slider_matrix(modalities: &[Modality]) {
    run_expanded_case(
        "Slider",
        OfficialSkin::app(
            "@fret-ui/app/components/slider.fret",
            &[FIELD],
            r#"
        state level: Value = 40
        official::Slider(value <=> level, label: "Brightness", step: 5) { root { width: 240px } }
    "#,
        ),
        r#"
        slider {
            width: 200px; default-value: 40; min: 0; max: 100; step: 5
            box @part(track) { width: 200px; height: 24px
                box @part(thumb) { width: 20px; height: 24px; aria-label: "Brightness" }
            }
        }
    "#,
        &[("range.handle", first_part("slider", "thumb"))],
        expanded_axes(modalities),
        app::run_slider_contract,
    );
}

#[test]
fn split_pane_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "SplitPane",
        OfficialSkin {
            component: "@fret-ui/studio/components/split_panel.fret",
            theme: Some(STUDIO_THEME),
            imports: &[],
            specimen: r#"
            official::SplitPanel(min_first: 40, min_second: 40) {
                root { width: 288px; height: 120px }
                slot first { text("Outline") }
                slot second { text("Inspector") }
            }
        "#,
            parked_editor: None,
            extra_import: None,
        },
        r#"
        split_pane {
            width: 280px; height: 120px; min-first: 40; min-second: 40
            col @part(first) { role: "group"; aria-label: "Outline"; text("Outline") }
            box @part(handle) { width: 12px; height: 120px; aria-label: "Resize outline" }
            col @part(second) { text("Inspector") }
        }
    "#,
        &[
            ("range.handle", part("split_pane", "handle")),
            ("range.first", part("split_pane", "first")),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_split_pane_contract,
    );
}

#[test]
fn scroll_area_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "ScrollArea",
        OfficialSkin::app(
            "@fret-ui/app/components/scroll_area.fret",
            &[],
            r#"
        official::ScrollArea(visibility: "always") {
            root { width: 220px; height: 120px }
            box { height: 420px; flex-shrink: 0; text("Scrollable log") }
        }
    "#,
        ),
        r#"
        scroll_area {
            width: 210px; height: 116px; visibility: "always"
            scroll_view @part(viewport) {
                width: 100%; height: 100%; scroll-axis: "vertical"; focusable: false
                box { height: 420px; flex-shrink: 0; text("Scrollable log") }
            }
            box @part(vertical-track) { width: 12px; height: 100%
                box @part(vertical-thumb) { width: 12px; aria-label: "Scroll log" }
            }
        }
    "#,
        &[
            ("range.handle", part("scroll_area", "vertical-thumb")),
            ("range.viewport", part("scroll_area", "viewport")),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_scroll_area_contract,
    );
}

const fn filter_locators(tag: &'static str) -> [(&'static str, Locator<'static>); 5] {
    [
        ("filter.trigger", part(tag, "trigger")),
        ("filter.panel", part(tag, "content")),
        ("filter.editor", part(tag, "input")),
        ("filter.hidden", item(tag, "option", "apple")),
        ("filter.match", item(tag, "option", "pear")),
    ]
}

#[test]
fn combobox_contract_on_official_and_minimal_skins() {
    run_expanded_case("Combobox", OfficialSkin::app("@fret-ui/app/components/combobox.fret", &[FIELD, OVERLAY_MOTION, ICONS, "@fret-ui/app/components/select.fret"], r#"
        state fruit: RowKey? = null
        official::Combobox(value <=> fruit, items: [{ id: "apple", label: "Apple" }, { id: "pear", label: "Pear" }]) {
            root { width: 240px }
        }
    "#).park_editor("combobox_search"), r#"
        combobox {
            box @part(trigger) { width: 180px; height: 34px; aria-label: "Choose fruit" }
            col @part(content) { width: 180px
                text_input @part(input) { height: 32px; aria-label: "Filter fruit"; caret-blink-ms: 0 }
                text("Apple") @part(option) { item-key: "apple"; height: 32px }
                text("Pear") @part(option) { item-key: "pear"; height: 32px }
            }
        }
    "#, &filter_locators("combobox"), expanded_axes(STANDARD_INPUTS), app::run_combobox_contract);
}

#[test]
fn command_palette_contract_on_official_and_minimal_skins() {
    run_expanded_case("CommandPalette", OfficialSkin::app("@fret-ui/app/components/command_palette.fret", &[BUTTON, PROGRESS, FIELD, OVERLAY_MOTION, ICONS], r#"
        state open: Bool = false
        official::CommandPalette(open <=> open, items: [{ id: "apple", label: "Apple" }, { id: "pear", label: "Pear" }]) {
            on select(id) => { set open = false; emit selected(id) }
        }
    "#).park_editor("command_palette_search"), r#"
        state open: Bool = false
        command_palette {
            open <=> open
            authored-results: true
            button @part(trigger) { width: 140px; height: 34px; label: "Commands" }
            col @part(content) { width: 220px; aria-label: "Commands"
                text_input @part(input) { height: 32px; aria-label: "Filter commands"; caret-blink-ms: 0 }
                col @part(results) {
                    button @part(option) { item-key: "apple"; label: "Apple"; height: 32px }
                    button @part(option) { item-key: "pear"; label: "Pear"; height: 32px
                        on click => { set open = false; emit selected("pear") }
                    }
                }
            }
        }
    "#, &filter_locators("command_palette"), expanded_axes(STANDARD_INPUTS), app::run_command_palette_contract);
}

#[test]
fn form_and_field_contract_on_official_and_minimal_skins() {
    let mut skin = OfficialSkin::app(
        "@fret-ui/app/components/form.fret",
        &[BUTTON, PROGRESS, ICONS],
        r#"
        state name: String = ""
        official::Form(label: "Registration", show_submit: true) {
            on submit => emit submitted()
            fields::Field(label: "Name", required: true, required_message: "Enter your name") {
                slot default(label_ref) {
                    text_input { key: "name"; height: 32px; labelled-by: label_ref; value <=> name using change; caret-blink-ms: 0 }
                }
            }
        }
    "#,
    );
    skin.extra_import = Some((FIELD, "fields"));
    run_expanded_case(
        "Form/Field",
        skin,
        r#"
        state name: String = ""
        form {
            aria-label: "Registration"; flex-direction: "column"
            on submit => emit submitted()
            field { required: true; required-message: "Enter your name"; flex-direction: "column"
                text("Name") @part(label)
                text_input @part(input) { key: "name"; width: 164px; height: 32px; value <=> name using change; caret-blink-ms: 0 }
                text("") @part(error)
            }
            button @part(trigger) { label: "Submit"; width: 120px; height: 32px }
        }
    "#,
        &[
            ("form.root", Locator::Control("form")),
            ("form.editor", Locator::Key("name")),
            ("form.submit", part("form", "trigger")),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_form_contract,
    );
}

#[test]
fn accordion_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "Accordion",
        OfficialSkin::app(
            "@fret-ui/app/components/accordion.fret",
            &[ICONS],
            r#"
        state expanded: Value = false
        official::Accordion(expanded: expanded, items: [
            { id: "overview", label: "Overview", content: "Project details" },
            { id: "notes", label: "Notes", content: "Project notes" },
        ]) {
            root { width: 260px }
            on toggle(next) => set expanded = next ?? false
        }
    "#,
        ),
        r#"
        accordion {
            width: 220px; flex-direction: "column"
            box @part(heading) {
                box @part(trigger) { item-key: "overview"; aria-label: "Overview"; width: 220px; height: 32px }
            }
            col @part(content) { item-key: "overview"; text("Project details") }
            box @part(heading) {
                box @part(trigger) { item-key: "notes"; aria-label: "Notes"; width: 220px; height: 32px }
            }
            col @part(content) { item-key: "notes"; text("Project notes") }
        }
    "#,
        &[
            ("accordion.first", item("accordion", "trigger", "overview")),
            ("accordion.second", item("accordion", "trigger", "notes")),
            (
                "accordion.panel_first",
                item("accordion", "content", "overview"),
            ),
            (
                "accordion.panel_second",
                item("accordion", "content", "notes"),
            ),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_accordion_contract,
    );
}

#[test]
fn pin_input_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "PinInput",
        OfficialSkin::app(
            "@fret-ui/app/components/pin_input.fret",
            &[FIELD],
            r#"
        state code: String = ""
        official::PinInput(value <=> code, length: 4) { on complete(next) => emit complete(next) }
    "#,
        )
        .park_editor("pin_editor"),
        r#"
        pin_input {
            length: 4; pattern: "numeric"; flex-direction: "column"
            on complete(next) => emit complete(next)
            text_input @part(input) { aria-label: "PIN"; width: 144px; height: 32px; caret-blink-ms: 0 }
            row { gap: 4px
                text("") @part(slot) { width: 24px; height: 24px }
                text("") @part(slot) { width: 24px; height: 24px }
                text("") @part(slot) { width: 24px; height: 24px }
                text("") @part(slot) { width: 24px; height: 24px }
            }
        }
    "#,
        &[("pin.editor", part("pin_input", "input"))],
        expanded_axes(STANDARD_INPUTS),
        app::run_pin_input_contract,
    );
}

#[test]
fn hold_button_contract_on_official_and_minimal_skins() {
    let mut config = expanded_axes(STANDARD_INPUTS);
    config.oracles.mask = config.oracles.mask.without(OracleMask::QUIESCENCE);
    run_expanded_case(
        "HoldButton",
        OfficialSkin::app(
            BUTTON,
            &[PROGRESS, ICONS],
            r#"
        official::Button(label: "Confirm", hold_ms: 64) { on activate => emit held() }
    "#,
        ),
        r#"
        hold_button {
            hold-ms: 64
            box @part(trigger) { key: "hold_button"; width: 108px; height: 42px; aria-label: "Confirm"; on press => emit held() }
        }
    "#,
        &[("hold.trigger", Locator::Key("hold_button"))],
        config,
        app::run_hold_button_contract,
    );
}

#[test]
fn menubar_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "MenuBar",
        OfficialSkin {
            component: "@fret-ui/studio/components/menu_bar.fret",
            theme: Some(STUDIO_THEME),
            imports: &[ICONS, "@fret-ui/studio/components/context_menu.fret"],
            specimen: r#"
            official::MenuBar(menus: [{ id: "file", label: "File", items: [
                { id: "apple", label: "Open" }, { id: "pear", label: "Save" },
            ] }])
        "#,
            parked_editor: None,
            extra_import: None,
        },
        r#"
        menu_bar {
            aria-label: "Main menu"
            menu @part(entry) {
                box @part(trigger) { aria-label: "File"; width: 100px; height: 36px }
                col @part(content) { width: 144px
                    menu_item @part(entry) { item-key: "apple"; aria-label: "Open"; height: 30px }
                    menu_item @part(entry) { item-key: "pear"; aria-label: "Save"; height: 30px }
                }
            }
        }
    "#,
        &[
            ("menu.bar", Locator::Control("menu_bar")),
            ("menu.trigger", part("menu", "trigger")),
            ("menu.panel", part("menu", "content")),
            ("menu.second", item("menu", "entry", "pear")),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_menu_bar_contract,
    );
}

#[test]
fn context_menu_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "ContextMenu",
        OfficialSkin::app(
            "@fret-ui/app/components/menu.fret",
            &[BUTTON, PROGRESS, OVERLAY_MOTION, ICONS],
            r#"
        official::ContextMenu(items: [{ id: "pear", label: "Rename" }]) {
            on select(id) => emit selected(id)
        }
    "#,
        ),
        r#"
        context_menu {
            button @part(trigger) { label: "Actions"; width: 112px; height: 34px }
            col @part(content) { width: 132px
                menu_item @part(entry) { item-key: "pear"; aria-label: "Rename"; height: 34px
                    on select => emit selected("pear")
                }
            }
        }
    "#,
        &[
            ("menu.trigger", part("context_menu", "trigger")),
            ("menu.panel", part("context_menu", "content")),
            ("menu.second", item("context_menu", "entry", "pear")),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_context_menu_contract,
    );
}

#[test]
fn drawer_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "Drawer",
        OfficialSkin::app(
            "@fret-ui/app/components/edge_overlays.fret",
            &[BUTTON, PROGRESS, OVERLAY_MOTION, ICONS],
            r#"
        state open: Bool = false
        official::Drawer(open <=> open) { text("Project details") }
    "#,
        ),
        r#"
        drawer {
            box @part(trigger) { aria-label: "Details"; width: 120px; height: 36px }
            col @part(content) { width: 224px; height: 132px; aria-label: "Details"
                box @part(handle) { height: 16px }
                text("Project details")
                box @part(close) { aria-label: "Close"; width: 100px; height: 36px }
            }
        }
    "#,
        &[
            ("dialog.trigger", part("drawer", "trigger")),
            ("dialog.panel", part("drawer", "content")),
            ("dialog.close", part("drawer", "close")),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_dialog_contract,
    );
}

#[test]
fn popover_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "Popover",
        OfficialSkin::app(
            "@fret-ui/app/components/popover.fret",
            &[BUTTON, PROGRESS, OVERLAY_MOTION, ICONS],
            r#"
        state open: Bool = false
        official::Popover(open <=> open) {
            slot footer { button @part(close) { label: "Close"; width: 100px; height: 34px } }
        }
    "#,
        ),
        r#"
        popover {
            box @part(trigger) { aria-label: "Details"; width: 116px; height: 34px }
            col @part(content) { width: 180px; aria-label: "Project details"
                text("Project details")
                box @part(close) { aria-label: "Close"; width: 100px; height: 34px }
            }
        }
    "#,
        &[
            ("overlay.trigger", part("popover", "trigger")),
            ("overlay.panel", part("popover", "content")),
            ("overlay.close", part("popover", "close")),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_popover_contract,
    );
}

const fn hover_locators(tag: &'static str) -> [(&'static str, Locator<'static>); 3] {
    [
        ("overlay.trigger", part(tag, "trigger")),
        ("overlay.panel", part(tag, "content")),
        ("overlay.other", Locator::Key("other")),
    ]
}

#[test]
fn hover_card_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "HoverCard",
        OfficialSkin::app(
            "@fret-ui/app/components/tooltip.fret",
            &[BUTTON, PROGRESS, OVERLAY_MOTION, ICONS],
            r#"
        col { gap: 8px; align-items: "start"
            official::HoverCard(title: "Project information", delay: 24ms)
            button { key: "other"; label: "Other"; width: 80px; height: 34px }
        }
    "#,
        ),
        r#"
        col { gap: 8px; align-items: "start"
            hover_card { delay: 24ms
                box @part(trigger) { aria-label: "Preview"; width: 120px; height: 34px }
                col @part(content) { width: 180px; aria-label: "Project information"; text("Project information") }
            }
            button { key: "other"; label: "Other"; width: 80px; height: 34px }
        }
    "#,
        &hover_locators("hover_card"),
        expanded_axes(HOVER_INPUTS),
        app::run_hover_card_contract,
    );
}

#[test]
fn tooltip_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "Tooltip",
        OfficialSkin::app(
            "@fret-ui/app/components/tooltip.fret",
            &[BUTTON, PROGRESS, OVERLAY_MOTION, ICONS],
            r#"
        col { gap: 8px; align-items: "start"
            official::Tooltip(message: "Project help", delay: 24ms)
            button { key: "other"; label: "Other"; width: 80px; height: 34px }
        }
    "#,
        ),
        r#"
        col { gap: 8px; align-items: "start"
            tooltip { delay: 24ms
                button @part(trigger) { label: "Help"; width: 108px; height: 34px }
                text("Project help") @part(content)
            }
            button { key: "other"; label: "Other"; width: 80px; height: 34px }
        }
    "#,
        &hover_locators("tooltip"),
        expanded_axes(HOVER_INPUTS),
        app::run_tooltip_contract,
    );
}

#[test]
fn toast_viewport_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "ToastViewport",
        OfficialSkin::app(
            "@fret-ui/app/components/toast.fret",
            &[
                BUTTON,
                PROGRESS,
                OVERLAY_MOTION,
                ICONS,
                "@fret-ui/app/components/badge.fret",
                "@fret-ui/app/components/kbd.fret",
            ],
            "official::ToastViewport",
        ),
        r#"
        toast_viewport {
            width: 240px; visible-count: 1; pointer-filter: "ignore-self"
            row @part(item) { height: 44px; gap: 8px
                text("") @part(message)
                button @part(toast-dismiss) { label: "Dismiss"; width: 96px; height: 36px }
            }
        }
    "#,
        &[
            ("toast.root", Locator::Control("toast_viewport")),
            ("toast.item", first_part("toast_viewport", "item")),
            (
                "toast.dismiss",
                first_part("toast_viewport", "toast-dismiss"),
            ),
        ],
        expanded_axes(STANDARD_INPUTS),
        app::run_toast_viewport_contract,
    );
}

#[test]
fn radial_menu_contract_on_official_and_minimal_skins() {
    run_expanded_case(
        "RadialMenu",
        OfficialSkin {
            component: "@fret-ui/hud/radial_wheel.fret",
            theme: None,
            imports: &[
                "@fret-ui/game/tokens.fret",
                "@fret-ui/hud/cue_profiles.fret",
            ],
            specimen: r#"
            official::RadialWheel(items: [{ id: "east", label: "East" }, { id: "west", label: "West" }], size: 200) {
                on select(id) => emit selected(id)
            }
        "#,
            parked_editor: None,
            extra_import: None,
        },
        r#"
        radial_menu {
            width: 190px; height: 190px; aria-label: "Action wheel"; deadzone: 20
            pointer-filter: "stop"
            value: null
            on change(id) => { if (id != null) { emit selected(id ?? "") } }
            text("East") @part(item) { item-key: "east"; pointer-filter: "ignore-tree"; position: "absolute"; inset-right: 8px; inset-top: 80px }
            text("West") @part(item) { item-key: "west"; pointer-filter: "ignore-tree"; position: "absolute"; inset-left: 8px; inset-top: 80px }
        }
    "#,
        &[
            ("radial.root", Locator::Control("radial_menu")),
            ("radial.east", item("radial_menu", "item", "east")),
        ],
        expanded_axes(&[
            Modality::Mouse,
            Modality::Keyboard,
            Modality::Touch,
            Modality::AccessKit,
            Modality::Gamepad(SeatId(2)),
        ]),
        game::run_radial_menu_contract,
    );
}
