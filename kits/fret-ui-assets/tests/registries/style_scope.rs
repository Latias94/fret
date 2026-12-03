use fret_core::layout::{JustifyContent, Length};

use super::*;

#[test]
fn private_rules_follow_authored_nodes_through_wrappers_and_slots() {
    let mut pack = Pack::read("app");
    pack.replace(
        "container.fret",
        r#"
        style ".scoped" { width 20; }
        export template Container {
            box class=scoped id=shell ...rest { slot default id=content; }
        }
    "#
        .into(),
    );
    pack.replace(
        "component.fret",
        r#"
        import "container.fret"
        style ".scoped" { width 40; }
        style ".forwarded" { height 24; }
        export template Component {
            use Container ...rest {
                slot default id=container-contents {
                    box class=scoped id=authored
                    slot default id=callers-content
                }
            }
        }
    "#
        .into(),
    );
    pack.replace(
        "scopes.fret",
        r#"
        import "component.fret"
        style ".scoped" { width 60; }
        template Fixture {
            use Component id=component class=forwarded opacity=0.5 {
                box class=scoped id=caller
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
    let mut pack = Pack::read("app");
    let mut tester = mount_gallery(
        revision(&mut pack, "light", APP_SIZE, "@fret-ui/app/", false),
        APP_SIZE,
        false,
    );
    let tree = &tester.tree;
    let trigger = keyed(&tester, "select-trigger");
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
        tree.bounds(keyed(&tester, "select-value")).unwrap().x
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
            .and(Finder::Role(fret_core::semantics::SemanticsRole::Button))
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
    for palette in ["light", "dark"] {
        let tester = mount_gallery(
            revision(&mut pack, palette, STUDIO_SIZE, "@fret-ui/studio/", false),
            STUDIO_SIZE,
            false,
        );
        let tree = &tester.tree;
        let snapshot = tester.snapshot();
        for panel in ["outliner", "asset-browser", "console"] {
            let [header] = Finder::Key("header")
                .within(Finder::Key(panel))
                .find(&snapshot)
                .try_into()
                .unwrap();
            let title = tree.children(header)[0];
            let header_style = tree.style(header).unwrap();
            let title_style = tree.style(title).unwrap();
            assert_eq!(
                header_style.background,
                token(&tester, "$surface.elevated"),
                "{panel} {palette}"
            );
            assert_eq!(
                header_style.border_color,
                token(&tester, "$border.subtle"),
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
