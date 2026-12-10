use fret_core::{
    ActionId, ChangeSource, CommandDescriptor, EditMode, EditPhase, KeyCode, OccupantId, SeatId,
    TransactionId, UiAction,
};
use fret_data::{UiValue, frame::SettlementOutcome};

use super::Scene;

const RUN: ActionId = ActionId(710);
const PALETTE: &str = r#"@fret(1)
extern shown: Bool
template Main {
    col {
        button { key: "editor"; width: 130px; height: 24px }
        button { key: "outside"; width: 130px; height: 24px }
        command_palette { key: "palette"; open <=> shown
            button @part(trigger) { key: "launcher"; width: 130px; height: 24px }
            col @part(content) { key: "panel"; width: 160px; height: 70px
                text_input @part(input) { key: "search"; width: 160px; height: 24px }
                col @part(results) {
                    text @part(option) { key: "result"; width: 160px; height: 24px }
                }
            }
        }
    }
}
"#;

fn palette() -> Scene {
    let mut scene = Scene::new(PALETTE, &[("shown", false.into())]);
    for (key, value) in [("editor", 11), ("outside", 22), ("launcher", 33)] {
        let node = scene.node(key);
        scene
            .tree
            .set_command_entity(node, Some(UiValue::I64(value)));
    }
    scene
        .tree
        .commands_mut()
        .register(CommandDescriptor::new(RUN, "Run command"));
    scene
}

fn opening(scene: &Scene) -> Option<u64> {
    scene.tree.layer_open_generation(scene.node("panel"))
}

