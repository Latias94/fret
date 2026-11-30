use fret_core::behaviors::Interaction;
use fret_core::input::{CursorIcon, KeyStroke, PointerCapture};
use fret_core::semantics::{SemanticsActions as SemanticAction, SemanticsNumeric};
use fret_core::{
    ChangeSource, CueTrigger, EditMode, EditPhase, InputEvent, InputResponse, KeyCode,
    NavDirection, NodeId, NodeKind, PathId, PointerButton, PointerId, PseudoState, SeatId, UiTree,
    UiValue,
};
use smol_str::{SmolStr, format_smolstr};

use super::controls::{control_cue, event_source, is_cancel};
use super::{Control, Widgets, emit};

#[derive(Debug, Clone, Copy)]
pub enum NumberRange {
    Integer { min: i64, max: i64 },
    Float { min: f64, max: f64 },
}

#[derive(Debug)]
pub struct DragNumber {
    /// The committed display value. Use `UiValue::Null` for mixed host-owned values.
    pub value: UiValue,
    pub range: NumberRange,
    pub speed: f32,
    pub path: Option<PathId>,
}

#[derive(Debug)]
pub(super) enum NumberMode {
    Press {
        pointer: PointerId,
        travel: [f64; 2],
        delta: f64,
    },
    Scrub {
        pointer: PointerId,
        base: UiValue,
        delta: f64,
    },
    Type,
}

#[derive(Debug)]
pub(super) struct NumberDraft {
    initial: SmolStr,
    description: Option<SmolStr>,
    error: Option<SmolStr>,
    conflict: bool,
    live: Option<NumberPreview>,
}

#[derive(Debug)]
struct NumberPreview {
    requested: UiValue,
    applied: Option<UiValue>,
}

impl Widgets {
    /// Applies a step or endpoint key claimed by the focused spin button.
    pub(super) fn number_key(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        if stroke.modifiers.shortcut()
            || tree.focused_for_seat(seat) != Some(id)
            || !matches!(tree.kind(id), Some(NodeKind::Text(_)))
            || tree.is_text_editing(id)
            || self.number_drafts.contains_key(&id)
            || self.number.as_ref().is_some_and(|(node, _)| *node == id)
            || !tree.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        let Some(Control::Number(number)) = self.controls.get_mut(&id) else {
            return false;
        };
        use KeyCode::{Arrow, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Up};
        use NumberRange::{Float, Integer};
        let value = match (&stroke.key, number.range) {
            (Arrow(Up), _) => number.step_value(1),
            (Arrow(Down), _) => number.step_value(-1),
            (PageUp, _) => number.step_value(10),
            (PageDown, _) => number.step_value(-10),
            (Home, Integer { min, .. }) => UiValue::I64(min),
            (End, Integer { max, .. }) => UiValue::I64(max),
            (Home, Float { min, .. }) => UiValue::F64(min),
            (End, Float { max, .. }) => UiValue::F64(max),
            _ => return false,
        };
        if value != number.value {
            let source = tree.active_input_device_for_seat(seat).source();
            number.value = value;
            number.show(tree, id);
            emit(
                tree,
                id,
                number.path,
                EditMode::Absolute(number.value.clone()),
                EditPhase::Commit,
                source,
            );
            control_cue(tree, id, CueTrigger::ValueChange, source, seat);
        }
        true
    }

