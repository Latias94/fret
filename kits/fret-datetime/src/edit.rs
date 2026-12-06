use fret_core::{EditPhase, EditSession, TransactionId};

/// A typed edit intent. Persist committed values through the host's model and Undo system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerEdit<T> {
    pub tx: TransactionId,
    pub phase: EditPhase,
    pub baseline: T,
    pub value: T,
}

/// An input can start an edit and publish one subsequent phase in the same call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerUpdate<T> {
    pub handled: bool,
    begin: Option<PickerEdit<T>>,
    change: Option<PickerEdit<T>>,
}

impl<T: Copy> PickerUpdate<T> {
    pub fn edits(&self) -> impl Iterator<Item = PickerEdit<T>> {
        [self.begin, self.change].into_iter().flatten()
    }

    pub(crate) fn handled() -> Self {
        Self {
            handled: true,
            ..Self::ignored()
        }
    }

    pub(crate) fn ignored() -> Self {
        Self {
            handled: false,
            begin: None,
            change: None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct PickerSession<T>(EditSession<T, T>);

impl<T: Copy + PartialEq> PickerSession<T> {
    pub(crate) fn new() -> Self {
        Self(EditSession::default())
    }

    pub(crate) fn session(&self) -> &EditSession<T, T> {
        &self.0
    }

    pub(crate) fn begin(&mut self, baseline: T, update: &mut PickerUpdate<T>) {
        if self.0.is_active() {
            return;
        }
        let tx = TransactionId::allocate();
        if self.0.begin(tx, baseline, baseline) {
            update.begin = Some(PickerEdit {
                tx,
                phase: EditPhase::Begin,
                baseline,
                value: baseline,
            });
        }
    }

    pub(crate) fn live(&mut self, value: T, update: &mut PickerUpdate<T>) {
        if let (Some(tx), Some(&baseline)) = (self.0.active_tx(), self.0.baseline())
            && self.0.draft() != Some(&value)
            && self.0.update_live(tx, value)
        {
            update.change = Some(PickerEdit {
                tx,
                phase: EditPhase::Live,
                baseline,
                value,
            });
        }
    }

    pub(crate) fn commit(&mut self, value: T, update: &mut PickerUpdate<T>) -> Option<T> {
        let tx = self.0.active_tx()?;
        self.0.update_live(tx, value);
        let (baseline, value) = self.0.commit(tx)?;
        update.change = Some(PickerEdit {
            tx,
            phase: EditPhase::Commit,
            baseline,
            value,
        });
        Some(value)
    }

    pub(crate) fn cancel(&mut self, update: &mut PickerUpdate<T>) -> Option<T> {
        let tx = self.0.active_tx()?;
        let baseline = self.0.cancel(tx)?;
        update.change = Some(PickerEdit {
            tx,
            phase: EditPhase::Cancel,
            baseline,
            value: baseline,
        });
        Some(baseline)
    }
}