fn open_receipt(scene: &mut Scene) -> (OccupantId, TransactionId) {
    let actions = scene.actions();
    let [
        UiAction::SetPath {
            source,
            tx,
            path,
            phase: EditPhase::Commit,
            mode: EditMode::Absolute(UiValue::Bool(true)),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one open request, got {actions:?}")
    };
    assert_eq!(*source, scene.node("palette"));
    assert_eq!(*path, scene.store.path("shown"));
    (scene.tree.occupant_id(*source).unwrap(), *tx)
}

fn accept_visibility(scene: &mut Scene, (owner, tx): (OccupantId, TransactionId), shown: bool) {
    let path = scene.store.path("shown");
    assert!(scene.store.set(path, shown.into()));
    let revision = scene.store.revision(path).unwrap();
    assert!(scene.base.settle_collection_open_request(
        &scene.tree,
        owner,
        tx,
        SettlementOutcome::Applied { revision }
    ));
    scene.flush();
}

#[test]
fn palette_plain_open_receipt_cannot_take_focus_after_the_invocation_stales() {
    for return_to_invoker in [false, true] {
        let mut scene = palette();
        scene.focus("launcher");
        assert!(scene.key(KeyCode::Enter).consumed);
        let request = open_receipt(&mut scene);
        assert_eq!(opening(&scene), None);
        scene.focus("outside");
        let focus = if return_to_invoker {
            "launcher"
        } else {
            "outside"
        };
        scene.focus(focus);
        accept_visibility(&mut scene, request, true);
        scene.advance_to(300);
        scene.flush();
        assert_eq!(opening(&scene), None);
        assert_eq!(scene.tree.focused(), Some(scene.node(focus)));
        assert!(scene.actions().is_empty());

        let id = scene.control("palette");
        assert!(scene.base.open_collection(
            &mut scene.tree,
            scene.mount.root(),
            id,
            SeatId::PRIMARY
        ));
        assert!(opening(&scene).is_some());
        assert_eq!(scene.tree.focused(), Some(scene.node("search")));
        let context = scene
            .tree
            .layer_command_context(scene.node("panel"), SeatId::PRIMARY)
            .unwrap();
        assert_eq!(context.target(), scene.node(focus));
    }
}

#[test]
fn controlled_palette_uses_the_invocation_context_snapshot_on_acceptance() {
    let mut scene = palette();
    scene.focus("editor");
    let id = scene.control("palette");
    assert!(
        scene
            .base
            .open_collection(&mut scene.tree, scene.mount.root(), id, SeatId::PRIMARY)
    );
    let request = open_receipt(&mut scene);
    let editor = scene.node("editor");
    accept_visibility(&mut scene, request, true);
    assert!(opening(&scene).is_some());
    let context = scene
        .tree
        .layer_command_context(scene.node("panel"), SeatId::PRIMARY)
        .unwrap();
    assert_eq!(context.target(), editor);
    assert_eq!(context.entity(), Some(&UiValue::I64(11)));
}

#[test]
fn controlled_palette_drops_an_open_with_a_stale_invocation_context() {
    let mut scene = palette();
    scene.focus("editor");
    let id = scene.control("palette");
    assert!(
        scene
            .base
            .open_collection(&mut scene.tree, scene.mount.root(), id, SeatId::PRIMARY)
    );
    let request = open_receipt(&mut scene);
    let editor = scene.node("editor");
    let focus_revision = scene.tree.focus_revision_for_seat(SeatId::PRIMARY);
    scene
        .tree
        .set_command_entity(editor, Some(UiValue::I64(99)));
    assert_eq!(
        scene.tree.focus_revision_for_seat(SeatId::PRIMARY),
        focus_revision
    );
    accept_visibility(&mut scene, request, true);
    assert_eq!(opening(&scene), None);
    assert_eq!(scene.tree.focused(), Some(editor));
    assert!(scene.actions().is_empty());
}

#[test]
fn palette_close_veto_preserves_the_opening_and_allows_exactly_one_new_execution() {
    let mut scene = palette();
    scene.focus("editor");
    let shown = scene.store.path("shown");
    assert!(scene.store.set(shown, true.into()));
    scene.flush();
    let live = opening(&scene).unwrap();
    let editor = scene.node("editor");
    let search = scene.node("search");
    assert_eq!(scene.tree.focused(), Some(search));
    assert_eq!(
        scene.tree.semantic_node(search).unwrap().active_descendant,
        Some(scene.node("result"))
    );
    let command_and_close = |scene: &mut Scene| {
        let actions = scene.actions();
        let [
            UiAction::Trigger {
                action: RUN,
                source,
                source_kind: ChangeSource::Keyboard,
                command_context: Some(context),
                ..
            },
            UiAction::SetPath {
                source: root,
                path,
                tx,
                phase: EditPhase::Commit,
                mode: EditMode::Absolute(UiValue::Bool(false)),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one command and one close request, got {actions:?}")
        };
        assert_eq!(*source, editor);
        assert_eq!(context.entity(), Some(&UiValue::I64(11)));
        assert_eq!(*path, shown);
        (scene.tree.occupant_id(*root).unwrap(), *tx)
    };

    assert!(scene.key(KeyCode::Enter).consumed);
    let (owner, denied) = command_and_close(&mut scene);
    scene.key(KeyCode::Enter);
    scene.advance_to(16);
    scene.key(KeyCode::Enter);
    assert!(scene.actions().is_empty());
    assert_eq!(opening(&scene), Some(live));
    assert!(scene.base.settle_collection_open_request(
        &scene.tree,
        owner,
        denied,
        SettlementOutcome::Rejected
    ));
    scene.flush();
    assert_eq!(opening(&scene), Some(live));
    assert_eq!(scene.tree.focused(), Some(search));
    assert!(scene.actions().is_empty());

    assert!(scene.key(KeyCode::Enter).consumed);
    let (retry_owner, retry) = command_and_close(&mut scene);
    assert_eq!(retry_owner, owner);
    assert_ne!(retry, denied);
    assert!(!scene.base.settle_collection_open_request(
        &scene.tree,
        owner,
        denied,
        SettlementOutcome::Rejected
    ));
    assert_eq!(opening(&scene), Some(live));
    scene.advance_to(32);
    scene.key(KeyCode::Enter);
    assert!(scene.actions().is_empty());
    accept_visibility(&mut scene, (owner, retry), false);
    assert_eq!(opening(&scene), None);
    assert_eq!(scene.tree.focused(), Some(editor));
    assert!(scene.actions().is_empty());

    assert!(scene.store.set(shown, true.into()));
    scene.flush();
    assert!(opening(&scene).is_some_and(|generation| generation != live));
    assert_eq!(scene.tree.focused(), Some(search));
    assert!(scene.actions().is_empty());
}
