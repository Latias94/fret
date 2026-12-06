use super::*;

pub(super) const SKIN: &str = r#"@fret(1)
extern readonly selection: InspectorModel = "selection"
action edit(InspectorEditRequest) = "edit"
template Main {
    reflection_inspector &panel {
        key: "panel"
        model: selection
        edit-request: edit
        box @part(sections) {
            for row in (&panel.rows) key (row.id) {
                text(row.label)
                for channel, idx in (row.channels) key (channel.id) @bounded(max: 4) {
                    text(f"{channel.label}: {match (channel.value) {
                        Same(n) => f"{n:.1}",
                        SameNull => "unset",
                        Mixed => "mixed",
                        Unavailable(reason) => reason,
                    }}")
                    if (channel.driven) {
                        text(f"{row.label}: driven")
                    }
                    if (channel.read_only_reason != null) {
                        text(channel.read_only_reason ?? "")
                    }
                    if (channel.editable) {
                        button("Edit") {
                            test-id: f"{row.label}/{idx}"
                            on click => emit edit({ channel: channel.id, value: 12.0 })
                        }
                    }
                }
            }
        }
    }
}
"#;

#[test]
fn native_descriptor_owns_model_rows_and_edit_requests() {
    let tag = ModelInspectorParts::TAG_SPEC;
    let descriptor = tag.authoring_descriptor().unwrap();
    assert_eq!(
        descriptor.effective_property("model").unwrap().kind,
        "InspectorModel"
    );
    assert_eq!(
        descriptor.value_output("rows").unwrap().kind,
        "List<InspectorRow>"
    );
    assert_eq!(
        descriptor.effective_property("edit-request").unwrap().kind,
        "Action<InspectorEditRequest>"
    );
    let mut catalog = fret_data::schema::DescriptorCatalog::default();
    catalog.register(descriptor).unwrap();
    parse_blueprint(SKIN)
        .unwrap()
        .compile_with_descriptor_catalog(&catalog, &[("fret-inspector", tag)])
        .unwrap();
    for source in [
        SKIN.replace("model: selection", ""),
        SKIN.replace("model: selection", "model <=> selection")
            .replace("extern readonly selection", "extern selection"),
        SKIN.replace(
            "extern readonly selection: InspectorModel",
            "extern readonly selection: String",
        ),
        SKIN.replace("edit-request: edit", "edit-request: wrong")
            .replace(
                "action edit(",
                "action wrong(String) = \"wrong\"\naction edit(",
            ),
        SKIN.replace(
            "extern readonly selection: InspectorModel",
            "extern readonly selection: Consensus<Number?>",
        ),
    ] {
        assert!(parse_blueprint(&source).unwrap().compile(&[tag]).is_err());
    }
}

