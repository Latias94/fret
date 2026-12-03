use fret_core::{
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, NodeKind, PointerButton, PointerId,
    PseudoState, UiValue, behaviors::LayerKind, observe::SnapshotMode, text::TextLayoutCache,
};
use fret_host::session::HostedSurface;
use fret_render::UiSurface;

use super::{
    APP_SURFACE, DUAL_SURFACE, HeadlessGallery, Result, click_node, dispatch_gallery_event,
    find_node_by_key, find_nodes_by_key, settings, step_headless,
};

pub(super) fn gallery_key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Default::default()),
        repeat: false,
    }
}

pub(super) fn required(ui: &HostedSurface, key: &str) -> Result<NodeId> {
    find_node_by_key(&ui.tree, ui.root, key).ok_or_else(|| format!("missing {key}").into())
}

fn by_test_id(ui: &HostedSurface, key: &str) -> Result<NodeId> {
    ui.tree
        .snapshot(SnapshotMode::Public)
        .nodes
        .into_iter()
        .find(|node| node.semantics.test_id.as_deref() == Some(key))
        .map(|node| node.id)
        .ok_or_else(|| format!("missing test-id {key}").into())
}

fn by_label(ui: &HostedSurface, label: &str) -> Result<NodeId> {
    ui.tree
        .snapshot(SnapshotMode::Public)
        .nodes
        .into_iter()
        .find(|node| {
            node.semantics.role == fret_core::semantics::SemanticsRole::Button
                && node.semantics.label.as_deref() == Some(label)
        })
        .map(|node| node.id)
        .ok_or_else(|| format!("missing button {label}").into())
}

fn modal(ui: &HostedSurface) -> Option<NodeId> {
    ui.tree
        .surface_layers(ui.root)
        .rfind(|layer| {
            layer.kind == LayerKind::Modal
                && !ui
                    .tree
                    .pseudo_state(layer.root)
                    .contains(PseudoState::EXITING)
        })
        .map(|layer| layer.root)
}

fn check_settings_error(
    ui: &HostedSurface,
    field: NodeId,
    text_cache: &mut TextLayoutCache,
) -> Result<()> {
    use accesskit::{Invalid, NodeId as AccessId, TreeId};
    use fret_a11y::{Accessibility, GraftTarget};

    let hint = ui
        .tree
        .semantic_node(field)
        .and_then(|node| node.described_by)
        .ok_or("Samples error has no semantic description link")?;
    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let updates = bridge.update(
        &ui.tree,
        ui.root,
        text_cache,
        GraftTarget {
            tree_id: TreeId::ROOT,
            scale: 1.0,
        },
    );
    let published = |id| {
        let access_id = AccessId(ui.tree.semantics_id(id));
        updates
            .iter()
            .flat_map(|update| &update.nodes)
            .find(|(id, _)| *id == access_id)
            .map(|(_, node)| node)
    };
    let editor = published(field).ok_or("AccessKit did not publish Samples")?;
    let error = published(hint).ok_or("AccessKit did not publish the linked error")?;
    assert_eq!(editor.invalid(), Some(Invalid::True));
    assert_eq!(
        editor.described_by(),
        &[AccessId(ui.tree.semantics_id(hint))]
    );
    assert_eq!(
        error.label().or(error.value()),
        Some("Samples must be a whole number from 1 to 64.")
    );
    Ok(())
}

fn check_settings_summary(ui: &HostedSurface, project: &str, samples: &str) -> Result<()> {
    for (key, expected) in [("committed-name", project), ("committed-samples", samples)] {
        let node = required(ui, key)?;
        let Some(NodeKind::Text(actual)) = ui.tree.kind(node) else {
            return Err(format!("expected text at {key}").into());
        };
        assert_eq!(actual.as_str(), expected, "{key}");
    }
    Ok(())
}

