use fret_core::{
    ChangeSource, CommitPolicy, FocusMode, InputEvent, KeyCode, NodeId, NodeKind, PseudoState as P,
    SeatId, UiTree,
    behaviors::Interaction,
    input::ControlKeys,
    semantics::{SemanticsFlags, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, ControlEvent, ControlInput, authored_order, input::RoutedInput};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    ControlState, EditKey, PartCardinality as Count, PartId, PortKind, ValuePort, WriteIssue,
    WriteRejection,
    controls::Behavior,
    projector::{Projection, activatable, activation},
    registry::{INPUT, TRIGGER, action_port, project, schema_parts, value_ports},
};

const SUBMIT: &str = "submit";
const LABEL: PartId = PartId("label");
const ERROR: PartId = PartId("error");
const STATUS: &[&str] = &[
    "data-dirty",
    "data-touched",
    "data-filled",
    "data-valid",
    "data-invalid",
    "data-validating",
    "data-focused",
    "data-disabled",
    "data-error",
    "data-error-code",
];
const FIELD_PARTS: [ControlPartSpec; 3] = [
    ControlPartSpec::new(INPUT.0, Count::One),
    ControlPartSpec::new(LABEL.0, Count::ZeroOrOne),
    ControlPartSpec::new(ERROR.0, Count::ZeroOrOne),
];
const FIELDSET_PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(LABEL.0, Count::ZeroOrOne)];
const FORM_PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrOne),
    ControlPartSpec::new(LABEL.0, Count::ZeroOrOne),
];
const TEXT_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);

pub(crate) const FIELD: ControlSpec = ControlSpec {
    tag: "field",
    kind: ControlKind::Field,
    sandbox_tag: SandboxTags::BOX,
    parts: &FIELD_PARTS,
    ports: &value_ports(TEXT_VALUE),
    schema_parts: &schema_parts(FIELD_PARTS),
    properties: &[
        TEXT_VALUE.value_properties()[0],
        TEXT_VALUE.value_properties()[1],
        PropSpec::new("required", PropType::Bool),
        PropSpec::new("required-message", PropType::Text),
        PropSpec::new("valid", PropType::Bool),
        PropSpec::new("error", PropType::Text),
        PropSpec::new("error-code", PropType::Text),
    ],
    projections: &[
        project(None, Role::Group, P::INVALID, STATUS),
        project(Some(INPUT), Role::Auto, P::INVALID, STATUS),
        project(Some(ERROR), Role::Auto, P::empty(), STATUS),
    ],
    focus_owner: Some(INPUT),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
};

pub(crate) const FIELDSET: ControlSpec = ControlSpec {
    tag: "fieldset",
    kind: ControlKind::Fieldset,
    parts: &FIELDSET_PARTS,
    ports: &[],
    schema_parts: &schema_parts(FIELDSET_PARTS),
    properties: &[],
    projections: &[project(None, Role::Group, P::INVALID, STATUS)],
    focus_owner: None,
    ..FIELD
};

pub(crate) const FORM: ControlSpec = ControlSpec {
    tag: "form",
    kind: ControlKind::Form,
    parts: &FORM_PARTS,
    ports: &[action_port(SUBMIT)],
    schema_parts: &schema_parts(FORM_PARTS),
    projections: &[
        project(None, Role::Form, P::INVALID, STATUS),
        project(Some(TRIGGER), Role::Button, P::empty(), &["data-disabled"]),
    ],
    focus_owner: Some(TRIGGER),
    ..FIELDSET
};

#[derive(Debug)]
pub(crate) enum FormBehavior {
    Field(Field),
    Group(FieldGroup),
}

/// Identifies one host validation request for a retained field and port binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValidationKey {
    pub control: ControlId,
    pub binding_generation: u32,
    pub validation_generation: u64,
}

/// The host validation state of the current field value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum FieldValidationState {
    #[default]
    Idle,
    Pending(ValidationKey),
    Valid,
    Invalid(WriteRejection),
}