    pub(super) fn cancel_number(&mut self, tree: &mut UiTree, id: NodeId, source: ChangeSource) {
        let active = self.number.as_ref().is_some_and(|(node, _)| *node == id);
        let mode = if active {
            self.number.take().map(|(_, mode)| mode)
        } else {
            None
        };
        let draft = self.number_drafts.remove(&id);
        let Some(Control::Number(number)) = self.controls.get_mut(&id) else {
            return;
        };
        if let Some(NumberMode::Scrub { base, .. }) = mode {
            number.cancel_scrub(tree, id, base, source);
        }
        if let Some(draft) = draft {
            let _ = tree.cancel_text_editing(id);
            if draft.live.is_some() {
                emit(
                    tree,
                    id,
                    number.path,
                    EditMode::Absolute(number.value.clone()),
                    EditPhase::Cancel,
                    source,
                );
            }
            draft.close(tree, id, self.number_feedback.get(&id).copied());
            if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
                number.show(tree, id);
            }
        }
    }

    pub(super) fn cancel_interrupted_number(&mut self, tree: &mut UiTree) {
        use fret_core::semantics::SemanticsFlags as F;
        let interrupted: Vec<_> = self
            .number_drafts
            .keys()
            .copied()
            .filter(|&id| {
                !matches!(tree.kind(id), Some(NodeKind::Text(_)))
                    || tree
                        .semantic_flags(id)
                        .intersects(F::DISABLED | F::READ_ONLY | F::HIDDEN)
            })
            .collect();
        for id in interrupted {
            if tree
                .kind(id)
                .is_some_and(|kind| !matches!(kind, NodeKind::Text(_)))
            {
                tree.suspend_input(id);
            }
            self.cancel_number(tree, id, ChangeSource::Programmatic);
        }
        if let Some((id, mode)) = self.number.as_ref() {
            let captured = |pointer| {
                tree.pointer_capture(pointer)
                    .is_some_and(|capture| capture.target == *id)
            };
            if !matches!(tree.kind(*id), Some(NodeKind::Text(_))) {
                tree.suspend_input(*id);
                self.cancel_number(tree, *id, ChangeSource::Programmatic);
            } else if matches!(mode, NumberMode::Press { pointer, .. } | NumberMode::Scrub { pointer, .. } if !captured(*pointer))
            {
                self.cancel_number(tree, *id, ChangeSource::Programmatic);
            }
        }
    }

    pub(super) fn update_number_semantics(&self, tree: &mut UiTree, id: NodeId) {
        if let Some(Control::Number(number)) = self.controls.get(&id) {
            let value = self
                .number_drafts
                .get(&id)
                .and_then(NumberDraft::preview)
                .and_then(|preview| {
                    number.coerce(preview.applied.as_ref().unwrap_or(&preview.requested))
                });
            number.semantics(tree, id, value.as_ref().unwrap_or(&number.value));
        }
    }

    /// Sends numeric draft feedback to a caller-owned text node, which can be styled inline.
    #[must_use]
    pub fn set_number_feedback_label(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        label: NodeId,
    ) -> bool {
        if !self.owns_tree(tree)
            || self.kind(id) != Some(super::WidgetKind::DragNumber)
            || id == label
            || !matches!(tree.kind(label), Some(NodeKind::Text(_)))
        {
            return false;
        }
        if let Some(previous) = self.number_feedback.insert(id, label)
            && previous != label
            && matches!(tree.kind(previous), Some(NodeKind::Text(_)))
        {
            let _ = tree
                .node_mut(previous)
                .and_then(|mut node| node.set_text(""));
        }
        if let Some(draft) = self.number_drafts.get(&id) {
            draft.publish(tree, id, Some(label));
        } else {
            let _ = tree.node_mut(label).and_then(|mut node| node.set_text(""));
        }
        true
    }

    pub(super) fn set_number_value(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        value: UiValue,
    ) -> bool {
        let Some(Control::Number(number)) = self.controls.get_mut(&id) else {
            return false;
        };
        if !matches!(tree.kind(id), Some(NodeKind::Text(_)))
            || matches!(self.number, Some((node, NumberMode::Scrub { .. })) if node == id)
        {
            return false;
        }
        let display = if value == UiValue::Null {
            UiValue::Null
        } else {
            let Some(value) = number.coerce(&value) else {
                return false;
            };
            value
        };
        if let Some(draft) = self.number_drafts.get_mut(&id) {
            let changed = match draft.preview() {
                Some(preview) => preview
                    .applied
                    .as_ref()
                    .map_or(preview.requested != display, |applied| *applied != value),
                None => number.value != display,
            };
            // An explicit mixed update can report changed host baselines behind the same display.
            if changed || display == UiValue::Null {
                number.value = display;
                number.semantics(tree, id, &number.value);
                draft.conflict = true;
                draft.publish(tree, id, self.number_feedback.get(&id).copied());
            }
        } else {
            number.value = display;
            number.show(tree, id);
        }
        true
    }

    pub(crate) fn has_number_draft(&self, id: NodeId) -> bool {
        self.number_drafts.contains_key(&id)
    }

    pub(crate) fn acknowledge_number_preview(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        requested: &UiValue,
        applied: &UiValue,
    ) -> bool {
        if !self.has_number_draft(id) || !self.owns_tree(tree) {
            return false;
        }
        self.cancel_interrupted_number(tree);
        let Some(draft) = self.number_drafts.get_mut(&id) else {
            return false;
        };
        let Some(Control::Number(number)) = self.controls.get(&id) else {
            return false;
        };
        let Some(preview) = draft.live.as_mut() else {
            return false;
        };
        if &preview.requested == requested
            && let Some(display) = number.coerce(applied)
        {
            preview.applied = Some(applied.clone());
            if !draft.conflict {
                number.semantics(tree, id, &display);
            }
        }
        true
    }

    pub(super) fn update_number(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        activation: Option<NodeId>,
        composing: bool,
        selection: Option<[usize; 2]>,
        response: &mut InputResponse,
    ) {
        use InputEvent::*;
        let source = event_source(tree, event);
        let target = response.target;
        let mut finished = None;
        if let Some((id, mode)) = self.number.take()
            && let Some(Control::Number(number)) = self.controls.get_mut(&id)
        {
            let read_only = tree.pseudo_state(id).contains(PseudoState::READ_ONLY);
            let next = match mode {
                NumberMode::Press { .. } if read_only => None,
                NumberMode::Press {
                    pointer,
                    mut travel,
                    mut delta,
                } => {
                    let capture = tree.pointer_capture(pointer);
                    if matches!(event, PointerUp { id, button: PointerButton::Primary, .. } if *id == pointer)
                    {
                        if activation == Some(id) {
                            response.consumed = true;
                            start_number_typing(tree, id, &mut self.number_drafts)
                        } else {
                            None
                        }
                    } else if !capture.is_some_and(|capture| capture.target == id) {
                        None
                    } else if let PointerMove {
                        id: moving,
                        delta: step,
                        ..
                    } = event
                        && *moving == pointer
                    {
                        for (acc, step) in travel.iter_mut().zip(step) {
                            if step.is_finite() {
                                *acc += f64::from(*step);
                            }
                        }
                        if step[0].is_finite() {
                            delta += scrub_motion(tree, step[0]);
                        }
                        let distance = travel[0].hypot(travel[1]);
                        let locked = !self.number_drafts.contains_key(&id)
                            && distance > 0.0
                            && distance >= f64::from(tree.gesture_slop(pointer))
                            && tree.capture_edit_pointer(PointerCapture {
                                id: pointer,
                                button: PointerButton::Primary,
                                target: id,
                                pointer_lock: pointer == PointerId::Mouse,
                                cancel_on_escape: true,
                            });
                        if locked {
                            let base = number.value.clone();
                            let origin = number.scrub_edit(&base, 0.0);
                            emit(
                                tree,
                                id,
                                number.path,
                                origin.clone(),
                                EditPhase::Begin,
                                source,
                            );
                            number.preview_scrub(tree, id, &base, delta, origin, source);
                            tree.node_mut(id)
                                .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grabbing)))
                                .unwrap_or_default();
                            Some(NumberMode::Scrub {
                                pointer,
                                base,
                                delta,
                            })
                        } else {
                            Some(NumberMode::Press {
                                pointer,
                                travel,
                                delta,
                            })
                        }
                    } else {
                        Some(NumberMode::Press {
                            pointer,
                            travel,
                            delta,
                        })
                    }
                }
                NumberMode::Scrub {
                    pointer,
                    base,
                    mut delta,
                } => {
                    let release = matches!(event, PointerUp { id, button: PointerButton::Primary, .. } if *id == pointer)
                        && target == Some(id);
                    if release
                        || !tree
                            .pointer_capture(pointer)
                            .is_some_and(|capture| capture.target == id)
                    {
                        if release && !read_only {
                            let mode = number.scrub_edit(&base, delta);
                            emit(
                                tree,
                                id,
                                number.path,
                                mode,
                                EditPhase::Commit,
                                pointer.source(),
                            );
                            tree.node_mut(id)
                                .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grab)))
                                .unwrap_or_default();
                        } else {
                            number.cancel_scrub(tree, id, base, pointer.source());
                        }
                        None
                    } else {
                        if let PointerMove {
                            id: moving,
                            delta: [dx, _],
                            ..
                        } = event
                            && *moving == pointer
                            && dx.is_finite()
                            && !read_only
                        {
                            let previous = number.scrub_edit(&base, delta);
                            delta += scrub_motion(tree, *dx);
                            number.preview_scrub(
                                tree,
                                id,
                                &base,
                                delta,
                                previous,
                                pointer.source(),
                            );
                        }
                        Some(NumberMode::Scrub {
                            pointer,
                            base,
                            delta,
                        })
                    }
                }
                NumberMode::Type => {
                    self.update_number_draft(tree, id, event, composing, selection, response)
                }
            };
            self.number = next.map(|mode| (id, mode));
            if self.number.is_some() {
                return;
            }
            finished = Some(id);
        }
        if let Some(id) =
            target.filter(|id| is_cancel(event) && self.number_drafts.contains_key(id))
        {
            self.cancel_number(tree, id, source);
            response.consumed = true;
        } else if let PointerDown {
            id: pointer,
            button: PointerButton::Primary,
            ..
        } = event
            && let Some(id) = target
            && matches!(self.controls.get(&id), Some(Control::Number(_)))
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
            && !tree.pseudo_state(id).contains(PseudoState::READ_ONLY)
            && tree
                .pointer_capture(*pointer)
                .is_some_and(|capture| capture.target == id)
        {
            self.number = Some((
                id,
                NumberMode::Press {
                    pointer: *pointer,
                    travel: [0.0; 2],
                    delta: 0.0,
                },
            ));
        } else if let Some(id) = activation.filter(|&id| Some(id) != finished)
            && matches!(self.controls.get(&id), Some(Control::Number(_)))
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
        {
            self.number =
                start_number_typing(tree, id, &mut self.number_drafts).map(|mode| (id, mode));
            response.consumed |= self.number.is_some();
        }
    }

    /// Updates live preview and validation after a host changes the focused number's text.
    /// Other editors, inactive drafts, and IME preedit are ignored.
    pub fn sync_number_draft(&mut self, tree: &mut UiTree, id: NodeId, source: ChangeSource) {
        if !self.owns_tree(tree)
            || tree.focused() != Some(id)
            || !tree.is_text_editing(id)
            || tree.marked_range_utf16(id).is_some()
        {
            return;
        }
        if let Some(Control::Number(number)) = self.controls.get(&id)
            && let Some(draft) = self.number_drafts.get_mut(&id)
            && let Some(NodeKind::Text(text)) = tree.kind(id)
        {
            let result = draft.parse(number, text);
            let feedback = self.number_feedback.get(&id).copied();
            draft.update(tree, id, number, result, source, feedback);
        }
    }

    fn update_number_draft(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        event: &InputEvent,
        composing: bool,
        selection: Option<[usize; 2]>,
        response: &mut InputResponse,
    ) -> Option<NumberMode> {
        let source = event_source(tree, event);
        let in_edit = tree.is_text_editing(id);
        if !in_edit && !composing && is_cancel(event) {
            self.cancel_number(tree, id, source);
            return None;
        }
        if tree.marked_range_utf16(id).is_some() {
            return Some(NumberMode::Type);
        }
        let confirm = !composing
            && (matches!(event, InputEvent::Confirm { .. }) && tree.input_activation() == Some(id)
                || !in_edit
                    && response.target == Some(id)
                    && matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Enter && !stroke.modifiers.shortcut()));
        let Some(Control::Number(number)) = self.controls.get_mut(&id) else {
            return None;
        };
        if !composing
            && in_edit
            && response.target == Some(id)
            && let InputEvent::Navigate {
                direction: direction @ (NavDirection::Left | NavDirection::Right),
                ..
            } = event
        {
            if let Some(edit) = tree.text_edit(id)
                && let Ok(base) = number.parse(edit.draft())
            {
                let delta = if *direction == NavDirection::Left {
                    -1.0
                } else {
                    1.0
                };
                let value = number.scrub_value(&base, delta);
                let _ = tree
                    .node_mut(id)
                    .and_then(|mut node| node.set_text(label(&value)));
            }
            response.consumed = true;
        }
        let draft = self.number_drafts.get_mut(&id)?;
        let Some(NodeKind::Text(text)) = tree.kind(id) else {
            return None;
        };
        let parsed = draft.parse(number, text);
        let feedback = self.number_feedback.get(&id).copied();
        match parsed {
            Ok(value) if confirm || !in_edit && !draft.conflict => {
                tree.set_text_editing(id, false);
                let draft = self.number_drafts.remove(&id)?;
                let had_live = draft.live.is_some();
                if value.is_none() && had_live {
                    emit(
                        tree,
                        id,
                        number.path,
                        EditMode::Absolute(number.value.clone()),
                        EditPhase::Cancel,
                        source,
                    );
                }
                draft.close(tree, id, feedback);
                if let Some(value) = value.filter(|value| had_live || *value != number.value) {
                    number.value = value;
                    emit(
                        tree,
                        id,
                        number.path,
                        EditMode::Absolute(number.value.clone()),
                        EditPhase::Commit,
                        source,
                    );
                    control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
                }
                number.show(tree, id);
                None
            }
            result => {
                draft.update(tree, id, number, result, source, feedback);
                if !in_edit && confirm {
                    tree.set_text_editing(id, true);
                    if let Some(selection) = selection {
                        let _ = tree.set_text_selection_utf16(id, selection);
                    }
                }
                if tree.is_text_editing(id) {
                    Some(NumberMode::Type)
                } else {
                    tree.node_mut(id)
                        .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grab)))
                        .unwrap_or_default();
                    None
                }
            }
        }
    }
}