pub(super) fn verify_settings(
    gallery: &mut HeadlessGallery,
    ui: &mut HostedSurface,
    screen: UiSurface,
) -> Result<()> {
    let surface = DUAL_SURFACE;
    check_settings_summary(ui, "Project: Atlas", "Samples: 8")?;
    let path = ui
        .store
        .find_path(settings::SETTINGS_PATH)
        .ok_or("missing host settings record")?;
    let initial = ui
        .store
        .get(path)
        .cloned()
        .ok_or("missing committed settings")?;
    let revision = ui.store.revision(path).ok_or("missing settings revision")?;
    let undo_path = ui
        .store
        .find_path("showcase.settings_can_undo")
        .ok_or("missing Undo state")?;
    let panel = required(ui, "dialog-panel")?;
    let [name, samples]: [NodeId; 2] = find_nodes_by_key(&ui.tree, panel, "input")
        .try_into()
        .map_err(|_| "expected Project name and Samples")?;
    let save = required(ui, "dialog-confirm")?;
    let trigger = required(ui, "dialog-trigger")?;
    let edit =
        |gallery: &mut HeadlessGallery, ui: &mut HostedSurface, field, value: &str| -> Result<()> {
            click_node(gallery, surface, ui, field, screen)?;
            let draft = ui
                .tree
                .text_edit(field)
                .ok_or("missing retained draft")?
                .draft();
            assert!(
                ui.tree
                    .set_text_selection_utf16(field, [0, draft.encode_utf16().count()])
            );
            dispatch_gallery_event(gallery, surface, ui, InputEvent::TextCommit(value.into()));
            step_headless(gallery, surface, ui, screen)
        };
    let open = |gallery: &mut HeadlessGallery, ui: &mut HostedSurface| -> Result<()> {
        if modal(ui).is_none() {
            click_node(gallery, surface, ui, trigger, screen)?;
            step_headless(gallery, surface, ui, screen)?;
        }
        assert_eq!(modal(ui), Some(panel));
        assert_eq!(ui.tree.focused(), Some(name));
        Ok(())
    };

    open(gallery, ui)?;
    let placement = ui
        .tree
        .layer_placement(panel)
        .ok_or("Settings dialog has no placement")?;
    assert_eq!(
        placement.target,
        fret_core::behaviors::PlacementTarget::ViewportCenter
    );
    edit(gallery, ui, samples, "65")?;
    assert!(required(ui, "settings-dirty").is_ok());
    click_node(gallery, surface, ui, save, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), Some(panel));
    assert_eq!(ui.store.get(path), Some(&initial));
    assert_eq!(ui.store.revision(path), Some(revision));
    assert_eq!(ui.store.get(undo_path), Some(&false.into()));
    check_settings_error(ui, samples, &mut gallery.text_cache)?;

    edit(gallery, ui, samples, "16")?;
    edit(gallery, ui, name, "Atlas Review")?;
    click_node(gallery, surface, ui, save, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), None);
    let edited = ui
        .store
        .get(path)
        .and_then(UiValue::as_object)
        .ok_or("missing committed settings record")?;
    assert_eq!(
        edited.get("name").and_then(UiValue::as_str),
        Some("Atlas Review")
    );
    assert_eq!(edited.get("samples").and_then(UiValue::as_i64), Some(16));
    assert_eq!(ui.store.revision(path), Some(revision + 1));
    check_settings_summary(ui, "Project: Atlas Review", "Samples: 16")?;
    let undo = by_test_id(ui, "settings-undo")?;
    click_node(gallery, surface, ui, undo, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(ui.store.get(path), Some(&initial));
    assert_eq!(ui.store.get(undo_path), Some(&false.into()));
    check_settings_summary(ui, "Project: Atlas", "Samples: 8")?;
    let restored = ui.store.revision(path).ok_or("missing restored revision")?;

    for dismissal in ["cancel", "escape", "backdrop"] {
        open(gallery, ui)?;
        assert_eq!(
            ui.tree.text_edit(samples).map(|edit| edit.draft()),
            Some("8")
        );
        edit(gallery, ui, samples, "32")?;
        match dismissal {
            "cancel" => {
                let button = required(ui, "dialog-cancel")?;
                click_node(gallery, surface, ui, button, screen)?;
            }
            "escape" => {
                dispatch_gallery_event(gallery, surface, ui, gallery_key(KeyCode::Escape));
            }
            _ => {
                for event in [
                    InputEvent::PointerDown {
                        id: PointerId::Mouse,
                        button: PointerButton::Primary,
                        point: [4.0, 60.0],
                    },
                    InputEvent::PointerUp {
                        id: PointerId::Mouse,
                        button: PointerButton::Primary,
                        point: [4.0, 60.0],
                    },
                ] {
                    dispatch_gallery_event(gallery, surface, ui, event);
                }
            }
        }
        step_headless(gallery, surface, ui, screen)?;
        assert_eq!(modal(ui), None, "{dismissal} left Settings open");
        assert_eq!(ui.store.revision(path), Some(restored));
        assert_eq!(ui.store.get(undo_path), Some(&false.into()));
    }

    open(gallery, ui)?;
    edit(gallery, ui, samples, "16")?;
    assert!(settings::change_samples_in_host(&mut ui.store, 24));
    let external = ui.store.get(path).cloned();
    step_headless(gallery, surface, ui, screen)?;
    let warning = required(ui, "settings-conflict")?;
    assert!(
        matches!(ui.tree.kind(warning), Some(NodeKind::Text(message)) if message.contains("changed elsewhere"))
    );
    let revision = ui.store.revision(path);
    click_node(gallery, surface, ui, save, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), Some(panel));
    assert_eq!(ui.store.get(path), external.as_ref());
    assert_eq!(ui.store.revision(path), revision);
    assert_eq!(ui.store.get(undo_path), Some(&false.into()));
    let reload = by_test_id(ui, "settings-reload")?;
    click_node(gallery, surface, ui, reload, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert!(required(ui, "settings-conflict").is_err());
    assert_eq!(
        ui.tree.text_edit(samples).map(|edit| edit.draft()),
        Some("24")
    );
    let cancel = required(ui, "dialog-cancel")?;
    click_node(gallery, surface, ui, cancel, screen)?;
    step_headless(gallery, surface, ui, screen)?;

    open(gallery, ui)?;
    edit(gallery, ui, samples, "32")?;
    click_node(gallery, surface, ui, save, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), None);
    assert_eq!(ui.store.get(undo_path), Some(&true.into()));
    assert!(ui.tree.activate_semantic(ui.root, undo));
    // The host changes the record while the user's Undo action is still queued.
    assert!(settings::change_samples_in_host(&mut ui.store, 48));
    let external = ui.store.get(path).cloned();
    let external_revision = ui.store.revision(path);
    gallery.actions(surface, ui, None, &mut Default::default());
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(ui.store.get(path), external.as_ref());
    assert_eq!(ui.store.revision(path), external_revision);
    assert_eq!(ui.store.get(undo_path), Some(&false.into()));
    check_settings_summary(ui, "Project: Atlas", "Samples: 48")?;
    Ok(())
}

