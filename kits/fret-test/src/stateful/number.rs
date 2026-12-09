use fret_base::{
    ControlEvent, ControlInput, ControlState, DraftPhase, EditKey, WriteIssue, WriteOutcome,
    WriteRejection,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, NodeKind, SeatId, UiAction,
};
use fret_data::{PathId, UiValue};

use super::{
    FretTester, Observations, key, node,
    runner::{FrameAudit, STORM_STEP},
};

struct Draft {
    value: u8,
    text: String,
    key: EditKey,
    submitted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Issue {
    Rejected,
    Conflict(u8),
}

pub(super) struct NumberEditor {
    path: PathId,
    host: u8,
    accepted: u8,
    source: ChangeSource,
    receipt_revision: Option<u64>,
    draft: Option<Draft>,
    retired: Option<EditKey>,
    issue: Option<Issue>,
}

impl NumberEditor {
    pub(super) fn new(path: PathId) -> Self {
        Self {
            path,
            host: 10,
            accepted: 10,
            source: ChangeSource::Programmatic,
            receipt_revision: None,
            draft: None,
            retired: None,
            issue: None,
        }
    }

    pub(super) fn edit(&mut self, ui: &mut FretTester, value: u8) {
        let editor = node(ui, "editor");
        if self.pending().is_some() || !ui.tree.set_focus_in(ui.root(), editor) {
            return;
        }
        let previous = self.draft.as_ref().map(|draft| draft.key);
        let text = format!("{value:04}");
        ui.dispatch(key(KeyCode::Character("0".into())));
        let end = ui
            .tree
            .text_edit(editor)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        let _ = ui.tree.set_text_selection_utf16(editor, [0, end]);
        assert!(
            ui.dispatch(InputEvent::TextCommit(text.clone().into()))
                .consumed,
            "numeric draft input"
        );
        let edit = self.edit_key(ui).expect("numeric draft transaction");
        if let Some(previous) = previous {
            assert_eq!(edit, previous, "typing replaced the transaction");
        }
        assert_ne!(
            Some(edit),
            self.retired,
            "numeric edit reused a retired receipt key"
        );
        let changed = self.draft.as_ref().is_none_or(|draft| draft.text != text);
        if changed && matches!(self.issue, Some(Issue::Rejected)) {
            self.issue = None;
        }
        self.draft = Some(Draft {
            value,
            text,
            key: edit,
            submitted: false,
        });
    }

    pub(super) fn submit(&mut self, ui: &mut FretTester) {
        let Some(draft) = self.draft.as_mut().filter(|draft| !draft.submitted) else {
            return;
        };
        let editor = node(ui, "editor");
        if !ui.tree.set_focus_in(ui.root(), editor) {
            return;
        }
        assert!(
            ui.dispatch(key(KeyCode::Enter)).consumed,
            "numeric commit input"
        );
        let actions = ui.take_output().actions;
        let commits: Vec<_> = actions.iter().filter(|action| matches!(action, UiAction::SetPath { phase: EditPhase::Commit, path, .. } if *path == self.path)).collect();
        let [commit] = commits.as_slice() else {
            panic!("expected one numeric commit, got {actions:?}")
        };
        assert!(
            matches!(commit, UiAction::SetPath { mode: EditMode::Absolute(UiValue::F64(value)), source_kind: ChangeSource::Keyboard, .. } if *value == f64::from(draft.value))
        );
        assert_eq!(
            ui.base.edit_key_for_action(commit),
            Some(draft.key),
            "commit receipt identity"
        );
        assert_eq!(state(ui).draft_phase(), Some(DraftPhase::Settling));
        assert_eq!(
            visible_text(ui),
            draft.text,
            "submission rebounded before frame"
        );
        draft.submitted = true;
        self.issue = None;
    }