impl NumberRange {
    pub(super) fn normalized(self) -> Self {
        match self {
            Self::Integer { min, max } => Self::Integer {
                min: min.min(max),
                max: min.max(max),
            },
            Self::Float { min, max } => {
                let min = if min.is_nan() {
                    f64::MIN
                } else {
                    min.clamp(f64::MIN, f64::MAX)
                };
                let max = if max.is_nan() {
                    f64::MAX
                } else {
                    max.clamp(f64::MIN, f64::MAX)
                };
                Self::Float {
                    min: min.min(max),
                    max: min.max(max),
                }
            }
        }
    }

    pub(super) fn zero(self) -> UiValue {
        match self {
            Self::Integer { min, max } => UiValue::I64(0.clamp(min, max)),
            Self::Float { min, max } => UiValue::F64(0.0_f64.clamp(min, max)),
        }
    }
}

impl DragNumber {
    fn semantics(&self, tree: &mut UiTree, id: NodeId, value: &UiValue) {
        let numeric = match (self.range, value) {
            (NumberRange::Integer { min, max }, UiValue::I64(value)) => {
                Some((*value as f64, min as f64, max as f64))
            }
            (NumberRange::Float { min, max }, UiValue::F64(value)) => Some((*value, min, max)),
            _ => None,
        };
        let mut node = tree.authored_semantics(id).cloned().unwrap_or_default();
        node.actions.insert(SemanticAction::SET_VALUE);
        node.actions.set(
            SemanticAction::INCREMENT | SemanticAction::DECREMENT,
            numeric.is_some(),
        );
        node.numeric = numeric.map(|(value, min, max)| SemanticsNumeric {
            value,
            min,
            max,
            step: self.step_size(),
        });
        let _ = tree
            .node_mut(id)
            .and_then(|mut target| target.set_semantics(Some(node)));
        tree.set_pseudo_state(id, PseudoState::INDETERMINATE, *value == UiValue::Null);
    }

