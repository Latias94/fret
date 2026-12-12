use std::sync::Arc;

use fret_core::{
    ChangeReason, EditMode, EditPhase, FocusMode, FocusOnPointer, NodeId, PointerId, PseudoState,
    SeatId, UiTree,
    behaviors::Interaction,
    input::{ArenaCandidateId, ControlKeys, GestureId, Modifiers, PointerButton, PointerCapture},
    layout::Length,
    semantics::{
        SemanticActionRequest, SemanticsActions, SemanticsNumeric, SemanticsProperties,
        SemanticsRole as Role,
    },
    text::TextContent,
};
use fret_data::{
    SandboxTags, UiValue, ValueKind,
    schema::{PropSpec, PropType},
};
use smol_str::{SmolStr, format_smolstr};

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlReadView, ControlSpec,
    ControlState, DraftPhase, EditProposal, EffectOp, PartCardinality as Count, PartId, PortKind,
    StepOutput, WriteIssue, WriterAuthority,
    projector::{Projection, activation},
    registry::{
        DECREASE, HANDLE, INCREASE, INPUT, NUMBER_FEEDBACK, NUMBER_FILL,
        project as projection_spec, schema_parts, value_ports,
    },
    write::Draft,
};

const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
pub(crate) const INVALID_NUMBER: &str = "invalid-number";
const PARTS: [ControlPartSpec; 6] = [
    ControlPartSpec::new(INPUT.0, Count::One),
    ControlPartSpec::new(HANDLE.0, Count::ZeroOrOne),
    ControlPartSpec::new(DECREASE.0, Count::ZeroOrOne),
    ControlPartSpec::new(INCREASE.0, Count::ZeroOrOne),
    ControlPartSpec::new(NUMBER_FILL.0, Count::ZeroOrOne),
    ControlPartSpec::new(NUMBER_FEEDBACK.0, Count::ZeroOrOne),
];
const OUTPUTS: &[&str] = &[
    "data-state",
    "data-invalid",
    "data-disabled",
    "data-scrubbing",
];

pub(crate) const SPEC: ControlSpec = ControlSpec {
    tag: "drag_number",
    kind: ControlKind::DragNumber,
    sandbox_tag: SandboxTags::BOX,
    parts: &PARTS,
    ports: &value_ports(VALUE),
    schema_parts: &schema_parts(PARTS),
    properties: &[
        VALUE.value_properties()[0],
        VALUE.value_properties()[1],
        PropSpec::new("min", PropType::Scalar),
        PropSpec::new("max", PropType::Scalar),
        PropSpec::new("minimum", PropType::Scalar),
        PropSpec::new("maximum", PropType::Scalar),
        PropSpec::new("step", PropType::Scalar),
        PropSpec::new("drag-speed", PropType::Scalar),
        PropSpec::new("integer", PropType::Bool),
        PropSpec::new("soft-min", PropType::Scalar),
        PropSpec::new("soft-max", PropType::Scalar),
        PropSpec::new("snap-step", PropType::Scalar),
        PropSpec::new("log-scale", PropType::Bool),
        PropSpec::new("relative", PropType::Bool),
        PropSpec::new("hide-scrub-cursor", PropType::Bool),
        PropSpec::new("allow-empty", PropType::Bool),
        PropSpec::new("scrub-input", PropType::Bool),
        PropSpec::new("scrub-group", PropType::Text),
        PropSpec::new("proportional", PropType::Bool),
        PropSpec::new("wrap-around", PropType::Bool),
        PropSpec::new("wheel-adjust", PropType::Bool),
        PropSpec::new("wheel-focus-required", PropType::Bool),
        PropSpec::new("precision", PropType::Value(ValueKind::I64)),
        PropSpec::new("unit", PropType::Text),
    ],
    projections: &[
        projection_spec(None, Role::Box, PseudoState::INVALID, OUTPUTS),
        projection_spec(Some(INPUT), Role::SpinButton, PseudoState::INVALID, OUTPUTS),
        projection_spec(Some(HANDLE), Role::Box, PseudoState::INVALID, OUTPUTS),
        projection_spec(Some(DECREASE), Role::Button, PseudoState::INVALID, OUTPUTS),
        projection_spec(Some(INCREASE), Role::Button, PseudoState::INVALID, OUTPUTS),
    ],
    focus_owner: Some(INPUT),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: OUTPUTS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata {
        port_domains: &[fret_data::schema::PortDomainSpec::new("value")
            .with_integer_prop("integer")
            .with_nullable_prop("allow-empty")],
        ..crate::spec::TagMetadata::RESETTABLE
    },
};

