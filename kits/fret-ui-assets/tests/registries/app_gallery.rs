use std::time::Duration;

use fret_core::{NodeKind, layout::Direction};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue,
    i18n::{L10nRequest, Localizer, PseudoLocalizer},
};
use fret_render::DrawCmd;
use fret_test::{Finder, FretTester};

use super::{gallery_data, keyed, mount_registry_fixture, mounted_path, record, set_list, text};

const SECTIONS: [(&str, &str, &str); 3] = [
    ("workspace", "Workspace & Settings", "workspace_page"),
    ("craft", "Craft & Overlays", "craft_page"),
    ("data", "Data & Collections", "collections_page"),
];

fn mount_gallery(size: (f32, f32), store: DataStore) -> FretTester {
    let (width, height) = size;
    mount_registry_fixture(
        "app",
        "Main",
        format!(
            r#"
            @fret(1)

            import "@fret-ui/app/themes/light.fret"
            import "@fret-ui/app/gallery.fret"
            template Main {{
                box &viewport {{
                    width: {width}px
                    height: {height}px
                    flex-direction: "column"
                    Gallery()
                }}
            }}
            "#
        ),
        size,
        store,
    )
}

struct MessageKeys;

impl Localizer for MessageKeys {
    fn revision(&self) -> u64 {
        1
    }
    fn locale(&self) -> &str {
        "en-US"
    }
    fn direction(&self) -> Direction {
        Direction::Ltr
    }
    fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
        out.push_str(request.key);
        true
    }
}

#[test]
fn app_gallery_fits_its_three_viewports_with_expanded_rtl_text() {
    super::with_app_gallery_stack(
        app_gallery_fits_its_three_viewports_with_expanded_rtl_text_fixture,
    );
}

fn app_gallery_fits_its_three_viewports_with_expanded_rtl_text_fixture() {
    for size in [(1220.0, 860.0), (960.0, 720.0), (720.0, 640.0)] {
        let mut store = gallery_data();
        store.set_localizer(Some(Box::new(PseudoLocalizer::new(
            MessageKeys,
            Direction::Rtl,
        ))));
        set_list(
            &mut store,
            "gallery.sections",
            SECTIONS.map(|(id, label, _)| {
                record([
                    ("id", text(id)),
                    (
                        "label",
                        text(&PseudoLocalizer::transform(label, Direction::Rtl)),
                    ),
                ])
            }),
        );
        let mut ui = mount_gallery(size, store);
        let tab = mounted_path(&ui, "gallery_tab");
        for (section, _, page) in SECTIONS {
            let _ = ui.store.set(tab, text(section));
            ui.pump(Duration::ZERO).unwrap();
            assert_eq!(ui.tree.root_direction(), Direction::Rtl);
            let heading_is_translated = ui.tree.children(keyed(&ui, page)).iter()
                .flat_map(|&child| ui.tree.children(child))
                .any(|&child| matches!(ui.tree.kind(child), Some(NodeKind::Text(value)) if value.contains('\u{202e}') && value.contains('~')));
            assert!(heading_is_translated, "{section} at {size:?}");
            let snapshot = ui.snapshot();
            let anomalies: Vec<_> = ui
                .check_layout_anomalies()
                .into_iter()
                .map(|anomaly| {
                    let node = snapshot.nodes.iter().find(|node| node.id == anomaly.node);
                    let source = ui.mounted().and_then(|mount| {
                        Some((mount.tag(anomaly.node)?, mount.source_span(anomaly.node)?))
                    });
                    let ancestry: Vec<_> =
                        std::iter::successors(Some(anomaly.node), |&node| ui.tree.parent(node))
                            .take(5)
                            .map(|node| {
                                (ui.tree.key(node), ui.tree.kind(node), ui.tree.bounds(node))
                            })
                            .collect();
                    (
                        ancestry,
                        node.and_then(|node| node.semantics.label.as_deref()),
                        anomaly.kind,
                        source,
                    )
                })
                .collect();
            assert!(anomalies.is_empty(), "{section} at {size:?}: {anomalies:?}");
        }
    }
}

