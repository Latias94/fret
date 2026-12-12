use fret_core::layout::{AxisSizing, Length};

use super::*;

#[test]
fn private_rules_follow_authored_nodes_through_wrappers_and_slots() {
    let mut pack = RegistryFixture::read("app");
    pack.replace(
        "container.fret",
        r#"@fret(1)

skin ScopedSkin {
    w: 20px
}

export component Container(...root: Props<Paint>) {
    col &shell(key: "shell", skin: ScopedSkin, ...root) {
        slot {}
    }
}
"#
        .into(),
    );
    pack.replace(
        "component.fret",
        r#"@fret(1)

import "./container.fret"

skin ScopedSkin {
    w: 40px
    h: 24px
}

export component Component(...root: Props<Paint>) {
    Container(...root) {
        fill {
            frame &authored(key: "authored", skin: ScopedSkin)
            slot {}
        }
    }
}
"#
        .into(),
    );
    pack.replace(
        "scopes.fret",
        r#"@fret(1)

import "./component.fret"

skin ScopedSkin {
    w: 60px
}

export component Fixture() {
    Component &component(opacity: 0.5) {
        frame &caller(key: "caller", skin: ScopedSkin)
    }
}
"#
        .into(),
    );
    let tester =
        FretTester::mount(pack.load("scopes.fret"), "Fixture", (200.0, 100.0), &tags()).unwrap();
    for (key, width) in [("shell", 20.0), ("authored", 40.0), ("caller", 60.0)] {
        assert_eq!(
            tester.tree.style(keyed(&tester, key)).unwrap().w,
            Some(AxisSizing::Fixed(Length::Px(width))),
            "{key}"
        );
    }
    assert_eq!(
        tester.tree.style(keyed(&tester, "shell")).unwrap().opacity,
        0.5
    );
    assert_eq!(tester.tree.style(keyed(&tester, "shell")).unwrap().h, None);
    assert_eq!(
        tester.tree.style(keyed(&tester, "authored")).unwrap().h,
        Some(AxisSizing::Fixed(Length::Px(24.0)))
    );
}

#[test]
fn app_select_and_command_results_keep_their_chrome() {
    let mut pack = RegistryFixture::read("app");
    let mut tester = mount_gallery(
        revision(&mut pack, "light", APP_SIZE, "@fret_ui/app/", false),
        APP_SIZE,
        false,
    );
    let tree = &tester.tree;
    let trigger = keyed(&tester, "select_trigger");
    let value = keyed(&tester, "select_value");
    let style = tree.style(trigger).unwrap();
    let palette = registry_palette("app", "light");
    // The label fills the space between the leading gutter and the chevron.
    assert_eq!(tree.style(value).unwrap().w, Some(AxisSizing::Fr(1.0)));
    assert_eq!(style.background, palette("$surface.input"));
    assert_eq!(style.border_color, palette("$border.strong"));
    assert_eq!(style.border_width, 1.0);
    let trigger_bounds = tree.bounds(trigger).unwrap();
    let value_bounds = tree.bounds(value).unwrap();
    let [caption, chevron] = tree.children(trigger) else {
        panic!("expected a label and a chevron in the Select trigger");
    };
    assert_eq!(*caption, value);
    let chevron_bounds = tree.bounds(*chevron).unwrap();
    assert_eq!(
        trigger_bounds.width,
        tree.bounds(keyed(&tester, "select")).unwrap().width
    );
    let leading_gutter = value_bounds.x - trigger_bounds.x;
    let trailing_gutter =
        (trigger_bounds.x + trigger_bounds.width) - (chevron_bounds.x + chevron_bounds.width);
    assert!(leading_gutter > 1.0);
    assert!(value_bounds.x + value_bounds.width <= chevron_bounds.x);
    assert!((leading_gutter - trailing_gutter).abs() < 1.0);

    let open = tester.store.path("showcase.palette_open");
    set_list(
        &mut tester.store,
        "showcase.palette_results",
        [(1u64, "Export PNG"), (2, "Export JPEG")].map(|(id, label)| {
            record([
                ("id", id.into()),
                ("label", text(label)),
                ("disabled", false.into()),
                ("shortcut", UiValue::Null),
                ("detail", UiValue::Null),
            ])
        }),
    );
    assert!(tester.store.set(open, true.into()));
    tester.pump_until_settled().unwrap();
    let palette_panel = tester
        .tree
        .find_by_key(tester.root(), "command_palette_panel");
    assert!(palette_panel.is_some(), "expected a command results panel");
    let panel = palette_panel.unwrap();
    let mount = tester.mounted().unwrap();
    let host = mount
        .live_nodes()
        .find(|&node| mount.tag(node) == Some("command_palette"))
        .unwrap();
    assert!(
        tester.tree.is_painted(panel),
        "expected the command results panel to open: open={:?}, presentation={:?}, request={:?}",
        mount.active_prop(&tester.store, host, "open"),
        tester
            .base
            .collection(tester.base.control(host).unwrap())
            .unwrap()
            .open_state(&tester.tree),
        tester
            .store
            .has_deliverable_event(&tester.tree, panel, &fret_core::EventKind::Dismiss)
    );
    let snapshot = tester.snapshot();
    let tree = &tester.tree;
    for label in ["Export PNG", "Export JPEG"] {
        let [result] = Finder::Label(label)
            .and(Finder::Role(fret_core::semantics::SemanticsRole::Option))
            .find(&snapshot)
            .try_into()
            .unwrap_or_else(|nodes: Vec<_>| {
                panic!("expected an option named {label}, got {nodes:?}")
            });
        let style = tree.style(result).unwrap();
        assert!(
            matches!(
                style.h,
                Some(AxisSizing::BoundedFit {
                    min: Length::Px(28.0),
                    ..
                })
            ),
            "{label}"
        );
        assert!(style.padding.top != Length::Px(0.0), "{label}");
        assert_eq!(style.text_color, palette("$text.primary"), "{label}");
    }
}

