use fret_core::{
    FocusMode, NodeId, NodeKind, PseudoState, UiTree,
    input::ControlKeys,
    layout::Length,
    semantics::{SemanticsActions, SemanticsNumeric},
};
use fret_data::UiValue;
use smol_str::{SmolStr, format_smolstr};

use crate::{
    ControlProjector, ControlState,
    projector::{Projection, activation},
    registry::{DECREASE, HANDLE, INCREASE, INPUT, NUMBER_FEEDBACK, NUMBER_FILL},
    write::Draft,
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
    pub hide_scrub_cursor: bool,
    precision: Option<usize>,
    unit: SmolStr,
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
            hide_scrub_cursor: false,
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

impl DragNumber {
    pub fn from_props(prop: impl Fn(&str) -> UiValue) -> Self {
        let min = scalar(&prop("min")).unwrap_or(-f64::MAX);
        let max = scalar(&prop("max")).unwrap_or(f64::MAX).max(min);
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
            hide_scrub_cursor: prop("hide-scrub-cursor") == UiValue::Bool(true),
            precision: prop("precision")
                .as_i64()
                .map(|value| value.clamp(0, 20) as usize),
            unit: prop("unit").as_str().unwrap_or_default().into(),
        }
    }

    pub fn value(&self, value: f64) -> UiValue {
        let value = value.clamp(self.min, self.max);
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
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        self.valid()
            && (*value == UiValue::Null
                || scalar(value).is_some_and(|value| !self.logarithmic || value > 0.0))
    }

    pub fn parse(&self, text: &str) -> Option<UiValue> {
        if !self.valid() {
            return None;
        }
        let text = text.trim();
        let mut arithmetic = Arithmetic(text.strip_suffix(self.unit.as_str()).unwrap_or(text));
        let value = arithmetic.sum(0)?;
        (arithmetic.0.trim().is_empty() && (!self.logarithmic || value > 0.0))
            .then(|| self.value(value))
    }

    pub fn scrub_baseline(&self, value: &UiValue) -> Option<f64> {
        let numeric = self.numeric(value);
        numeric
            .is_valid()
            .then(|| self.value(numeric.value))
            .and_then(|value| scalar(&value))
    }

    pub fn relative(&self) -> bool {
        self.relative
    }

    pub fn scrub_delta(&self, delta_px: f64, fine: bool) -> f64 {
        delta_px * (self.speed * fine_factor(fine))
    }

    pub fn scrub_value(&self, baseline: f64, travel: f64, snap: bool) -> Option<UiValue> {
        if !self.valid() || !baseline.is_finite() || !travel.is_finite() {
            return None;
        }
        let value = if self.logarithmic {
            if baseline <= 0.0 {
                return None;
            }
            let (min, max) = if self.soft_min < self.soft_max {
                (self.soft_min, self.soft_max)
            } else {
                (self.min, self.max)
            };
            if travel == 0.0 {
                baseline
            } else {
                (baseline.ln() + (travel / (max - min)) * (max.ln() - min.ln())).exp()
            }
        } else {
            baseline + travel
        };
        self.gesture_value(baseline, value, snap)
    }

    pub fn wheel_value(
        &self,
        current: &UiValue,
        steps: f64,
        fine: bool,
        snap: bool,
    ) -> Option<UiValue> {
        let baseline = self.scrub_baseline(current)?;
        if !steps.is_finite() || steps == 0.0 {
            return None;
        }
        self.scrub_value(baseline, steps * (self.step * fine_factor(fine)), snap)
    }

    fn gesture_value(&self, baseline: f64, value: f64, snap: bool) -> Option<UiValue> {
        if value.is_nan() {
            return None;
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
        let endpoint = if upper { self.max } else { self.min };
        (self.valid() && endpoint.abs() < f64::MAX).then(|| self.value(endpoint))
    }

    pub fn step_value(&self, current: &UiValue, steps: f64) -> Option<UiValue> {
        let baseline = self.scrub_baseline(current)?;
        Some(self.value(baseline + self.step * steps))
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

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let scrubbing = control
            .draft
            .as_ref()
            .is_some_and(|draft| draft.scrub.is_some());
        let state = if scrubbing {
            "scrubbing"
        } else if control.draft.is_some() {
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
        let projection = || Projection {
            pseudo,
            state: Some(state),
            scrubbing,
            ..Default::default()
        };
        projector.project(tree, control.spec, control.root, None, projection());
        if let Some(handle) = control.part(HANDLE) {
            projector.project(tree, control.spec, handle, Some(HANDLE), projection());
        }
        for part in [DECREASE, INCREASE] {
            if let Some(node) = control.part(part) {
                activation(tree, node, FocusMode::All, ControlKeys::empty());
                let mut projection = projection();
                if valid && control.writable() {
                    projection.semantics.actions = SemanticsActions::ACTIVATE;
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
            if !matches!(tree.kind(feedback), Some(NodeKind::Text(current)) if current == text) {
                let _ = tree
                    .node_mut(feedback)
                    .and_then(|mut node| node.set_text(text));
            }
        }
        if let Some(input) = control.part(INPUT) {
            self.ensure_editor(tree, input);
            let keys = if control.draft.is_none() {
                ControlKeys::VERTICAL
                    | ControlKeys::PAGE
                    | ControlKeys::EDGES
                    | ControlKeys::ALT_UP
                    | ControlKeys::ALT_DOWN
                    | ControlKeys::EDITING
            } else {
                ControlKeys::empty()
            };
            activation(tree, input, FocusMode::All, keys);
            let mut projection = projection();
            if control.waiting_for_receipt() {
                projection.pseudo.insert(PseudoState::READ_ONLY);
            }
            if valid {
                projection.semantics.numeric = Some(numeric);
                if control.writable() {
                    projection.semantics.actions = SemanticsActions::SET_VALUE
                        | SemanticsActions::INCREMENT
                        | SemanticsActions::DECREMENT;
                }
            }
            projector.project(tree, control.spec, input, Some(INPUT), projection);
            if tree.marked_range_utf16(input).is_none() {
                let text = control
                    .preview_draft()
                    .and_then(|draft| draft.text.clone())
                    .unwrap_or_else(|| self.label(control.displayed_value()));
                if !matches!(tree.kind(input), Some(NodeKind::Text(current)) if *current == text) {
                    let _ = tree
                        .node_mut(input)
                        .and_then(|mut node| node.set_text(text));
                }
            }
        }
    }

    fn ensure_editor(&self, tree: &mut UiTree, input: NodeId) {
        if !matches!(tree.kind(input), Some(NodeKind::Text(_))) {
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

fn fine_factor(fine: bool) -> f64 {
    if fine { 0.1 } else { 1.0 }
}

struct Arithmetic<'a>(&'a str);

impl Arithmetic<'_> {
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
            self.number()?
        };
        Some(value * sign)
    }

    fn consume(&mut self, token: char) -> bool {
        self.0 = self.0.trim_start();
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn number(&mut self) -> Option<f64> {
        let mantissa = self
            .0
            .bytes()
            .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
            .count();
        let mut end = mantissa;
        let bytes = self.0.as_bytes();
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            end += 1;
            end += usize::from(matches!(bytes.get(end), Some(b'+' | b'-')));
            end += bytes[end..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
        }
        let (number, rest) = self.0.split_at(end);
        let value = number
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())?;
        self.0 = rest;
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
        .or_else(|| match tree.kind(node) {
            Some(NodeKind::Text(text)) => Some(text.clone()),
            _ => None,
        })
}