    pub(super) fn accept(
        &mut self,
        ui: &mut FretTester,
        canonical: u8,
        observed: &mut Observations,
    ) {
        let Some(key) = self.pending() else { return };
        let phase = state(ui).draft_phase();
        let revision = ui.store.revision(self.path).unwrap_or_default() + 1;
        let outcome = WriteOutcome::Accepted {
            canonical: value(canonical),
            revision,
        };
        assert!(
            ui.base
                .acknowledge_write(&mut ui.tree, &mut ui.store, key, outcome),
            "matching receipt was ignored"
        );
        assert_eq!(
            visible_text(ui),
            canonical.to_string(),
            "receipt rebounded to pre-commit host value"
        );
        self.retired = Some(key);
        self.accepted = canonical;
        self.receipt_revision = Some(revision);
        self.source = ChangeSource::Keyboard;
        self.issue = None;
        self.draft = None;
        match phase {
            Some(DraftPhase::Settling) => observed.immediate_receipts += 1,
            Some(DraftPhase::AwaitingReceipt) => observed.delayed_receipts += 1,
            _ => panic!("receipt accepted outside a submitted numeric edit: {phase:?}"),
        }
    }

    pub(super) fn reject(
        &mut self,
        ui: &mut FretTester,
        keep_draft: bool,
        observed: &mut Observations,
    ) {
        let Some(key) = self.pending() else { return };
        let outcome = WriteOutcome::Rejected(rejection());
        assert!(
            ui.base
                .acknowledge_write(&mut ui.tree, &mut ui.store, key, outcome),
            "matching rejection was ignored"
        );
        assert_eq!(
            state(ui).issue(),
            Some(&WriteIssue::Rejected(rejection())),
            "rejection reason lost"
        );
        if ui.tree.focused() != Some(node(ui, "editor")) {
            assert_eq!(
                visible_text(ui),
                self.accepted.to_string(),
                "blurred rejection failed to restore accepted value"
            );
            assert_eq!(
                state(ui).edit_key(),
                None,
                "blurred rejection left a live draft transaction"
            );
            self.draft = None;
            self.retired = Some(key);
            self.issue = Some(Issue::Rejected);
            observed.rejected_receipts += 1;
            return;
        }
        let draft = self.draft.as_mut().unwrap();
        assert_eq!(
            visible_text(ui),
            draft.text,
            "rejection failed to restore the draft"
        );
        draft.key = state(ui).edit_key().expect("reopened draft transaction");
        assert_ne!(draft.key, key, "rejection reopened a settled receipt");
        draft.submitted = false;
        self.retired = Some(key);
        self.issue = Some(Issue::Rejected);
        // The host can ask Base to discard the reopened draft after receiving the reason.
        if !keep_draft {
            self.cancel(ui);
            self.retired = Some(key);
        }
        observed.rejected_receipts += 1;
    }

    pub(super) fn cancel(&mut self, ui: &mut FretTester) {
        let Some(draft) = self.draft.take() else {
            return;
        };
        let surface = ui.root();
        let target = node(ui, "editor");
        assert_eq!(
            ui.base.handle(
                &mut ui.tree,
                &mut ui.store,
                surface,
                ControlInput {
                    target,
                    source: ChangeSource::Keyboard,
                    seat: SeatId::PRIMARY,
                    event: ControlEvent::Cancel,
                }
            ),
            Some(draft.key),
            "cancelled the wrong draft"
        );
        self.retired = Some(draft.key);
        self.issue = None;
    }

    pub(super) fn write(&mut self, ui: &mut FretTester, host: u8) {
        let changed = host != self.host;
        assert_eq!(
            ui.store.set(self.path, value(host)),
            changed,
            "host path equality cutoff"
        );
        self.host = host;
        // Host bindings settle only on a typed receipt, even if readback matches the proposal.
        let matches_pending = self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.submitted && draft.value == host);
        if changed && host != self.accepted && !matches_pending {
            self.accepted = host;
            self.source = ChangeSource::Programmatic;
            self.receipt_revision = None;
            if self.draft.is_some() {
                self.issue = Some(Issue::Conflict(host));
            }
        }
    }

    pub(super) fn echo(&mut self, ui: &mut FretTester) {
        self.write(ui, self.accepted);
    }

