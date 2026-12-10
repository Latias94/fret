use fret_core::{
    InputEvent, KeyCode, KeyStroke, PointerButton, PointerId, UiTree,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    ContainerAxisProof, DataStore, parse_blueprint,
    patch::{MountOptions, ReloadDecision, patch_blueprint},
};
use fret_devtools::{
    BatchTrace,
    workbench::inspector::{
        FrameOverlayKind, InspectorSession, InspectorSnapshot, compile_inspector_package,
    },
};
use fret_render::{
    Affine2d, AlphaHitMask, BatchBreakReason, BlendMode, DamageRegion, DrawCmd, DrawList, Rect,
};

fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke {
            key,
            modifiers: Default::default(),
            physical_key: None,
        },
        repeat: false,
    }
}

#[test]
fn copies_post_phase_b_geometry_into_the_isolated_pass() {
    let viewport = Rect::new(0., 0., 320., 180.);
    let rect = Rect::new(7., 15., 24., 12.);
    let mut snapshot = InspectorSnapshot::new(1, viewport);
    snapshot.record_damage(DamageRegion::FULL);
    snapshot.record_batches([BatchTrace {
        rect,
        instance_start: 41,
        reason: BatchBreakReason::OverlapOrder,
    }]);
    let mut draw = DrawList::new();
    draw.push_transform(Affine2d::translation([10., 3.]).matrix());
    draw.push(DrawCmd::PushLayer {
        bounds: rect,
        opacity: 0.5,
        blend_mode: BlendMode::SrcOver,
        color_matrix: None,
    });
    draw.push(DrawCmd::PopLayer);
    draw.push(DrawCmd::PopTransform);
    snapshot.record_isolation(&draw);
    snapshot.record_container(19, rect, ContainerAxisProof::Inline);
    snapshot.record_node_bytes(19, rect, 528);
    let mask = AlphaHitMask::from_alpha8(3, 1, &[255, 255, 0], 128).unwrap();
    snapshot.record_alpha_mask(19, rect, &mask);
    let mut session = InspectorSession::new();
    assert!(session.publish(snapshot));
    assert!(session.overlay_primitives().is_empty());
    assert!(session.route_input(key(KeyCode::Function(12))).is_some());
    assert!(session.is_open());
    let marks = session.overlay_primitives().to_vec();
    assert_eq!(marks.len(), 6);
    assert_eq!(
        (marks[0].kind, marks[0].bounds),
        (FrameOverlayKind::Damage, viewport)
    );
    assert_eq!(
        marks[1].kind,
        FrameOverlayKind::BatchBreak {
            reason: BatchBreakReason::OverlapOrder,
            instance_start: 41
        }
    );
    assert_eq!(marks[2].bounds, Rect::new(17., 18., 24., 12.));
    assert_eq!(
        marks[3].kind,
        FrameOverlayKind::Container(ContainerAxisProof::Inline)
    );
    assert_eq!(marks[4].kind, FrameOverlayKind::NodeBytes(528));
    assert_eq!(marks[5].bounds, Rect::new(7., 15., 16., 12.));
    let pass = session.render(1.0);
    assert_eq!(pass.frame, Some(1));
    assert!(!pass.geometry.commands().is_empty());
    assert_eq!(
        draw.commands().len(),
        4,
        "the subject stream still owns only its original draws"
    );
    assert!(!session.publish(InspectorSnapshot::new(0, viewport)));
    assert_eq!(session.overlay_primitives(), marks);
}

