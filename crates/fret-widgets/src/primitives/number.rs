use fret_core::input::{CursorIcon, PointerCapture};
use fret_core::semantics::{SemanticsActions as SemanticAction, SemanticsNumeric};
use fret_core::{
    ChangeSource, CueTrigger, EditPhase, InputEvent, InputResponse, NavDirection, NodeId, NodeKind,
    PathId, PointerButton, PointerId, SeatId, UiTree, UiValue,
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
    pub value: UiValue,
    pub range: NumberRange,
    pub speed: f32,
    pub path: Option<PathId>,
}

#[derive(Debug)]
pub(super) enum NumberMode {
    Press {
        pointer: PointerId,
        delta: [f64; 2],
    },
    Scrub {
        pointer: PointerId,
        base: UiValue,
        delta: f64,
    },
    Type {
        base: UiValue,
    },
}

impl Widgets {
    pub(super) fn cancel_number(&mut self, tree: &mut UiTree, id: NodeId) {
        if self.number.as_ref().is_some_and(|(node, _)| *node == id) {
            let Some((_, mode)) = self.number.take() else {
                return;
            };
            let base = match mode {
                NumberMode::Press { .. } => return,
                NumberMode::Scrub { base, .. } | NumberMode::Type { base } => base,
            };
            if let Some(Control::Number(number)) = self.controls.get_mut(&id) {
                if matches!(tree.kind(id), Some(NodeKind::Text(_))) {
                    finish_number(tree, id, number, None, base, ChangeSource::Programmatic);
                } else {
                    number.value = base;
                    emit(
                        tree,
                        id,
                        number.path,
                        number.value.clone(),
                        EditPhase::Cancel,
                        ChangeSource::Programmatic,
                    );
                }
            }
        }
    }

    pub(super) fn cancel_interrupted_number(&mut self, tree: &mut UiTree) {
        if let Some((id, mode)) = self.number.as_ref() {
            let captured = |pointer| {
                tree.pointer_capture(pointer)
                    .is_some_and(|capture| capture.target == *id)
            };
            if !matches!(tree.kind(*id), Some(NodeKind::Text(_))) {
                tree.suspend_input(*id);
                self.cancel_number(tree, *id);
            } else if matches!(mode, NumberMode::Press { pointer, .. } | NumberMode::Scrub { pointer, .. } if !captured(*pointer))
            {
                self.cancel_number(tree, *id);
            }
        }
    }

    pub(super) fn update_number_semantics(&self, tree: &mut UiTree, id: NodeId) {
        if let Some(Control::Number(number)) = self.controls.get(&id) {
            number.semantics(tree, id);
        }
    }