    pub(super) fn show(&self, tree: &mut UiTree, id: NodeId) {
        if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
            let _ = tree
                .node_mut(id)
                .and_then(|mut node| node.set_text(self.label()));
            self.semantics(tree, id, &self.value);
        }
    }

    pub(super) fn label(&self) -> SmolStr {
        label(&self.value)
    }
    pub(super) fn coerce(&self, value: &UiValue) -> Option<UiValue> {
        use NumberRange::{Float, Integer};
        Some(match (self.range, value) {
            (Integer { min, max }, UiValue::I64(value)) => UiValue::I64((*value).clamp(min, max)),
            (Integer { min, max }, UiValue::F64(value)) if value.is_finite() => {
                UiValue::I64((value.round() as i64).clamp(min, max))
            }
            (Float { min, max }, UiValue::I64(value)) => {
                UiValue::F64((*value as f64).clamp(min, max))
            }
            (Float { min, max }, UiValue::F64(value)) if value.is_finite() => {
                UiValue::F64((*value).clamp(min, max))
            }
            _ => return None,
        })
    }

    fn parse(&self, text: &str) -> Result<UiValue, SmolStr> {
        let text = text.trim();
        match self.range {
            NumberRange::Integer { min, max } => {
                use std::num::IntErrorKind::{NegOverflow, PosOverflow};
                match text.parse::<i64>() {
                    Ok(value) if value < min => Err(format_smolstr!("Minimum is {min}.")),
                    Ok(value) if value > max => Err(format_smolstr!("Maximum is {max}.")),
                    Ok(value) => Ok(UiValue::I64(value)),
                    Err(error) if *error.kind() == NegOverflow => {
                        Err(format_smolstr!("Minimum is {min}."))
                    }
                    Err(error) if *error.kind() == PosOverflow => {
                        Err(format_smolstr!("Maximum is {max}."))
                    }
                    Err(_) => Err("Enter a valid integer.".into()),
                }
            }
            NumberRange::Float { min, max } => match text.parse::<f64>() {
                Ok(value) if value.is_finite() && value < min => {
                    Err(format_smolstr!("Minimum is {min}."))
                }
                Ok(value) if value.is_finite() && value > max => {
                    Err(format_smolstr!("Maximum is {max}."))
                }
                Ok(value) if value.is_finite() => Ok(UiValue::F64(value)),
                _ => Err("Enter a valid number.".into()),
            },
        }
    }

    fn scrub_delta(&self, delta: f64) -> f64 {
        let delta = delta
            * f64::from(if self.speed.is_finite() {
                self.speed
            } else {
                0.0
            });
        match self.range {
            NumberRange::Integer { .. } => delta.round(),
            NumberRange::Float { .. } => delta,
        }
    }

    fn step_size(&self) -> f64 {
        let speed = f64::from(self.speed.abs());
        if !speed.is_finite() || speed == 0.0 {
            return 0.0;
        }
        match self.range {
            NumberRange::Integer { .. } => speed.round().max(1.0),
            NumberRange::Float { .. } => speed,
        }
    }

    pub(super) fn step_value(&self, steps: i32) -> UiValue {
        if self.value == UiValue::Null {
            return UiValue::Null;
        }
        self.value_after_delta(&self.value, self.step_size() * f64::from(steps))
    }

    pub(super) fn scrub_value(&self, base: &UiValue, delta: f64) -> UiValue {
        self.value_after_delta(base, self.scrub_delta(delta))
    }

    fn value_after_delta(&self, base: &UiValue, increment: f64) -> UiValue {
        match (self.range, base) {
            (NumberRange::Integer { min, max }, UiValue::I64(base)) => {
                let value = i128::from(*base).saturating_add(increment as i128);
                UiValue::I64(value.clamp(i128::from(min), i128::from(max)) as i64)
            }
            (NumberRange::Float { min, max }, UiValue::F64(base)) => {
                UiValue::F64((base + increment).clamp(min, max))
            }
            _ => self.range.zero(),
        }
    }

    fn scrub_edit(&self, base: &UiValue, delta: f64) -> EditMode {
        if *base == UiValue::Null {
            EditMode::RelativeDelta(self.scrub_delta(delta))
        } else {
            EditMode::Absolute(self.scrub_value(base, delta))
        }
    }

    fn preview_scrub(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        base: &UiValue,
        delta: f64,
        previous: EditMode,
        source: ChangeSource,
    ) {
        let mode = self.scrub_edit(base, delta);
        if mode == previous {
            return;
        }
        if let EditMode::Absolute(value) = &mode {
            self.value = value.clone();
            self.show(tree, id);
        }
        emit(tree, id, self.path, mode, EditPhase::Live, source);
        control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
    }

    fn cancel_scrub(&mut self, tree: &mut UiTree, id: NodeId, base: UiValue, source: ChangeSource) {
        let mode = self.scrub_edit(&base, 0.0);
        self.value = base;
        if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
            self.show(tree, id);
            tree.node_mut(id)
                .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grab)))
                .unwrap_or_default();
        }
        emit(tree, id, self.path, mode, EditPhase::Cancel, source);
    }
}