fn verify_radios(
    gallery: &mut HeadlessGallery,
    ui: &mut HostedSurface,
    screen: UiSurface,
    next_control: NodeId,
) -> Result<()> {
    use accesskit::{NodeId as AccessId, Role, Toggled, TreeId};
    use fret_a11y::{Accessibility, GraftTarget};

    let group = required(ui, "radio-options")?;
    let [draft, balanced, high, ultra]: [NodeId; 4] =
        find_nodes_by_key(&ui.tree, group, "radio-option")
            .try_into()
            .map_err(|_| "expected four render quality choices")?;
    let path = ui
        .store
        .find_path("gallery.render_quality")
        .ok_or("missing host render quality")?;
    assert_eq!(ui.store.origin(path), Some(fret_data::PathOrigin::Host));

    let key = |gallery: &mut HeadlessGallery, ui: &mut HostedSurface, event| -> Result<()> {
        assert!(
            dispatch_gallery_event(gallery, APP_SURFACE, ui, event)
                .0
                .consumed
        );
        step_headless(gallery, APP_SURFACE, ui, screen)
    };
    key(gallery, ui, gallery_key(KeyCode::Tab))?;
    assert_eq!(ui.tree.focused(), Some(balanced));
    key(gallery, ui, gallery_key(KeyCode::Tab))?;
    assert_eq!(ui.tree.focused(), Some(next_control));
    key(
        gallery,
        ui,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Tab,
                fret_core::Modifiers {
                    shift: true,
                    ..Default::default()
                },
            ),
            repeat: false,
        },
    )?;
    assert_eq!(ui.tree.focused(), Some(balanced));

    for (choice, label) in [(draft, "Draft"), (high, "High")] {
        key(gallery, ui, gallery_key(KeyCode::Arrow(NavDirection::Up)))?;
        assert_eq!(ui.tree.focused(), Some(choice));
        assert_eq!(ui.store.get(path).and_then(UiValue::as_str), Some(label));
    }

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let updates = bridge.update(
        &ui.tree,
        ui.root,
        &mut gallery.text_cache,
        GraftTarget {
            tree_id: TreeId::ROOT,
            scale: 1.0,
        },
    );
    let published = |node| {
        let access_id = AccessId(ui.tree.semantics_id(node));
        updates
            .iter()
            .flat_map(|update| &update.nodes)
            .find(|(id, _)| *id == access_id)
            .map(|(_, node)| node)
    };
    assert_eq!(
        published(group).map(|node| node.role()),
        Some(Role::RadioGroup)
    );
    assert!(
        updates
            .iter()
            .any(|update| update.focus == AccessId(ui.tree.semantics_id(high)))
    );
    for radio in [draft, balanced, high, ultra] {
        let entry = published(radio).ok_or("AccessKit did not publish a radio option")?;
        assert_eq!(entry.role(), Role::RadioButton);
        assert_eq!(
            entry.toggled(),
            Some(if radio == high {
                Toggled::True
            } else {
                Toggled::False
            })
        );
    }
    Ok(())
}