    pub(super) fn update_number(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        target: Option<NodeId>,
        activation: Option<NodeId>,
        composing: bool,
        response: &mut InputResponse,
    ) {
        use InputEvent::*;
        let source = event_source(tree, event);
        let mut finished = None;
        if let Some((id, mode)) = self.number.take()
            && let Some(Control::Number(number)) = self.controls.get_mut(&id)
        {
            let next = match mode {
                NumberMode::Press { pointer, mut delta } => {
                    let capture = tree.pointer_capture(pointer);
                    if matches!(event, PointerUp { id, button: PointerButton::Primary, .. } if *id == pointer)
                    {
                        if activation == Some(id) {
                            response.consumed = true;
                            Some(start_number_typing(tree, id, number, source))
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
                        for (acc, step) in delta.iter_mut().zip(step) {
                            if step.is_finite() {
                                *acc += f64::from(*step);
                            }
                        }
                        let distance = delta[0].hypot(delta[1]);
                        let locked = distance > 0.0
                            && distance >= f64::from(tree.gesture_slop(pointer))
                            && tree.capture_pointer(PointerCapture {
                                id: pointer,
                                button: PointerButton::Primary,
                                target: id,
                                pointer_lock: pointer == PointerId::Mouse,
                                cancel_on_escape: true,
                            });
                        if locked {
                            let base = number.value.clone();
                            emit(
                                tree,
                                id,
                                number.path,
                                base.clone(),
                                EditPhase::Begin,
                                source,
                            );
                            let value = number.scrub_value(&base, delta[0]);
                            number_live(tree, id, number, value, source);
                            tree.set_cursor(id, Some(CursorIcon::Grabbing));
                            response.cursor = CursorIcon::Grabbing;
                            Some(NumberMode::Scrub {
                                pointer,
                                base,
                                delta: delta[0],
                            })
                        } else {
                            Some(NumberMode::Press { pointer, delta })
                        }
                    } else {
                        Some(NumberMode::Press { pointer, delta })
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
                        finish_number(
                            tree,
                            id,
                            number,
                            if release {
                                Some(number.value.clone())
                            } else {
                                None
                            },
                            base,
                            pointer.source(),
                        );
                        if target == Some(id) {
                            response.cursor = CursorIcon::Grab;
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
                        {
                            delta += f64::from(*dx);
                            let value = number.scrub_value(&base, delta);
                            number_live(tree, id, number, value, pointer.source());
                        }
                        Some(NumberMode::Scrub {
                            pointer,
                            base,
                            delta,
                        })
                    }
                }
                NumberMode::Type { base } => {
                    let in_edit = tree.is_text_editing(id);
                    let confirm = matches!(event, Confirm { .. }) && activation == Some(id);
                    if !composing
                        && in_edit
                        && response.target == Some(id)
                        && let Navigate {
                            direction: direction @ (NavDirection::Left | NavDirection::Right),
                            ..
                        } = event
                    {
                        let value = number.scrub_value(
                            &number.value,
                            if *direction == NavDirection::Left {
                                -1.0
                            } else {
                                1.0
                            },
                        );
                        if value != number.value {
                            tree.set_text_editing(id, false);
                            number_live(tree, id, number, value, source);
                            tree.set_text_editing(id, true);
                        }
                        response.consumed = true;
                    }
                    if !in_edit || (confirm && !composing) {
                        let escaped =
                            is_cancel(event) && !composing || matches!(event, WindowFocus(false));
                        let value = (!escaped)
                            .then(|| match tree.kind(id) {
                                Some(NodeKind::Text(text)) => number.parse(text),
                                _ => None,
                            })
                            .flatten();
                        finish_number(tree, id, number, value, base, source);
                        None
                    } else {
                        if tree.marked_range_utf16(id).is_none()
                            && let Some(edit) = tree.text_edit(id)
                            && let Some(value) = number.parse(edit.draft())
                            && number.value != value
                        {
                            number.value = value.clone();
                            number.semantics(tree, id);
                            emit(tree, id, number.path, value, EditPhase::Live, source);
                        }
                        Some(NumberMode::Type { base })
                    }
                }
            };
            self.number = next.map(|mode| (id, mode));
            if self.number.is_some() {
                return;
            }
            finished = Some(id);
        }
        if let PointerDown {
            id: pointer,
            button: PointerButton::Primary,
            ..
        } = event
            && let Some(id) = target
            && matches!(self.controls.get(&id), Some(Control::Number(_)))
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
            && tree
                .pointer_capture(*pointer)
                .is_some_and(|capture| capture.target == id)
        {
            self.number = Some((
                id,
                NumberMode::Press {
                    pointer: *pointer,
                    delta: [0.0; 2],
                },
            ));
        } else if let Some(id) = activation.filter(|&id| Some(id) != finished)
            && let Some(Control::Number(number)) = self.controls.get(&id)
            && matches!(tree.kind(id), Some(NodeKind::Text(_)))
        {
            self.number = Some((id, start_number_typing(tree, id, number, source)));
            response.consumed = true;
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
    pub(super) fn semantics(&self, tree: &mut UiTree, id: NodeId) {
        let (value, min, max) = match (self.range, &self.value) {
            (NumberRange::Integer { min, max }, UiValue::I64(value)) => {
                (*value as f64, min as f64, max as f64)
            }
            (NumberRange::Float { min, max }, UiValue::F64(value)) => (*value, min, max),
            _ => return,
        };
        let step = self.speed.abs() as f64;
        let mut node = tree.authored_semantics(id).cloned().unwrap_or_default();
        node.actions |=
            SemanticAction::SET_VALUE | SemanticAction::INCREMENT | SemanticAction::DECREMENT;
        node.numeric = Some(SemanticsNumeric {
            value,
            min,
            max,
            step,
        });
        tree.set_semantics(id, Some(node));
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

    fn parse(&self, text: &str) -> Option<UiValue> {
        let text = text.trim();
        let value = match self.range {
            NumberRange::Integer { .. } => UiValue::I64(text.parse().ok()?),
            NumberRange::Float { .. } => UiValue::F64(text.parse().ok()?),
        };
        self.coerce(&value)
    }

    pub(super) fn label(&self) -> SmolStr {
        match self.value {
            UiValue::I64(value) => format_smolstr!("{value}"),
            UiValue::F64(value) => format_smolstr!("{value}"),
            _ => SmolStr::default(),
        }
    }

    pub(super) fn scrub_value(&self, base: &UiValue, delta: f64) -> UiValue {
        let increment = delta
            * f64::from(if self.speed.is_finite() {
                self.speed
            } else {
                0.0
            });
        match (self.range, base) {
            (NumberRange::Integer { min, max }, UiValue::I64(base)) => UiValue::I64(
                base.saturating_add(increment.round() as i64)
                    .clamp(min, max),
            ),
            (NumberRange::Float { min, max }, UiValue::F64(base)) => {
                UiValue::F64((base + increment).clamp(min, max))
            }
            _ => self.range.zero(),
        }
    }
}

fn start_number_typing(
    tree: &mut UiTree,
    id: NodeId,
    number: &DragNumber,
    source: ChangeSource,
) -> NumberMode {
    tree.set_text_editing(id, true);
    let units = number.label().encode_utf16().count();
    let _ = tree.set_text_selection_utf16(id, [0, units]);
    tree.set_cursor(id, Some(CursorIcon::Text));
    let base = number.value.clone();
    emit(
        tree,
        id,
        number.path,
        base.clone(),
        EditPhase::Begin,
        source,
    );
    NumberMode::Type { base }
}

fn number_live(
    tree: &mut UiTree,
    id: NodeId,
    number: &mut DragNumber,
    value: UiValue,
    source: ChangeSource,
) {
    if number.value != value {
        number.value = value.clone();
        number.semantics(tree, id);
        let _ = tree.set_text(id, number.label());
        emit(tree, id, number.path, value, EditPhase::Live, source);
        control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
    }
}

fn finish_number(
    tree: &mut UiTree,
    id: NodeId,
    number: &mut DragNumber,
    value: Option<UiValue>,
    base: UiValue,
    source: ChangeSource,
) {
    tree.set_text_editing(id, false);
    let phase = if value.is_some() {
        EditPhase::Commit
    } else {
        EditPhase::Cancel
    };
    let changed = value.as_ref().is_some_and(|value| *value != number.value);
    number.value = value.unwrap_or(base);
    number.semantics(tree, id);
    let _ = tree.set_text(id, number.label());
    tree.set_cursor(id, Some(CursorIcon::Grab));
    emit(tree, id, number.path, number.value.clone(), phase, source);
    if changed {
        control_cue(tree, id, CueTrigger::ValueChange, source, SeatId::PRIMARY);
    }
}