#[derive(Debug, Default)]
pub(crate) struct Field {
    required: bool,
    required_message: Option<SmolStr>,
    external_valid: Option<bool>,
    external_error: Option<WriteRejection>,
    issue: Option<WriteRejection>,
    validation: FieldValidationState,
    binding_generation: u32,
    editor_binding: Option<(NodeId, Option<(ControlId, u32)>)>,
    validation_generation: u64,
    validated_value: Option<Box<FieldValue>>,
    status: FieldStatus,
    submitted: bool,
    input: Option<NodeId>,
    text_port: Option<NodeId>,
    previous: Option<FieldValue>,
    containers: SmallVec<[ControlId; 2]>,
}

impl Field {
    fn invalidate_validation(&mut self) {
        self.validation_generation = self.validation_generation.wrapping_add(1);
        self.validation = FieldValidationState::Idle;
        self.validated_value = None;
    }
}

#[derive(Debug, Default)]
pub(crate) struct FieldGroup {
    fields: FxHashMap<ControlId, FieldStatus>,
    counts: [usize; 7],
    disabled: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FieldStatus {
    dirty: bool,
    touched: bool,
    filled: bool,
    focused: bool,
    disabled: bool,
    valid: Option<bool>,
    validating: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum FieldValue {
    SecretLength(usize),
    Value(UiValue),
}

impl FieldValue {
    fn filled(&self) -> bool {
        match self {
            Self::SecretLength(length) => *length != 0,
            Self::Value(value) => match value {
                UiValue::Null | UiValue::Bool(false) => false,
                UiValue::Str(value) => !value.is_empty(),
                UiValue::List(values) => !values.is_empty(),
                _ => true,
            },
        }
    }
}

impl FormBehavior {
    pub(crate) fn new(kind: ControlKind) -> Self {
        if kind == ControlKind::Field {
            Self::Field(Field::default())
        } else {
            Self::Group(FieldGroup::default())
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        if let Self::Field(field) = self {
            field.required = prop("required").as_bool().unwrap_or_default();
            field.required_message = message(prop("required-message"));
            field.external_valid = prop("valid").as_bool();
            field.external_error = message(prop("error")).map(|message| WriteRejection {
                code: code(prop("error-code"), "external"),
                message,
            });
        }
    }

    pub(crate) fn default_value(&self) -> UiValue {
        UiValue::Null
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        matches!(self, Self::Field(field) if field.text_port.is_some())
            && matches!(value, UiValue::Str(_) | UiValue::Null)
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let (status, issue) = match self {
            Self::Field(field) => (field.status, field.issue.as_ref()),
            Self::Group(group) => (group.status(), None),
        };
        let label = control.part(LABEL);
        let error = control.part(ERROR);
        let inputs = control.part(INPUT);
        for (node, part) in std::iter::once((control.root, None))
            .chain(inputs.map(|node| (node, Some(INPUT))))
            .chain(error.map(|node| (node, Some(ERROR))))
        {
            let mut projection = status.projection();
            if matches!(self, Self::Field(field) if field.text_port == Some(node)) {
                projection.pseudo.set(
                    P::READ_ONLY,
                    !control.writable() || control.waiting_for_receipt(),
                );
            }
            if part == Some(ERROR) {
                projection.semantics.inert = issue.is_none();
            } else {
                projection.semantics.labelled_by = label;
                projection.semantics.described_by = error.filter(|_| issue.is_some());
            }
            if part.is_none() {
                projection.semantics.controls.extend(inputs);
            }
            if let Some(issue) = issue {
                projection.attr("data-error", issue.message.clone());
                projection.attr("data-error-code", issue.code.clone());
                if error.is_none() {
                    projection.semantics.description = Some(issue.message.clone());
                }
            }
            projector.project(tree, control.spec, node, part, projection);
        }
        let feedback = issue.map_or("", |issue| issue.message.as_str());
        if let Some(error) = error
            && matches!(tree.kind(error), Some(NodeKind::Text(text)) if text != feedback)
        {
            let _ = tree
                .node_mut(error)
                .and_then(|mut node| node.set_text(feedback));
        }
        if control.spec.kind == ControlKind::Form {
            let submit = control.part(TRIGGER);
            let writable = |node| {
                control.actions.contains_key(&(SUBMIT, node))
                    || control.actions.contains_key(&(SUBMIT, control.root))
            };
            if let Some(node) = submit {
                activation(tree, node, FocusMode::All, ControlKeys::empty());
                let mut projection = Projection::default();
                projection.semantics.actions = activatable(writable(node));
                projector.project(tree, control.spec, node, Some(TRIGGER), projection);
            }
        }
    }
}

impl FieldStatus {
    fn flags(self) -> [bool; 7] {
        [
            self.dirty,
            self.touched,
            self.filled,
            self.focused,
            !self.disabled && self.valid == Some(true),
            !self.disabled && self.valid == Some(false),
            self.validating,
        ]
    }

    fn projection(self) -> Projection {
        let mut projection = Projection::default();
        projection.semantics.aria_disabled = self.disabled;
        for (key, enabled) in [
            ("data-dirty", self.dirty),
            ("data-touched", self.touched),
            ("data-filled", self.filled),
            ("data-focused", self.focused),
            ("data-disabled", self.disabled),
            ("data-validating", self.validating),
        ] {
            if enabled {
                projection.attr(key, "true");
            }
        }
        if let Some(valid) = self.valid {
            projection.attr("data-valid", if valid { "true" } else { "false" });
            projection.pseudo.set(P::INVALID, !valid);
        }
        projection
    }
}

impl FieldGroup {
    fn update(&mut self, field: ControlId, next: Option<FieldStatus>) -> bool {
        if self.fields.get(&field).copied() == next {
            return false;
        }
        let previous = if let Some(next) = next {
            self.fields.insert(field, next)
        } else {
            self.fields.remove(&field)
        };
        let before = previous.unwrap_or_default().flags();
        let after = next.unwrap_or_default().flags();
        for (count, (before, after)) in self.counts.iter_mut().zip(before.into_iter().zip(after)) {
            *count = *count + usize::from(after) - usize::from(before);
        }
        true
    }

    fn status(&self) -> FieldStatus {
        let [dirty, touched, filled, focused, valid, invalid, validating] = self.counts;
        FieldStatus {
            dirty: dirty != 0,
            touched: touched != 0,
            filled: filled != 0,
            focused: focused != 0,
            disabled: self.disabled,
            valid: if invalid != 0 {
                Some(false)
            } else if valid != 0 {
                Some(true)
            } else {
                None
            },
            validating: validating != 0,
        }
    }
}

fn message(value: UiValue) -> Option<SmolStr> {
    value
        .as_str()
        .filter(|message| !message.is_empty())
        .map(SmolStr::new)
}

fn code(value: UiValue, fallback: &'static str) -> SmolStr {
    message(value).unwrap_or_else(|| fallback.into())
}

fn field_issue(field: &Field, issue: Option<WriteRejection>) -> Option<WriteRejection> {
    let missing = field.required && !field.status.filled && !field.status.disabled;
    issue
        .or_else(|| field.external_error.clone())
        .or_else(|| match &field.validation {
            FieldValidationState::Invalid(rejection) => Some(rejection.clone()),
            _ => None,
        })
        .or_else(|| {
            (missing && (field.status.dirty || field.submitted)).then(|| WriteRejection {
                code: "valueMissing".into(),
                message: field
                    .required_message
                    .clone()
                    .unwrap_or_else(|| "This field is required.".into()),
            })
        })
}

impl BaseRuntime {
    /// Starts host validation for the field's current value. Enabled pending fields block submit.
    pub fn begin_field_validation(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
    ) -> Option<ValidationKey> {
        self.live_field(tree, id)?;
        self.refresh_field(tree, id, false, false);
        let (field, binding_generation) = self.live_field(tree, id)?;
        let value = field.previous.clone()?;
        field.invalidate_validation();
        let key = ValidationKey {
            control: id,
            binding_generation,
            validation_generation: field.validation_generation,
        };
        field.validation = FieldValidationState::Pending(key);
        field.validated_value = Some(Box::new(value));
        self.refresh_field(tree, id, false, false);
        Some(key)
    }

    /// Applies a host result only while its request is current for this field and binding.
    pub fn resolve_field_validation(
        &mut self,
        tree: &mut UiTree,
        key: ValidationKey,
        result: Result<(), WriteRejection>,
    ) -> bool {
        let Some((field, generation)) = self.live_field(tree, key.control) else {
            return false;
        };
        if generation != key.binding_generation
            || field.validation != FieldValidationState::Pending(key)
        {
            return false;
        }
        self.refresh_field(tree, key.control, false, false);
        let Some((field, _)) = self.live_field(tree, key.control) else {
            return false;
        };
        if field.validation != FieldValidationState::Pending(key) {
            return false;
        }
        field.validation = match result {
            Ok(()) => FieldValidationState::Valid,
            Err(issue) => FieldValidationState::Invalid(issue),
        };
        self.refresh_field(tree, key.control, false, false);
        true
    }

    /// Returns retained host validation state for a mounted field.
    pub fn field_validation_state(&self, id: ControlId) -> Option<&FieldValidationState> {
        let Behavior::Form(behavior) = &self.controls.get(id)?.behavior else {
            return None;
        };
        let FormBehavior::Field(field) = behavior.as_ref() else {
            return None;
        };
        Some(&field.validation)
    }

    fn live_field(&mut self, tree: &UiTree, id: ControlId) -> Option<(&mut Field, u32)> {
        let control = self.controls.get_mut(id)?;
        if self.owner.is_none_or(|owner| owner.0 != tree.id())
            || tree.kind(control.root).is_none()
            || tree.pseudo_state(control.root).contains(P::EXITING)
            || !control
                .part(INPUT)
                .is_some_and(|node| tree.kind(node).is_some())
        {
            return None;
        }
        let generation = control.generation;
        let Behavior::Form(behavior) = &mut control.behavior else {
            return None;
        };
        let FormBehavior::Field(field) = behavior.as_mut() else {
            return None;
        };
        Some((field, generation))
    }

    /// Clears host validation before the caller projects the changed or cancelled field.
    pub(super) fn invalidate_field_validation(&mut self, id: ControlId) {
        if let Some(control) = self.controls.get_mut(id)
            && let Behavior::Form(behavior) = &mut control.behavior
            && let FormBehavior::Field(field) = behavior.as_mut()
        {
            field.invalidate_validation();
        }
    }

    pub(super) fn configure_text_field(
        &mut self,
        tree: &UiTree,
        mount: &MountedBlueprint,
        id: ControlId,
    ) -> bool {
        let control = &mut self.controls[id];
        let input = control.part(INPUT);
        let Behavior::Form(behavior) = &mut control.behavior else {
            return false;
        };
        let FormBehavior::Field(field) = behavior.as_mut() else {
            return false;
        };
        // The Field can own the port when the editor has no authored value of its own.
        let next = input.filter(|&node| {
            tree.text_edit(node)
                .and_then(|edit| edit.config())
                .is_some()
                && !tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
                && mount.property_source(node, "value").is_none()
                && mount.write_binding(node, "value").is_none()
                && ["value", "default-value"]
                    .into_iter()
                    .any(|prop| mount.property_source(control.root, prop).is_some())
        });
        std::mem::replace(&mut field.text_port, next) != next
    }

    pub(super) fn text_field_input(&self, id: ControlId) -> Option<NodeId> {
        match &self.controls.get(id)?.behavior {
            Behavior::Form(behavior) => match behavior.as_ref() {
                FormBehavior::Field(field) => field.text_port,
                FormBehavior::Group(_) => None,
            },
            _ => None,
        }
    }

    pub(super) fn text_field_at(&self, node: NodeId) -> Option<ControlId> {
        let owner = self.part_owner(node)?;
        (owner.part == INPUT && self.text_field_input(owner.control) == Some(node))
            .then_some(owner.control)
    }

    pub(super) fn sync_form(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(control) = self.controls.get(id) else {
            return;
        };
        if let Behavior::Form(behavior) = &control.behavior {
            match behavior.as_ref() {
                FormBehavior::Field(field) => {
                    if let Some(input) = field.text_port
                        && tree.marked_range_utf16(input).is_none()
                        && !tree.semantic_flags(input).contains(SemanticsFlags::SECRET)
                    {
                        let text = control.displayed_value().as_str().unwrap_or_default();
                        if matches!(tree.kind(input), Some(NodeKind::Text(current)) if current != text)
                        {
                            let _ = tree
                                .node_mut(input)
                                .and_then(|mut node| node.set_text(text));
                        }
                        if tree.focused() == Some(input)
                            && tree.window_has_focus(tree.interaction_root(input))
                            && control.writable()
                            && !control.waiting_for_receipt()
                            && !tree.is_text_editing(input)
                        {
                            tree.set_text_editing(input, true);
                        }
                    }
                    self.refresh_field(tree, id, false, false);
                }
                FormBehavior::Group(group) => {
                    let disabled = tree.pseudo_state(control.root).contains(P::DISABLED);
                    if group.disabled != disabled {
                        let fields: SmallVec<[_; 8]> = group.fields.keys().copied().collect();
                        if let Behavior::Form(behavior) = &mut self.controls[id].behavior
                            && let FormBehavior::Group(group) = behavior.as_mut()
                        {
                            group.disabled = disabled;
                        }
                        for field in fields {
                            self.refresh_field(tree, field, false, false);
                        }
                    }
                }
            }
        } else if let Some(owner) = tree
            .parent(control.root)
            .and_then(|parent| self.part_owner(parent))
            && owner.part == INPUT
            && self.controls[owner.control].spec.kind == ControlKind::Field
        {
            self.refresh_field(tree, owner.control, false, false);
        }
    }

    pub(super) fn retire_form(&mut self, tree: &mut UiTree, id: ControlId) {
        self.invalidate_field_validation(id);
        let Some(control) = self.controls.get_mut(id) else {
            return;
        };
        if let Behavior::Form(behavior) = &mut control.behavior
            && let FormBehavior::Field(field) = behavior.as_mut()
        {
            for group in std::mem::take(&mut field.containers) {
                self.update_group(tree, group, id, None);
            }
        }
    }

    fn update_group(
        &mut self,
        tree: &mut UiTree,
        group: ControlId,
        field: ControlId,
        status: Option<FieldStatus>,
    ) {
        let Some(control) = self.controls.get_mut(group) else {
            return;
        };
        if let Behavior::Form(behavior) = &mut control.behavior
            && let FormBehavior::Group(group) = behavior.as_mut()
            && group.update(field, status)
            && let Some(projector) = &self.projector
        {
            control.behavior.project(projector, tree, control);
        }
    }

    fn form_containers(&self, tree: &UiTree, root: NodeId) -> SmallVec<[ControlId; 2]> {
        let mut containers = SmallVec::new();
        for id in std::iter::successors(tree.parent(root), |&node| tree.parent(node))
            .filter_map(|node| self.control(node))
        {
            match self.controls[id].spec.kind {
                ControlKind::Fieldset => containers.push(id),
                ControlKind::Form => {
                    containers.push(id);
                    break;
                }
                _ => {}
            }
        }
        containers
    }

    fn field_binding(&self, tree: &UiTree, input: NodeId) -> (NodeId, Option<&ControlState>) {
        let nested = tree
            .children(input)
            .iter()
            .filter_map(|&node| self.controls.get(self.control(node)?))
            .find(|control| control.spec.value_port().is_some());
        let target = nested
            .and_then(|control| control.part(INPUT).or_else(|| control.part(TRIGGER)))
            .unwrap_or(input);
        (target, nested)
    }

    fn observe_field(
        tree: &UiTree,
        target: NodeId,
        nested: Option<&ControlState>,
    ) -> (Option<FieldValue>, Option<WriteRejection>, bool) {
        let secret = tree.semantic_flags(target).contains(SemanticsFlags::SECRET);
        let value = tree.marked_range_utf16(target).is_none().then(|| {
            if let Some(draft) = nested
                .filter(|control| !control.secret && !secret)
                .and_then(|control| control.draft.as_ref())
            {
                draft.text.as_ref().map_or_else(
                    || FieldValue::Value(draft.value.clone()),
                    |text| FieldValue::Value(UiValue::from(text.as_str())),
                )
            } else if let Some(text) = tree
                .text_edit(target)
                .filter(|edit| edit.config().is_some())
            {
                if secret {
                    FieldValue::SecretLength(text.draft().len())
                } else {
                    FieldValue::Value(UiValue::from(text.draft()))
                }
            } else if let Some(control) = nested.filter(|control| !control.secret && !secret) {
                FieldValue::Value(control.accepted_value().clone())
            } else {
                FieldValue::Value(UiValue::Null)
            }
        });
        let issue = nested
            .and_then(|control| control.issue())
            .map(|issue| match issue {
                WriteIssue::Rejected(rejection) => rejection.clone(),
                WriteIssue::Conflict { .. } => WriteRejection {
                    code: "conflict".into(),
                    message: "The value changed while editing.".into(),
                },
            });
        let edited = nested.is_some_and(|control| {
            control.draft.as_ref().map_or(
                control.change_source() != ChangeSource::Programmatic,
                |draft| {
                    draft.source != ChangeSource::Programmatic
                        && (draft.text.is_some() || draft.value != *control.accepted_value())
                },
            )
        });
        (value, issue, edited)
    }

    fn refresh_field(&mut self, tree: &mut UiTree, id: ControlId, edited: bool, blurred: bool) {
        let Some(control) = self.controls.get(id) else {
            return;
        };
        let root = control.root;
        let binding_generation = control.generation;
        let input = control.part(INPUT);
        let focused = tree.pseudo_state(root).contains(P::FOCUS_WITHIN);
        let containers = self.form_containers(tree, root);
        let (editor, nested) = input.map_or((root, None), |input| self.field_binding(tree, input));
        let editor_binding = input.map(|_| {
            (
                editor,
                nested.and_then(|control| Some((self.control(control.root)?, control.generation))),
            )
        });
        let disabled = tree.pseudo_state(editor).contains(P::DISABLED);
        let managed = self.text_field_input(id).map(|_| control);
        let (value, issue, nested_edit) = Self::observe_field(tree, editor, managed.or(nested));
        let Behavior::Form(behavior) = &mut self.controls[id].behavior else {
            return;
        };
        let FormBehavior::Field(field) = behavior.as_mut() else {
            return;
        };
        let previous = field.status;
        if field.input != input {
            field.status = FieldStatus::default();
            field.previous = None;
            field.input = input;
            field.invalidate_validation();
        }
        if field.binding_generation != binding_generation || field.editor_binding != editor_binding
        {
            field.binding_generation = binding_generation;
            field.editor_binding = editor_binding;
            field.invalidate_validation();
        }
        if let Some(value) = value {
            let changed = field
                .previous
                .as_ref()
                .is_some_and(|before| *before != value);
            if field
                .validated_value
                .as_deref()
                .is_some_and(|validated| validated != &value)
            {
                field.invalidate_validation();
            }
            if changed {
                field.status.dirty |= edited || nested_edit;
            }
            field.status.filled = value.filled();
            field.previous = Some(value);
        }
        field.status.touched |= blurred || previous.focused && !focused;
        field.status.focused = focused;
        field.status.disabled = disabled;
        field.status.validating = matches!(field.validation, FieldValidationState::Pending(_));
        let next_issue = field_issue(field, issue);
        let issue_changed = field.issue != next_issue;
        field.issue = next_issue;
        field.status.valid = if field.issue.is_some() || field.external_valid == Some(false) {
            Some(false)
        } else if field.required && !disabled {
            field.status.filled.then_some(true)
        } else if field.validation == FieldValidationState::Valid {
            Some(true)
        } else {
            field.external_valid
        };
        let status = field.status;
        let old_containers = (field.containers != containers)
            .then(|| std::mem::replace(&mut field.containers, containers.clone()));
        if (previous != status || issue_changed)
            && let Some(projector) = &self.projector
        {
            let control = &self.controls[id];
            control.behavior.project(projector, tree, control);
        }
        if let Some(old_containers) = &old_containers {
            for &group in old_containers
                .iter()
                .filter(|group| !containers.contains(group))
            {
                self.update_group(tree, group, id, None);
            }
        }
        for group in containers {
            self.update_group(tree, group, id, Some(status));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_form(
        &mut self,
        tree: &mut UiTree,
        _store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        if control.part(TRIGGER) != Some(target)
            && !(target == control.root
                && matches!(source, ChangeSource::Programmatic | ChangeSource::Agent))
        {
            return None;
        }
        self.submit_form(tree, surface, id, target, seat, source)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_form(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        if control.spec.kind != ControlKind::Form
            || !tree.can_interact_for_seat(surface, seat, target, Interaction::Activate)
        {
            return None;
        }
        let Behavior::Form(behavior) = &control.behavior else {
            return None;
        };
        let FormBehavior::Group(group) = behavior.as_ref() else {
            return None;
        };
        let root = control.root;
        let fields: SmallVec<[_; 8]> = group.fields.keys().copied().collect();
        if !fields.is_empty()
            && self.active_edits.iter().any(|&id| {
                self.field_at(tree, self.controls[id].root)
                    .is_some_and(|field| group.fields.contains_key(&field))
            })
        {
            return None;
        }
        if fields.iter().any(|id| {
            self.controls
                .get(*id)
                .and_then(|field| field.part(INPUT))
                .is_some_and(|node| {
                    tree.marked_range_utf16(self.field_binding(tree, node).0)
                        .is_some()
                })
        }) {
            return None;
        }
        let mut invalid = false;
        let mut validating = false;
        let mut first: Option<(SmallVec<[usize; 4]>, NodeId, ControlId)> = None;
        for field in fields {
            if let Some(control) = self.controls.get_mut(field)
                && let Behavior::Form(behavior) = &mut control.behavior
                && let FormBehavior::Field(state) = behavior.as_mut()
            {
                state.submitted = true;
            }
            self.refresh_field(tree, field, false, false);
            let Some(control) = self.controls.get(field) else {
                continue;
            };
            let Behavior::Form(behavior) = &control.behavior else {
                continue;
            };
            let FormBehavior::Field(state) = behavior.as_ref() else {
                continue;
            };
            if state.status.disabled {
                continue;
            }
            validating |= state.status.validating;
            if state.status.valid != Some(false) {
                continue;
            }
            invalid = true;
            if let Some(input) = control.part(INPUT) {
                let (editor, _) = self.field_binding(tree, input);
                if tree.focus_mode(editor) != FocusMode::None
                    && tree.can_interact_for_seat(surface, seat, editor, Interaction::Focus)
                {
                    let order = authored_order(tree, root, editor);
                    if first
                        .as_ref()
                        .is_none_or(|(previous, ..)| order < *previous)
                    {
                        first = Some((order, editor, field));
                    }
                }
            }
        }
        if invalid {
            if let Some((_, editor, field)) = first {
                let previous = tree
                    .focused_for_seat(seat)
                    .and_then(|node| self.field_at(tree, node));
                if tree.set_focus_for_seat(surface, seat, editor) {
                    if let Some(previous) = previous.filter(|&previous| previous != field) {
                        self.refresh_field(tree, previous, false, true);
                    }
                    self.refresh_field(tree, field, false, false);
                }
            }
            return None;
        }
        if validating {
            return None;
        }
        self.emit_control_action(tree, id, target, surface, seat, source, SUBMIT, None)
    }

    pub(super) fn field_at(&self, tree: &UiTree, node: NodeId) -> Option<ControlId> {
        std::iter::successors(Some(node), |&node| tree.parent(node))
            .filter_map(|node| self.part_owner(node))
            .find(|owner| {
                owner.part == INPUT && self.controls[owner.control].spec.kind == ControlKind::Field
            })
            .map(|owner| owner.control)
    }

    pub(super) fn route_text_field(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let (Some(node), SeatId::PRIMARY) = (input.before, input.event.seat()) else {
            return false;
        };
        let Some(id) = self.text_field_at(node) else {
            return false;
        };
        let source = input.source();
        let tree = &mut *input.tree;
        if tree.marked_range_utf16(node).is_some()
            || tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
        {
            return false;
        }
        let control = &self.controls[id];
        let phase = control.draft_phase();
        let blurred = tree.focused() != Some(node);
        let editing = tree.is_text_editing(node);
        let enter = !input.composing
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
            if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter));
        let escape = !input.composing
            && (matches!(input.event, InputEvent::Cancel { .. })
                || matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
                if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut()));
        if escape && !editing && phase.is_some() {
            self.cancel_edit(tree, id, false, fret_core::ChangeReason::Escape);
            self.project(tree, id);
            return true;
        }
        if control.waiting_for_receipt() {
            return enter;
        }
        if !control.writable() || control.port.is_secret(input.store) {
            return false;
        }
        let policy = match control.port {
            ValuePort::TwoWay { write, .. } => Some(write.commit),
            _ => None,
        };
        if blurred && policy == Some(CommitPolicy::Enter) {
            self.cancel_edit(tree, id, false, fret_core::ChangeReason::Blur);
            self.project(tree, id);
            return false;
        }
        let Some(text) = tree.text_edit(node).map(|edit| edit.draft()) else {
            return false;
        };
        let current = control
            .draft_value()
            .unwrap_or_else(|| control.accepted_value());
        let changed = current.as_str().unwrap_or_default() != text;
        let confirm = enter && !editing;
        let submit = match policy {
            Some(CommitPolicy::Change) => changed || phase.is_some() && confirm,
            Some(CommitPolicy::Blur) => blurred,
            _ => confirm || blurred,
        };
        if !changed && !(submit && phase.is_some()) {
            if confirm && !blurred && policy == Some(CommitPolicy::Blur) {
                tree.set_text_editing(node, true);
            }
            return enter && phase.is_some();
        }
        let value = UiValue::from(text);
        let event = if submit {
            ControlEvent::Commit(value)
        } else {
            ControlEvent::Preview(value)
        };
        let reason = if blurred {
            fret_core::ChangeReason::Blur
        } else if input.ime_commit {
            fret_core::ChangeReason::ImeCommit
        } else {
            fret_core::ChangeReason::Typing
        };
        self.handle_with_reason(
            tree,
            input.store,
            input.surface,
            ControlInput {
                target: node,
                source,
                seat: SeatId::PRIMARY,
                event,
            },
            reason,
        );
        enter && (confirm || phase.is_some())
    }

    pub(super) fn route_form(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let seat = input.event.seat();
        let source = input.source();
        let tree = &mut *input.tree;
        let focused = tree.focused_for_seat(seat);
        if input.before == focused && matches!(input.event, InputEvent::PointerMove { .. }) {
            return false;
        }
        let before = input.before.and_then(|node| self.field_at(tree, node));
        let after = if focused == input.before {
            before
        } else {
            focused.and_then(|node| self.field_at(tree, node))
        };
        let edited = matches!(input.event, InputEvent::TextCommit(_))
            || !input.composing && matches!(input.event, InputEvent::KeyDown { .. });
        if let Some(field) = before.filter(|field| Some(*field) != after) {
            let blurred = !tree
                .pseudo_state(self.controls[field].root)
                .contains(P::FOCUS_WITHIN);
            self.refresh_field(tree, field, edited, blurred);
        }
        if let Some(field) = after {
            self.refresh_field(tree, field, edited && before == after, false);
        }
        let enter = matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
            if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut());
        if input.composing || input.confirmed_field_edit || !enter {
            return false;
        }
        let Some((field, editor)) = before.zip(input.before) else {
            return false;
        };
        if !tree
            .text_edit(editor)
            .and_then(|edit| edit.config())
            .is_some_and(|config| !config.multiline)
        {
            return false;
        }
        let Behavior::Form(behavior) = &self.controls[field].behavior else {
            return false;
        };
        let FormBehavior::Field(field) = behavior.as_ref() else {
            return false;
        };
        let Some(id) = field.containers.last().copied().filter(|&id| {
            self.controls
                .get(id)
                .is_some_and(|control| control.spec.kind == ControlKind::Form)
        }) else {
            return false;
        };
        let control = &self.controls[id];
        let target = control.part(TRIGGER).unwrap_or(control.root);
        if !control.actions.contains_key(&(SUBMIT, target))
            && !control.actions.contains_key(&(SUBMIT, control.root))
        {
            return false;
        }
        self.submit_form(tree, input.surface, id, target, seat, source);
        true
    }
}
