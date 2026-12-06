use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use fret_base::{BaseRuntime, DraftPhase, EditKey};
use fret_core::{
    EditMode, EditPhase, FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage, GestureId, NodeId,
    OccupantId, SeatId, SurfaceOrigin, TransactionId, TreeId, UiAction, UiTree,
    input::{ArenaCandidateId, PointerSequenceKey},
    value::VectorChannel,
};
use fret_data::PathId;

use crate::stateful::Observations;

type Claim = (PointerSequenceKey, GestureId, ArenaCandidateId);

#[derive(Debug, Default)]
struct GestureClaims(Mutex<Vec<Claim>>);

impl FrameDiagnosticSink for GestureClaims {
    fn on_stage_boundary(
        &self,
        _: TreeId,
        _: u64,
        _: FrameStage,
        records: &[FrameDiagnosticRecord],
    ) {
        self.0
            .lock()
            .unwrap()
            .extend(records.iter().filter_map(|record| match *record {
                FrameDiagnosticRecord::GestureClaim {
                    key,
                    gesture,
                    candidate,
                } => Some((key, gesture, candidate)),
                _ => None,
            }));
    }
}

#[derive(Debug)]
struct EditLease {
    source: OccupantId,
    surface: OccupantId,
    target: Option<OccupantId>,
}