#[derive(Debug)]
pub(crate) struct DragNumber {
    min: f64,
    max: f64,
    soft_min: f64,
    soft_max: f64,
    step: f64,
    snap_step: f64,
    speed: f64,
    integer: bool,
    logarithmic: bool,
    relative: bool,
    proportional: bool,
    wrap_around: bool,
    pub hide_scrub_cursor: bool,
    pub scrub_input: bool,
    pub scrub_group: SmolStr,
    pub wheel_adjust: bool,
    pub wheel_focus_required: bool,
    allow_empty: bool,
    pub pressed: Option<Pressed>,
    precision: Option<usize>,
    unit: SmolStr,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Pressed {
    pub device: fret_core::input::InputDeviceId,
    pub pointer: PointerId,
    pub target: NodeId,
    pub gesture: GestureId,
    pub candidate: ArenaCandidateId,
    pub capture_token: Option<fret_core::TransactionId>,
}

impl Pressed {
    pub fn cancel(self, tree: &mut UiTree) {
        if self.capture_token.is_some()
            && tree.controller_capture_token_for_device(self.device, self.pointer)
                == self.capture_token
            && tree.release_pointer_capture_for_device(self.device, self.pointer, self.target)
        {
            return;
        }
        tree.cancel_gesture_candidate(self.gesture, self.candidate);
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Scrub {
    pub press: Pressed,
    baseline: f64,
    anchor: f64,
    travel: f64,
    snapped: bool,
    pub scale_speed: Option<f64>,
}

impl Scrub {
    pub fn inherit_travel(&mut self, leader: Self, modifiers: Modifiers) {
        if !leader.snapped || modifiers.ctrl {
            self.travel = leader.travel;
        }
    }
}

pub(crate) enum Event<'a> {
    Step {
        steps: f64,
        snap: bool,
    },
    Endpoint(bool),
    Wheel {
        steps: f64,
        modifiers: Modifiers,
    },
    Text {
        text: &'a str,
        phase: EditPhase,
        reason: ChangeReason,
    },
    Press {
        press: Pressed,
        group_scale_speed: Option<f64>,
    },
    Move {
        scrub: Scrub,
        delta: f64,
        modifiers: Modifiers,
    },
}

pub(crate) fn step(
    state: &DragNumber,
    event: Event<'_>,
    view: ControlReadView<'_>,
) -> StepOutput<Option<Scrub>> {
    let mut output = StepOutput::default();
    if !view.writable {
        return output;
    }
    output.proposal = match event {
        Event::Step { steps, snap } => state.step_proposal(view.displayed, steps, snap),
        Event::Endpoint(upper) => state
            .endpoint(upper)
            .map(|value| EditProposal::absolute(value, EditPhase::Commit, ChangeReason::StepKey)),
        Event::Wheel { steps, modifiers } => state.wheel_proposal(view.accepted, steps, modifiers),
        Event::Text {
            text,
            phase,
            reason,
        } => state.text_proposal(text, view.accepted, phase, reason),
        Event::Press {
            press,
            group_scale_speed,
        } => {
            if let Some(baseline) = state.scrub_baseline(view.accepted) {
                let scale_speed = group_scale_speed.or(state.proportional.then_some(state.speed));
                output.changes = Some(Scrub {
                    press,
                    baseline,
                    anchor: baseline,
                    travel: 0.0,
                    snapped: false,
                    scale_speed,
                });
                output.effects.push(EffectOp::Capture(PointerCapture {
                    id: press.pointer,
                    button: PointerButton::Primary,
                    target: press.target,
                    pointer_lock: press.pointer == PointerId::Mouse,
                    cancel_on_escape: true,
                }));
                let value = view.accepted.clone();
                output.proposal = if state.relative
                    && (scale_speed.is_some() || state.logarithmic && baseline > 0.0)
                {
                    EditProposal::scale_ratio(
                        UiValue::F64(baseline),
                        1.0,
                        EditPhase::Begin,
                        ChangeReason::Drag,
                    )
                } else if state.relative && !state.wrap_around {
                    EditProposal::relative(
                        UiValue::F64(baseline),
                        0.0,
                        EditPhase::Begin,
                        ChangeReason::Drag,
                    )
                } else {
                    Some(EditProposal::absolute(
                        value,
                        EditPhase::Begin,
                        ChangeReason::Drag,
                    ))
                };
            }
            return output;
        }
        Event::Move {
            mut scrub,
            delta,
            modifiers,
        } => {
            if !delta.is_finite() {
                return output;
            }
            if scrub.scale_speed.is_none()
                && scrub.snapped
                && !modifiers.ctrl
                && let Some(displayed) = scalar(view.displayed)
            {
                scrub.anchor = displayed;
                scrub.travel = 0.0;
            }
            scrub.travel += delta * step_factor(modifiers);
            let travel = (scrub.travel * state.speed).clamp(-f64::MAX, f64::MAX);
            scrub.snapped = modifiers.ctrl;
            if let Some(speed) = scrub.scale_speed {
                // One octave of gain per unit of travel, shared with joined axes.
                let ratio = (scrub.travel * speed).clamp(-1022.0, 1023.0).exp2();
                let value = state.gesture_value(scrub.baseline, scrub.anchor * ratio, false);
                output.proposal = value.and_then(|value| {
                    // Keep the bounded preview when applying the raw ratio would exceed
                    // this axis's range. A mixed value leaves the baselines to the host.
                    if state.relative
                        && (*view.accepted == UiValue::Null
                            || EditMode::ScaleRatio(ratio).apply_to(view.accepted).as_ref()
                                == Some(&value))
                    {
                        EditProposal::scale_ratio(value, ratio, EditPhase::Live, ChangeReason::Drag)
                    } else {
                        Some(EditProposal::absolute(
                            value,
                            EditPhase::Live,
                            ChangeReason::Drag,
                        ))
                    }
                });
                output.changes = Some(scrub);
                return output;
            }
            if let Some(value) =
                state.scrub_value(scrub.baseline, scrub.anchor, travel, scrub.snapped)
            {
                output.proposal = if state.relative && state.logarithmic && scrub.baseline > 0.0 {
                    let ratio = scalar(&value).unwrap_or(scrub.baseline) / scrub.baseline;
                    EditProposal::scale_ratio(value, ratio, EditPhase::Live, ChangeReason::Drag)
                } else if state.relative && !state.wrap_around {
                    let delta = scalar(&value).unwrap_or(scrub.baseline) - scrub.baseline;
                    let (value, delta) = if delta.is_finite() {
                        (value, delta)
                    } else {
                        let delta = delta.clamp(-f64::MAX, f64::MAX);
                        (state.value(scrub.baseline + delta), delta)
                    };
                    EditProposal::relative(value, delta, EditPhase::Live, ChangeReason::Drag)
                } else {
                    Some(EditProposal::absolute(
                        value,
                        EditPhase::Live,
                        ChangeReason::Drag,
                    ))
                };
                output.changes = Some(scrub);
            }
            return output;
        }
    };
    output
}

impl Default for DragNumber {
    fn default() -> Self {
        Self {
            min: -f64::MAX,
            max: f64::MAX,
            soft_min: -f64::MAX,
            soft_max: f64::MAX,
            step: 1.0,
            snap_step: 1.0,
            speed: 1.0,
            integer: false,
            logarithmic: false,
            relative: true,
            proportional: false,
            wrap_around: false,
            hide_scrub_cursor: false,
            scrub_input: false,
            scrub_group: SmolStr::default(),
            wheel_adjust: false,
            wheel_focus_required: false,
            allow_empty: false,
            pressed: None,
            precision: None,
            unit: SmolStr::default(),
        }
    }
}

pub(crate) fn scalar(value: &UiValue) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|value| value as f64))
        .filter(|value| value.is_finite())
}

