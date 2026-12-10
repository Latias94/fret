use std::borrow::Cow;

use fret_core::{EditPhase, TransactionId, UiTree};
use fret_data::{DataStore, FieldKind, UiReflect, UiSchema, UiValue, fret_schema, parse_blueprint};
use fret_inspector::{
    ColorEditTarget, DocumentEdit, DocumentId, EditHistory, InspectorController, InspectorTargets,
    ReflectedSink, TargetId, TargetRef, TransactionSink,
    color::{ColorEdit, ColorEditKind},
};
use fret_render::Color;

const DOCUMENT: DocumentId = DocumentId(1);
const FIRST: Color = Color::from_linear(2.0, 0.5, 0.25, 0.4);
const SECOND: Color = Color::from_linear(3.0, 0.25, 0.5, 0.6);
const SCRUBBED: Color = Color::from_linear(4.0, 0.5, 0.5, 0.75);

struct Material(Color);

impl UiReflect for Material {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Material"; "tint" => "Tint", FieldKind::Color;))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        (path == "tint").then_some(self.0.into())
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        if let Some(color) = value.as_color().filter(|_| path == "tint") {
            self.0 = color;
            true
        } else {
            false
        }
    }
}

struct Materials([Material; 2]);

impl InspectorTargets for Materials {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect> {
        let index = usize::try_from(target.target.0).ok()?;
        Some(self.0.get(index).filter(|_| target.document == DOCUMENT)?)
    }

    fn resolve_mut(&mut self, target: TargetRef) -> Option<&mut dyn UiReflect> {
        let index = usize::try_from(target.target.0).ok()?;
        Some(
            self.0
                .get_mut(index)
                .filter(|_| target.document == DOCUMENT)?,
        )
    }
}

