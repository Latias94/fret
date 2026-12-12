use std::time::Duration;

use fret_core::{layout::Direction, semantics::SemanticsRole};
use fret_data::{DataStore, SurfaceEnvironment, i18n::PseudoLocalizer};
use fret_render::DrawCmd;
use fret_test::{Finder, FretTester};

use super::{
    gallery_data, gallery_section, mount_registry_blueprint, mount_registry_fixture, mounted_path,
    package_fixtures,
};

const SECTIONS: [u64; 3] = [1, 2, 3];

#[track_caller]
fn only(ui: &FretTester, finder: Finder<'_>) -> fret_core::NodeId {
    let [node] = finder
        .find(&ui.snapshot())
        .try_into()
        .unwrap_or_else(|nodes: Vec<_>| panic!("expected one {finder:?}, got {nodes:?}"));
    node
}

fn mount_gallery(size: (f32, f32), store: DataStore) -> FretTester {
    let (width, height) = size;
    mount_registry_fixture(
        "app",
        "Main",
        format!(
            r#"@fret(1)

import {{ light }} from "@fret_ui/app/themes/light.fret"

import {{ Gallery }} from "@fret_ui/app/gallery.fret"

export component Main() {{
    col &viewport(w: {width}px, h: {height}px) {{
        Gallery()
    }}
}}
"#
        ),
        size,
        store,
    )
}

#[test]
fn app_gallery_fits_its_three_viewports_with_expanded_rtl_text() {
    const CATALOG: &str = "@fret_ui/app/locales/en.ftl";
    // v1 reads translations from the compiled catalog. Expand the gallery's
    // titles before compilation so the test lays out the localized glyphs.
    let catalog = package_fixtures::source(CATALOG)
        .lines()
        .map(|line| {
            if let Some((key, title)) = line.split_once(" = ")
                && key.starts_with("fret-ui-app-gallery-")
            {
                return format!(
                    "{key} = {}",
                    PseudoLocalizer::transform(title, Direction::Rtl)
                );
            }
            line.to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let blueprint = package_fixtures::fixture_with_files(
        r#"@fret(1)
import { Gallery } from "@fret_ui/app/gallery.fret"

export component Main() {
    col(w: 100vw, h: 100vh) {
        Gallery()
    }
}
"#,
        &[(CATALOG, &catalog)],
    );
    for size in [(1220.0, 860.0), (960.0, 720.0), (720.0, 640.0)] {
        let mut store = gallery_data();
        store.set_system_locale(Some("en"), Direction::Rtl);
        let mut ui = mount_registry_blueprint("app", "Main", blueprint.clone(), size, store);
        let selected = gallery_section(&ui);
        for section in SECTIONS {
            assert!(
                ui.store
                    .commit_local_value(selected, section.into())
                    .is_some()
            );
            ui.pump(Duration::ZERO).unwrap();
            assert_eq!(ui.tree.root_direction(), Direction::Rtl);
            let heading = only(
                &ui,
                Finder::Role(SemanticsRole::Heading)
                    .and(Finder::Key("gallery_section_title"))
                    .within(Finder::Label("Component gallery")),
            );
            assert!(
                matches!(ui.tree.text_content(heading), Some(fret_core::text::TextContent::Plain(value)) if value.contains('\u{202e}') && value.contains('~')),
                "section {section} at {size:?}"
            );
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
        r#"@fret(1)

import { Dialog, dark } from "@fret_ui/app/index.fret"

state open: Bool = false

export component Main() {
    Dialog(open <=> open, title: "Export preview")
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
    let panel = only(&ui, Finder::Role(SemanticsRole::Dialog));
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
    use accesskit_consumer::Tree;
    use fret_a11y::accesskit::{Role, Toggled};
    use fret_core::{InputEvent, KeyCode, KeyStroke, NavDirection};

    let mut ui = mount_gallery((1220.0, 860.0), gallery_data());
    ui.pump(Duration::ZERO).unwrap();
    let selected = gallery_section(&ui);
    let segment = Finder::Role(SemanticsRole::RadioButton)
        .within(Finder::Label("Gallery section").and(Finder::Role(SemanticsRole::RadioGroup)));
    let [workspace, craft, data] = segment.find(&ui.snapshot()).try_into().unwrap();
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, workspace));
    for (node, expected) in [(craft, 2u64), (data, 3)] {
        super::key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.tree.focused(), Some(node));
        assert_eq!(ui.store.get(selected), Some(&expected.into()));
        let mut bridge = super::accessibility::bridge();
        let tree = Tree::new(super::accessibility::project(&mut bridge, &ui), true);
        let focus = tree.state().focus().unwrap();
        let (id, tree_id) = focus.locate();
        assert_eq!(bridge.published_node(tree_id, id), Some(node));
        assert_eq!(focus.data().role(), Role::RadioButton);
        assert_eq!(focus.data().toggled(), Some(Toggled::True));
    }

    for _ in 0..2 {
        super::key(&mut ui, KeyCode::Arrow(NavDirection::Left));
        ui.pump(Duration::ZERO).unwrap();
    }
    assert_eq!(ui.tree.focused(), Some(workspace));
    let trigger = only(
        &ui,
        Finder::Label("Export project…").and(Finder::Role(SemanticsRole::Button)),
    );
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
    let panel = only(&ui, Finder::Role(SemanticsRole::Dialog));
    let [cancel, confirm, close] = ["Cancel", "Export", "Close"].map(|label| {
        only(
            &ui,
            Finder::Label(label)
                .and(Finder::Role(SemanticsRole::Button))
                .within(Finder::Id(panel)),
        )
    });
    assert_eq!(ui.tree.focused(), Some(cancel));
    let mut bridge = super::accessibility::bridge();
    let tree = Tree::new(super::accessibility::project(&mut bridge, &ui), true);
    let focus = tree.state().focus().unwrap();
    let (id, tree_id) = focus.locate();
    assert_eq!(bridge.published_node(tree_id, id), Some(cancel));
    assert_eq!(focus.data().label(), Some("Cancel"));
    assert!(
        std::iter::successors(focus.parent(), |node| node.parent())
            .any(|ancestor| ancestor.data().role() == Role::Dialog)
    );
    super::key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(confirm));
    super::key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(close));
    assert_eq!(
        ui.tree.semantic_node(close).unwrap().label.as_deref(),
        Some("Close")
    );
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
    assert!(
        ui.with_mount(|tree, store, base, _| base.dismiss_attempt(tree, store, attempt))
            .unwrap()
    );
    assert!(ui.take_output().actions.iter().any(
        |action| matches!(action, fret_core::UiAction::Trigger { action, .. }
        if ui.store.action_interner().resolve(*action) == Some("gallery.export.cancel"))
    ));
    assert_eq!(ui.store.get(open), Some(&true.into()));
    assert!(ui.store.set(open, false.into()));
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(200)).unwrap();
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert_eq!(
        ui.tree.surface_layers(root).count(),
        0,
        "remaining layers: {:?}",
        ui.tree
            .surface_layers(root)
            .map(|layer| (
                layer.root,
                ui.tree.key(layer.root),
                ui.tree.pseudo_state(layer.root)
            ))
            .collect::<Vec<_>>()
    );
}