pub(crate) fn length_px_or_scalar(value: &UiValue) -> Option<f64> {
    match *value {
        UiValue::Length(Length::Px(px)) => Some(f64::from(px)).filter(|value| value.is_finite()),
        _ => scalar(value),
    }
}

// The v1 compiler types `min` and `max` as lengths. Controls use numeric bounds.
pub(crate) fn numeric_bounds(prop: &impl Fn(&str) -> UiValue) -> [Option<f64>; 2] {
    [("minimum", "min"), ("maximum", "max")].map(|(name, alias)| {
        length_px_or_scalar(&prop(name)).or_else(|| length_px_or_scalar(&prop(alias)))
    })
}

impl DragNumber {
    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        let pressed = self.pressed;
        *self = Self::from_props(prop);
        self.pressed = pressed;
    }

    pub fn from_props(prop: impl Fn(&str) -> UiValue) -> Self {
        let wrap_around = prop("wrap-around") == UiValue::Bool(true);
        let [min, max] = numeric_bounds(&prop);
        let min = min.unwrap_or(if wrap_around { 0.0 } else { -f64::MAX });
        let max = max
            .unwrap_or(if wrap_around { 360.0 } else { f64::MAX })
            .max(min);
        let soft_min = scalar(&prop("soft-min")).unwrap_or(min).clamp(min, max);
        let soft_max = scalar(&prop("soft-max"))
            .unwrap_or(max)
            .clamp(soft_min, max);
        let step = scalar(&prop("step"))
            .filter(|&value| value > 0.0)
            .unwrap_or(1.0);
        let speed = scalar(&prop("drag-speed"))
            .filter(|&value| value > 0.0)
            .unwrap_or(step);
        let snap_step = scalar(&prop("snap-step"))
            .filter(|&value| value > 0.0)
            .unwrap_or(step);
        Self {
            min,
            max,
            soft_min,
            soft_max,
            step,
            snap_step,
            speed,
            integer: prop("integer") == UiValue::Bool(true),
            logarithmic: prop("log-scale") == UiValue::Bool(true),
            relative: prop("relative") != UiValue::Bool(false),
            proportional: prop("proportional") == UiValue::Bool(true),
            wrap_around,
            hide_scrub_cursor: prop("hide-scrub-cursor") == UiValue::Bool(true),
            scrub_input: prop("scrub-input") == UiValue::Bool(true),
            scrub_group: prop("scrub-group").as_str().unwrap_or_default().into(),
            wheel_adjust: prop("wheel-adjust") == UiValue::Bool(true),
            wheel_focus_required: prop("wheel-focus-required") == UiValue::Bool(true),
            allow_empty: prop("allow-empty") == UiValue::Bool(true),
            pressed: None,
            precision: prop("precision")
                .as_i64()
                .map(|value| value.clamp(0, 20) as usize),
            unit: prop("unit").as_str().unwrap_or_default().into(),
        }
    }

    pub fn value(&self, value: f64) -> UiValue {
        let value = if self.wrap_around && self.valid() && value.is_finite() {
            let value = if self.integer { value.round() } else { value };
            let width = self.max - self.min;
            let offset = (value.rem_euclid(width) - self.min.rem_euclid(width)).rem_euclid(width);
            let wrapped = self.min + offset;
            if wrapped < self.max {
                wrapped
            } else {
                self.min
            }
        } else {
            value.clamp(self.min, self.max)
        };
        if self.integer {
            let [min, max] = self.integer_bounds();
            UiValue::I64(value.round().clamp(min, max.max(min)) as i64)
        } else {
            UiValue::F64(value)
        }
    }

    fn integer_bounds(&self) -> [f64; 2] {
        [
            self.min.ceil().max(i64::MIN as f64),
            self.max.floor().min(i64::MAX as f64),
        ]
    }

    pub fn valid(&self) -> bool {
        let [min, max] = self.integer_bounds();
        (!self.logarithmic || 0.0 < self.min && self.min < self.max)
            && (!self.integer || min <= max)
            && (!self.wrap_around
                || !self.logarithmic
                    && !self.proportional
                    && self.min < self.max
                    && (self.max - self.min).is_finite()
                    && (!self.integer || self.min.fract() == 0.0 && self.max.fract() == 0.0))
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        self.valid()
            && (*value == UiValue::Null || scalar(value).is_some_and(|value| self.in_domain(value)))
    }

    fn in_domain(&self, value: f64) -> bool {
        value.is_finite()
            && (!self.logarithmic || (value > 0.0 && (self.min..=self.max).contains(&value)))
    }

    fn text_proposal(
        &self,
        text: &str,
        accepted: &UiValue,
        phase: EditPhase,
        reason: ChangeReason,
    ) -> Option<EditProposal> {
        if !self.valid() {
            return None;
        }
        let text = text.trim();
        if text.is_empty() {
            return (self.allow_empty || *accepted == UiValue::Null)
                .then(|| EditProposal::absolute(UiValue::Null, phase, reason));
        }
        let unit = self.unit.as_str();
        let text = text.strip_suffix(unit).unwrap_or(text).trim();
        let mixed = *accepted == UiValue::Null;
        let (operator, expression) = if let Some(rest) = text.strip_prefix("+=") {
            (Some(b'+'), rest)
        } else if let Some(rest) = text.strip_prefix("-=") {
            (Some(b'-'), rest)
        } else if let Some(rest) = text.strip_prefix("*=") {
            (Some(b'*'), rest)
        } else if let Some(rest) = text.strip_prefix("/=") {
            (Some(b'/'), rest)
        } else if let Some(rest) = text.strip_prefix('=') {
            (None, rest)
        } else if let Some(rest) = text.strip_prefix('*') {
            (Some(b'*'), rest)
        } else if let Some(rest) = text.strip_prefix('/') {
            (Some(b'/'), rest)
        } else if self.relative
            && let Some(rest) = text.strip_prefix('+')
            && (mixed || rest.starts_with(char::is_whitespace))
        {
            (Some(b'+'), rest)
        } else if self.relative
            && mixed
            && let Some(rest) = text.strip_prefix('-')
        {
            (Some(b'-'), rest)
        } else {
            (None, text)
        };
        // Keep arithmetic precedence when the authored unit overlaps math syntax.
        let operand = Arithmetic::evaluate(expression, "").or_else(|| {
            if unit.is_empty() {
                None
            } else {
                Arithmetic::evaluate(expression, unit)
            }
        })?;
        let Some(operator) = operator else {
            return self
                .in_domain(operand)
                .then(|| EditProposal::absolute(self.value(operand), phase, reason));
        };
        let baseline = self.scrub_baseline(accepted)?;
        match operator {
            b'+' => {
                let value = baseline + operand;
                if !self.in_domain(value) {
                    return None;
                }
                if self.relative {
                    EditProposal::relative(self.value(value), operand, phase, reason)
                } else {
                    Some(EditProposal::absolute(self.value(value), phase, reason))
                }
            }
            b'-' => {
                let value = baseline - operand;
                if !self.in_domain(value) {
                    return None;
                }
                if self.relative {
                    EditProposal::relative(self.value(value), -operand, phase, reason)
                } else {
                    Some(EditProposal::absolute(self.value(value), phase, reason))
                }
            }
            b'*' => {
                let value = baseline * operand;
                if !self.in_domain(value) {
                    return None;
                }
                if self.relative {
                    EditProposal::scale_ratio(self.value(value), operand, phase, reason)
                } else {
                    Some(EditProposal::absolute(self.value(value), phase, reason))
                }
            }
            b'/' => {
                if operand == 0.0 {
                    return None;
                }
                let ratio = 1.0 / operand;
                let value = baseline * ratio;
                if !self.in_domain(value) {
                    return None;
                }
                if self.relative {
                    EditProposal::scale_ratio(self.value(value), ratio, phase, reason)
                } else {
                    Some(EditProposal::absolute(self.value(value), phase, reason))
                }
            }
            _ => None,
        }
    }

    pub fn scrub_baseline(&self, value: &UiValue) -> Option<f64> {
        let numeric = self.numeric(value);
        numeric
            .is_valid()
            .then(|| self.value(numeric.value))
            .and_then(|value| scalar(&value))
    }

    fn scrub_value(&self, baseline: f64, anchor: f64, travel: f64, snap: bool) -> Option<UiValue> {
        if !self.valid() {
            return None;
        }
        let value = if self.logarithmic {
            if anchor <= 0.0 {
                return None;
            }
            let (min, max) = if self.soft_min < self.soft_max {
                (self.soft_min, self.soft_max)
            } else {
                (self.min, self.max)
            };
            if travel == 0.0 {
                anchor
            } else {
                (anchor.ln() + (travel / (max - min)) * (max.ln() - min.ln())).exp()
            }
        } else {
            anchor + travel
        };
        self.gesture_value(baseline, value, snap)
    }

    fn wheel_proposal(
        &self,
        current: &UiValue,
        steps: f64,
        modifiers: Modifiers,
    ) -> Option<EditProposal> {
        let baseline = self.scrub_baseline(current)?;
        if !steps.is_finite() || steps == 0.0 {
            return None;
        }
        let travel = ((steps * step_factor(modifiers)) * self.step).clamp(-f64::MAX, f64::MAX);
        let value = self.scrub_value(baseline, baseline, travel, modifiers.ctrl)?;
        if scalar(&value) == scalar(current) {
            return None;
        }
        self.adjustment(current, value, travel, ChangeReason::Wheel)
    }

    fn gesture_value(&self, baseline: f64, value: f64, snap: bool) -> Option<UiValue> {
        if value.is_nan() {
            return None;
        }
        if self.wrap_around {
            let snapped = (value / self.snap_step).round() * self.snap_step;
            let value = if snap && snapped.is_finite() {
                snapped
            } else {
                value
            };
            return value.is_finite().then(|| self.value(value));
        }
        let min = self.soft_min.min(baseline).max(self.min);
        let max = self.soft_max.max(baseline).min(self.max);
        let value = value.clamp(min, max);
        let snapped = (value / self.snap_step).round() * self.snap_step;
        let value = if snap && snapped.is_finite() {
            snapped.clamp(min, max)
        } else {
            value
        };
        if self.integer {
            let [hard_min, hard_max] = self.integer_bounds();
            let min = min.ceil().max(hard_min);
            let max = max.floor().min(hard_max);
            Some(UiValue::I64(value.round().clamp(min, max.max(min)) as i64))
        } else {
            Some(UiValue::F64(value))
        }
    }

    pub fn endpoint(&self, upper: bool) -> Option<UiValue> {
        let endpoint = if upper && self.wrap_around {
            let step = if self.integer {
                self.step.max(1.0)
            } else {
                self.step
            };
            (self.max - step).max(self.min)
        } else if upper {
            self.max
        } else {
            self.min
        };
        (self.valid() && endpoint.abs() < f64::MAX).then(|| self.value(endpoint))
    }

    fn step_proposal(&self, current: &UiValue, steps: f64, snap: bool) -> Option<EditProposal> {
        let baseline = self.scrub_baseline(current)?;
        let delta = (self.step * steps).clamp(-f64::MAX, f64::MAX);
        let value = if snap {
            self.scrub_value(baseline, baseline, delta, true)?
        } else {
            self.value(baseline + delta)
        };
        if *current != UiValue::Null && scalar(&value) == Some(baseline) {
            return None;
        }
        self.adjustment(current, value, delta, ChangeReason::StepKey)
    }

    pub(crate) fn button_step(&self, control: &ControlState, part: PartId) -> Option<EditProposal> {
        self.can_step(control).then_some(())?;
        self.step_proposal(control.displayed_value(), button_steps(part)?, false)
    }

    pub(crate) fn button_step_pending(&self, control: &ControlState, part: PartId) -> bool {
        control.writable()
            && control.issue().is_none()
            && control.waiting_for_receipt()
            && control.draft.as_ref().is_some_and(|draft| {
                draft.reason == ChangeReason::StepKey
                    && control.part(part) == Some(draft.target)
                    && (draft.mode == crate::write::DraftMode::Absolute
                        || matches!(draft.writer, Some(WriterAuthority::MountedLocalPath(_))))
            })
            && button_steps(part)
                .and_then(|steps| self.step_proposal(control.draft_value()?, steps, false))
                .is_some()
    }

    fn adjustment(
        &self,
        current: &UiValue,
        value: UiValue,
        delta: f64,
        reason: ChangeReason,
    ) -> Option<EditProposal> {
        if *current == UiValue::Null && self.relative && !self.wrap_around {
            // A dummy display baseline cannot bound or quantize edits across real baselines.
            EditProposal::relative(value, delta, EditPhase::Commit, reason)
        } else {
            Some(EditProposal::absolute(value, EditPhase::Commit, reason))
        }
    }

    pub fn can_step(&self, control: &ControlState) -> bool {
        control.writable()
            && self.pressed.is_none()
            && (control.draft.is_none()
                || control.draft.as_ref().is_some_and(|draft| {
                    draft.phase == DraftPhase::Editing
                        && draft.scrub.is_none()
                        && draft.text.is_some()
                        && control.draft_value().and_then(scalar).is_some()
                        && !matches!(control.issue(), Some(WriteIssue::Rejected(issue)) if issue.code == INVALID_NUMBER)
                }))
    }

    pub(crate) fn scrub_active(&self, control: &ControlState) -> bool {
        self.pressed.is_some()
            || control
                .draft
                .as_ref()
                .is_some_and(|draft| draft.scrub.is_some())
    }

    pub fn label(&self, value: &UiValue) -> SmolStr {
        let display = match value {
            UiValue::I64(value) => format_smolstr!("{value}"),
            UiValue::F64(value) => match self.precision {
                Some(precision) => format_smolstr!("{value:.precision$}"),
                None => format_smolstr!("{value}"),
            },
            _ => return SmolStr::default(),
        };
        if self.unit.is_empty() {
            display
        } else {
            format_smolstr!("{display} {}", self.unit)
        }
    }

    pub fn numeric(&self, value: &UiValue) -> SemanticsNumeric {
        // Numeric action resolution rejects invalid ranges and values.
        let value = if self.accepts(value) {
            scalar(value)
                .unwrap_or(if self.logarithmic { self.soft_min } else { 0.0 })
                .clamp(self.min, self.max)
        } else {
            f64::NAN
        };
        SemanticsNumeric {
            value,
            min: self.min,
            max: self.max,
            step: self.step,
        }
    }

    pub fn semantic_proposal(
        &self,
        accepted: &UiValue,
        request: SemanticActionRequest,
    ) -> Option<EditProposal> {
        let numeric = self.numeric(accepted);
        let (value, reason) = match (request.action, request.numeric) {
            (SemanticsActions::SET_VALUE, Some(value)) => {
                let value = numeric.set_value_input(value)?;
                (
                    self.in_domain(value).then_some(value)?,
                    ChangeReason::Typing,
                )
            }
            (action @ (SemanticsActions::INCREMENT | SemanticsActions::DECREMENT), value)
                if *accepted == UiValue::Null && self.relative && !self.wrap_around =>
            {
                let value = if let Some(value) = value {
                    numeric.action_value(SemanticsActions::SET_VALUE, Some(value))?
                } else {
                    numeric.action_value(action, None)?
                };
                let steps = if action == SemanticsActions::INCREMENT {
                    1.0
                } else {
                    -1.0
                };
                return self.adjustment(
                    accepted,
                    self.value(value),
                    self.step * steps,
                    ChangeReason::Programmatic,
                );
            }
            (SemanticsActions::INCREMENT | SemanticsActions::DECREMENT, Some(value)) => (
                numeric.action_value(SemanticsActions::SET_VALUE, Some(value))?,
                ChangeReason::Programmatic,
            ),
            (action, None) => (
                numeric.action_value(action, None)?,
                ChangeReason::Programmatic,
            ),
            _ => return None,
        };
        Some(EditProposal::absolute(
            self.value(value),
            EditPhase::Commit,
            reason,
        ))
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let live_draft = control
            .draft
            .as_ref()
            .filter(|draft| tree.is_seat_stamp_live(draft.seat_stamp));
        let scrubbing = live_draft.is_some_and(|draft| draft.scrub.is_some());
        let state = if scrubbing {
            "scrubbing"
        } else if live_draft.is_some() {
            "editing"
        } else {
            "idle"
        };
        let mut pseudo = control.projected_state();
        let mixed = *control.displayed_value() == UiValue::Null;
        pseudo.set(PseudoState::INDETERMINATE, mixed);
        let numeric = self.numeric(&control.accepted);
        let valid = numeric.is_valid();
        if !valid {
            pseudo.insert(PseudoState::INVALID);
        }
        projector.project(
            tree,
            control.spec,
            control.root,
            None,
            number_projection(pseudo, state, scrubbing),
        );
        if let Some(handle) = control.part(HANDLE) {
            projector.project(
                tree,
                control.spec,
                handle,
                Some(HANDLE),
                number_projection(pseudo, state, scrubbing),
            );
        }
        for part in [DECREASE, INCREASE] {
            if let Some(node) = control.part(part) {
                activation(tree, node, FocusMode::Click, ControlKeys::empty());
                if let Some(input) = control.part(INPUT) {
                    tree.set_focus_on_pointer(node, FocusOnPointer::Redirect(input));
                }
                let mut projection = number_projection(pseudo, state, scrubbing);
                if self.button_step(control, part).is_some() {
                    projection.semantics.actions = SemanticsActions::ACTIVATE;
                } else if !self.button_step_pending(control, part) {
                    projection.pseudo.insert(PseudoState::DISABLED);
                }
                projector.project(tree, control.spec, node, Some(part), projection);
            }
        }
        if let Some(fill) = control.part(NUMBER_FILL) {
            let fraction = scalar(control.displayed_value())
                .filter(|_| self.min < self.max && (self.max - self.min).is_finite())
                .map_or(0.0, |value| {
                    (value.clamp(self.min, self.max) - self.min) / (self.max - self.min)
                });
            let _ = tree.node_mut(fill).and_then(|mut node| {
                node.edit_style(|style| style.width = Length::Percent((fraction * 100.0) as f32))
            });
        }
        if let Some(feedback) = control.part(NUMBER_FEEDBACK) {
            let text = match &control.issue {
                Some(crate::WriteIssue::Rejected(issue)) => issue.message.as_str(),
                _ => "",
            };
            if !matches!(tree.text_content(feedback), Some(TextContent::Plain(current)) if current == text)
            {
                let _ = tree
                    .node_mut(feedback)
                    .and_then(|mut node| node.set_text(text));
            }
        }
        if let Some(input) = control.part(INPUT) {
            self.ensure_editor(tree, input);
            if !control.waiting_for_receipt()
                && !pseudo.contains(PseudoState::READ_ONLY)
                && tree.pseudo_state(input).contains(PseudoState::READ_ONLY)
            {
                projector.project(
                    tree,
                    control.spec,
                    input,
                    Some(INPUT),
                    number_projection(pseudo, state, scrubbing),
                );
            }
            let surface = tree.interaction_root(input);
            let can_edit =
                |seat| tree.can_interact_for_seat(surface, seat, input, Interaction::Edit);
            let editable = control.writable() && can_edit(SeatId::PRIMARY);
            let accepts_keys = control.writable()
                && (editable
                    || tree.focused_seats().any(|(seat, focus)| {
                        seat != SeatId::PRIMARY && focus == input && can_edit(seat)
                    }));
            let keys = if accepts_keys && (control.draft.is_none() || self.can_step(control)) {
                let mut keys = ControlKeys::VERTICAL
                    | ControlKeys::CTRL_VERTICAL
                    | ControlKeys::ALT_UP
                    | ControlKeys::ALT_DOWN
                    | ControlKeys::EDITING;
                if control.draft.is_none() {
                    keys |= ControlKeys::PAGE | ControlKeys::EDGES;
                }
                keys
            } else {
                ControlKeys::empty()
            };
            activation(tree, input, FocusMode::All, keys);
            let mut projection = number_projection(pseudo, state, scrubbing);
            if control.waiting_for_receipt() {
                projection.pseudo.insert(PseudoState::READ_ONLY);
            }
            if valid {
                projection.semantics.numeric = Some(numeric);
                if editable && !self.scrub_active(control) {
                    projection.semantics.actions = SemanticsActions::SET_VALUE
                        | SemanticsActions::INCREMENT
                        | SemanticsActions::DECREMENT;
                }
            }
            let error = control
                .issue
                .is_some()
                .then(|| control.part(NUMBER_FEEDBACK))
                .flatten();
            let mixed_value_text = mixed
                && tree
                    .authored_semantics(input)
                    .and_then(|sem| sem.properties.as_ref())
                    .is_none_or(|props| props.valuetext.is_none());
            if error.is_some() || mixed_value_text {
                let mut props = SemanticsProperties::default();
                props.error_message = error;
                props.valuetext = mixed_value_text.then(|| "Mixed".into());
                projection.semantics.properties = Some(Arc::new(props));
            }
            projector.project(tree, control.spec, input, Some(INPUT), projection);
            if tree.marked_range_utf16(input).is_none() {
                let text = control
                    .preview_draft()
                    .and_then(|draft| draft.text.clone())
                    .unwrap_or_else(|| self.label(control.displayed_value()));
                if !matches!(tree.text_content(input), Some(TextContent::Plain(current)) if current == text)
                {
                    let _ = tree
                        .node_mut(input)
                        .and_then(|mut node| node.set_text(text));
                }
            }
        }
    }

    fn ensure_editor(&self, tree: &mut UiTree, input: NodeId) {
        if !matches!(tree.text_content(input), Some(TextContent::Plain(_))) {
            let _ = tree.node_mut(input).and_then(|mut node| node.set_text(""));
        }
        if tree
            .text_edit(input)
            .and_then(|edit| edit.config())
            .is_none()
        {
            tree.set_text_input(input, Some(Default::default()));
        }
    }
}