    pub(super) fn stale(&self, ui: &mut FretTester, observed: &mut Observations) {
        if let Some(key) = self.retired {
            let outcome = WriteOutcome::Accepted {
                canonical: value(99),
                revision: 10_000,
            };
            assert!(
                !ui.base
                    .acknowledge_write(&mut ui.tree, &mut ui.store, key, outcome),
                "retired receipt mutated a new edit"
            );
            observed.stale_receipt_during_edit |= state(ui).edit_key().is_some();
        }
    }

    pub(super) fn edit_key(&self, ui: &FretTester) -> Option<EditKey> {
        state(ui).edit_key()
    }

    pub(super) fn has_pending(&self) -> bool {
        self.pending().is_some()
    }

    pub(super) fn on_scrub_cancelled(&mut self) {
        self.issue = None;
    }

    pub(super) fn reconcile_gamepad_commits(&mut self, ui: &mut FretTester) {
        if self.draft.is_some() {
            return;
        }
        let current = state(ui);
        let Some(key) = current.edit_key() else {
            return;
        };
        if !matches!(
            current.draft_phase(),
            Some(DraftPhase::Settling | DraftPhase::AwaitingReceipt)
        ) {
            return;
        }
        let actions = ui.take_output().actions;
        let Some(next) = actions.iter().rev().find_map(|action| {
            let UiAction::SetPath {
                phase: EditPhase::Commit,
                path,
                mode: EditMode::Absolute(UiValue::F64(next)),
                source_kind: ChangeSource::Gamepad,
                ..
            } = action
            else {
                return None;
            };
            (*path == self.path && ui.base.edit_key_for_action(action) == Some(key))
                .then_some(*next)
        }) else {
            return;
        };
        assert!(
            next.is_finite()
                && next.fract() == 0.0
                && (0.0..=100.0).contains(&next)
                && (next - f64::from(self.accepted)).abs() <= 1.0,
            "unexpected gamepad numeric step {next} from {}",
            self.accepted
        );
        let canonical = next as u8;
        let revision = ui.store.revision(self.path).unwrap_or_default() + 1;
        assert!(
            ui.base.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                key,
                WriteOutcome::Accepted {
                    canonical: value(canonical),
                    revision,
                },
            ),
            "matching gamepad step receipt was ignored"
        );
        self.retired = Some(key);
        self.accepted = canonical;
        self.receipt_revision = Some(revision);
        self.source = ChangeSource::Gamepad;
        self.issue = None;
    }

    pub(super) fn accept_scrub(&mut self, ui: &mut FretTester, key: EditKey, source: ChangeSource) {
        let revision = ui.store.revision(self.path).unwrap_or_default() + 1;
        assert!(ui.base.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            key,
            WriteOutcome::Accepted {
                canonical: value(self.accepted),
                revision,
            },
        ));
        self.retired = Some(key);
        self.receipt_revision = Some(revision);
        self.source = source;
        self.issue = None;
    }

    pub(super) fn on_programmatic_blur(&mut self, ui: &FretTester) {
        if self.draft.as_ref().is_some_and(|draft| !draft.submitted)
            && ui.tree.focused() != Some(node(ui, "editor"))
        {
            let draft = self.draft.take().unwrap();
            self.retired = Some(draft.key);
            if !matches!(self.issue, Some(Issue::Rejected)) {
                self.issue = None;
            }
        }
    }

    pub(super) fn on_dispatch_blur(&mut self, ui: &FretTester, was_focused: bool) {
        if was_focused
            && self.draft.as_ref().is_some_and(|draft| !draft.submitted)
            && ui.tree.focused() != Some(node(ui, "editor"))
        {
            if matches!(self.issue, Some(Issue::Rejected)) {
                let draft = self.draft.take().unwrap();
                self.retired = Some(draft.key);
            } else if let Some(draft) = self.draft.as_mut() {
                draft.submitted = true;
                self.issue = None;
            }
        }
    }

    pub(super) fn ime_external_replace(
        &mut self,
        ui: &mut FretTester,
        value: u8,
        observed: &mut Observations,
        frames: &mut FrameAudit<'_>,
    ) {
        if self.pending().is_some() {
            return;
        }
        let editor = node(ui, "editor");
        if !ui.tree.set_focus_in(ui.root(), editor) {
            return;
        }
        if !ui
            .dispatch(InputEvent::ImePreedit {
                text: "测试".into(),
                selection_utf16: None,
            })
            .consumed
        {
            return;
        }
        assert!(
            ui.tree.marked_range_utf16(editor).is_some(),
            "IME preedit failed to mark numeric editor"
        );
        // External host replacement while composition is live must not clobber preedit.
        let mut next = (self.host + 1 + (value % 49)) % 101;
        if next == self.accepted {
            next = (next + 1) % 101;
        }
        self.write(ui, next);
        frames.present(ui, STORM_STEP, "numeric IME external write");
        assert!(
            ui.tree.marked_range_utf16(editor).is_some(),
            "external host write clobbered active numeric IME preedit"
        );
        // AccessKit mutations must be blocked while IME composition is live.
        if let Some(handled) = ui.dispatch_surface_audit_accesskit_action(
            editor,
            fret_a11y::accesskit::Action::Increment,
            None,
        ) {
            assert!(
                !handled,
                "AccessKit Increment bypassed active IME preedit guard"
            );
        }
        // Stale retired receipts must remain ignored during active IME composition.
        self.stale(ui, observed);
        assert!(
            ui.dispatch(key(KeyCode::Escape)).consumed,
            "Escape failed to cancel numeric IME preedit"
        );
        assert!(
            ui.tree.marked_range_utf16(editor).is_none(),
            "cancelled numeric IME preedit left a marked range"
        );
        // Re-project the settled numeric display after IME cancellation.
        frames.present(ui, STORM_STEP, "numeric IME cancelled");
        observed.ime_external_replaces += 1;
    }

    pub(super) fn apply_accesskit_action(
        &mut self,
        ui: &mut FretTester,
        mode: u8,
        observed: &mut Observations,
    ) -> bool {
        if self.pending().is_some() || self.draft.is_some() {
            return false;
        }
        let editor = node(ui, "editor");
        let (action, data, expected) = match mode % 3 {
            0 if self.accepted < 100 => (
                fret_a11y::accesskit::Action::Increment,
                None,
                self.accepted + 1,
            ),
            1 if self.accepted > 0 => (
                fret_a11y::accesskit::Action::Decrement,
                None,
                self.accepted - 1,
            ),
            _ => {
                let target = if self.accepted == 50 { 42 } else { 50 };
                (
                    fret_a11y::accesskit::Action::SetValue,
                    Some(fret_a11y::accesskit::ActionData::NumericValue(f64::from(
                        target,
                    ))),
                    target,
                )
            }
        };
        let Some(handled) = ui.dispatch_surface_audit_accesskit_action(editor, action, data) else {
            return false;
        };
        if !handled {
            return false;
        }
        let actions = ui.take_output().actions;
        let edit_key = self.check_accesskit_proposal(ui, &actions, expected);
        // The host rounds SetValue down to its own canonical value after validating the request.
        let canonical = if action == fret_a11y::accesskit::Action::SetValue {
            expected - 1
        } else {
            expected
        };
        let revision = ui.store.revision(self.path).unwrap_or_default() + 1;
        assert!(
            ui.base.acknowledge_write(
                &mut ui.tree,
                &mut ui.store,
                edit_key,
                WriteOutcome::Accepted {
                    canonical: value(canonical),
                    revision,
                },
            ),
            "AccessKit numeric receipt was rejected"
        );
        self.retired = Some(edit_key);
        self.accepted = canonical;
        self.receipt_revision = Some(revision);
        self.source = ChangeSource::Programmatic;
        self.issue = None;
        self.draft = None;
        observed.accesskit_actions += 1;
        true
    }

    fn check_accesskit_proposal(
        &self,
        ui: &FretTester,
        actions: &[UiAction],
        expected: u8,
    ) -> EditKey {
        let mut commits = actions.iter().filter(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )
        });
        let commit = commits.next().expect("missing AccessKit numeric proposal");
        assert!(
            commits.next().is_none(),
            "duplicate AccessKit numeric proposal"
        );
        let UiAction::SetPath {
            source,
            path,
            channel,
            seat,
            surface,
            mode,
            source_kind,
            ..
        } = commit
        else {
            unreachable!()
        };
        assert_eq!(
            *source,
            node(ui, "number"),
            "AccessKit numeric proposal source node"
        );
        assert_eq!(
            (*path, *channel),
            (self.path, None),
            "AccessKit numeric proposal writer"
        );
        assert_eq!(
            (*seat, *surface, *source_kind),
            (
                SeatId::PRIMARY,
                ui.tree.surface_origin(ui.root()),
                ChangeSource::Programmatic
            ),
            "AccessKit numeric proposal origin"
        );
        assert_eq!(
            *mode,
            EditMode::Absolute(value(expected)),
            "AccessKit numeric proposal payload"
        );
        let proposal = ui
            .base
            .proposal_for_action(&ui.tree, commit)
            .expect("admitted AccessKit numeric proposal");
        assert_eq!(
            proposal.occupant,
            ui.tree.occupant_id(node(ui, "editor")),
            "AccessKit numeric proposal target"
        );
        ui.base
            .edit_key_for_action(commit)
            .expect("AccessKit numeric commit receipt key")
    }

    fn pending(&self) -> Option<EditKey> {
        self.draft
            .as_ref()
            .filter(|draft| draft.submitted)
            .map(|draft| draft.key)
    }

    pub(super) fn check(&self, ui: &FretTester, observed: &mut Observations) {
        let state = state(ui);
        assert_eq!(
            state.accepted_value(),
            &value(self.accepted),
            "numeric accepted value"
        );
        assert_eq!(
            state.change_source(),
            self.source,
            "write readback lost source attribution"
        );
        if let Some(revision) = self.receipt_revision {
            assert_eq!(
                state.revision(),
                revision,
                "echo changed the acknowledged revision"
            );
        }
        let mut displayed = self.accepted;
        let mut text = displayed.to_string();
        if let Some(draft) = &self.draft {
            let phase = if draft.submitted {
                DraftPhase::AwaitingReceipt
            } else {
                displayed = draft.value;
                text.clone_from(&draft.text);
                DraftPhase::Editing
            };
            assert_eq!(state.draft_phase(), Some(phase), "numeric draft phase");
            assert_eq!(state.edit_key(), Some(draft.key), "numeric draft key");
            assert_eq!(
                state.draft_value(),
                Some(&value(draft.value)),
                "numeric draft value"
            );
            assert_eq!(
                state.draft_text(),
                Some(draft.text.as_str()),
                "numeric draft text"
            );
        } else {
            assert_eq!(
                state.edit_key(),
                None,
                "numeric session survived settlement"
            );
        }
        let issue = state.issue().map(|issue| match issue {
            WriteIssue::Rejected(reason) => {
                assert_eq!(reason, &rejection(), "numeric rejection reason");
                Issue::Rejected
            }
            WriteIssue::Conflict { current, .. } => {
                assert_eq!(current, &value(self.accepted), "numeric conflict value");
                Issue::Conflict(self.accepted)
            }
        });
        assert_eq!(issue, self.issue, "numeric write issue");
        assert_eq!(
            state.displayed_value(),
            &value(displayed),
            "numeric projected value"
        );
        assert_eq!(visible_text(ui), text, "numeric editor display");
        observed.awaiting_receipt |= state.draft_phase() == Some(DraftPhase::AwaitingReceipt);
    }
}

fn state(ui: &FretTester) -> &ControlState {
    ui.base
        .state(ui.base.control(node(ui, "number")).unwrap())
        .unwrap()
}

fn visible_text(ui: &FretTester) -> &str {
    match ui.tree.kind(node(ui, "editor")) {
        Some(NodeKind::Text(text)) => text,
        _ => panic!("numeric editor is missing"),
    }
}

fn value(number: u8) -> UiValue {
    UiValue::F64(f64::from(number))
}

fn rejection() -> WriteRejection {
    WriteRejection {
        code: "locked".into(),
        message: "The host rejected the write".into(),
    }
}