#[test]
fn loads_the_portable_panel_and_keeps_rollback_visible_until_a_successful_reload() {
    let bytes = compile_inspector_package().unwrap();
    let mut session = InspectorSession::from_fretb(&bytes).unwrap();
    assert!(InspectorSession::from_fretb(&bytes[..bytes.len() - 1]).is_err());
    let subject = UiTree::new();
    assert_ne!(session.tree_id(), subject.id());
    let viewport = Rect::new(10., 15., 400., 200.);
    let error =
        parse_blueprint("@fret(1)\nexport component Main() { frame(w: \"wide\") }").unwrap_err();
    session.record_rollback(&error.to_string());
    assert!(
        session.render(1.0).geometry.commands().is_empty(),
        "no frame geometry is available yet"
    );
    assert!(session.publish(InspectorSnapshot::new(25, viewport)));
    let pass = session.render(1.0);
    let banner = pass.rollback.unwrap();
    assert_eq!(banner.message, error.to_string());
    assert_eq!(banner.bounds.y, viewport.y);
    assert_eq!(
        banner.bounds.x + banner.bounds.width,
        viewport.x + viewport.width
    );
    assert!(!pass.geometry.commands().is_empty());
    assert!(!session.is_open());
    assert!(session.route_input(key(KeyCode::Escape)).is_none());
    assert!(session.publish(InspectorSnapshot::new(26, viewport)));
    assert!(session.render(1.0).rollback.is_some());
    session.clear_rollback();
    let cleared = session.render(1.0);
    assert!(cleared.rollback.is_none());
    assert!(cleared.geometry.commands().is_empty());

    assert!(
        session
            .route_input(key(KeyCode::Function(12)))
            .unwrap()
            .consumed
    );
    assert!(!session.render(1.0).panel.commands().is_empty());
    let panel_point = [
        viewport.x + viewport.width - 4.0,
        viewport.y + viewport.height - 4.0,
    ];
    let outside = [viewport.x + 4.0, viewport.y + 4.0];
    let down = |point| InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point,
    };
    let up = |point| InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point,
    };
    assert!(session.route_input(down(outside)).is_none());
    assert!(session.route_input(up(panel_point)).is_none());
    assert!(session.route_input(down(panel_point)).unwrap().consumed);
    assert!(session.route_input(key(KeyCode::Escape)).unwrap().consumed);
    let escape_up = InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
    };
    assert!(session.route_input(escape_up).unwrap().consumed);
    assert!(session.route_input(up(outside)).unwrap().consumed);
    assert!(!session.is_open());

    let resized = Rect::new(5., 10., 300., 120.);
    assert!(session.publish(InspectorSnapshot::new(27, resized)));
    session.set_open(true);
    assert!(!session.render(2.0).panel.commands().is_empty());
    assert!(session.route_input(down(panel_point)).is_none());
    let resized_panel_point = [
        resized.x + resized.width - 4.0,
        resized.y + resized.height - 4.0,
    ];
    assert!(
        session
            .route_input(down(resized_panel_point))
            .unwrap()
            .consumed
    );
    assert!(
        session
            .route_input(up(resized_panel_point))
            .unwrap()
            .consumed
    );
}

#[test]
fn retains_the_named_node_across_a_strict_source_reload() {
    let mut subject = UiTree::new();
    let mut store = DataStore::new();
    let source = "@fret(1)\nexport component Main() { text &item(\"before\") }";
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut subject, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = mount.named_node("item").unwrap();
    assert_eq!(subject.text_content(node).unwrap().as_str(), "before");
    patch_blueprint(
        &mut subject,
        &mut store,
        &mut mount,
        parse_blueprint(&source.replace("\"before\"", "\"after\"")).unwrap(),
    )
    .unwrap();
    assert_eq!(mount.named_node("item"), Some(node));
    assert_eq!(subject.text_content(node).unwrap().as_str(), "after");
}

#[test]
fn copies_survivor_telemetry_without_retaining_subject_state() {
    let mut subject = UiTree::new();
    let mut store = DataStore::new();
    let initial =
        "@fret(1)\nexport component Main() { frame &item(w: 20dp, h: 25dp); frame &old() }";
    let mut mount = parse_blueprint(initial)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut subject, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = mount.named_node("item").unwrap();
    let old = mount.named_node("old").unwrap();
    let next = "@fret(1)\nexport component Main() { frame &item(w: 25dp, h: 25dp); frame &new() }";
    patch_blueprint(
        &mut subject,
        &mut store,
        &mut mount,
        parse_blueprint(next).unwrap(),
    )
    .unwrap();
    subject.layout(LayoutPass::new(ViewportMetrics::new([100.0, 100.0])));
    let report = mount.reload_impact().unwrap();
    let retained = report
        .survivors
        .iter()
        .find(|entry| entry.previous == node)
        .unwrap();
    assert_eq!(retained.current, Some(node));
    assert_eq!(retained.evidence.handle.as_deref(), Some("item"));
    assert!(retained.current_site.is_some());
    assert_eq!(retained.decision, ReloadDecision::Preserve);
    assert!(
        report
            .survivors
            .iter()
            .any(|entry| entry.previous == old && entry.decision == ReloadDecision::Remove)
    );
    assert_eq!(report.entering, [mount.named_node("new").unwrap()]);
    let mut snapshot = InspectorSnapshot::new(3, Rect::new(0.0, 0.0, 100.0, 100.0));
    let bounds = subject.bounds(node).unwrap();
    snapshot.record_survivors(report, |current| {
        (node == current).then(|| subject.bounds(current)).flatten()
    });
    drop((subject, store, mount));

    let mut session = InspectorSession::new();
    session.set_open(true);
    assert!(session.publish(snapshot));
    let [mark] = session.overlay_primitives() else {
        panic!("expected one survivor")
    };
    assert_eq!(mark.node, node.semantics_id());
    assert_eq!(mark.bounds, bounds);
    assert_eq!(
        mark.kind,
        FrameOverlayKind::Survivor(ReloadDecision::Preserve)
    );
}