fn button_steps(part: PartId) -> Option<f64> {
    match part {
        DECREASE => Some(-1.0),
        INCREASE => Some(1.0),
        _ => None,
    }
}

fn number_projection(pseudo: PseudoState, state: &'static str, scrubbing: bool) -> Projection {
    Projection {
        pseudo,
        state: Some(state),
        scrubbing,
        ..Default::default()
    }
}

pub(crate) fn step_factor(modifiers: Modifiers) -> f64 {
    match (modifiers.shift, modifiers.alt) {
        (true, false) => 0.1,
        (false, true) => 10.0,
        _ => 1.0,
    }
}

struct Arithmetic<'a> {
    rest: &'a str,
    unit: &'a str,
}

impl<'a> Arithmetic<'a> {
    fn evaluate(rest: &'a str, unit: &'a str) -> Option<f64> {
        let mut arithmetic = Self { rest, unit };
        let value = arithmetic.sum(0)?;
        arithmetic.rest.trim().is_empty().then_some(value)
    }

    fn sum(&mut self, depth: u8) -> Option<f64> {
        let mut value = self.product(depth)?;
        loop {
            value = if self.consume('+') {
                value + self.product(depth)?
            } else if self.consume('-') {
                value - self.product(depth)?
            } else {
                return Some(value);
            };
            if !value.is_finite() {
                return None;
            }
        }
    }

