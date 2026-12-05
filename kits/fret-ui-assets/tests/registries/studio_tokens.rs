use std::time::Duration;

use fret_core::input::{PointerButton, PointerId, PointerPhase};
use fret_core::layout::Direction;
use fret_data::DataStore;
use fret_render::Color;
use fret_test::Finder;

use super::{
    contrast_over, keyed, mount_registry_fixture, mounted_path, record, set_list, text, token,
};

pub(super) const STUDIO_EXTRA_TOKENS: &[&str] = &[
    "surface.track",
    "surface.frame",
    "surface.panel",
    "surface.section",
    "surface.control",
    "border.hairline",
    "border.control",
    "density.row",
    "density.input",
    "density.section",
    "density.chrome",
    "density.status",
    "axis.x.base",
    "axis.y.base",
    "axis.z.base",
    "axis.w.base",
    "axis.x.ink",
    "axis.y.ink",
    "axis.z.ink",
    "axis.w.ink",
    "override.bar",
    "keyframe.none",
    "keyframe.keyed",
    "keyframe.animated",
    "keyframe.driven",
    "dirty.indicator",
    "radius.xs",
    "picker.marker-light",
    "picker.marker-dark",
];

#[test]
fn studio_text_and_indicators_keep_contrast_on_their_surfaces() {
    const CONTROL_SURFACES: [&str; 7] = [
        "surface.track",
        "surface.input",
        "surface.frame",
        "surface.panel",
        "surface.section",
        "surface.control",
        "surface.overlay",
    ];
    let mut axis_identity = None;
    for theme in ["dark", "light", "high-contrast"] {
        let ui = mount_registry_fixture(
            "studio",
            "Fixture",
            format!(
                r#"
                @fret(1)

                import "@fret-ui/studio/themes/{theme}.fret" as studio
                template Fixture {{
                    box {{
                        bg: $(studio::surface.panel)
                    }}
                }}
                "#
            ),
            (160.0, 32.0),
            DataStore::new(),
        );
        let paint = |role: &str| token(&ui, &format!("$studio::{role}"));
        let hc = theme == "high-contrast";
        let ink_floor = if hc { 7.0 } else { 4.5 };
        for role in super::TOKENS
            .into_iter()
            .chain(STUDIO_EXTRA_TOKENS.iter().copied())
        {
            assert!(
                ui.store
                    .get(mounted_path(&ui, &format!("$studio::{role}")))
                    .is_some(),
                "{theme}/{role}"
            );
        }
        for (alias, role) in [
            ("base", "frame"),
            ("raised", "panel"),
            ("elevated", "section"),
        ] {
            assert_eq!(
                paint(&format!("surface.{alias}")),
                paint(&format!("surface.{role}"))
            );
        }
        for role in [
            "hairline", "subtle", "default", "control", "strong", "focus",
        ] {
            assert_eq!(paint(&format!("border.{role}")).a, 1.0, "{theme}/{role}");
        }
        let axis = ["x", "y", "z", "w"];
        let bases = axis.map(|axis| paint(&format!("axis.{axis}.base")));
        assert_eq!(bases, *axis_identity.get_or_insert(bases));
        for surface in CONTROL_SURFACES.into_iter().chain([
            "surface.hover",
            "surface.pressed",
            "accent.subtle",
            "scrub.fill",
        ]) {
            let ground = paint(surface);
            let ratio = |role| contrast_over(paint(role), ground);
            let [primary, secondary, muted, disabled] = [
                "text.primary",
                "text.secondary",
                "text.muted",
                "text.disabled",
            ]
            .map(ratio);
            assert!(
                primary > secondary && secondary > muted && muted >= ink_floor && muted > disabled,
                "{theme}/{surface}: {primary:.2} > {secondary:.2} > {muted:.2} > {disabled:.2}"
            );
            // Track is a backdrop. Hover and pressed are enabled-only states.
            if hc {
                assert!(
                    disabled >= 7.0,
                    "{theme}/{surface}: disabled {disabled:.2}:1"
                );
            } else if !matches!(
                surface,
                "surface.track" | "surface.hover" | "surface.pressed"
            ) {
                assert!(
                    (3.0..4.5).contains(&disabled),
                    "{theme}/{surface}: disabled {disabled:.2}:1"
                );
            }
            for role in [
                "axis.x.ink",
                "axis.y.ink",
                "axis.z.ink",
                "axis.w.ink",
                "accent.primary",
            ] {
                assert!(
                    ratio(role) >= ink_floor,
                    "{theme}/{surface}: {role} at {:.2}:1",
                    ratio(role)
                );
            }
            for role in [
                "override.bar",
                "keyframe.none",
                "keyframe.keyed",
                "keyframe.animated",
                "keyframe.driven",
                "dirty.indicator",
                "border.strong",
                "border.focus",
            ] {
                assert!(
                    ratio(role) >= 3.0,
                    "{theme}/{surface}: {role} at {:.2}:1",
                    ratio(role)
                );
            }
            if CONTROL_SURFACES.contains(&surface) {
                assert!(
                    ratio("border.control") >= 3.0,
                    "{theme}/{surface}: border.control"
                );
            }
        }

        for role in ["info", "success", "warning", "danger"] {
            let ink = paint(&format!("status.{role}"));
            let tint = paint(&format!("status.{role}-tint"));
            for surface in CONTROL_SURFACES {
                let ground = super::composite_over(tint, paint(surface));
                assert!(
                    contrast_over(ink, ground) >= ink_floor,
                    "{theme}/{surface}: status.{role}"
                );
            }
        }
    }
}

