use fret_core::behaviors::Interaction;
use fret_core::input::{
    ControlKeys, CursorIcon, KeyStroke, Modifiers, PointerCapture, PointerLockCursor,
};
use fret_core::layout::Length;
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
    Integer {
        min: i64,
        max: i64,
    },
    /// An integer range with either endpoint omitted.
    IntegerBounds {
        min: Option<i64>,
        max: Option<i64>,
    },
    /// Nonfinite endpoints are treated as omitted.
    Float {
        min: f64,
        max: f64,
    },
}

pub(super) const NUMBER_KEYS: ControlKeys = ControlKeys::VERTICAL
    .union(ControlKeys::PAGE)
    .union(ControlKeys::EDGES)
    .union(ControlKeys::ALT_UP)
    .union(ControlKeys::ALT_DOWN);

const MAX_NUMBER_EXPRESSION_BYTES: usize = 512;

#[derive(Debug)]
pub struct DragNumber {
    /// The committed display value. Use `UiValue::Null` for mixed host-owned values.
    pub value: UiValue,
    pub range: NumberRange,
    pub speed: f32,
    pub path: Option<PathId>,
    pub format: NumberFormat,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NumberFormat {
    pub precision: Option<u8>,
    pub unit: Option<SmolStr>,
    pub step: Option<f64>,
}

#[derive(Debug, Default)]
pub(super) struct NumberInteraction {
    pub(super) fine_step: Option<(SeatId, i8)>,
    pub(super) fill: Option<NodeId>,
    pub(super) hide_scrub_cursor: bool,
    relative_scrub: bool,
}

impl NumberInteraction {
    fn arrow_value(
        &mut self,
        number: &DragNumber,
        scale: f64,
        direction: i8,
        seat: SeatId,
    ) -> UiValue {
        let previous = self.fine_step.take();
        let step = number.step_size();
        if scale == 0.1 && (1.0..10.0).contains(&step) && matches!(number.value, UiValue::I64(_)) {
            let increment = (step as i8) * direction;
            let previous =
                previous.filter(|&(owner, tenths)| owner == seat && tenths.signum() == direction);
            let tenths = previous.map_or(0, |(_, tenths)| tenths) + increment;
            if tenths.abs() < 10 {
                self.fine_step = Some((seat, tenths));
                return number.value.clone();
            }
            return number.value_after_delta(&number.value, f64::from(tenths / 10));
        }
        number.step_value(scale * f64::from(direction))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NumberFeedback {
    InvalidInteger,
    InvalidNumber,
    Minimum(UiValue),
    Maximum(UiValue),
    Conflict,
}

impl std::fmt::Display for NumberFeedback {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInteger => out.write_str("Enter a valid integer."),
            Self::InvalidNumber => out.write_str("Enter a valid number."),
            Self::Minimum(minimum) => write!(out, "Minimum is {}.", label(minimum)),
            Self::Maximum(maximum) => write!(out, "Maximum is {}.", label(maximum)),
            Self::Conflict => out.write_str("Value changed externally. Press Enter to apply your edit or Escape to use the latest value."),
        }
    }
}

#[derive(Debug)]
pub(super) enum NumberMode {
    Press {
        pointer: PointerId,
        hit: NodeId,
        travel: [f64; 2],
    },
    Scrub {
        pointer: PointerId,
        scrub: NumberScrub,
    },
    Type,
}

#[derive(Debug)]
pub(super) struct NumberScrub {
    base: UiValue,
    delta: f64,
    relative: bool,
}

#[derive(Debug)]
pub(super) struct NumberDraft {
    initial: SmolStr,
    description: Option<SmolStr>,
    error: Option<NumberFeedback>,
    conflict: bool,
    live: Option<NumberPreview>,
}

#[derive(Debug)]
struct NumberPreview {
    requested: UiValue,
    applied: Option<UiValue>,
}

impl Widgets {
    /// Publishes scrub deltas for targets that resolve a shared gesture against their own baselines.
    #[must_use]
    pub(crate) fn set_number_relative_scrub(
        &mut self,
        tree: &UiTree,
        id: NodeId,
        relative: bool,
    ) -> bool {
        if !self.owns_tree(tree) || tree.kind(id).is_none() {
            return false;
        }
        let Some(Control::Number(_, interaction)) = self.controls.get_mut(&id) else {
            return false;
        };
        interaction.relative_scrub = relative;
        true
    }