pub(super) fn verify_staples(
    gallery: &mut HeadlessGallery,
    ui: &mut HostedSurface,
    screen: UiSurface,
) -> Result<()> {
    let surface = APP_SURFACE;
    let staples = required(ui, "gallery-staples")?;
    let cards = ui.tree.children(staples);
    assert_eq!(cards.len(), 3);
    let column_width = ui.tree.bounds(cards[0]).ok_or("missing Card bounds")?.width;
    assert!(column_width > 0.0);
    for &card in cards {
        let style = ui.tree.style(card).ok_or("missing staple Card style")?;
        assert_eq!(style.width, fret_core::layout::Length::Px(0.0));
        assert_eq!(style.flex_grow, 1.0);
        let bounds = ui.tree.bounds(card).ok_or("missing Card bounds")?;
        assert!((bounds.width - column_width).abs() <= 1.0);
    }
    for key in [
        "text-area",
        "separator",
        "password-input",
        "segment-track",
        "radio-options",
        "progress-fill",
        "scroll-area-viewport",
        "alert",
        "empty-state",
        "kbd",
        "tag",
    ] {
        required(ui, key)?;
    }
    let click = |gallery: &mut HeadlessGallery, ui: &mut HostedSurface, node| -> Result<()> {
        let _ = ui.tree.scroll_into_view(ui.root, node);
        step_headless(gallery, surface, ui, screen)?;
        click_node(gallery, surface, ui, node, screen)?;
        step_headless(gallery, surface, ui, screen)
    };
    let search = required(ui, "search-input")?;
    assert_eq!(
        ui.tree.text_edit(search).map(|edit| edit.draft()),
        Some("png")
    );
    let clear = required(ui, "search-clear")?;
    click(gallery, ui, clear)?;
    assert_eq!(ui.tree.text_edit(search).map(|edit| edit.draft()), Some(""));
    assert_eq!(ui.tree.focused(), Some(search));
    assert!(required(ui, "search-clear").is_err());
    assert!(
        matches!(ui.tree.kind(required(ui, "search-match-count")?), Some(NodeKind::Text(count)) if count.as_str() == "2")
    );
    assert!(
        dispatch_gallery_event(gallery, surface, ui, InputEvent::TextCommit("jpeg".into()))
            .0
            .consumed
    );
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(
        ui.tree.text_edit(search).map(|edit| edit.draft()),
        Some("jpeg")
    );
    assert!(
        dispatch_gallery_event(gallery, surface, ui, gallery_key(KeyCode::Escape))
            .0
            .consumed
    );
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(ui.tree.text_edit(search).map(|edit| edit.draft()), Some(""));

    let segments = find_nodes_by_key(&ui.tree, ui.root, "segment");
    click(gallery, ui, *segments.first().ok_or("missing segment")?)?;
    dispatch_gallery_event(
        gallery,
        surface,
        ui,
        gallery_key(KeyCode::Arrow(NavDirection::Right)),
    );
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(
        gallery
            .app
            .get_local_str(surface, &ui.store, "preview_mode")
            .as_deref(),
        Some("history")
    );

    let combo = required(ui, "combobox-trigger")?;
    verify_radios(gallery, ui, screen, combo)?;
    click(gallery, ui, combo)?;
    let query = required(ui, "combobox-search")?;
    assert_eq!(ui.tree.focused(), Some(query));
    dispatch_gallery_event(
        gallery,
        surface,
        ui,
        InputEvent::TextCommit("unavailable".into()),
    );
    step_headless(gallery, surface, ui, screen)?;
    let empty = required(ui, "combobox-empty")?;
    assert!(
        ui.tree
            .snapshot(SnapshotMode::Public)
            .nodes
            .iter()
            .any(|node| node.id == empty)
    );
    assert!(
        ui.tree
            .set_text_selection_utf16(query, [0, "unavailable".len()])
    );
    dispatch_gallery_event(
        gallery,
        surface,
        ui,
        InputEvent::TextCommit(" HIGH ".into()),
    );
    step_headless(gallery, surface, ui, screen)?;
    assert!(
        !ui.tree
            .snapshot(SnapshotMode::Public)
            .nodes
            .iter()
            .any(|node| node.id == empty)
    );
    let popup = required(ui, "combobox-popup")?;
    let high = find_nodes_by_key(&ui.tree, popup, "combobox-option")
        .into_iter()
        .find(|&option| {
            ui.tree
                .semantic_node(option)
                .is_some_and(|node| node.label.as_deref() == Some("High"))
        })
        .ok_or("missing High combobox option")?;
    assert!(
        dispatch_gallery_event(
            gallery,
            surface,
            ui,
            gallery_key(KeyCode::Arrow(NavDirection::Down))
        )
        .0
        .consumed
    );
    assert_eq!(ui.tree.focused(), Some(high));
    dispatch_gallery_event(gallery, surface, ui, gallery_key(KeyCode::Enter));
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(
        gallery
            .app
            .get_local_str(surface, &ui.store, "asset_choice")
            .as_deref(),
        Some("High")
    );
    assert_eq!(ui.tree.layer_surface(popup), None);

    let transfer = by_test_id(ui, "transfer-activity")?;
    click(gallery, ui, transfer)?;
    let spinner = required(ui, "spinner")?;
    assert!(ui.tree.kind(spinner).is_some());
    click(gallery, ui, transfer)?;
    assert!(required(ui, "spinner").is_err());

    let trigger = by_label(ui, "Clear notes")?;
    click(gallery, ui, trigger)?;
    assert!(modal(ui).is_some());
    dispatch_gallery_event(gallery, surface, ui, gallery_key(KeyCode::Escape));
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), None);
    assert_eq!(
        gallery
            .app
            .get_local_str(surface, &ui.store, "workspace_notes")
            .as_deref(),
        Some("Keep a copy of the approved preview.")
    );
    click(gallery, ui, trigger)?;
    let panel = modal(ui).ok_or("missing confirmation dialog")?;
    let confirm = find_nodes_by_key(&ui.tree, panel, "button")
        .into_iter()
        .find(|&button| {
            ui.tree
                .semantic_node(button)
                .is_some_and(|node| node.label.as_deref() == Some("Clear notes"))
        })
        .ok_or("missing confirmation button")?;
    click(gallery, ui, confirm)?;
    assert_eq!(modal(ui), None);
    assert_eq!(
        gallery
            .app
            .get_local_str(surface, &ui.store, "workspace_notes")
            .as_deref(),
        Some("")
    );
    Ok(())
}