#[test]
fn studio_dark_inspector_divider_contrasts_with_adjacent_surfaces() {
    let mut ui = mount_registry_fixture(
        "studio",
        "Fixture",
        r#"
        @fret(1)
        import "@fret-ui/studio/themes/dark.fret"
        import "@fret-ui/studio/components/inspector_section.fret"
        template Fixture {
            InspectorSection(label: "Transform", default_expanded: false)
        }
        "#
        .into(),
        (280.0, 80.0),
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let glyph = keyed(&ui, "collapsed_chevron");
    let [toggle, header, panel] =
        std::iter::successors(ui.tree.parent(glyph), |&node| ui.tree.parent(node))
            .take(4)
            .skip(1)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
    assert_eq!(ui.mounted().unwrap().part(toggle), Some("trigger"));
    let section = ui.tree.style(header).unwrap();
    let panel = ui.tree.style(panel).unwrap();
    assert_eq!(section.border_color, token(&ui, "$border.default"));
    for (name, background) in [("section", section.background), ("panel", panel.background)] {
        let ratio = contrast_over(section.border_color, background);
        assert!(
            (1.15..=1.75).contains(&ratio),
            "dark/{name}: divider {ratio:.2}:1"
        );
    }
}

#[test]
fn studio_chrome_and_density_layers_resolve_in_the_registry_namespace() {
    let mut store = DataStore::new();
    set_list(
        &mut store,
        "breadcrumbs",
        [("home", "Assets"), ("meshes", "Meshes")]
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    let mut ui = mount_registry_fixture(
        "studio",
        "Fixture",
        r#"
        @fret(1)

        import "@fret-ui/studio/themes/dark.fret"
        import "@fret-ui/studio/themes/density.fret"
        import "@fret-ui/studio/components/breadcrumb.fret"
        import "@fret-ui/studio/index.fret" as studio
        theme fixture_colors {
            @tokens {
                density.row: 34
                surface.frame: #CCCCCC
            }
        }
        template Fixture {
            box {
                width: 260px
                flex-direction: "column"
                box &outer @theme(apply: "fixture_colors") {
                    key: "outer"
                    height: $(density.row)
                    bg: $(surface.frame)
                }
                studio::MenuBar()
                box &tools {
                    key: "tools"
                    studio::ToolStrip()
                }
                studio::InspectorSection()
                box &status {
                    key: "status"
                    studio::StatusBar()
                }
                studio::Breadcrumb(items: breadcrumbs) {
                    slot separator {
                        icon &custom_separator {
                            key: "custom_separator"
                            class: "studio-breadcrumb-chevron"
                            path: "M9 6l6 6-6 6"
                            stroke-width: 3
                        }
                    }
                }
                box &default_density {
                    key: "default_density"
                    studio::IconButton(label: "Reset", icon: $(studio::icons-icon.reset))
                }
                box &compact @theme(apply: "compact") {
                    key: "compact"
                    studio::IconButton(label: "Reset", icon: $(studio::icons-icon.reset))
                }
                box &comfortable @theme(apply: "comfortable") {
                    key: "comfortable"
                    studio::IconButton(label: "Reset", icon: $(studio::icons-icon.reset))
                }
            }
        }
        "#
        .into(),
        (260.0, 260.0),
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    for (key, height) in [("outer", 34.0), ("menu_bar", 26.0), ("header", 24.0)] {
        assert_eq!(
            ui.tree.bounds(keyed(&ui, key)).unwrap().height,
            height,
            "{key}"
        );
    }
    for (parent, height) in [("tools", 26.0), ("status", 22.0)] {
        let [component] = ui.tree.children(keyed(&ui, parent)) else {
            panic!("expected one component in {parent}");
        };
        assert_eq!(
            ui.tree.bounds(*component).unwrap().height,
            height,
            "{parent}"
        );
    }
    for (key, size) in [
        ("default_density", 22.0),
        ("compact", 20.0),
        ("comfortable", 26.0),
    ] {
        let button = ui.tree.find_by_key(keyed(&ui, key), "icon_button").unwrap();
        let bounds = ui.tree.bounds(button).unwrap();
        assert_eq!([bounds.width, bounds.height], [size, size], "{key}");
    }
    let frame = ui.tree.style(keyed(&ui, "menu_bar")).unwrap().background;
    assert_eq!(frame, Color::from_hex("#1A1B1D").unwrap());
    let outer = ui.tree.style(keyed(&ui, "outer")).unwrap().background;
    assert_eq!(outer, Color::from_hex("#CCCCCC").unwrap());
    assert_ne!(frame, outer);

    let separator = keyed(&ui, "custom_separator");
    let bounds = ui.tree.bounds(separator).unwrap();
    assert_eq!([bounds.width, bounds.height], [12.0, 12.0]);
    assert_eq!(
        ui.tree.style(separator).unwrap().text_color,
        token(&ui, "$text.muted")
    );
    ui.tree.set_root_language(Direction::Rtl, Some("ar".into()));
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.world_affine(separator).unwrap().to_cols_array()[0] < -0.99);
}

#[test]
fn studio_split_divider_animates_only_the_hover_paint() {
    let mut ui = mount_registry_fixture(
        "studio",
        "Fixture",
        r#"
        @fret(1)

        import "@fret-ui/studio/themes/dark.fret"
        import "@fret-ui/studio/components/split_panel.fret"
        template Fixture {
            SplitPanel() { root { width: 240px; height: 100px } }
        }
        "#
        .into(),
        (240.0, 100.0),
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let divider = keyed(&ui, "divider");
    let rect = ui.tree.bounds(divider).unwrap();
    let middle = rect.y + rect.height * 0.5;
    let center = [rect.x + rect.width * 0.5, middle];
    let paint = |ui: &fret_test::FretTester| ui.tree.style(divider).unwrap().background;
    let resting = token(&ui, "$border.default");
    let hover = token(&ui, "$accent.primary");
    assert_eq!(rect.width, 1.0);
    assert_eq!(
        ui.tree.hit_test(ui.root(), [rect.x - 3.25, middle]),
        Some(divider)
    );
    assert_ne!(
        ui.tree.hit_test(ui.root(), [rect.x - 3.75, middle]),
        Some(divider)
    );

    let target = Finder::Key("divider");
    ui.hover(&target, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), resting);
    ui.pump(Duration::from_millis(75)).unwrap();
    assert_ne!(paint(&ui), resting);
    assert_ne!(paint(&ui), hover);
    assert_eq!(ui.tree.bounds(divider).unwrap(), rect);
    ui.pump(Duration::from_millis(75)).unwrap();
    assert_eq!(paint(&ui), hover);
    ui.pump(Duration::from_millis(50)).unwrap();
    assert_eq!(paint(&ui), hover);

    let away = PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [4.0, middle]);
    ui.dispatch(away.clone());
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), resting);
    ui.hover(&target, true).unwrap();
    ui.pump(Duration::from_millis(75)).unwrap();
    ui.dispatch(away.clone());
    ui.pump(Duration::from_millis(200)).unwrap();
    assert_eq!(paint(&ui), resting);

    ui.hover(&target, true).unwrap();
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, center));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), token(&ui, "$accent.active"));
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, center));
    ui.dispatch(away);
    ui.pump(Duration::ZERO).unwrap();

    ui.tree.set_reduced_motion(true);
    ui.hover(&target, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(paint(&ui), hover);
}