#[test]
fn app_modal_samples_entrance_reversal_and_reduced_motion() {
    let mut ui = mount_registry_fixture(
        "app",
        "Main",
        r#"
        @fret(1)

        import "@fret-ui/app/index.fret"
        import "@fret-ui/app/themes/dark.fret"
        state open: Bool = false
        template Main {
            Dialog(open: open, title: "Export preview")
        }
        "#
        .into(),
        (720.0, 640.0),
        DataStore::new(),
    );
    ui.set_screen_overlay(true);
    let open = mounted_path(&ui, "open");
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.store.set(open, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    let panel = ui.tree.find_by_key(ui.root(), "dialog_panel").unwrap();
    let opacity = |ui: &FretTester| ui.tree.style(panel).unwrap().opacity;
    let mut samples = vec![opacity(&ui)];
    for (before, after) in [(0, 16), (16, 75), (75, 150), (150, 200)] {
        ui.pump(Duration::from_millis(after - before)).unwrap();
        samples.push(opacity(&ui));
    }
    assert_eq!(samples[0], 0.0);
    assert_eq!(samples[4], 1.0);
    assert!(
        samples.windows(2).all(|pair| pair[0] <= pair[1]),
        "{samples:?}"
    );
    assert!(
        0.0 < samples[1] && samples[1] < samples[2] && samples[2] < 1.0,
        "{samples:?}"
    );
    assert!(
        ui.draw_list()
            .commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::BackdropBlur { .. }))
    );

    assert!(ui.store.set(open, false.into()));
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(75)).unwrap();
    let midflight = opacity(&ui);
    let geometry = ui.tree.visual_bounds(panel);
    assert!(midflight > 0.0 && midflight < 1.0);
    assert!(ui.store.set(open, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(opacity(&ui), midflight);
    assert_eq!(ui.tree.visual_bounds(panel), geometry);
    ui.pump(Duration::from_millis(16)).unwrap();
    assert!(opacity(&ui) > midflight);

    let root = ui.root();
    let mut environment = SurfaceEnvironment::new(
        fret_core::layout::ViewportMetrics::new([720.0, 640.0]),
        1.0,
        1.0,
    );
    environment.reduced_transparency = true;
    ui.store
        .set_surface_environment(&ui.tree, root, environment);
    ui.tree.set_reduced_motion(true);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(opacity(&ui), 1.0);
    assert!(
        !ui.draw_list()
            .commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::BackdropBlur { .. }))
    );
    assert!(ui.store.set(open, false.into()));
    assert!(!ui.pump(Duration::ZERO).unwrap().motion_busy);
    assert_eq!(ui.tree.surface_layers(root).count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn app_gallery_keyboard_switches_sections_and_projects_modal_focus() {
    super::with_app_gallery_stack(
        app_gallery_keyboard_switches_sections_and_projects_modal_focus_fixture,
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn app_gallery_keyboard_switches_sections_and_projects_modal_focus_fixture() {
    use accesskit_consumer::Tree;
    use fret_a11y::accesskit::{Role, Toggled};
    use fret_core::{InputEvent, KeyCode, KeyStroke, NavDirection};

    let mut ui = mount_gallery((1220.0, 860.0), gallery_data());
    ui.pump(Duration::ZERO).unwrap();
    let selected = mounted_path(&ui, "gallery_tab");
    let segment = Finder::Key("segment").within(Finder::Label("Gallery section"));
    let [workspace, craft, data] = segment.find(&ui.snapshot()).try_into().unwrap();
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, workspace));
    for (node, expected) in [(craft, "craft"), (data, "data")] {
        super::key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.tree.focused(), Some(node));
        assert_eq!(
            ui.store.get(selected).and_then(UiValue::as_str),
            Some(expected)
        );
        let tree = Tree::new(
            super::accessibility::project(&mut super::accessibility::bridge(), &ui),
            true,
        );
        let focus = tree.state().focus().unwrap();
        assert_eq!(
            u128::from(focus.id()) >> 64,
            u128::from(ui.tree.semantics_id(node))
        );
        assert_eq!(focus.data().role(), Role::RadioButton);
        assert_eq!(focus.data().toggled(), Some(Toggled::True));
    }

    for _ in 0..2 {
        super::key(&mut ui, KeyCode::Arrow(NavDirection::Left));
        ui.pump(Duration::ZERO).unwrap();
    }
    assert_eq!(ui.tree.focused(), Some(workspace));
    let trigger = keyed(&ui, "dialog_trigger");
    assert!(ui.tree.set_focus_in(root, trigger));
    let open = mounted_path(&ui, "export_open");
    assert!(
        ui.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: false
        })
        .consumed
    );
    assert!(ui.take_output().actions.iter().any(|action| matches!(action, fret_core::UiAction::Trigger { source, action, .. }
        if *source == trigger && ui.store.action_interner().resolve(*action) == Some("gallery.export"))));
    assert!(ui.store.set(open, true.into()));
    ui.pump(Duration::from_millis(200)).unwrap();
    let panel = keyed(&ui, "dialog_panel");
    let cancel = keyed(&ui, "dialog_cancel");
    let confirm = keyed(&ui, "dialog_confirm");
    assert_eq!(ui.tree.focused(), Some(cancel));
    let tree = Tree::new(
        super::accessibility::project(&mut super::accessibility::bridge(), &ui),
        true,
    );
    let focus = tree.state().focus().unwrap();
    assert_eq!(focus.data().label(), Some("Cancel"));
    assert!(
        std::iter::successors(focus.parent(), |node| node.parent())
            .any(|ancestor| ancestor.data().role() == Role::Dialog)
    );
    super::key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(confirm));
    super::key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(cancel));
    super::key(&mut ui, KeyCode::Escape);
    let [attempt] = ui.tree.drain_dismiss_attempts().collect::<Vec<_>>()[..] else {
        panic!("expected one dismissal request from Escape");
    };
    assert_eq!(attempt.root, panel);
    assert_eq!(attempt.surface, root);
    assert_eq!(attempt.reason, fret_core::behaviors::DismissReason::Escape);
    assert!(
        ui.tree
            .surface_layers(root)
            .any(|layer| layer.root == panel)
    );
    assert!(ui.tree.resolve_dismiss_attempt(attempt, true));
    ui.pump(Duration::from_millis(200)).unwrap();
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert_eq!(ui.tree.surface_layers(root).count(), 0);
}
