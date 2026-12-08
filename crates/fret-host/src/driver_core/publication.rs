use std::collections::HashMap;

use fret_base::{BaseRuntime, ControlEvent, ControlInput, DraftPhase, UiSurfaceRuntime};
use fret_core::{
    ChangeReason, ChangeSource, EditMode, EditPhase, FrameClockSample, InputEvent, KeyCode, NodeId,
    TransactionId, UiAction, UiTree,
};
use fret_data::{
    BlueprintError, DataStore,
    frame::{PublishedAction, PublishedBatch, SurfaceFrameInput},
};

/// Run admission first. A batch captured by the normal flush is authoritative,
/// even if a subsequent host hook failed. Deliver its effects in the shell.
pub(crate) fn admit_publication<A>(
    mut runtime: UiSurfaceRuntime<'_>,
    frame: Option<(SurfaceFrameInput, FrameClockSample)>,
    app: &mut A,
    flush: impl FnOnce(&mut A, &mut UiSurfaceRuntime<'_>) -> Result<(), BlueprintError>,
    fallback: impl FnOnce(&mut A, &mut UiSurfaceRuntime<'_>) -> Result<PublishedBatch, BlueprintError>,
) -> Result<(PublishedBatch, Option<BlueprintError>), BlueprintError> {
    if let Some((input, clock)) = frame {
        runtime = runtime.with_clock(clock);
        runtime.set_frame_metrics(input);
        runtime.advance(std::time::Duration::ZERO);
    }
    runtime.capture_publication();
    let result = flush(app, &mut runtime);
    if let Some(batch) = runtime.take_publication() {
        runtime.refresh_input_state();
        return Ok((batch, result.err()));
    }
    result?;
    let batch = fallback(app, &mut runtime)?;
    runtime.refresh_input_state();
    Ok((batch, None))
}

/// Owns the Cancel obligation for edit begins already handed to the application.
#[derive(Debug, Default)]
pub(crate) struct EditLeases(HashMap<TransactionId, Vec<PublishedAction>>);

impl EditLeases {
    pub(crate) fn authorize(&mut self, actions: &mut Vec<PublishedAction>, tree: &UiTree) {
        let mut retired = Vec::new();
        actions.retain(|item| {
            if item.is_deliverable_in(tree) {
                return true;
            }
            if matches!(
                item.edit_phase(),
                Some(EditPhase::Commit | EditPhase::Cancel)
            ) && let Some(tx) = edit_transaction(item)
                && let Some(begins) = self.0.remove(&tx)
            {
                retired.extend(begins.into_iter().map(cancel_delivered_edit));
            }
            false
        });
        actions.extend(retired);
        for item in actions.iter() {
            let Some(tx) = edit_transaction(item) else {
                continue;
            };
            match item.edit_phase() {
                Some(EditPhase::Begin) => self.0.entry(tx).or_default().push(item.clone()),
                Some(EditPhase::Commit | EditPhase::Cancel) => {
                    self.0.remove(&tx);
                }
                _ => {}
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn cancel_all(&mut self) -> Vec<PublishedAction> {
        let mut leases: Vec<_> = self.0.drain().collect();
        leases.sort_unstable_by_key(|(tx, _)| tx.0);
        leases
            .into_iter()
            .flat_map(|(_, items)| items)
            .map(cancel_delivered_edit)
            .collect()
    }

    pub(crate) fn cancel_input(
        &self,
        tree: &mut UiTree,
        store: &mut DataStore,
        controls: &mut BaseRuntime,
        root: NodeId,
    ) {
        // Resolve owners before touching the retained tree. An earlier cancellation can
        // change the route or issue a terminal action for another target in the same edit.
        let mut sources = Vec::new();
        for item in self.0.values().flatten() {
            if !item.is_deliverable_in(tree) {
                continue;
            }
            match item.action {
                UiAction::SetPath { source, seat, .. } | UiAction::Trigger { source, seat, .. } => {
                    sources.push((source, seat));
                }
                _ => {}
            }
        }
        sources.sort_unstable();
        sources.dedup();
        for (source, seat) in sources {
            if controls
                .part_owner(source)
                .and_then(|owner| controls.state(owner.control))
                .is_some_and(|state| state.draft_phase() == Some(DraftPhase::Editing))
            {
                let _ = controls.handle(
                    tree,
                    store,
                    root,
                    ControlInput {
                        target: source,
                        seat,
                        source: ChangeSource::Programmatic,
                        event: ControlEvent::Cancel,
                    },
                );
            }
            tree.cancel_node_edits(source);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditInterrupt {
    Escape,
    Undo,
}

impl EditInterrupt {
    pub(crate) fn from_event(event: &InputEvent) -> Option<Self> {
        let InputEvent::KeyDown {
            stroke,
            repeat: false,
        } = event
        else {
            return None;
        };
        let modifiers = stroke.modifiers;
        match &stroke.key {
            KeyCode::Escape => Some(Self::Escape),
            KeyCode::Character(key)
                if key.eq_ignore_ascii_case("z")
                    && (modifiers.ctrl || modifiers.meta)
                    && !modifiers.shift
                    && !modifiers.alt =>
            {
                Some(Self::Undo)
            }
            _ => None,
        }
    }
}

pub(crate) fn edit_transaction(item: &PublishedAction) -> Option<TransactionId> {
    item.edit
        .as_ref()
        .map(|edit| edit.tx)
        .or(match item.action {
            UiAction::SetPath { tx, .. } => Some(tx),
            _ => None,
        })
}

fn cancel_delivered_edit(mut item: PublishedAction) -> PublishedAction {
    let cancel_mode = |mode: &EditMode| match mode {
        EditMode::Absolute(_) => EditMode::Absolute(fret_core::UiValue::Null),
        EditMode::RelativeDelta(_) => EditMode::RelativeDelta(0.0),
        EditMode::ScaleRatio(_) => EditMode::ScaleRatio(1.0),
    };
    if let Some(edit) = &mut item.edit {
        edit.phase = EditPhase::Cancel;
        edit.reason = ChangeReason::CaptureLost;
        edit.mode = cancel_mode(&edit.mode);
    }
    if let UiAction::SetPath {
        phase,
        mode,
        reason,
        ..
    } = &mut item.action
    {
        *phase = EditPhase::Cancel;
        *reason = ChangeReason::CaptureLost;
        *mode = cancel_mode(mode);
    }
    item
}
