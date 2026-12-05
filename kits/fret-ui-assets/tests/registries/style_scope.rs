use fret_core::layout::{JustifyContent, Length};

use super::*;

#[test]
fn private_rules_follow_authored_nodes_through_wrappers_and_slots() {
    let mut pack = Pack::read("app");
    pack.replace(
        "container.fret",
        r#"
        @fret(1)

        style (.scoped) {
            width: 20px
        }
        export template Container {
            forward root: Props<Paint>
            box &shell ...root {
                key: "shell"
                class: "scoped"
                slot default @key("content")
            }
        }
        "#
        .into(),
    );
    pack.replace(
        "component.fret",
        r#"
        @fret(1)

        import "container.fret"
        style (.scoped) {
            width: 40px
        }
        style (.forwarded) {
            height: 24px
        }
        export template Component {
            forward root: Props<Paint>
            Container ...root {
                slot default @key("container-contents") {
                    box &authored {
                        key: "authored"
                        class: "scoped"
                    }
                    slot default @key("callers-content")
                }
            }
        }
        "#
        .into(),
    );
    pack.replace(
        "scopes.fret",
        r#"
        @fret(1)

        import "component.fret"
        style (.scoped) {
            width: 60px
        }
        template Fixture {
            Component &component {
                root { class: "forwarded"; opacity: 0.5 }
                box &caller {
                    key: "caller"
                    class: "scoped"
                }
            }
        }
        "#
        .into(),
    );
    let tester =
        FretTester::mount(pack.load("scopes.fret"), "Fixture", (200.0, 100.0), &tags()).unwrap();
    for (key, width) in [("shell", 20.0), ("authored", 40.0), ("caller", 60.0)] {
        assert_eq!(
            tester.tree.style(keyed(&tester, key)).unwrap().width,
            Length::Px(width),
            "{key}"
        );
    }
    assert_eq!(
        tester.tree.style(keyed(&tester, "shell")).unwrap().opacity,
        0.5
    );
    assert_eq!(
        tester.tree.style(keyed(&tester, "shell")).unwrap().height,
        Length::Auto
    );
}

#[test]
fn app_select_and_command_results_keep_their_chrome() {
    super::with_app_gallery_stack(app_select_and_command_results_keep_their_chrome_fixture);
}

fn app_select_and_command_results_keep_their_chrome_fixture() {
    let mut pack = Pack::read("app");
    let mut tester = mount_gallery(
        revision(&mut pack, "light", APP_SIZE, "@fret-ui/app/", false),
        APP_SIZE,
        false,
    );
    let tree = &tester.tree;
    let trigger = keyed(&tester, "select_trigger");
    let style = tree.style(trigger).unwrap();
    assert_eq!(style.justify_content, JustifyContent::SPACE_BETWEEN);
    assert_eq!(style.background, token(&tester, "$surface.input"));
    assert_eq!(style.border_color, token(&tester, "$border.strong"));
    assert_eq!(style.border_width, 1.0);
    assert_eq!(
        tree.bounds(trigger).unwrap().width,
        tree.bounds(keyed(&tester, "select")).unwrap().width
    );
    assert!(
        tree.bounds(keyed(&tester, "select_value")).unwrap().x
            > tree.bounds(trigger).unwrap().x + 1.0
    );

    let open = tester.store.path("showcase.palette_open");
    set_list(
        &mut tester.store,
        "showcase.palette_results",
        [("png", "Export PNG"), ("jpeg", "Export JPEG")]
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    assert!(tester.store.set(open, true.into()));
    tester.pump_until_settled().unwrap();
    let snapshot = tester.snapshot();
    let tree = &tester.tree;
    for label in ["Export PNG", "Export JPEG"] {
        let [result] = Finder::Label(label)
            .and(Finder::Role(fret_core::semantics::SemanticsRole::Option))
            .find(&snapshot)
            .try_into()
            .unwrap();
        let style = tree.style(result).unwrap();
        assert_eq!(style.min_height, Length::Px(28.0), "{label}");
        assert!(style.padding.top != Length::Px(0.0), "{label}");
        assert_eq!(style.text_color, token(&tester, "$text.primary"), "{label}");
    }
}

#[test]
fn studio_panel_headers_keep_their_layout_and_palette() {
    let mut pack = Pack::read("studio");
    for palette in ["light", "dark", "high-contrast"] {
        let tester = mount_gallery(
            revision(&mut pack, palette, STUDIO_SIZE, "@fret-ui/studio/", false),
            STUDIO_SIZE,
            false,
        );
        let tree = &tester.tree;
        let snapshot = tester.snapshot();
        let mount = tester.mounted().unwrap();
        for panel in ["outliner", "asset-browser", "console"] {
            let [panel_root] = snapshot
                .nodes
                .iter()
                .filter_map(|node| (mount.part(node.id) == Some(panel)).then_some(node.id))
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            let header = tree.find_by_key(panel_root, "header").unwrap();
            let title = tree.children(header)[0];
            let header_style = tree.style(header).unwrap();
            let title_style = tree.style(title).unwrap();
            assert_eq!(
                header_style.background,
                token(&tester, "$surface.section"),
                "{panel} {palette}"
            );
            assert_eq!(
                header_style.border_color,
                token(&tester, "$border.default"),
                "{panel} {palette}"
            );
            assert_eq!(
                title_style.text_color,
                token(&tester, "$text.primary"),
                "{panel} {palette}"
            );
            assert_eq!(title_style.flex_grow, 1.0, "{panel} {palette}");
            let header_bounds = tree.bounds(header).unwrap();
            let title_bounds = tree.bounds(title).unwrap();
            assert_eq!(header_bounds.height, 24.0, "{panel} {palette}");
            assert!(title_bounds.x > header_bounds.x, "{panel} {palette}");
            assert!(
                title_bounds.width > 0.0 && title_bounds.width < header_bounds.width,
                "{panel} {palette}"
            );
            if panel == "console" {
                let clear = tree.bounds(keyed(&tester, "clear")).unwrap();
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
            ("time", text("09:41:03")),
            ("message", text("Texture pack offline")),
            ("detail", text("Retrying with local preview")),
            ("repeats", 3.into()),
        ]),
    ));
    let tester = mount_studio_component(
        "components/log_console",
        r#"
        LogRow &ltr(entry: entry)
        box {
            direction: "rtl"
            LogRow &rtl(entry: entry)
        }
        LogRow &plain()
        "#,
        store,
    );
    let tree = &tester.tree;
    let [ltr, rtl_wrapper, plain] = tree
        .children(keyed(&tester, "component_fixture"))
        .try_into()
        .unwrap();
    let [rtl] = tree.children(rtl_wrapper) else {
        panic!("expected one RTL log row");
    };
    for (key, row) in [("ltr", ltr), ("rtl", *rtl)] {
        let bounds = |part| tree.bounds(tree.find_by_key(row, part).unwrap()).unwrap();
        let message = bounds("message");
        let detail = bounds("detail");
        let repeat = bounds("repeats");
        assert_eq!(message.height, 22.0, "{key}");
        assert_eq!(detail.y, message.y + message.height, "{key}");
        assert_eq!(tree.bounds(row).unwrap().height, 38.0, "{key}");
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
    assert_eq!(tree.bounds(plain).unwrap().height, 22.0);
}