#[test]
fn studio_panel_headers_keep_their_layout_and_palette() {
    let mut pack = RegistryFixture::read("studio");
    for theme in ["light", "dark", "high-contrast"] {
        let tester = mount_gallery(studio_workspace(&mut pack, theme), STUDIO_SIZE, false);
        let palette = registry_palette("studio", theme);
        let tree = &tester.tree;
        let snapshot = tester.snapshot();
        let mount = tester.mounted().unwrap();
        for panel in ["outliner", "asset_browser", "console"] {
            let [panel_root] = snapshot
                .nodes
                .iter()
                .filter_map(|node| (mount.part(node.id) == Some(panel)).then_some(node.id))
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            let child_part = |parent, name| {
                let [node] = tree
                    .children(parent)
                    .iter()
                    .copied()
                    .filter(|&node| mount.part(node) == Some(name))
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap_or_else(|found| {
                        panic!("{panel} {theme}: expected one {name}: {found:?}")
                    });
                node
            };
            let header = child_part(panel_root, "header");
            let title = child_part(header, "title");
            let header_style = tree.style(header).unwrap();
            let title_style = tree.style(title).unwrap();
            assert_eq!(
                header_style.background,
                palette("$surface.section"),
                "{panel} {theme}"
            );
            assert_eq!(
                header_style.border_color,
                palette("$border.default"),
                "{panel} {theme}"
            );
            assert_eq!(
                title_style.text_color,
                palette("$text.primary"),
                "{panel} {theme}"
            );
            assert_eq!(title_style.w, Some(AxisSizing::Fr(1.0)), "{panel} {theme}");
            let header_bounds = tree.bounds(header).unwrap();
            let title_bounds = tree.bounds(title).unwrap();
            assert_eq!(header_bounds.height, 26.0, "{panel} {theme}");
            assert!(title_bounds.x > header_bounds.x, "{panel} {theme}");
            assert!(
                title_bounds.width > 0.0 && title_bounds.width < header_bounds.width,
                "{panel} {theme}"
            );
            if panel == "console" {
                let [clear] = Finder::Label("Clear")
                    .and(Finder::Role(SemanticsRole::Button))
                    .within(Finder::Id(header))
                    .find(&snapshot)
                    .try_into()
                    .unwrap();
                let clear = tree.bounds(clear).unwrap();
                assert!(clear.x >= title_bounds.x + title_bounds.width);
                assert!(clear.x + clear.width < header_bounds.x + header_bounds.width);
            }
        }
    }
}

#[test]
fn studio_log_details_align_with_the_message_column() {
    let mut store = DataStore::new();
    let entry = store.path("entry");
    assert!(store.set(
        entry,
        record([
            ("id", 1u64.into()),
            ("time", text("09:41:03")),
            ("level", 0u64.into()), // LogSeverity.Info
            ("level_label", UiValue::Null),
            ("message", text("Texture pack offline")),
            ("detail", text("Retrying with local preview")),
            ("repeats", 3.into()),
        ]),
    ));
    let tester = mount_studio_component(
        r#"
        col(key: "log_rows", w: 100%, text_style: $StudioTokens.font.body) {
            LogRow(entry: entry ?? {}, key: "ltr")
            col(w: 100%, direction: .rtl) {
                LogRow(entry: entry ?? {}, key: "rtl")
            }
            LogRow(key: "plain")
        }
        "#,
        store,
    );
    let tree = &tester.tree;
    let [ltr, rtl_wrapper, plain] = tree
        .children(keyed(&tester, "log_rows"))
        .try_into()
        .unwrap();
    let [rtl] = tree.children(rtl_wrapper) else {
        panic!("expected one RTL log row");
    };
    for (key, row) in [("ltr", ltr), ("rtl", *rtl)] {
        let bounds = |name| {
            let [node] = package_fixtures::parts(&tester, name)
                .filter(|&node| {
                    std::iter::successors(tree.parent(node), |&node| tree.parent(node))
                        .any(|parent| parent == row)
                })
                .collect::<Vec<_>>()
                .try_into()
                .unwrap_or_else(|found| panic!("{key}: expected one {name}: {found:?}"));
            tree.bounds(node).unwrap()
        };
        let message = bounds("message");
        let detail = bounds("detail");
        let repeat = bounds("repeats");
        assert_eq!(message.height, 24.0, "{key}");
        assert_eq!(detail.y, message.y + message.height, "{key}");
        assert_eq!(tree.bounds(row).unwrap().height, 40.0, "{key}");
        if key == "rtl" {
            assert!(bounds("time").x > message.x);
            assert_eq!(detail.x + detail.width, message.x + message.width);
            assert_eq!(detail.x, repeat.x);
        } else {
            assert!(bounds("time").x < message.x);
            assert_eq!(detail.x, message.x);
            assert_eq!(detail.x + detail.width, repeat.x + repeat.width);
        }
    }
    assert_eq!(tree.bounds(plain).unwrap().height, 24.0);
}