fn scrub_motion(tree: &UiTree, dx: f32) -> f64 {
    let modifiers = tree.input_modifiers();
    let scale = match (modifiers.shift, modifiers.alt) {
        (true, false) => 0.1,
        (false, true) => 10.0,
        _ => 1.0,
    };
    f64::from(dx) * scale
}

fn start_number_typing(
    tree: &mut UiTree,
    id: NodeId,
    drafts: &mut std::collections::HashMap<NodeId, NumberDraft>,
) -> Option<NumberMode> {
    tree.set_text_editing(id, true);
    let edit = tree.text_edit(id).filter(|edit| edit.is_editing())?;
    let units = edit.draft().encode_utf16().count();
    drafts.entry(id).or_insert_with(|| NumberDraft {
        initial: edit.draft().into(),
        description: tree
            .authored_semantics(id)
            .and_then(|node| node.description.clone()),
        error: None,
        conflict: false,
        live: None,
    });
    let _ = tree.set_text_selection_utf16(id, [0, units]);
    tree.node_mut(id)
        .and_then(|mut node| node.set_cursor(Some(CursorIcon::Text)))
        .unwrap_or_default();
    Some(NumberMode::Type)
}

impl NumberDraft {
    fn parse(&self, number: &DragNumber, text: &str) -> Result<Option<UiValue>, SmolStr> {
        if text == "—" && self.initial == "—" {
            Ok(None)
        } else {
            number.parse(text).map(Some)
        }
    }