fn fixture() -> (
    InspectorController,
    Materials,
    UiTree,
    DataStore,
    fret_data::patch::MountedBlueprint,
) {
    let mut controller = InspectorController::default();
    let targets = Materials([Material(FIRST), Material(SECOND)]);
    controller.set_selection(DOCUMENT, [TargetId(0), TargetId(1)]);
    controller.refresh(&targets);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(
        r#"@fret(1)
template Panel { box &picker { key: "picker" } }"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap()
    .mount(&mut tree, &mut store, "Panel", Default::default())
    .unwrap();
    (controller, targets, tree, store, mount)
}

fn edit(tx: TransactionId, phase: EditPhase, after: Color) -> ColorEdit {
    ColorEdit {
        tx,
        phase,
        kind: ColorEditKind::Session,
        before: FIRST,
        after,
    }
}

#[test]
fn preview_is_live_and_a_multiselect_gesture_is_one_undoable_edit() {
    let (mut inspector, mut targets, tree, _store, mount) = fixture();
    let picker = tree.find_by_key(mount.root(), "picker").unwrap();
    let target = inspector
        .capture_color_target("tint", &tree, &mount, picker)
        .unwrap();
    let tx = TransactionId::allocate();
    for (phase, after) in [
        (EditPhase::Begin, FIRST),
        (EditPhase::Live, SECOND),
        (EditPhase::Live, SCRUBBED),
    ] {
        assert!(
            inspector
                .route_color_edit(
                    &target,
                    &tree,
                    &mount,
                    edit(tx, phase, after),
                    &mut ReflectedSink(&mut targets)
                )
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        inspector.draft("tint", None).unwrap().mode,
        fret_core::EditMode::Absolute(SCRUBBED.into())
    );
    assert_eq!(
        targets.0.each_ref().map(|material| material.0),
        [FIRST, SECOND]
    );

    let receipt = inspector
        .route_color_edit(
            &target,
            &tree,
            &mount,
            edit(tx, EditPhase::Commit, SCRUBBED),
            &mut ReflectedSink(&mut targets),
        )
        .unwrap()
        .unwrap();
    let mut history = EditHistory::<DocumentEdit>::default();
    history.push(receipt.applied);
    assert_eq!(history.undo_len(), 1);
    assert_eq!(
        targets.0.each_ref().map(|material| material.0),
        [SCRUBBED; 2]
    );
    assert!(inspector.draft("tint", None).is_none());
    history
        .try_undo(|edits| {
            ReflectedSink(&mut targets)
                .apply(edits[0].reversed())
                .map(drop)
        })
        .unwrap();
    assert_eq!(
        targets.0.each_ref().map(|material| material.0),
        [FIRST, SECOND]
    );
    history
        .try_redo(|edits| {
            ReflectedSink(&mut targets)
                .apply(edits[0].clone())
                .map(drop)
        })
        .unwrap();
    assert_eq!(
        targets.0.each_ref().map(|material| material.0),
        [SCRUBBED; 2]
    );
}

#[test]
fn multi_select_eyedropper_preserves_each_alpha_and_undoes_together() {
    let (mut inspector, mut targets, tree, _store, mount) = fixture();
    targets.0[0].0.a = 0.25;
    targets.0[1].0.a = 0.85;
    inspector.refresh(&targets);
    let baseline = targets.0.each_ref().map(|material| material.0);
    let picker = tree.find_by_key(mount.root(), "picker").unwrap();
    let target = inspector
        .capture_color_target("tint", &tree, &mount, picker)
        .unwrap();
    let tx = TransactionId::allocate();
    let mut route = |phase, after| {
        inspector
            .route_color_edit(
                &target,
                &tree,
                &mount,
                ColorEdit {
                    kind: ColorEditKind::Eyedropper,
                    ..edit(tx, phase, after)
                },
                &mut ReflectedSink(&mut targets),
            )
            .unwrap()
    };
    assert!(route(EditPhase::Begin, baseline[0]).is_none());
    let receipt = route(EditPhase::Commit, SCRUBBED).unwrap();
    let mut history = EditHistory::<DocumentEdit>::default();
    history.push(receipt.applied);
    assert_eq!(history.undo_len(), 1);
    assert_eq!(
        targets.0.each_ref().map(|material| material.0),
        baseline.map(|color| Color {
            a: color.a,
            ..SCRUBBED
        })
    );
    history
        .try_undo(|edits| {
            ReflectedSink(&mut targets)
                .apply(edits[0].reversed())
                .map(drop)
        })
        .unwrap();
    assert_eq!(targets.0.each_ref().map(|material| material.0), baseline);
}

#[test]
fn conflicting_cancelled_and_stale_sessions_cannot_turn_into_one_shot_writes() {
    let (mut inspector, mut targets, mut tree, mut store, mut mount) = fixture();
    let picker = tree.find_by_key(mount.root(), "picker").unwrap();
    let target = inspector
        .capture_color_target("tint", &tree, &mount, picker)
        .unwrap();
    let tx = TransactionId::allocate();
    let mut route =
        |inspector: &mut InspectorController, target: &ColorEditTarget, tx, phase, after| {
            inspector.route_color_edit(
                target,
                &tree,
                &mount,
                edit(tx, phase, after),
                &mut ReflectedSink(&mut targets),
            )
        };
    route(&mut inspector, &target, tx, EditPhase::Begin, FIRST).unwrap();
    route(&mut inspector, &target, tx, EditPhase::Live, SCRUBBED).unwrap();
    route(&mut inspector, &target, tx, EditPhase::Cancel, FIRST).unwrap();
    assert!(inspector.draft("tint", None).is_none());
    assert!(
        route(&mut inspector, &target, tx, EditPhase::Commit, SCRUBBED)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        targets.0.each_ref().map(|material| material.0),
        [FIRST, SECOND]
    );

    let tx = TransactionId::allocate();
    inspector
        .route_color_edit(
            &target,
            &tree,
            &mount,
            edit(tx, EditPhase::Begin, FIRST),
            &mut ReflectedSink(&mut targets),
        )
        .unwrap();
    targets.0[1].0 = Color::BLACK;
    inspector.refresh(&targets);
    let conflict = inspector
        .route_color_edit(
            &target,
            &tree,
            &mount,
            edit(tx, EditPhase::Commit, SCRUBBED),
            &mut ReflectedSink(&mut targets),
        )
        .unwrap_err();
    assert_eq!(conflict.code, "edit.conflict");
    assert!(inspector.draft("tint", None).is_none());
    assert_eq!(
        targets.0.each_ref().map(|material| material.0),
        [FIRST, Color::BLACK]
    );

    let tx = TransactionId::allocate();
    inspector
        .route_color_edit(
            &target,
            &tree,
            &mount,
            edit(tx, EditPhase::Begin, FIRST),
            &mut ReflectedSink(&mut targets),
        )
        .unwrap();
    inspector.set_selection(DOCUMENT, [TargetId(1)]);
    inspector.refresh(&targets);
    assert!(
        inspector
            .route_color_edit(
                &target,
                &tree,
                &mount,
                edit(tx, EditPhase::Commit, SCRUBBED),
                &mut ReflectedSink(&mut targets)
            )
            .unwrap()
            .is_none()
    );

    let target = inspector
        .capture_color_target("tint", &tree, &mount, picker)
        .unwrap();
    let tx = TransactionId::allocate();
    inspector
        .route_color_edit(
            &target,
            &tree,
            &mount,
            edit(tx, EditPhase::Begin, FIRST),
            &mut ReflectedSink(&mut targets),
        )
        .unwrap();
    mount.unmount(&mut tree, &mut store);
    assert!(
        inspector
            .route_color_edit(
                &target,
                &tree,
                &mount,
                edit(tx, EditPhase::Commit, SCRUBBED),
                &mut ReflectedSink(&mut targets)
            )
            .unwrap()
            .is_none()
    );
    assert!(inspector.draft("tint", None).is_none());
    assert_eq!(targets.0[1].0, Color::BLACK);
}

#[test]
fn multiselect_color_alpha_and_ev_preserve_each_target_rgb_and_alpha() {
    let (mut inspector, mut targets, tree, _store, mount) = fixture();
    let picker = tree.find_by_key(mount.root(), "picker").unwrap();
    let target = inspector
        .capture_color_target("tint", &tree, &mount, picker)
        .unwrap();
    let tx = TransactionId::allocate();
    let mut history = EditHistory::<DocumentEdit>::default();
    for phase in [EditPhase::Begin, EditPhase::Live, EditPhase::Commit] {
        let result = inspector
            .route_color_edit(
                &target,
                &tree,
                &mount,
                ColorEdit {
                    kind: ColorEditKind::Alpha { session: true },
                    ..edit(tx, phase, Color { a: 0.25, ..FIRST })
                },
                &mut history.recording(&mut ReflectedSink(&mut targets)),
            )
            .unwrap();
        assert_eq!(result.is_some(), phase == EditPhase::Commit);
    }
    assert_eq!(targets.0[0].0, Color { a: 0.25, ..FIRST });
    assert_eq!(targets.0[1].0, Color { a: 0.25, ..SECOND });
    let tx = TransactionId::allocate();
    let ev = ColorEdit {
        kind: ColorEditKind::Exposure {
            session: false,
            stops: 1.0,
        },
        ..edit(tx, EditPhase::Commit, SCRUBBED)
    };
    for expected in [true, false] {
        assert_eq!(
            inspector
                .route_color_edit(
                    &target,
                    &tree,
                    &mount,
                    ev,
                    &mut history.recording(&mut ReflectedSink(&mut targets))
                )
                .unwrap()
                .is_some(),
            expected
        );
    }
    for (material, baseline) in targets.0.iter().zip([FIRST, SECOND]) {
        assert_eq!(
            material.0,
            Color::from_linear(baseline.r * 2.0, baseline.g * 2.0, baseline.b * 2.0, 0.25)
        );
    }
    assert_eq!(history.undo_len(), 2);
}
