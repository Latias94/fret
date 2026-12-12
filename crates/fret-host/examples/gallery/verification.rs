use fret_core::{
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, PointerButton, PointerId, PseudoState,
    UiValue,
    behaviors::LayerKind,
    input::PointerPhase,
    observe::SnapshotMode,
    semantics::{SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_host::session::HostedSurface;
use fret_render::UiSurface;

use super::{
    APP_SURFACE, DUAL_SURFACE, HeadlessGallery, Result, click_node, dispatch_gallery_event,
    find_node_by_key, settings, step_headless,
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

pub(super) fn select_page(
    gallery: &mut HeadlessGallery,
    ui: &mut HostedSurface,
    screen: UiSurface,
    label: &str,
) -> Result<()> {
    let heading = match label {
        "Workspace" => "Project workspace",
        "Craft" => "Control craft and overlays",
        "Collections" => "Exports and preview assets",
        _ => return Err(format!("unknown Gallery section {label}").into()),
    };
    let group = by_role_label(ui, SemanticsRole::RadioGroup, "Gallery section")?;
    let segment = ui
        .tree
        .children(group)
        .iter()
        .copied()
        .find(|&node| {
            ui.tree.semantic_node(node).is_some_and(|entry| {
                entry.role == SemanticsRole::RadioButton && entry.label.as_deref() == Some(label)
            })
        })
        .ok_or_else(|| format!("missing {label} in Gallery section navigation"))?;
    click_node(gallery, APP_SURFACE, ui, segment, screen)?;
    step_headless(gallery, APP_SURFACE, ui, screen)?;
    assert!(
        ui.tree
            .semantic_flags(segment)
            .contains(SemanticsFlags::CHECKED),
        "Gallery did not select {label}, open layers: {:?}",
        ui.tree
            .surface_layers(ui.root)
            .map(|layer| (
                layer.kind,
                ui.tree
                    .semantic_node(layer.root)
                    .and_then(|node| node.label)
            ))
            .collect::<Vec<_>>()
    );
    let viewport = by_role_label(ui, SemanticsRole::ScrollView, "Component gallery")?;
    let title = by_heading(ui, heading)?;
    assert!(
        std::iter::successors(ui.tree.parent(title), |&node| ui.tree.parent(node))
            .any(|node| node == viewport),
        "{heading} must be in the Gallery viewport"
    );
    Ok(())
}

pub(super) fn by_heading(ui: &HostedSurface, text: &str) -> Result<NodeId> {
    ui.tree
        .snapshot(SnapshotMode::Public)
        .nodes
        .into_iter()
        .find(|node| {
            node.semantics.role == SemanticsRole::Heading
                && ui.tree.eligibility(node.id).is_painted()
                && ui
                    .tree
                    .text_content(node.id)
                    .is_some_and(|content| content.as_str() == text)
        })
        .map(|node| node.id)
        .ok_or_else(|| format!("missing heading {text}").into())
}

pub(super) fn scroll_page(
    gallery: &mut HeadlessGallery,
    ui: &mut HostedSurface,
    screen: UiSurface,
) -> Result<()> {
    let scroll = by_role_label(ui, SemanticsRole::ScrollView, "Component gallery")?;
    let [_, before] = ui.tree.scroll_offset(scroll);
    let [_, limit] = ui.tree.scroll_limit(scroll);
    assert!(limit > 0.0, "Gallery section has no scrollable content");
    let bounds = ui
        .tree
        .visual_bounds(scroll)
        .ok_or("missing Gallery scroll bounds")?;
    // Use the page margin so a nested scroller or value field cannot claim the wheel.
    let point = [bounds.x + 4.0, bounds.y + bounds.height / 2.0];
    let delta = if before < limit { 620.0 } else { -620.0 };
    let event = PointerPhase::Wheel([0.0, delta], Default::default()).at(PointerId::Mouse, point);
    let (response, _) = dispatch_gallery_event(gallery, APP_SURFACE, ui, event);
    assert!(
        response.consumed,
        "Gallery viewport did not handle the wheel event"
    );
    step_headless(gallery, APP_SURFACE, ui, screen)?;
    assert_ne!(
        ui.tree.scroll_offset(scroll)[1],
        before,
        "Gallery viewport did not scroll after a wheel event"
    );
    Ok(())
}

pub(super) fn by_label(ui: &HostedSurface, label: &str) -> Result<NodeId> {
    by_role_label(ui, SemanticsRole::Button, label)
}

pub(super) fn by_role_label(
    ui: &HostedSurface,
    role: SemanticsRole,
    label: &str,
) -> Result<NodeId> {
    let snapshot = ui.tree.snapshot(SnapshotMode::Public);
    snapshot
        .nodes
        .iter()
        .find(|node| node.semantics.role == role && node.semantics.label.as_deref() == Some(label))
        .map(|node| node.id)
        .ok_or_else(|| {
            let matches: Vec<_> = snapshot
                .nodes
                .iter()
                .filter(|node| {
                    node.semantics.label.as_deref() == Some(label)
                        || ui
                            .tree
                            .text_content(node.id)
                            .is_some_and(|text| text.as_str() == label)
                })
                .map(|node| {
                    (
                        node.id,
                        &node.key,
                        node.semantics.role,
                        &node.semantics.label,
                    )
                })
                .collect();
            format!("missing {role:?} {label}, matches {matches:?}").into()
        })
}

// Use controller ownership for parts that may still be parked in a closed layer.
pub(super) fn part(ui: &HostedSurface, owner: NodeId, role: &'static str) -> Result<NodeId> {
    let control = ui
        .controls
        .control(owner)
        .or_else(|| ui.controls.part_owner(owner).map(|owner| owner.control))
        .and_then(|id| ui.controls.state(id))
        .ok_or_else(|| format!("missing controller for {owner:?}"))?;
    control
        .part(fret_base::PartId(role))
        .ok_or_else(|| format!("missing {} {role} part", control.spec().tag).into())
}

pub(super) fn text_node(ui: &HostedSurface, text: &str) -> Result<NodeId> {
    ui.tree
        .snapshot(SnapshotMode::Public)
        .nodes
        .into_iter()
        .find(|node| {
            ui.tree
                .text_content(node.id)
                .is_some_and(|content| content.as_str() == text)
                && ui.tree.eligibility(node.id).is_painted()
        })
        .map(|node| node.id)
        .ok_or_else(|| format!("missing visible text {text:?}").into())
}

pub(super) fn descendant_with_label(
    ui: &HostedSurface,
    root: NodeId,
    label: &str,
) -> Result<NodeId> {
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        if ui
            .tree
            .semantic_node(node)
            .is_some_and(|entry| entry.label.as_deref() == Some(label))
        {
            return Ok(node);
        }
        nodes.extend(ui.tree.children(node).iter().rev().copied());
    }
    Err(format!("missing {label:?} under {root:?}").into())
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

fn settings_editor(ui: &HostedSurface, panel: NodeId, label: &str) -> Result<NodeId> {
    let mut nodes = vec![panel];
    while let Some(node) = nodes.pop() {
        if ui.tree.text_edit(node).is_some()
            && ui.tree.semantic_node(node).is_some_and(|entry| {
                entry.role == SemanticsRole::TextInput && entry.label.as_deref() == Some(label)
            })
        {
            return Ok(node);
        }
        nodes.extend(ui.tree.children(node));
    }
    Err(format!("missing {label} settings editor").into())
}

fn check_settings_error(
    ui: &HostedSurface,
    field: NodeId,
    text_cache: &mut TextLayoutCache,
) -> Result<()> {
    use accesskit::{Invalid, TreeId};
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
        let access_id = bridge.published_id(id)?;
        updates
            .iter()
            .flat_map(|update| &update.nodes)
            .find(|(id, _)| *id == access_id)
            .map(|(_, node)| node)
    };
    let editor = published(field).ok_or("AccessKit did not publish Samples")?;
    let error = published(hint).ok_or("AccessKit did not publish the linked error")?;
    assert_eq!(editor.invalid(), Some(Invalid::True));
    assert!(
        editor
            .described_by()
            .contains(&bridge.published_id(hint).unwrap())
    );
    assert_eq!(
        error.label().or(error.value()),
        Some("Samples must be a whole number from 1 to 64.")
    );
    Ok(())
}

fn check_settings_summary(ui: &HostedSurface, project: &str, samples: &str) -> Result<()> {
    for (key, expected) in [("committed_name", project), ("committed_samples", samples)] {
        let node = required(ui, key)?;
        let Some(actual) = ui.tree.text_content(node) else {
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
    let trigger = by_label(ui, "Edit project settings")?;
    let panel = part(ui, trigger, "content")?;
    let name = settings_editor(ui, panel, "Project name")?;
    let samples = settings_editor(ui, panel, "Samples")?;
    let save = descendant_with_label(ui, panel, "Save")?;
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
    assert!(required(ui, "settings_dirty").is_ok());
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
    let undo = by_label(ui, "Undo settings change")?;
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
                let button = descendant_with_label(ui, panel, "Cancel")?;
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
    let warning = required(ui, "settings_conflict")?;
    assert!(
        ui.tree
            .text_content(warning)
            .is_some_and(|message| message.as_str().contains("changed elsewhere"))
    );
    let revision = ui.store.revision(path);
    click_node(gallery, surface, ui, save, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), Some(panel));
    assert_eq!(ui.store.get(path), external.as_ref());
    assert_eq!(ui.store.revision(path), revision);
    assert_eq!(ui.store.get(undo_path), Some(&false.into()));
    let reload = descendant_with_label(ui, panel, "Reload settings")?;
    click_node(gallery, surface, ui, reload, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert!(required(ui, "settings_conflict").is_err());
    assert_eq!(
        ui.tree.text_edit(samples).map(|edit| edit.draft()),
        Some("24")
    );
    let cancel = descendant_with_label(ui, panel, "Cancel")?;
    click_node(gallery, surface, ui, cancel, screen)?;
    step_headless(gallery, surface, ui, screen)?;

    open(gallery, ui)?;
    edit(gallery, ui, samples, "32")?;
    click_node(gallery, surface, ui, save, screen)?;
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), None);
    assert_eq!(ui.store.get(undo_path), Some(&true.into()));
    use accesskit::{Action, ActionRequest, TreeId};
    use fret_a11y::{Accessibility, GraftTarget};

    let mut bridge = Accessibility::default();
    bridge.set_active(true);
    let _ = bridge.update(
        &ui.tree,
        ui.root,
        &mut gallery.text_cache,
        GraftTarget {
            tree_id: TreeId::ROOT,
            scale: 1.0,
        },
    );
    assert!(
        ui.accessibility_action(
            surface,
            &mut *gallery.app,
            &bridge,
            ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: bridge
                    .published_id(undo)
                    .ok_or("missing AccessKit Undo button")?,
                data: None,
            },
        )
    );
    // The host changes the record while the user's Undo action is still queued.
    assert!(settings::change_samples_in_host(&mut ui.store, 48));
    let external = ui.store.get(path).cloned();
    let external_revision = ui.store.revision(path);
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
    use accesskit::{Role, Toggled, TreeId};
    use fret_a11y::{Accessibility, GraftTarget};

    let group = by_role_label(ui, SemanticsRole::RadioGroup, "Render quality")?;
    let [draft, balanced, high] =
        ["Draft", "Balanced", "High"].map(|label| descendant_with_label(ui, group, label).unwrap());
    assert_eq!(
        ui.tree
            .children(group)
            .iter()
            .filter(|&&node| {
                ui.tree
                    .semantic_node(node)
                    .is_some_and(|semantics| semantics.role == SemanticsRole::RadioButton)
            })
            .count(),
        3
    );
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
        let access_id = bridge.published_id(node)?;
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
            .any(|update| Some(update.focus) == bridge.published_id(high))
    );
    for radio in [draft, balanced, high] {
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
    for (role, label) in [
        (SemanticsRole::Form, "Project settings"),
        (SemanticsRole::MultilineTextInput, "Review notes"),
        (SemanticsRole::RadioGroup, "Preview view"),
        (SemanticsRole::RadioGroup, "Render quality"),
    ] {
        by_role_label(ui, role, label)?;
    }
    assert!(
        ui.tree
            .snapshot(SnapshotMode::Public)
            .nodes
            .iter()
            .any(|node| {
                node.semantics.role == SemanticsRole::TextInput
                    && node.semantics.flags.contains(SemanticsFlags::SECRET)
                    && node.semantics.labelled_by_targets().any(|label| {
                        ui.tree
                            .text_content(label)
                            .is_some_and(|text| text.as_str() == "Preview password")
                    })
            })
    );
    assert!(
        ui.tree
            .snapshot(SnapshotMode::Public)
            .nodes
            .iter()
            .any(|node| node.semantics.role == SemanticsRole::Separator)
    );
    let click = |gallery: &mut HeadlessGallery, ui: &mut HostedSurface, node| -> Result<()> {
        let _ = ui.tree.scroll_into_view(ui.root, node);
        step_headless(gallery, surface, ui, screen)?;
        click_node(gallery, surface, ui, node, screen)?;
        step_headless(gallery, surface, ui, screen)
    };
    let search = by_role_label(ui, SemanticsRole::TextInput, "Find exports")?;
    assert_eq!(ui.tree.text_edit(search).map(|edit| edit.draft()), Some(""));
    click(gallery, ui, search)?;
    assert!(
        dispatch_gallery_event(gallery, surface, ui, InputEvent::TextCommit("png".into()))
            .0
            .consumed
    );
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(
        ui.tree.text_edit(search).map(|edit| edit.draft()),
        Some("png")
    );
    text_node(ui, "Review.png")?;
    assert!(text_node(ui, "Draft.jpeg").is_err());
    let clear = by_label(ui, "Clear search")?;
    click(gallery, ui, clear)?;
    assert_eq!(ui.tree.text_edit(search).map(|edit| edit.draft()), Some(""));
    assert_eq!(ui.tree.focused(), Some(search));
    assert!(by_label(ui, "Clear search").is_err());
    text_node(ui, "Review.png")?;
    text_node(ui, "Draft.jpeg")?;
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

    let group = by_role_label(ui, SemanticsRole::RadioGroup, "Preview view")?;
    let overview = descendant_with_label(ui, group, "Overview")?;
    click(gallery, ui, overview)?;
    assert!(ui.tree.set_focus_in(ui.root, overview));
    dispatch_gallery_event(
        gallery,
        surface,
        ui,
        gallery_key(KeyCode::Arrow(NavDirection::Right)),
    );
    step_headless(gallery, surface, ui, screen)?;
    let preview_mode = gallery
        .app
        .local_path(surface, ui, "preview_mode")
        .ok_or("missing preview mode")?;
    assert_eq!(ui.store.get(preview_mode), Some(&2u64.into()));

    let combo = by_role_label(ui, SemanticsRole::ComboBox, "Preview quality")?;
    verify_radios(gallery, ui, screen, combo)?;
    click(gallery, ui, combo)?;
    let query = part(ui, combo, "input")?;
    assert_eq!(ui.tree.focused(), Some(query));
    dispatch_gallery_event(
        gallery,
        surface,
        ui,
        InputEvent::TextCommit("unavailable".into()),
    );
    step_headless(gallery, surface, ui, screen)?;
    let empty = part(ui, combo, "empty")?;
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
    let popup = part(ui, combo, "content")?;
    let high = descendant_with_label(ui, popup, "High")?;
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
    assert_eq!(ui.tree.focused(), Some(query));
    assert_eq!(
        ui.tree
            .semantic_node(query)
            .and_then(|node| node.active_descendant),
        Some(high)
    );
    dispatch_gallery_event(gallery, surface, ui, gallery_key(KeyCode::Enter));
    step_headless(gallery, surface, ui, screen)?;
    let asset_choice = gallery
        .app
        .local_path(surface, ui, "asset_choice")
        .ok_or("missing asset choice")?;
    assert_eq!(ui.store.get(asset_choice), Some(&3u64.into()));
    assert_eq!(ui.tree.layer_surface(popup), None);

    let trigger = by_label(ui, "Clear notes")?;
    click(gallery, ui, trigger)?;
    assert!(modal(ui).is_some());
    dispatch_gallery_event(gallery, surface, ui, gallery_key(KeyCode::Escape));
    step_headless(gallery, surface, ui, screen)?;
    assert_eq!(modal(ui), None);
    assert_eq!(
        gallery.app.get_local_str(surface, ui, "workspace_notes"),
        Some("Keep a copy of the approved preview.")
    );
    click(gallery, ui, trigger)?;
    assert!(modal(ui).is_some());
    let confirm = descendant_with_label(
        ui,
        modal(ui).ok_or("missing confirmation dialog")?,
        "Clear notes",
    )?;
    click(gallery, ui, confirm)?;
    assert_eq!(modal(ui), None);
    assert_eq!(
        gallery.app.get_local_str(surface, ui, "workspace_notes"),
        Some("")
    );

    select_page(gallery, ui, screen, "Craft")?;
    let transfer = by_role_label(ui, SemanticsRole::Switch, "Show transfer activity")?;
    assert_eq!(part(ui, transfer, "trigger")?, transfer);
    click(gallery, ui, transfer)?;
    by_role_label(ui, SemanticsRole::Status, "Preparing preview")?;
    click(gallery, ui, transfer)?;
    assert!(by_role_label(ui, SemanticsRole::Status, "Preparing preview").is_err());
    Ok(())
}