    fn update(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        number: &DragNumber,
        result: Result<Option<UiValue>, SmolStr>,
        source: ChangeSource,
        feedback: Option<NodeId>,
    ) {
        if let Ok(Some(value)) = &result
            && tree.is_text_editing(id)
            && !self.conflict
            && self
                .live
                .as_ref()
                .map_or(&number.value, |preview| &preview.requested)
                != value
        {
            if self.live.is_none() {
                emit(
                    tree,
                    id,
                    number.path,
                    EditMode::Absolute(number.value.clone()),
                    EditPhase::Begin,
                    source,
                );
            }
            self.live = Some(NumberPreview {
                requested: value.clone(),
                applied: None,
            });
            number.semantics(tree, id, value);
            emit(
                tree,
                id,
                number.path,
                EditMode::Absolute(value.clone()),
                EditPhase::Live,
                source,
            );
            control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
        }
        let error = result.err();
        if self.error != error {
            self.error = error;
            self.publish(tree, id, feedback);
        }
    }

    fn preview(&self) -> Option<&NumberPreview> {
        self.live.as_ref().filter(|_| !self.conflict)
    }

    fn publish(&self, tree: &mut UiTree, id: NodeId, label: Option<NodeId>) {
        let conflict = "Value changed externally. Press Enter to apply your edit or Escape to use the latest value.";
        let message = match (&self.error, self.conflict) {
            (Some(error), true) => Some(format_smolstr!("{error} {conflict}")),
            (None, true) => Some(conflict.into()),
            (error, false) => error.clone(),
        };
        tree.set_pseudo_state(id, PseudoState::INVALID, self.error.is_some());
        if let Some(label) =
            label.filter(|&label| matches!(tree.kind(label), Some(NodeKind::Text(_))))
        {
            let _ = tree
                .node_mut(label)
                .and_then(|mut node| node.set_text(message.as_deref().unwrap_or_default()));
        }
        if let Some(mut node) = tree.authored_semantics(id).cloned() {
            node.description = message.or_else(|| self.description.clone());
            let _ = tree
                .node_mut(id)
                .and_then(|mut target| target.set_semantics(Some(node)));
        }
    }

    fn close(mut self, tree: &mut UiTree, id: NodeId, label: Option<NodeId>) {
        self.error = None;
        self.conflict = false;
        self.publish(tree, id, label);
        if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
            tree.node_mut(id)
                .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grab)))
                .unwrap_or_default();
        }
    }
}

fn label(value: &UiValue) -> SmolStr {
    match value {
        UiValue::I64(value) => format_smolstr!("{value}"),
        UiValue::F64(value) => format_smolstr!("{value}"),
        UiValue::Null => "—".into(),
        _ => SmolStr::default(),
    }
}