#[test]
fn native_channel_loops_and_requests_use_live_model_and_latest_accepted_value() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selection = store.path("selection");
    let model = InspectorModel {
        document: DOCUMENT,
        targets: vec![A, B],
    };
    assert!(store.set(selection, model.to_value()));
    let mut entries = Entries(BTreeMap::from([
        (target(A), Entry::new()),
        (target(B), Entry::new()),
    ]));
    entries
        .0
        .get_mut(&target(B))
        .unwrap()
        .values
        .insert("position", UiValue::Vec3([1.0, 8.0, 3.0]));
    entries
        .0
        .get_mut(&target(B))
        .unwrap()
        .values
        .remove("offset");
    entries.0.get_mut(&target(B)).unwrap().tint_locked = true;
    let mut mount = parse_blueprint(SKIN)
        .unwrap()
        .compile(&[ModelInspectorParts::TAG_SPEC])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = tree.find_by_key(mount.root(), "panel").unwrap();
    let mut parts = ModelInspectorParts::attach(&tree, &store, &mount, panel).unwrap();
    let mut controller = InspectorController::default();
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    controller.set_field_driven("rotation", true);
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    assert!(mount.local_path(mount.root_instance(), "rows").is_none());

    let button = |tree: &UiTree, mount: &MountedBlueprint, id| {
        mount
            .live_nodes()
            .find(|&node| {
                tree.semantic_node(node)
                    .is_some_and(|semantics| semantics.test_id.as_deref() == Some(id))
            })
            .unwrap()
    };
    let x = button(&tree, &mount, "Position/0");
    let y = button(&tree, &mount, "Position/1");
    let labels: Vec<_> = mount
        .live_nodes()
        .filter_map(|node| mount.active_prop(&store, node, "value"))
        .collect();
    assert!(labels.contains(&"X: 1.0".into()));
    assert!(labels.contains(&"Y: mixed".into()));
    assert!(labels.contains(&"X: unset".into()));
    assert!(labels.contains(&"Y: unset".into()));
    assert!(labels.contains(&"X: field.unavailable".into()));
    assert!(labels.contains(&"W: 4.0".into()));
    assert!(labels.contains(&"Rotation: driven".into()));
    assert!(labels.contains(&"R: 2.0".into()));
    assert!(labels.contains(&"Locked by permissions".into()));
    assert!(!mount.live_nodes().any(|node| {
        tree.semantic_node(node).is_some_and(|semantics| {
            matches!(
                semantics.test_id.as_deref(),
                Some("Optional UV/0" | "UV/0" | "Rotation/0" | "Tint/0")
            )
        })
    }));
    assert!(!mount.publish_typed_controller_output(&mut store, panel, "rows", &UiValue::Null));
    for node in [x, y] {
        assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Keyboard));
    }
    let requests = store.drain_actions(&mut tree);
    assert_eq!(requests.len(), 2);
    for request in &requests {
        let result = parts.handle_action(
            &mut controller,
            &tree,
            &store,
            &mount,
            request,
            None,
            &mut ReflectedSink(&mut entries),
        );
        assert!(matches!(result, InspectorAction::Applied(_)), "{result:?}");
    }
    for target in [target(A), target(B)] {
        assert_eq!(
            entries.0[&target].values["position"],
            UiValue::Vec3([12.0, 12.0, 3.0])
        );
    }

    let model = InspectorModel {
        document: DOCUMENT,
        targets: vec![B],
    };
    assert!(store.set(selection, model.to_value()));
    assert_eq!(
        parts.handle_action(
            &mut controller,
            &tree,
            &store,
            &mount,
            &requests[0],
            None,
            &mut ReflectedSink(&mut entries),
        ),
        InspectorAction::Handled,
    );
    mount.flush(&mut tree, &mut store).unwrap();
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    let result = parts.handle_action(
        &mut controller,
        &tree,
        &store,
        &mount,
        &requests[0],
        None,
        &mut ReflectedSink(&mut entries),
    );
    assert!(!matches!(result, InspectorAction::Applied(_)));
}

#[test]
fn inspector_attachment_publishes_flat_rows_for_an_authored_skin() {
    let source = parse_blueprint(
        r#"@fret(1)
        template Main {
            state query: String = ""
            state rows: List<InspectorFieldRow>? = null
            reflection_inspector &panel {
                text_input &filter @part(filter) { value <=> query using change }
                box @part(sections) {}
            }
        }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = source
        .compile(&[InspectorParts::TAG_SPEC])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = mount
        .live_nodes()
        .find(|&node| mount.tag(node) == Some("reflection_inspector"))
        .unwrap();
    let mut parts = InspectorParts::attach(&tree, &store, &mount, panel).unwrap();
    let mut controller = InspectorController::default();
    controller.set_selection(DOCUMENT, [A]);
    controller.refresh(&Entries(BTreeMap::from([(target(A), Entry::new())])));
    parts
        .publish(&mut controller, &mut tree, &mut store, &mut mount)
        .unwrap();
    let rows = store.get(parts.rows).and_then(UiValue::as_list).unwrap();
    assert!(rows.iter().any(|row| {
        let row = row.as_object().unwrap();
        row["role"].as_str() == Some("channel") && row["path"].as_str() == Some("position")
    }));
    assert!(rows.iter().any(|row| {
        let row = row.as_object().unwrap();
        row.get("path").and_then(UiValue::as_str) == Some("tint")
            && row.get("color_value") == Some(&Color::from_linear(2.0, 0.5, 0.25, 0.4).into())
    }));
}