    /// Exposes the current draft feedback for localization or custom presentation.
    pub fn number_feedback(&self, id: NodeId) -> impl Iterator<Item = &NumberFeedback> {
        static CONFLICT: NumberFeedback = NumberFeedback::Conflict;
        self.number_drafts.get(&id).into_iter().flat_map(|draft| {
            draft
                .error
                .iter()
                .chain(draft.conflict.then_some(&CONFLICT))
        })
    }

    pub(super) fn step_number(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        increment: i32,
        source: ChangeSource,
        seat: SeatId,
    ) -> bool {
        if tree.is_text_editing(id)
            || !tree.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        let Some(Control::Number(number, interaction)) = self.controls.get_mut(&id) else {
            return false;
        };
        interaction.fine_step = None;
        let next = number.step_value(f64::from(increment));
        if next == number.value {
            return false;
        }
        number.value = next;
        number.show(tree, id, interaction.fill);
        emit(
            tree,
            id,
            number.path,
            EditMode::Absolute(number.value.clone()),
            EditPhase::Commit,
            source,
        );
        control_cue(tree, id, CueTrigger::ValueChange, source, seat);
        true
    }

    /// Applies a step or endpoint key claimed by the focused spin button.
    pub(super) fn number_key(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        id: NodeId,
        stroke: &KeyStroke,
        seat: SeatId,
    ) -> bool {
        use KeyCode::{Arrow, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Up};
        let modifiers = stroke.modifiers;
        if modifiers.ctrl
            || modifiers.meta
            || modifiers.alt && !matches!(stroke.key, Arrow(Up | Down))
            || tree.focused_for_seat(seat) != Some(id)
            || !matches!(tree.kind(id), Some(NodeKind::Text(_)))
            || tree.is_text_editing(id)
            || self.number_drafts.contains_key(&id)
            || self.number.as_ref().is_some_and(|(node, _)| *node == id)
            || !tree.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        let Some(Control::Number(number, interaction)) = self.controls.get_mut(&id) else {
            return false;
        };
        if !matches!(stroke.key, Arrow(Up | Down)) {
            interaction.fine_step = None;
        }
        let value = match stroke.key {
            Arrow(Up | Down) => {
                let direction = if stroke.key == Arrow(Up) { 1 } else { -1 };
                Some(interaction.arrow_value(number, precision_scale(modifiers), direction, seat))
            }
            PageUp => Some(number.step_value(10.0)),
            PageDown => Some(number.step_value(-10.0)),
            Home | End => number.range.endpoint(stroke.key == End),
            _ => return false,
        };
        if let Some(value) = value.filter(|value| *value != number.value) {
            let source = tree.active_input_device_for_seat(seat).source();
            number.value = value;
            number.show(tree, id, interaction.fill);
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
        let mode = self
            .number
            .take_if(|(node, _)| *node == id)
            .map(|(_, mode)| mode);
        match &mode {
            Some(NumberMode::Scrub { pointer, .. }) => {
                let _ = tree.release_pointer_capture(*pointer, id);
            }
            Some(NumberMode::Press { pointer, hit, .. }) => {
                let _ = tree.release_pointer_capture(*pointer, *hit);
            }
            Some(NumberMode::Type) | None => {}
        }
        let draft = self.number_drafts.remove(&id);
        let Some(Control::Number(number, interaction)) = self.controls.get_mut(&id) else {
            return;
        };
        interaction.fine_step = None;
        if let Some(NumberMode::Scrub { scrub, .. }) = mode {
            number.cancel_scrub(tree, id, scrub, source, interaction.fill);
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
                number.show(tree, id, interaction.fill);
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
            let captured = |pointer, target| {
                tree.pointer_capture(pointer)
                    .is_some_and(|capture| capture.target == target)
            };
            if !matches!(tree.kind(*id), Some(NodeKind::Text(_))) {
                tree.suspend_input(*id);
                self.cancel_number(tree, *id, ChangeSource::Programmatic);
            } else if matches!(mode, NumberMode::Press { pointer, hit, .. } if !captured(*pointer, *hit))
                || matches!(mode, NumberMode::Scrub { pointer, .. } if !captured(*pointer, *id))
            {
                self.cancel_number(tree, *id, ChangeSource::Programmatic);
            }
        }
    }

    pub(super) fn update_number_semantics(&self, tree: &mut UiTree, id: NodeId) {
        if let Some(Control::Number(number, interaction)) = self.controls.get(&id) {
            let value = self
                .number_drafts
                .get(&id)
                .and_then(NumberDraft::preview)
                .and_then(|preview| {
                    number.coerce(preview.applied.as_ref().unwrap_or(&preview.requested))
                });
            number.present_value(
                tree,
                id,
                value.as_ref().unwrap_or(&number.value),
                interaction.fill,
            );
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
        let Some(Control::Number(number, interaction)) = self.controls.get_mut(&id) else {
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
        if number.value != display {
            interaction.fine_step = None;
        }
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
                number.present_value(tree, id, &number.value, interaction.fill);
                draft.conflict = true;
                draft.publish(tree, id, self.number_feedback.get(&id).copied());
            }
        } else {
            number.value = display;
            number.show(tree, id, interaction.fill);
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
        let Some(Control::Number(number, interaction)) = self.controls.get(&id) else {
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
                number.present_value(tree, id, &display, interaction.fill);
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
        let active = self.number.take().and_then(|(id, mode)| {
            let Some(Control::Number(number, interaction)) = self.controls.get_mut(&id) else {
                if let NumberMode::Scrub { pointer, .. } = mode {
                    let _ = tree.release_pointer_capture(pointer, id);
                }
                return None;
            };
            Some((id, mode, number, interaction))
        });
        if let Some((id, mode, number, interaction)) = active {
            let read_only = tree
                .semantic_flags(id)
                .contains(fret_core::semantics::SemanticsFlags::READ_ONLY);
            let next = match mode {
                NumberMode::Press { .. } if read_only => None,
                NumberMode::Press {
                    pointer,
                    hit,
                    mut travel,
                } => {
                    let capture = tree.pointer_capture(pointer);
                    if matches!(event, PointerUp { id, button: PointerButton::Primary, .. } if *id == pointer)
                    {
                        if activation == Some(hit)
                            && (hit == id || tree.set_focus_in(tree.interaction_root(id), id))
                        {
                            response.consumed = true;
                            start_number_typing(tree, id, &mut self.number_drafts)
                        } else {
                            None
                        }
                    } else if !capture.is_some_and(|capture| capture.target == hit) {
                        None
                    } else if let PointerMove {
                        id: moving,
                        delta: step,
                        ..
                    } = event
                        && *moving == pointer
                    {
                        let previous = travel;
                        let step = step.map(|step| {
                            if step.is_finite() {
                                f64::from(step)
                            } else {
                                0.0
                            }
                        });
                        for (acc, step) in travel.iter_mut().zip(step) {
                            *acc += step;
                        }
                        let distance = travel[0].hypot(travel[1]);
                        let slop = f64::from(tree.gesture_slop(pointer));
                        let locked = !self.number_drafts.contains_key(&id)
                            && distance > 0.0
                            && distance >= slop
                            && tree.capture_controller_edit_pointer_with_cursor(
                                PointerCapture {
                                    id: pointer,
                                    button: PointerButton::Primary,
                                    target: id,
                                    pointer_lock: pointer == PointerId::Mouse,
                                    cancel_on_escape: true,
                                },
                                if interaction.hide_scrub_cursor {
                                    PointerLockCursor::Hidden
                                } else {
                                    PointerLockCursor::Visible
                                },
                            );
                        if locked {
                            interaction.fine_step = None;
                            let mut scrub = NumberScrub {
                                base: number.value.clone(),
                                delta: 0.0,
                                relative: interaction.relative_scrub,
                            };
                            let begin = number.scrub_edit(&scrub);
                            emit(
                                tree,
                                id,
                                number.path,
                                begin.clone(),
                                EditPhase::Begin,
                                source,
                            );
                            if distance > slop {
                                scrub.delta = scrub_crossing_remainder(previous, step, slop)
                                    * precision_scale(tree.input_modifiers());
                                number.preview_scrub(
                                    tree,
                                    id,
                                    &scrub,
                                    begin,
                                    source,
                                    interaction.fill,
                                );
                            }
                            Some(NumberMode::Scrub { pointer, scrub })
                        } else {
                            Some(NumberMode::Press {
                                pointer,
                                hit,
                                travel,
                            })
                        }
                    } else {
                        Some(NumberMode::Press {
                            pointer,
                            hit,
                            travel,
                        })
                    }
                }
                NumberMode::Scrub { pointer, mut scrub } => {
                    let release = matches!(event, PointerUp { id, button: PointerButton::Primary, .. } if *id == pointer)
                        && target == Some(id);
                    if release
                        || !tree
                            .pointer_capture(pointer)
                            .is_some_and(|capture| capture.target == id)
                    {
                        let _ = tree.release_pointer_capture(pointer, id);
                        if release && !read_only {
                            let mode = number.scrub_edit(&scrub);
                            emit(
                                tree,
                                id,
                                number.path,
                                mode,
                                EditPhase::Commit,
                                pointer.source(),
                            );
                        } else {
                            number.cancel_scrub(
                                tree,
                                id,
                                scrub,
                                pointer.source(),
                                interaction.fill,
                            );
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
                            let previous = number.scrub_edit(&scrub);
                            scrub.delta += f64::from(*dx) * precision_scale(tree.input_modifiers());
                            number.preview_scrub(
                                tree,
                                id,
                                &scrub,
                                previous,
                                pointer.source(),
                                interaction.fill,
                            );
                        }
                        Some(NumberMode::Scrub { pointer, scrub })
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
            && let Some(hit) = target
            && let id = match self.targets.get(&hit) {
                Some(super::Target::NumberHandle(id)) => *id,
                _ => hit,
            }
            && let Some(Control::Number(_, interaction)) = self.controls.get_mut(&id)
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
            && tree.can_interact_in(tree.interaction_root(id), id, Interaction::Edit)
            && tree
                .pointer_capture(*pointer)
                .is_some_and(|capture| capture.target == hit)
        {
            interaction.fine_step = None;
            self.number = Some((
                id,
                NumberMode::Press {
                    pointer: *pointer,
                    hit,
                    travel: [0.0; 2],
                },
            ));
        } else if let Some(id) = activation.filter(|&id| Some(id) != finished)
            && let Some(Control::Number(_, interaction)) = self.controls.get_mut(&id)
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
        {
            interaction.fine_step = None;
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
        if let Some(Control::Number(number, interaction)) = self.controls.get(&id)
            && let Some(draft) = self.number_drafts.get_mut(&id)
            && let Some(NodeKind::Text(text)) = tree.kind(id)
        {
            let result = draft.parse(number, text);
            let feedback = self.number_feedback.get(&id).copied();
            if let Some(value) = draft.update(tree, id, number, result, source, feedback) {
                number.present_value(tree, id, value, interaction.fill);
            }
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
                    && matches!(event, InputEvent::KeyDown { stroke, .. } if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut()));
        let Some(Control::Number(number, interaction)) = self.controls.get_mut(&id) else {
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
                number.show(tree, id, interaction.fill);
                None
            }
            result => {
                if !in_edit && !confirm && result.is_err() && draft.live.take().is_some() {
                    emit(
                        tree,
                        id,
                        number.path,
                        EditMode::Absolute(number.value.clone()),
                        EditPhase::Cancel,
                        source,
                    );
                    number.present_value(tree, id, &number.value, interaction.fill);
                }
                if let Some(value) = draft.update(tree, id, number, result, source, feedback) {
                    number.present_value(tree, id, value, interaction.fill);
                }
                if !in_edit && confirm {
                    tree.set_text_editing(id, true);
                    if let Some(selection) = selection {
                        let _ = tree.set_text_selection_utf16(id, selection);
                    }
                }
                if tree.is_text_editing(id) {
                    Some(NumberMode::Type)
                } else {
                    set_scrub_cursor(tree, id);
                    None
                }
            }
        }
    }
}

enum NumberLimits {
    Integer { min: i64, max: i64 },
    Float { min: f64, max: f64 },
}

impl NumberRange {
    /// Constructs an integer range with optional endpoints.
    pub fn integer(min: Option<i64>, max: Option<i64>) -> Self {
        match (min, max) {
            (Some(min), Some(max)) => Self::Integer { min, max },
            _ => Self::IntegerBounds { min, max },
        }
    }

    /// Constructs a float range with optional finite endpoints.
    pub fn float(min: Option<f64>, max: Option<f64>) -> Self {
        Self::Float {
            min: min.unwrap_or(f64::NEG_INFINITY),
            max: max.unwrap_or(f64::INFINITY),
        }
    }

    pub(super) fn normalized(self) -> Self {
        match self {
            Self::Integer { min, max }
            | Self::IntegerBounds {
                min: Some(min),
                max: Some(max),
            } => Self::Integer {
                min: min.min(max),
                max: min.max(max),
            },
            Self::Float { min, max } if min.is_finite() && max.is_finite() && min > max => {
                Self::Float { min: max, max: min }
            }
            Self::Float { min, max } => Self::float(
                min.is_finite().then_some(min),
                max.is_finite().then_some(max),
            ),
            _ => self,
        }
    }

    fn endpoint(self, upper: bool) -> Option<UiValue> {
        match self {
            Self::Integer { min, max } => Some(UiValue::I64(if upper { max } else { min })),
            Self::IntegerBounds { min, max } => (if upper { max } else { min }).map(UiValue::I64),
            Self::Float { min, max } => {
                let value = if upper { max } else { min };
                value.is_finite().then_some(UiValue::F64(value))
            }
        }
    }

    fn fill_fraction(self, value: &UiValue) -> f64 {
        let fraction = match (self, value) {
            (Self::Integer { min, max }, UiValue::I64(value)) if min < max => {
                let offset = i128::from(*value) - i128::from(min);
                let span = i128::from(max) - i128::from(min);
                offset as f64 / span as f64
            }
            (Self::Float { min, max }, UiValue::F64(value))
                if min.is_finite() && max.is_finite() && min < max && value.is_finite() =>
            {
                let span = max - min;
                if span.is_finite() {
                    (*value - min) / span
                } else {
                    (*value / 2.0 - min / 2.0) / (max / 2.0 - min / 2.0)
                }
            }
            _ => 0.0,
        };
        fraction.clamp(0.0, 1.0)
    }

    // Clamp values and project numeric semantics within the scalar type's finite domain.
    fn limits(self) -> NumberLimits {
        match self {
            Self::Integer { min, max } => NumberLimits::Integer { min, max },
            Self::IntegerBounds { min, max } => NumberLimits::Integer {
                min: min.unwrap_or(i64::MIN),
                max: max.unwrap_or(i64::MAX),
            },
            Self::Float { min, max } => NumberLimits::Float {
                min: min.max(f64::MIN),
                max: max.min(f64::MAX),
            },
        }
    }

    pub(super) fn zero(self) -> UiValue {
        match self.limits() {
            NumberLimits::Integer { min, max } => UiValue::I64(0.clamp(min, max)),
            NumberLimits::Float { min, max } => UiValue::F64(0.0_f64.clamp(min, max)),
        }
    }
}

impl DragNumber {
    fn present_value(&self, tree: &mut UiTree, id: NodeId, value: &UiValue, fill: Option<NodeId>) {
        if let Some(fill) = fill {
            let width = Length::Percent((self.range.fill_fraction(value) * 100.0) as f32);
            let _ = tree
                .node_mut(fill)
                .and_then(|mut node| node.edit_style(|style| style.width = width));
        }
        let numeric = match (self.range.limits(), value) {
            (NumberLimits::Integer { min, max }, UiValue::I64(value)) => {
                Some((*value as f64, min as f64, max as f64))
            }
            (NumberLimits::Float { min, max }, UiValue::F64(value)) => Some((*value, min, max)),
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

    pub(super) fn show(&self, tree: &mut UiTree, id: NodeId, fill: Option<NodeId>) {
        if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
            let _ = tree
                .node_mut(id)
                .and_then(|mut node| node.set_text(self.label()));
            self.present_value(tree, id, &self.value, fill);
        }
    }

    pub(super) fn label(&self) -> SmolStr {
        let display = match (&self.value, self.format.precision) {
            (UiValue::F64(value), Some(precision)) => {
                let precision = usize::from(precision.min(20));
                format_smolstr!("{value:.precision$}")
            }
            _ => label(&self.value),
        };
        match self.format.unit.as_deref() {
            Some(unit) if self.value != UiValue::Null && !unit.is_empty() => {
                format_smolstr!("{display} {unit}")
            }
            _ => display,
        }
    }
    pub(super) fn coerce(&self, value: &UiValue) -> Option<UiValue> {
        use NumberLimits::{Float, Integer};
        Some(match (self.range.limits(), value) {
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

    fn parse(&self, text: &str) -> Result<UiValue, NumberFeedback> {
        if text.len() > MAX_NUMBER_EXPRESSION_BYTES {
            return Err(match self.range {
                NumberRange::Float { .. } => NumberFeedback::InvalidNumber,
                _ => NumberFeedback::InvalidInteger,
            });
        }
        let text = text.trim();
        let text = self
            .format
            .unit
            .as_deref()
            .and_then(|unit| text.strip_suffix(unit))
            .map_or(text, str::trim_end);
        match self.range.limits() {
            NumberLimits::Integer { min, max } => {
                let Some(ArithmeticValue::Integer(Fraction {
                    numerator,
                    denominator: 1,
                })) = Arithmetic::evaluate(text, true)
                else {
                    return Err(NumberFeedback::InvalidInteger);
                };
                if numerator < i128::from(min) {
                    Err(NumberFeedback::Minimum(UiValue::I64(min)))
                } else if numerator > i128::from(max) {
                    Err(NumberFeedback::Maximum(UiValue::I64(max)))
                } else {
                    Ok(UiValue::I64(numerator as i64))
                }
            }
            NumberLimits::Float { min, max } => {
                let Some(ArithmeticValue::Float(value)) = Arithmetic::evaluate(text, false) else {
                    return Err(NumberFeedback::InvalidNumber);
                };
                if value < min {
                    Err(NumberFeedback::Minimum(UiValue::F64(min)))
                } else if value > max {
                    Err(NumberFeedback::Maximum(UiValue::F64(max)))
                } else {
                    Ok(UiValue::F64(value))
                }
            }
        }
    }

    fn scrub_delta(&self, delta: f64) -> f64 {
        delta
            * f64::from(if self.speed.is_finite() {
                self.speed
            } else {
                0.0
            })
    }

    fn step_size(&self) -> f64 {
        let speed = self
            .format
            .step
            .unwrap_or_else(|| f64::from(self.speed.abs()));
        if !speed.is_finite() || speed == 0.0 {
            return 0.0;
        }
        match self.range {
            NumberRange::Float { .. } => speed,
            _ => speed.round().max(1.0),
        }
    }

    pub(super) fn step_value(&self, steps: f64) -> UiValue {
        if self.value == UiValue::Null {
            return UiValue::Null;
        }
        self.value_after_delta(&self.value, self.step_size() * steps)
    }

    pub(super) fn scrub_value(&self, base: &UiValue, delta: f64) -> UiValue {
        self.value_after_delta(base, self.scrub_delta(delta))
    }

    fn value_after_delta(&self, base: &UiValue, increment: f64) -> UiValue {
        match (self.range.limits(), base) {
            (NumberLimits::Integer { min, max }, UiValue::I64(base)) => {
                let value = i128::from(*base).saturating_add(increment.round() as i128);
                UiValue::I64(value.clamp(i128::from(min), i128::from(max)) as i64)
            }
            (NumberLimits::Float { min, max }, UiValue::F64(base)) => {
                UiValue::F64((base + increment).clamp(min, max))
            }
            _ => self.range.zero(),
        }
    }

    fn scrub_edit(&self, scrub: &NumberScrub) -> EditMode {
        if scrub.relative || scrub.base == UiValue::Null {
            let delta = self.scrub_delta(scrub.delta);
            EditMode::RelativeDelta(match self.range {
                NumberRange::Float { .. } => delta,
                _ => delta.round(),
            })
        } else if scrub.delta == 0.0 {
            EditMode::Absolute(scrub.base.clone())
        } else {
            EditMode::Absolute(self.scrub_value(&scrub.base, scrub.delta))
        }
    }

    fn preview_scrub(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        scrub: &NumberScrub,
        previous: EditMode,
        source: ChangeSource,
        fill: Option<NodeId>,
    ) {
        let mode = self.scrub_edit(scrub);
        if mode == previous {
            return;
        }
        if scrub.base != UiValue::Null {
            let value = self.scrub_value(&scrub.base, scrub.delta);
            if value != self.value {
                self.value = value;
                self.show(tree, id, fill);
            }
        }
        emit(tree, id, self.path, mode, EditPhase::Live, source);
        control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
    }

    fn cancel_scrub(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        mut scrub: NumberScrub,
        source: ChangeSource,
        fill: Option<NodeId>,
    ) {
        scrub.delta = 0.0;
        let mode = self.scrub_edit(&scrub);
        self.value = scrub.base;
        self.show(tree, id, fill);
        emit(tree, id, self.path, mode, EditPhase::Cancel, source);
    }
}

/// Horizontal travel after the current motion segment exits the circular gesture slop.
fn scrub_crossing_remainder([x, y]: [f64; 2], [dx, dy]: [f64; 2], slop: f64) -> f64 {
    let step_length_squared = dx * dx + dy * dy;
    let inside = slop * slop - x * x - y * y;
    if step_length_squared == 0.0 || inside < 0.0 {
        return dx;
    }
    let dot = x * dx + y * dy;
    let intersection =
        ((dot * dot + step_length_squared * inside).sqrt() - dot) / step_length_squared;
    dx * (1.0 - intersection.clamp(0.0, 1.0))
}

fn precision_scale(modifiers: Modifiers) -> f64 {
    match (modifiers.shift, modifiers.alt) {
        (true, false) => 0.1,
        (false, true) => 10.0,
        _ => 1.0,
    }
}

pub(super) fn set_scrub_cursor(tree: &mut UiTree, id: NodeId) {
    let cursor = tree
        .style(id)
        .filter(|style| style.cursor.is_none())
        .map(|_| CursorIcon::EwResize);
    let _ = tree
        .node_mut(id)
        .and_then(|mut node| node.set_cursor(cursor));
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
    fn parse(&self, number: &DragNumber, text: &str) -> Result<Option<UiValue>, NumberFeedback> {
        if text == self.initial && (self.live.is_none() || text == "—") {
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
        result: Result<Option<UiValue>, NumberFeedback>,
        source: ChangeSource,
        feedback: Option<NodeId>,
    ) -> Option<&UiValue> {
        let live_changed = if let Ok(Some(value)) = &result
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
            emit(
                tree,
                id,
                number.path,
                EditMode::Absolute(value.clone()),
                EditPhase::Live,
                source,
            );
            control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
            true
        } else {
            false
        };
        let error = result.err();
        if self.error != error {
            self.error = error;
            self.publish(tree, id, feedback);
        }
        self.live
            .as_ref()
            .filter(|_| live_changed)
            .map(|preview| &preview.requested)
    }

    fn preview(&self) -> Option<&NumberPreview> {
        self.live.as_ref().filter(|_| !self.conflict)
    }

    fn publish(&self, tree: &mut UiTree, id: NodeId, label: Option<NodeId>) {
        let conflict = NumberFeedback::Conflict;
        let message = match (&self.error, self.conflict) {
            (Some(error), true) => Some(format_smolstr!("{error} {conflict}")),
            (None, true) => Some(format_smolstr!("{conflict}")),
            (error, false) => error.as_ref().map(|error| format_smolstr!("{error}")),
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
            set_scrub_cursor(tree, id);
        }
    }
}

struct Arithmetic<'a> {
    rest: &'a str,
    integer: bool,
}

impl<'a> Arithmetic<'a> {
    fn evaluate(text: &'a str, integer: bool) -> Option<ArithmeticValue> {
        const MAX_DEPTH: u8 = 32;
        let mut parser = Self {
            rest: text,
            integer,
        };
        let value = parser.expression(0, MAX_DEPTH)?;
        parser.rest.is_empty().then_some(value)
    }

    fn expression(&mut self, min_precedence: u8, budget: u8) -> Option<ArithmeticValue> {
        let budget = budget.checked_sub(1)?;
        let mut value = match self.rest.as_bytes().first().copied()? {
            sign @ (b'+' | b'-') => {
                self.rest = self.rest[1..].trim_start();
                let value = self.expression(3, budget)?;
                if sign == b'-' { value.negate()? } else { value }
            }
            b'(' => {
                self.rest = self.rest[1..].trim_start();
                let value = self.expression(0, budget)?;
                self.rest = self.rest.strip_prefix(')')?.trim_start();
                value
            }
            _ => self.literal()?,
        };
        while let Some(op) = self.rest.as_bytes().first().copied() {
            let precedence = match op {
                b'+' | b'-' => 1,
                b'*' | b'/' => 2,
                _ => break,
            };
            if precedence < min_precedence {
                break;
            }
            self.rest = self.rest[1..].trim_start();
            let rhs = self.expression(precedence + 1, budget)?;
            value = value.apply(op, rhs)?;
        }
        Some(value)
    }

    fn literal(&mut self) -> Option<ArithmeticValue> {
        let digits = |text: &'a str| text.trim_start_matches(|ch: char| ch.is_ascii_digit());
        let whole = digits(self.rest);
        let mut tail = whole.strip_prefix('.').map_or(whole, digits);
        if let Some(exp) = tail.strip_prefix(['e', 'E']) {
            tail = digits(exp.strip_prefix(['+', '-']).unwrap_or(exp));
        }
        let literal = &self.rest[..self.rest.len() - tail.len()];
        self.rest = tail.trim_start();
        if self.integer {
            Fraction::parse(literal).map(ArithmeticValue::Integer)
        } else {
            let value: f64 = literal.parse().ok()?;
            value.is_finite().then_some(ArithmeticValue::Float(value))
        }
    }
}

enum ArithmeticValue {
    Integer(Fraction),
    Float(f64),
}

impl ArithmeticValue {
    fn negate(self) -> Option<Self> {
        Some(match self {
            Self::Integer(mut value) => {
                value.numerator = value.numerator.checked_neg()?;
                Self::Integer(value)
            }
            Self::Float(value) => Self::Float(-value),
        })
    }

    fn apply(self, op: u8, rhs: Self) -> Option<Self> {
        match (self, rhs) {
            (Self::Integer(left), Self::Integer(right)) => left.apply(op, right).map(Self::Integer),
            (Self::Float(left), Self::Float(right)) => {
                let result = match op {
                    b'+' => left + right,
                    b'-' => left - right,
                    b'*' => left * right,
                    b'/' if right != 0.0 => left / right,
                    _ => return None,
                };
                result.is_finite().then_some(Self::Float(result))
            }
            _ => None,
        }
    }
}

// Integer controls retain exact i64 values even when an intermediate value is fractional.
struct Fraction {
    numerator: i128,
    denominator: i128,
}

impl Fraction {
    fn parse(literal: &str) -> Option<Self> {
        let (whole, digits) = literal.split_once('.').unwrap_or((literal, ""));
        if whole.is_empty() && digits.is_empty() {
            return None;
        }
        let digits = digits.trim_end_matches('0');
        let whole = if whole.is_empty() {
            0i128
        } else {
            whole.parse().ok()?
        };
        let fraction = if digits.is_empty() {
            0
        } else {
            digits.parse().ok()?
        };
        let denominator = 10i128.checked_pow(digits.len() as u32)?;
        Self::reduce(
            whole.checked_mul(denominator)?.checked_add(fraction)?,
            denominator,
        )
    }

    fn apply(self, op: u8, rhs: Self) -> Option<Self> {
        let (numerator, denominator) = match op {
            b'+' | b'-' => {
                let left = self.numerator.checked_mul(rhs.denominator)?;
                let right = rhs.numerator.checked_mul(self.denominator)?;
                let numerator = if op == b'+' {
                    left.checked_add(right)?
                } else {
                    left.checked_sub(right)?
                };
                (numerator, self.denominator.checked_mul(rhs.denominator)?)
            }
            b'*' => (
                self.numerator.checked_mul(rhs.numerator)?,
                self.denominator.checked_mul(rhs.denominator)?,
            ),
            b'/' => (
                self.numerator.checked_mul(rhs.denominator)?,
                self.denominator.checked_mul(rhs.numerator)?,
            ),
            _ => return None,
        };
        Self::reduce(numerator, denominator)
    }

    fn reduce(mut numerator: i128, mut denominator: i128) -> Option<Self> {
        if denominator == 0 {
            return None;
        }
        if denominator < 0 {
            numerator = numerator.checked_neg()?;
            denominator = denominator.checked_neg()?;
        }
        let (mut divisor, mut remainder) = (denominator, numerator.rem_euclid(denominator));
        while remainder != 0 {
            (divisor, remainder) = (remainder, divisor % remainder);
        }
        Some(Self {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
        })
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