impl EditLease {
    fn assert_live(&self, tree: &UiTree) {
        assert!(
            self.source.is_live_in(tree)
                && self.surface.is_live_in(tree)
                && self.target.is_none_or(|target| target.is_live_in(tree)),
            "edit lease refers to a retired occupant: {self:?}"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EditRoute {
    source: NodeId,
    path: PathId,
    channel: Option<VectorChannel>,
    seat: SeatId,
    surface: SurfaceOrigin,
}

#[derive(Debug)]
struct StartedEdit {
    route: EditRoute,
    lease: EditLease,
    key: Option<EditKey>,
    terminal: Option<EditPhase>,
}

#[derive(Debug)]
pub(crate) struct ReplayAudit {
    claims: Arc<GestureClaims>,
    winners: HashMap<PointerSequenceKey, (GestureId, ArenaCandidateId)>,
    edits: HashMap<TransactionId, StartedEdit>,
}

impl ReplayAudit {
    pub(crate) fn start(tree: &mut UiTree) -> Self {
        let claims = Arc::new(GestureClaims::default());
        tree.set_diagnostic_sink(Some(claims.clone()));
        Self {
            claims,
            winners: HashMap::new(),
            edits: HashMap::new(),
        }
    }

    pub(crate) fn assert_gesture_claims(&mut self, tree: &UiTree) {
        tree.flush_diagnostics(0, FrameStage::InputArbitration);
        for (key, gesture, candidate) in self.claims.0.lock().unwrap().drain(..) {
            let previous = self.winners.insert(key, (gesture, candidate));
            assert!(
                previous.is_none(),
                "multiple gesture winners for {key:?}: {previous:?} and {candidate:?}"
            );
        }
    }

    pub(crate) fn observe_edit(&mut self, tree: &UiTree, base: &BaseRuntime, action: &UiAction) {
        let UiAction::SetPath {
            source,
            path,
            channel,
            seat,
            surface,
            tx,
            phase,
            ref mode,
            ..
        } = *action
        else {
            return;
        };
        let route = EditRoute {
            source,
            path,
            channel,
            seat,
            surface,
        };
        if phase == EditPhase::Begin {
            let key = base.edit_key_for_action(action);
            let target = key.map(|_| {
                base.proposal_for_action(tree, action)
                    .and_then(|proposal| proposal.occupant)
                    .expect("published Base edit is missing its target lease")
            });
            assert_eq!(
                surface.tree,
                tree.id(),
                "edit surface belongs to another tree"
            );
            let lease = EditLease {
                source: tree.occupant_id(source).expect("live edit source"),
                surface: tree.occupant_id(surface.root).expect("live edit surface"),
                target,
            };
            lease.assert_live(tree);
            assert!(
                self.edits
                    .insert(
                        tx,
                        StartedEdit {
                            route,
                            lease,
                            key,
                            terminal: None
                        }
                    )
                    .is_none(),
                "duplicate edit Begin for {tx:?}"
            );
        } else if let Some(edit) = self.edits.get_mut(&tx) {
            assert_eq!(edit.route, route, "edit changed writer or input origin");
            match phase {
                EditPhase::Live => {
                    assert!(
                        edit.terminal.is_none(),
                        "Live after edit terminal for {tx:?}"
                    );
                    edit.lease.assert_live(tree);
                }
                EditPhase::Commit | EditPhase::Cancel => {
                    assert!(
                        edit.terminal.replace(phase).is_none(),
                        "multiple edit terminals for {tx:?}"
                    );
                    if phase == EditPhase::Commit {
                        edit.lease.assert_live(tree);
                    }
                }
                EditPhase::Begin => unreachable!(),
            }
        } else {
            assert!(
                phase == EditPhase::Commit && matches!(mode, EditMode::Absolute(_)),
                "{phase:?} without edit Begin for {tx:?}"
            );
        }
    }

    pub(crate) fn assert_edit_leases(&self, tree: &UiTree, base: &BaseRuntime) {
        for edit in self.edits.values() {
            let state = edit.key.and_then(|key| {
                base.state(key.control)
                    .filter(|state| state.edit_key() == Some(key))
            });
            if edit.terminal.is_none() || state.is_some() {
                edit.lease.assert_live(tree);
            }
            if edit.terminal.is_none() && edit.key.is_some() {
                assert_eq!(
                    state.and_then(|state| state.draft_phase()),
                    Some(DraftPhase::Editing),
                    "published edit lost its lease before a terminal"
                );
            }
        }
    }

    pub(crate) fn finish(&self, observed: &mut Observations) {
        observed.gesture_winners = self.winners.len();
        observed.edit_begins = self.edits.len();
        for (&tx, edit) in &self.edits {
            match edit.terminal {
                Some(EditPhase::Commit) => observed.edit_commits += 1,
                Some(EditPhase::Cancel) => observed.edit_cancels += 1,
                _ => panic!("missing edit terminal for {tx:?}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use fret_core::{
        GestureRegistration, GestureSpec, InputDeviceId, NodeKind, NodeStyle, OwnerStamp,
        PhysicalSequenceId, PointerButton, PointerId,
    };

    use super::*;

    #[test]
    #[should_panic(expected = "Live without edit Begin")]
    fn a_dropped_begin_is_detected_before_live() {
        observe_without_begin(EditPhase::Live);
    }

    #[test]
    #[should_panic(expected = "Cancel without edit Begin")]
    fn a_dropped_begin_is_detected_before_cancel() {
        observe_without_begin(EditPhase::Cancel);
    }

    #[test]
    fn a_standalone_absolute_commit_is_valid() {
        observe_without_begin(EditPhase::Commit);
    }

    fn observe_without_begin(phase: EditPhase) {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let path = fret_data::DataStore::new().path("value");
        let mut audit = ReplayAudit::start(&mut tree);
        audit.observe_edit(
            &tree,
            &BaseRuntime::default(),
            &UiAction::SetPath {
                source: root,
                path,
                channel: None,
                seat: SeatId::PRIMARY,
                surface: tree.surface_origin(root),
                tx: TransactionId::allocate(),
                phase,
                mode: EditMode::Absolute(1_i64.into()),
                source_kind: fret_core::ChangeSource::Keyboard,
                reason: fret_core::ChangeReason::Programmatic,
            },
        );
    }

    #[test]
    #[should_panic(expected = "multiple gesture winners")]
    fn a_second_claim_on_the_same_physical_press_fails() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut audit = ReplayAudit::start(&mut tree);
        let key = PointerSequenceKey {
            device: InputDeviceId(1),
            pointer: PointerId::Touch(5),
            button: PointerButton::Primary,
            sequence: PhysicalSequenceId(1),
        };
        let gesture = tree
            .begin_pointer_sequence(root, SeatId::PRIMARY, key, [0.0; 2], 0)
            .unwrap();
        let candidate = tree
            .register_gesture_candidate(
                gesture,
                GestureRegistration {
                    owner: OwnerStamp {
                        node: root,
                        occupant: tree.occupant_epoch(root).unwrap(),
                        registration_gen: 0,
                    },
                    spec: GestureSpec::FreeDrag { slop: 6.0 },
                    depth: 0,
                    immediate: true,
                    strict_tap: false,
                },
            )
            .unwrap();
        let _ = tree.seal_pointer_sequence(gesture);
        audit.assert_gesture_claims(&tree);
        assert_eq!(audit.winners.get(&key), Some(&(gesture, candidate)));
        tree.record_diagnostic(FrameDiagnosticRecord::GestureClaim {
            key,
            gesture,
            candidate: ArenaCandidateId(candidate.0 + 1),
        });
        audit.assert_gesture_claims(&tree);
    }
}