    fn product(&mut self, depth: u8) -> Option<f64> {
        let mut value = self.atom(depth)?;
        loop {
            value = if self.consume('*') {
                value * self.atom(depth)?
            } else if self.consume('/') {
                value / self.atom(depth)?
            } else {
                return Some(value);
            };
            if !value.is_finite() {
                return None;
            }
        }
    }

    fn atom(&mut self, depth: u8) -> Option<f64> {
        let mut sign = 1.0;
        loop {
            if self.consume('-') {
                sign = -sign;
            } else if !self.consume('+') {
                break;
            }
        }
        let value = if self.consume('(') {
            if depth >= 32 {
                return None;
            }
            let value = self.sum(depth + 1)?;
            self.consume(')').then_some(value)?
        } else {
            let value = self.number()?;
            if !self.unit.is_empty()
                && let Some(rest) = self.rest.trim_start().strip_prefix(self.unit)
                && rest.trim_start().starts_with(['+', '-', '*', '/', ')'])
            {
                self.rest = rest;
            }
            value
        };
        Some(value * sign)
    }

    fn consume(&mut self, token: char) -> bool {
        self.rest = self.rest.trim_start();
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn number(&mut self) -> Option<f64> {
        if self
            .rest
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("pi"))
        {
            self.rest = &self.rest[2..];
            return Some(std::f64::consts::PI);
        }
        let mantissa = self
            .rest
            .bytes()
            .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
            .count();
        let mut end = mantissa;
        let bytes = self.rest.as_bytes();
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            let mut exponent = end + 1;
            exponent += usize::from(matches!(bytes.get(exponent), Some(b'+' | b'-')));
            let digits = bytes[exponent..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits > 0 {
                end = exponent + digits;
            }
        }
        let (number, rest) = self.rest.split_at(end);
        let value = number
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())?;
        self.rest = rest;
        Some(value)
    }
}

pub(crate) fn committed_text(
    tree: &UiTree,
    node: NodeId,
    draft: Option<&Draft>,
) -> Option<smol_str::SmolStr> {
    tree.text_edit(node)
        .filter(|edit| edit.is_editing())
        .map(|edit| edit.draft().into())
        .or_else(|| draft.and_then(|draft| draft.text.clone()))
        .or_else(|| match tree.text_content(node) {
            Some(TextContent::Plain(text)) => Some(text.into()),
            _ => None,
        })
}
