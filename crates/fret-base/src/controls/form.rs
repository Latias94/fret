use std::sync::Arc;

use fret_core::{
    ChangeReason, ChangeSource, CommitPolicy, EditPhase, EventKind, FocusMode, InputEvent, KeyCode,
    NodeId, NodeKind, OccupantId, PseudoState as P, SeatId, TransactionId, UiAction, UiTree,
    WriteBinding,
    behaviors::Interaction,
    input::{ControlKeys, EditReceiptDependency},
    semantics::{ControlSemantics, SemanticsFlags, SemanticsProperties, SemanticsRole as Role},
};
use fret_data::{
    DataStore, PathId, SandboxTags, UiValue, WriterAuthority,
    frame::SettlementOutcome,
    patch::{EventRoute, MountedBlueprint},
    schema::{PropSpec, PropType},
    store::SecretFieldAttrGrant,
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{BaseRuntime, ControlEvent, ControlInput, authored_order, input::RoutedInput};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    ControlState, EditKey, EditOrigin, PartCardinality as Count, PartId, PortKind, ValuePort,
    WriteIssue, WriteRejection,
    controls::Behavior,
    projector::{Projection, activatable, activation},
    registry::{INPUT, TRIGGER, action_port, project, schema_parts, value_ports},
};

const SUBMIT: &str = "submit";
const LABEL: PartId = PartId("label");
const ERROR: PartId = PartId("error");
const ERROR_TEXT: PartId = PartId("error-text");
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
const FIELD_PARTS: [ControlPartSpec; 4] = [
    ControlPartSpec::new(INPUT.0, Count::OneOrMore),
    ControlPartSpec::new(LABEL.0, Count::ZeroOrOne),
    ControlPartSpec::new(ERROR.0, Count::ZeroOrOne),
    ControlPartSpec::new(ERROR_TEXT.0, Count::ZeroOrOne),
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
        project(Some(ERROR), Role::Alert, P::empty(), STATUS),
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
    Field(Box<Field>),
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
    target: Option<FieldTarget>,
    editor_occupant: Option<OccupantId>,
    native_write: Option<(NodeId, WriteBinding)>,
    private: bool,
    feedback: Option<FieldFeedback>,
    input_projection: Option<(OccupantId, OccupantId)>,
    validation_generation: u64,
    validated_value: Option<Box<FieldValue>>,
    status: FieldStatus,
    submitted: bool,
    edited: bool,
    input: Option<NodeId>,
    text_port: Option<NodeId>,
    accepted_text: Option<SmolStr>,
    explicit_submit_editor: Option<NodeId>,
    pending_submit: Option<PendingSubmit>,
    baseline: Option<Box<FieldValue>>,
    previous: Option<FieldValue>,
    containers: SmallVec<[ControlId; 2]>,
}

#[derive(Debug)]
struct PendingSubmit {
    write: SubmitWrite,
    outcome: Option<SettlementOutcome>,
    form: ControlId,
    origin: EditOrigin,
    editor: OccupantId,
    trigger: OccupantId,
    surface: OccupantId,
    seat_generation: u64,
    route: (NodeId, EventRoute),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubmitWrite {
    Field(EditKey),
    NativeText(TransactionId),
}

impl Field {
    fn invalidate_validation(&mut self) {
        self.validation_generation = self.validation_generation.wrapping_add(1);
        self.validation = FieldValidationState::Idle;
        self.validated_value = None;
    }

    fn public_status(&self, private: bool) -> FieldStatus {
        if private {
            FieldStatus {
                dirty: false,
                filled: false,
                validating: false,
                ..self.status
            }
        } else {
            self.status
        }
    }

    fn public_issue(&self, _private: bool) -> Option<&WriteRejection> {
        self.issue.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FieldControl {
    id: ControlId,
    root: NodeId,
    generation: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FieldTarget {
    owner: NodeId,
    editor: Option<NodeId>,
    control: Option<FieldControl>,
    delegated: bool,
}

impl FieldTarget {
    fn is_disabled(self, tree: &UiTree) -> bool {
        // Use interaction state so the Field's own ARIA projection cannot keep it disabled.
        tree.pseudo_state(self.owner).contains(P::DISABLED)
    }

    fn binding(self) -> (Option<NodeId>, Option<FieldControl>) {
        (
            self.editor
                .or_else(|| self.control.is_none().then_some(self.owner)),
            self.control,
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct FieldFeedback {
    owner: NodeId,
    required: bool,
    invalid: bool,
    error: Option<NodeId>,
    description: Option<SmolStr>,
    described_by: SmallVec<[NodeId; 4]>,
    labelled_by: SmallVec<[NodeId; 4]>,
}

impl FieldFeedback {
    pub(super) fn apply(&self, node: NodeId, projection: &mut Projection) {
        if node == self.owner {
            projection.pseudo |= self.state();
            self.merge(&mut projection.semantics);
        }
    }

    fn state(&self) -> P {
        if self.invalid { P::INVALID } else { P::empty() }
    }

    fn merge(&self, semantics: &mut ControlSemantics) {
        if self.required || self.error.is_some() {
            let properties = semantics.properties_mut();
            if self.required {
                properties.required = Some(true);
            }
            properties.error_message = properties.error_message.or(self.error);
        }
        semantics
            .additional_descriptions
            .extend(self.described_by.iter().copied().chain(self.error));
        semantics
            .additional_labels
            .extend_from_slice(&self.labelled_by);
        if let Some(description) = &self.description
            && semantics.description.is_none()
        {
            semantics.description = Some(description.clone());
        }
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
    Secret { revision: u64, filled: bool },
    Value(UiValue),
}

impl FieldValue {
    fn filled(&self) -> bool {
        match self {
            Self::Secret { filled, .. } => *filled,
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
            Self::Field(Box::default())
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
        if matches!(self, Self::Group(_)) {
            self.project_with_input(projector, tree, control, None);
        }
    }

    fn project_with_input(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        input_projection: Option<(OccupantId, OccupantId)>,
    ) {
        let (status, issue) = match self {
            Self::Field(field) => {
                let private = field.private
                    || control.secret
                    || field
                        .target
                        .and_then(|target| target.editor)
                        .is_some_and(|editor| {
                            tree.semantic_flags(editor).contains(SemanticsFlags::SECRET)
                        });
                (field.public_status(private), field.public_issue(private))
            }
            Self::Group(group) => (group.status(), None),
        };
        let mut labels: SmallVec<[NodeId; 4]> = tree
            .authored_semantics(control.root)
            .into_iter()
            .flat_map(|semantics| semantics.labelled_by_targets())
            .collect();
        if labels.is_empty() {
            labels.extend(control.part(LABEL));
        }
        let error = control.part(ERROR);
        let inputs = primary_part(tree, control, INPUT);
        let target = match self {
            Self::Field(field) => field.target,
            Self::Group(_) => None,
        };
        for (node, part) in std::iter::once((control.root, None))
            .chain(input_projection.map(|(_, target)| (target.node, Some(INPUT))))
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
                if tree
                    .authored_semantics(node)
                    .is_none_or(|semantics| semantics.labelled_by_targets().next().is_none())
                {
                    projection
                        .semantics
                        .additional_labels
                        .extend_from_slice(&labels);
                }
            }
            if part.is_none() {
                projection
                    .semantics
                    .controls
                    .extend(target.map(|target| target.owner).or(inputs));
                if let Self::Field(field) = self {
                    let mut properties = SemanticsProperties::default();
                    properties.required = field.required.then_some(true);
                    properties.error_message = error.filter(|_| issue.is_some());
                    if field.required || properties.error_message.is_some() {
                        projection.semantics.properties = Some(Arc::new(properties));
                    }
                    projection
                        .semantics
                        .additional_descriptions
                        .extend(error.filter(|_| issue.is_some()));
                }
            }
            if let Some(issue) = issue {
                projection.attr("data-error", issue.message.clone());
                projection.attr("data-error-code", issue.code.clone());
                if part.is_none() && error.is_none() {
                    projection.semantics.description = Some(issue.message.clone());
                }
            }
            if let Some((source, _)) = input_projection.filter(|_| part == Some(INPUT)) {
                projector.project_owned(
                    tree,
                    source,
                    node,
                    control.spec.projections,
                    part,
                    projection,
                );
            } else {
                projector.project(tree, control.spec, node, part, projection);
            }
        }
        let feedback = issue.map_or("", |issue| issue.message.as_str());
        if let Some(error) = control.part(ERROR_TEXT).or(error)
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

fn primary_part(tree: &UiTree, control: &ControlState, part: PartId) -> Option<NodeId> {
    let mut matches = control
        .parts
        .iter()
        .filter(|binding| binding.owner.part == part);
    let fallback = matches.next()?.node;
    if tree.parent(fallback) == Some(control.root) {
        return Some(fallback);
    }
    Some(
        matches
            .find(|binding| tree.parent(binding.node) == Some(control.root))
            .map_or(fallback, |binding| binding.node),
    )
}

fn text_editor(tree: &UiTree, node: NodeId) -> bool {
    tree.text_edit(node)
        .and_then(|edit| edit.config())
        .is_some()
}

fn control_focus_owner(tree: &UiTree, control: &ControlState) -> Option<NodeId> {
    if control.spec.kind == ControlKind::Combobox
        && let Some(trigger) = control.part(TRIGGER)
    {
        return Some(trigger);
    }
    let Some(part) = control.spec.focus_owner else {
        return (tree.focus_mode(control.root) != FocusMode::None).then_some(control.root);
    };
    let candidates = || {
        control
            .parts
            .iter()
            .filter(|binding| binding.owner.part == part)
            .map(|binding| binding.node)
            .filter(|&node| tree.focus_mode(node) == FocusMode::All && tree.is_available(node))
    };
    if matches!(
        control.spec.kind,
        ControlKind::RadioGroup | ControlKind::ToggleGroup
    ) && let Some(checked) =
        candidates().find(|&node| tree.pseudo_state(node).contains(P::CHECKED))
    {
        return Some(checked);
    }
    candidates().next().or_else(|| control.part(part))
}

fn primary_multiline_submit(tree: &UiTree, node: NodeId, event: &InputEvent) -> bool {
    matches!(event, InputEvent::KeyDown { stroke, repeat: false }
        if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter)
            && tree.shortcut_platform().is_primary(stroke.modifiers))
        && primary_multiline_enabled(tree, node)
}

fn primary_multiline_enabled(tree: &UiTree, node: NodeId) -> bool {
    tree.text_edit(node)
        .and_then(|edit| edit.config())
        .is_some_and(|config| config.multiline && config.submit_on_primary_enter)
}

fn field_issue(
    field: &Field,
    issue: Option<WriteRejection>,
    private: bool,
) -> Option<WriteRejection> {
    let missing = !private && field.required && !field.status.filled && !field.status.disabled;
    issue
        .or_else(|| field.external_error.clone())
        .or_else(|| match &field.validation {
            FieldValidationState::Invalid(rejection) => Some(rejection.clone()),
            _ => None,
        })
        .or_else(|| {
            (missing && (field.edited || field.submitted)).then(|| WriteRejection {
                code: "valueMissing".into(),
                message: field
                    .required_message
                    .clone()
                    .unwrap_or_else(|| "This field is required.".into()),
            })
        })
}

impl BaseRuntime {
    /// Starts host validation for the current value. Pending public fields block submit while enabled.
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

    /// Publishes one authorized attribute on a secret Field root for the current projection.
    /// Call after reconciliation. A subsequent Field projection clears the disclosure.
    pub fn publish_secret_field_attr(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        id: ControlId,
        (editor, path): (NodeId, PathId),
        attribute: &str,
        authorization: Option<&SecretFieldAttrGrant>,
    ) -> bool {
        if !self.owns(tree, store)
            || !matches!(attribute, "data-filled" | "data-dirty")
            || self.live_field(tree, id).is_none()
        {
            return false;
        }
        self.refresh_field(tree, id, false, false);
        let root = self.controls[id].root;
        let Some((field, _)) = self.live_field(tree, id) else {
            return false;
        };
        if !field.private {
            return false;
        }
        let allowed = field
            .target
            .is_some_and(|target| target.editor == Some(editor))
            && tree.semantic_flags(editor).contains(SemanticsFlags::SECRET)
            && store.allows_derived_field_attr(
                tree,
                (editor, Some(path)),
                root,
                attribute,
                authorization,
            );
        let enabled = match attribute {
            "data-filled" => field.status.filled,
            _ => field.status.dirty,
        };
        if let Some(projector) = &self.projector {
            tree.set_state_attr(
                root,
                projector.channel(),
                attribute,
                (allowed && enabled).then_some("true"),
            );
        }
        allowed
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
            field.pending_submit = None;
        }
    }

    pub(super) fn configure_text_field(
        &mut self,
        tree: &UiTree,
        mount: &MountedBlueprint,
        id: ControlId,
    ) -> bool {
        let target = self.field_target(tree, &self.controls[id]);
        let editor = target.and_then(|target| target.editor);
        let control = &mut self.controls[id];
        let Behavior::Form(behavior) = &mut control.behavior else {
            return false;
        };
        let FormBehavior::Field(field) = behavior.as_mut() else {
            return false;
        };
        let native_write =
            editor.and_then(|node| Some((node, mount.write_binding(node, "value")?)));
        if std::mem::replace(&mut field.native_write, native_write) != native_write
            && field
                .pending_submit
                .as_ref()
                .is_some_and(|pending| matches!(pending.write, SubmitWrite::NativeText(_)))
        {
            field.pending_submit = None;
        }
        field.explicit_submit_editor = editor.filter(|node| {
            mount.write_binding(*node, "value").is_some_and(|binding| {
                binding.commit == CommitPolicy::Blur && !primary_multiline_enabled(tree, *node)
            }) || mount.event_route(tree, *node, &EventKind::Submit).is_some()
        });
        // The Field can own the port when the editor has no authored value of its own.
        let next = editor.filter(|&node| {
            target.is_some_and(|target| target.control.is_none() && !target.delegated)
                && !tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
                && mount.property_source(node, "value").is_none()
                && mount.write_binding(node, "value").is_none()
                && ["value", "default-value"]
                    .into_iter()
                    .any(|prop| mount.property_source(control.root, prop).is_some())
        });
        let changed = std::mem::replace(&mut field.text_port, next) != next;
        if changed {
            field.accepted_text = None;
        }
        changed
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

    pub(super) fn text_field_at(&self, tree: &UiTree, node: NodeId) -> Option<ControlId> {
        self.field_at(tree, node)
            .filter(|&id| self.text_field_input(id) == Some(node))
    }

    pub(super) fn sync_form(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(control) = self.controls.get(id) else {
            return;
        };
        match control.spec.kind {
            ControlKind::DragNumber => self.sync_number_edit(tree, id),
            ControlKind::Field => {
                // Entering read-only can end the native text session and restore its baseline.
                self.refresh_field_with_projection(tree, id, false, false, true);
            }
            _ => {}
        }
        let control = &self.controls[id];
        if let Behavior::Form(behavior) = &control.behavior {
            match behavior.as_ref() {
                FormBehavior::Field(field) => {
                    if let Some(input) = field.text_port
                        && !tree.semantic_flags(input).contains(SemanticsFlags::SECRET)
                    {
                        let accepted = control.accepted_value().as_str().unwrap_or_default();
                        let composing = tree.text_commit_is_ime(input);
                        let replaced = field.accepted_text.as_deref() != Some(accepted);
                        let text = if composing {
                            accepted
                        } else {
                            control.displayed_value().as_str().unwrap_or_default()
                        };
                        if (!composing || replaced)
                            && matches!(tree.kind(input), Some(NodeKind::Text(current)) if current != text || composing)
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
                        if replaced {
                            let accepted = SmolStr::new(accepted);
                            if let Behavior::Form(behavior) = &mut self.controls[id].behavior
                                && let FormBehavior::Field(field) = behavior.as_mut()
                            {
                                field.accepted_text = Some(accepted);
                            }
                        }
                    }
                    self.settle_field_submit(tree, id);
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
        } else {
            let fields = self.fields_at(tree, control.root);
            for field in fields {
                self.refresh_field(tree, field, false, false);
            }
        }
    }

    pub(super) fn retire_form(&mut self, tree: &mut UiTree, id: ControlId) {
        self.invalidate_field_validation(id);
        let Some(control) = self.controls.get_mut(id) else {
            return;
        };
        let Behavior::Form(behavior) = &mut control.behavior else {
            return;
        };
        let FormBehavior::Field(field) = behavior.as_mut() else {
            return;
        };
        let target = field.target.take();
        if let Some((source, input)) = field.input_projection.take()
            && let Some(projector) = &self.projector
        {
            projector.clear_owned(tree, source, input);
        }
        field.feedback = None;
        let containers = std::mem::take(&mut field.containers);
        if let Some(target) = target {
            self.publish_field_feedback(tree, target.owner);
        }
        for group in containers {
            self.update_group(tree, group, id, None);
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

    fn field_candidate(
        &self,
        tree: &UiTree,
        node: NodeId,
        controller: Option<ControlId>,
    ) -> Option<(FieldTarget, bool)> {
        if let Some(id) = controller {
            let control = &self.controls[id];
            if control.spec.kind == ControlKind::Field {
                let mut target = self.field_target(tree, control)?;
                target.delegated = true;
                return Some((target, true));
            }
            return Some((
                FieldTarget {
                    owner: control_focus_owner(tree, control)?,
                    editor: control.part(INPUT).filter(|&node| {
                        text_editor(tree, node) || control.spec.kind == ControlKind::DragNumber
                    }),
                    control: Some(FieldControl {
                        id,
                        root: node,
                        generation: control.generation,
                    }),
                    delegated: false,
                },
                control.spec.value_port().is_some(),
            ));
        }
        let editor = text_editor(tree, node);
        (editor || tree.focus_mode(node) != FocusMode::None).then_some((
            FieldTarget {
                owner: node,
                editor: editor.then_some(node),
                control: None,
                delegated: false,
            },
            editor,
        ))
    }

    fn field_target(&self, tree: &UiTree, field: &ControlState) -> Option<FieldTarget> {
        let input = primary_part(tree, field, INPUT)?;
        if input == field.root {
            return None;
        }
        let candidates = std::iter::once(input).chain(field.parts.iter().filter_map(|binding| {
            (binding.owner.part == INPUT && binding.node != input).then_some(binding.node)
        }));
        let mut best = None;
        let mut consider = |node, controller| {
            let (target, preferred) = self.field_candidate(tree, node, controller)?;
            let enabled = !target.is_disabled(tree);
            // Value endpoints outrank generic focus targets. Keep the first at each priority.
            let priority = (preferred, enabled);
            if best.is_none_or(|(_, previous)| priority > previous) {
                best = Some((target, priority));
            }
            (preferred && enabled).then_some(target)
        };
        let nested_field = |controller: Option<ControlId>| {
            controller.is_some_and(|id| self.controls[id].spec.kind == ControlKind::Field)
        };
        let mut wrappers = SmallVec::<[NodeId; 2]>::new();
        // Explicit parts take precedence over descendants found inside wrappers.
        for node in candidates.filter(|&node| !tree.layers().contains(node)) {
            let controller = self.control(node);
            if let Some(target) = consider(node, controller) {
                return Some(target);
            }
            if !nested_field(controller) {
                wrappers.push(node);
            }
        }

        let mut covered_parts = SmallVec::<[NodeId; 2]>::new();
        let mut pending = SmallVec::<[NodeId; 8]>::new();
        for wrapper in wrappers {
            if covered_parts.contains(&wrapper) {
                continue;
            }
            pending.extend(tree.children(wrapper).iter().rev().copied());
            while let Some(node) = pending.pop() {
                if tree.layers().contains(node) {
                    continue;
                }
                let controller = self.control(node);
                if self.part_owner(node).is_some_and(|owner| {
                    owner.part == INPUT && self.controls[owner.control].root == field.root
                }) {
                    covered_parts.push(node);
                } else if let Some(target) = consider(node, controller) {
                    return Some(target);
                }
                // A nested Field already resolved its own input parts.
                if !nested_field(controller) {
                    pending.extend(tree.children(node).iter().rev().copied());
                }
            }
        }
        best.map(|(target, _)| target)
    }

    fn observe_field(
        tree: &UiTree,
        target: NodeId,
        nested: Option<&ControlState>,
        private: bool,
    ) -> (Option<FieldValue>, Option<WriteRejection>, bool) {
        let value = if let Some(control) = nested.filter(|_| !private) {
            Some(FieldValue::Value(
                control
                    .draft_value()
                    .unwrap_or_else(|| control.accepted_value())
                    .clone(),
            ))
        } else {
            tree.marked_range_utf16(target).is_none().then(|| {
                if let Some(text) = tree
                    .text_edit(target)
                    .filter(|edit| edit.config().is_some())
                {
                    if private {
                        FieldValue::Secret {
                            revision: text.content_revision(),
                            filled: !text.draft().is_empty(),
                        }
                    } else {
                        FieldValue::Value(UiValue::from(text.draft()))
                    }
                } else {
                    FieldValue::Value(UiValue::Null)
                }
            })
        };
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
            let typing = matches!(
                control.reason(),
                ChangeReason::Typing | ChangeReason::ImeCommit
            );
            control.draft.as_ref().map_or(
                control.change_source() != ChangeSource::Programmatic || typing,
                |draft| {
                    (draft.source != ChangeSource::Programmatic || typing)
                        && (draft.text.is_some()
                            || control
                                .draft_value()
                                .is_some_and(|value| value != control.accepted_value()))
                },
            )
        });
        (value, issue, edited)
    }

    fn refresh_field(&mut self, tree: &mut UiTree, id: ControlId, edited: bool, blurred: bool) {
        self.refresh_field_with_projection(tree, id, edited, blurred, false);
    }

    fn refresh_field_with_projection(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        edited: bool,
        blurred: bool,
        project: bool,
    ) {
        let Some(control) = self.controls.get(id) else {
            return;
        };
        let root = control.root;
        let binding_generation = control.generation;
        let input = primary_part(tree, control, INPUT);
        let focused = tree.pseudo_state(root).contains(P::FOCUS_WITHIN);
        let containers = self.form_containers(tree, root);
        let target = self.field_target(tree, control);
        let projection_node = target
            .filter(|target| target.control.is_none() && !target.delegated)
            .map(|target| target.owner)
            .or(input.filter(|&node| {
                target.is_none_or(|target| {
                    !target.delegated
                        && target.owner != node
                        && target.control.is_none_or(|control| control.root != node)
                })
            }))
            .filter(|&node| {
                node != root
                    && self.control(node).is_none()
                    && self
                        .part_owner(node)
                        .is_none_or(|owner| owner.control == id)
            });
        let input_projection = tree
            .occupant_id(root)
            .zip(projection_node.and_then(|node| tree.occupant_id(node)));
        let nested =
            target.and_then(|target| target.control.map(|control| &self.controls[control.id]));
        let editor = target.and_then(|target| target.editor).unwrap_or(root);
        let editor_occupant = target
            .and_then(|target| target.editor)
            .and_then(|editor| tree.occupant_id(editor));
        let private = tree.semantic_flags(editor).contains(SemanticsFlags::SECRET)
            || control.secret
            || nested.is_some_and(|control| control.secret);
        let error_part = control.part(ERROR);
        let label_part = control.part(LABEL);
        let disabled = target.map_or_else(
            || tree.pseudo_state(root).contains(P::DISABLED),
            |target| target.is_disabled(tree),
        );
        let managed = self.text_field_input(id).map(|_| control);
        let (value, issue, nested_edit) =
            Self::observe_field(tree, editor, managed.or(nested), private);
        let Behavior::Form(behavior) = &mut self.controls[id].behavior else {
            return;
        };
        let FormBehavior::Field(field) = behavior.as_mut() else {
            return;
        };
        let previous = field.status;
        let previous_target = std::mem::replace(&mut field.target, target);
        let previous_projection = std::mem::replace(&mut field.input_projection, input_projection);
        let projection_changed = previous_projection != input_projection;
        if projection_changed
            && let Some((source, input)) = previous_projection
            && let Some(projector) = &self.projector
        {
            projector.clear_owned(tree, source, input);
        }
        let previous_editor = std::mem::replace(&mut field.editor_occupant, editor_occupant);
        let was_private = std::mem::replace(&mut field.private, private);
        let rebound = field.input != input
            || field.binding_generation != binding_generation
            || previous_target.map(FieldTarget::binding) != target.map(FieldTarget::binding)
            || previous_editor != editor_occupant
            || was_private != private;
        if rebound {
            field.status = FieldStatus::default();
            field.previous = None;
            field.baseline = None;
            field.submitted = false;
            field.edited = false;
            field.pending_submit = None;
            field.input = input;
            field.binding_generation = binding_generation;
            field.invalidate_validation();
        }
        if previous.disabled != disabled {
            field.invalidate_validation();
            field.pending_submit = None;
        }
        if let Some(value) = value {
            let changed = field
                .previous
                .as_ref()
                .is_some_and(|before| *before != value);
            if changed
                && edited
                && field
                    .pending_submit
                    .as_ref()
                    .is_some_and(|pending| matches!(pending.write, SubmitWrite::NativeText(_)))
            {
                field.pending_submit = None;
            }
            if field
                .validated_value
                .as_deref()
                .is_some_and(|validated| validated != &value)
            {
                field.invalidate_validation();
            }
            field.edited |= changed && (edited || nested_edit);
            if field.baseline.is_none() || changed && !field.edited {
                if matches!(value, FieldValue::Secret { .. }) {
                    tree.mark_secret_baseline(editor);
                }
                field.baseline = Some(Box::new(value.clone()));
            }
            field.status.dirty = field.edited
                && match value {
                    FieldValue::Secret { .. } => tree
                        .text_edit(editor)
                        .is_some_and(|edit| !edit.matches_secret_baseline()),
                    FieldValue::Value(_) => field.baseline.as_deref() != Some(&value),
                };
            field.status.filled = value.filled();
            field.previous = Some(value);
        }
        field.status.touched |= blurred || previous.focused && !focused;
        field.status.focused = focused;
        field.status.disabled = disabled;
        field.status.validating = matches!(field.validation, FieldValidationState::Pending(_));
        let next_issue = field_issue(field, issue, private);
        let issue_changed = field.issue != next_issue;
        field.issue = next_issue;
        field.status.valid = if field.issue.is_some() || field.external_valid == Some(false) {
            Some(false)
        } else if !private && field.required && !disabled {
            field.status.filled.then_some(true)
        } else if field.validation == FieldValidationState::Valid {
            Some(true)
        } else {
            field.external_valid
        };
        let status_changed = previous != field.status;
        let status = field.public_status(private);
        let public_issue = field.public_issue(private);
        let feedback = target.map(|target| {
            let authored = tree.authored_semantics(root);
            let mut labelled_by = SmallVec::new();
            if tree
                .authored_semantics(target.owner)
                .is_none_or(|semantics| {
                    semantics.label.is_none() && semantics.labelled_by_targets().next().is_none()
                })
            {
                labelled_by.extend(
                    authored
                        .into_iter()
                        .flat_map(|semantics| semantics.labelled_by_targets()),
                );
                if labelled_by.is_empty() {
                    labelled_by.extend(label_part);
                }
            }
            FieldFeedback {
                owner: target.owner,
                required: field.required,
                invalid: status.valid == Some(false),
                error: error_part.filter(|_| public_issue.is_some()),
                description: public_issue
                    .filter(|_| error_part.is_none())
                    .map(|issue| issue.message.clone()),
                described_by: authored
                    .into_iter()
                    .flat_map(|semantics| semantics.described_by_targets())
                    .collect(),
                labelled_by,
            }
        });
        let feedback_changed = field.feedback != feedback;
        if feedback_changed {
            field.feedback = feedback;
        }
        let old_containers = (field.containers != containers)
            .then(|| std::mem::replace(&mut field.containers, containers.clone()));
        if (project
            || rebound
            || status_changed
            || issue_changed
            || projection_changed
            || previous_target != target)
            && let Some(projector) = &self.projector
        {
            let control = &self.controls[id];
            if let Behavior::Form(behavior) = &control.behavior {
                behavior.project_with_input(projector, tree, control, input_projection);
            }
        }
        if let Some(previous) = previous_target
            && target.is_none_or(|next| previous.owner != next.owner)
        {
            self.publish_field_feedback(tree, previous.owner);
        }
        if feedback_changed && let Some(target) = target {
            self.publish_field_feedback(tree, target.owner);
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

    /// Clears the form's edits, validation and interaction state, using committed values as the new baseline.
    pub fn reset_form(&mut self, tree: &mut UiTree, id: ControlId) -> bool {
        let Some(control) = self.controls.get(id) else {
            return false;
        };
        if self.owner.is_none_or(|owner| owner.0 != tree.id())
            || control.spec.kind != ControlKind::Form
        {
            return false;
        }
        let Behavior::Form(behavior) = &control.behavior else {
            return false;
        };
        let FormBehavior::Group(group) = behavior.as_ref() else {
            return false;
        };
        let fields: SmallVec<[_; 8]> = group.fields.keys().copied().collect();
        let edits: SmallVec<[_; 8]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&edit| {
                self.edit_field(tree, edit)
                    .is_some_and(|field| fields.contains(&field))
            })
            .collect();
        for edit in edits {
            self.cancel(tree, edit, false);
            self.project(tree, edit);
        }
        for id in fields {
            if let Some(editor) = self
                .field_target(tree, &self.controls[id])
                .and_then(|target| target.editor)
            {
                let _ = tree.cancel_text_editing(editor);
            }
            if let Some((field, _)) = self.live_field(tree, id) {
                field.baseline = None;
                field.previous = None;
                field.submitted = false;
                field.edited = false;
                field.pending_submit = None;
                field.status.dirty = false;
                field.status.touched = false;
                field.invalidate_validation();
            }
            self.refresh_field(tree, id, false, false);
            self.project(tree, id);
        }
        true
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
        self.submit_form(
            tree,
            id,
            EditOrigin {
                target,
                surface,
                seat,
                source,
            },
        )
    }

    fn submit_form(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
    ) -> Option<EditKey> {
        if !self.validate_form_submit(tree, id, origin) {
            return None;
        }
        self.emit_control_action(tree, id, origin, SUBMIT, None)
    }

    fn validate_form_submit(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
    ) -> bool {
        let EditOrigin {
            surface,
            target,
            seat,
            ..
        } = origin;
        let Some(control) = self.controls.get(id) else {
            return false;
        };
        if control.spec.kind != ControlKind::Form
            || !tree.can_interact_for_seat(surface, seat, target, Interaction::Activate)
        {
            return false;
        }
        let Behavior::Form(behavior) = &control.behavior else {
            return false;
        };
        let FormBehavior::Group(group) = behavior.as_ref() else {
            return false;
        };
        let root = control.root;
        let fields: SmallVec<[_; 8]> = group
            .fields
            .keys()
            .copied()
            .filter(|&id| {
                self.field_target(tree, &self.controls[id])
                    .is_some_and(|target| !target.is_disabled(tree))
            })
            .collect();
        let edits: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                self.edit_field(tree, id)
                    .is_some_and(|field| fields.contains(&field))
            })
            .collect();
        for &id in &edits {
            if matches!(self.controls[id].behavior, Behavior::DragNumber(_)) {
                self.sync_number_edit(tree, id);
            }
        }
        if edits.iter().any(|id| self.active_edits.contains(id)) {
            return false;
        }
        if fields.iter().any(|id| {
            self.controls
                .get(*id)
                .and_then(|field| self.field_target(tree, field))
                .and_then(|target| target.editor)
                .is_some_and(|editor| tree.marked_range_utf16(editor).is_some())
        }) {
            return false;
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
            validating |=
                state.public_status(state.private).validating || state.pending_submit.is_some();
            if state.status.valid != Some(false) {
                continue;
            }
            invalid = true;
            if let Some(owner) = state.target.map(|target| target.owner)
                && tree
                    .semantic_flags(owner)
                    .contains(SemanticsFlags::FOCUSABLE)
                && tree.can_interact_for_seat(surface, seat, owner, Interaction::Focus)
            {
                let order = authored_order(tree, root, owner);
                if first
                    .as_ref()
                    .is_none_or(|(previous, ..)| order < *previous)
                {
                    first = Some((order, owner, field));
                }
            }
        }
        if let Some((_, owner, field)) = first {
            let previous = tree
                .focused_for_seat(seat)
                .and_then(|node| self.field_at(tree, node));
            if tree.set_focus_for_seat(surface, seat, owner) {
                if let Some(previous) = previous.filter(|&previous| previous != field) {
                    self.refresh_field(tree, previous, false, true);
                }
                self.refresh_field(tree, field, false, false);
            }
        }
        !invalid && !validating
    }

    pub(super) fn field_at(&self, tree: &UiTree, node: NodeId) -> Option<ControlId> {
        self.enclosing_fields(tree, node).next()
    }

    pub(super) fn enclosing_fields(
        &self,
        tree: &UiTree,
        node: NodeId,
    ) -> impl Iterator<Item = ControlId> {
        std::iter::successors(Some(node), |&node| tree.parent(node))
            .filter_map(|node| self.part_owner(node))
            .filter(|owner| {
                owner.part == INPUT && self.controls[owner.control].spec.kind == ControlKind::Field
            })
            .map(|owner| owner.control)
    }

    fn fields_at(&self, tree: &UiTree, node: NodeId) -> SmallVec<[ControlId; 2]> {
        let mut fields = SmallVec::new();
        for field in self.enclosing_fields(tree, node) {
            if !fields.contains(&field) {
                fields.push(field);
            }
        }
        fields
    }

    fn publish_field_feedback(&self, tree: &mut UiTree, owner: NodeId) {
        let mut semantics = ControlSemantics::default();
        for id in self.fields_at(tree, owner) {
            if let Behavior::Form(behavior) = &self.controls[id].behavior
                && let FormBehavior::Field(field) = behavior.as_ref()
                && let Some(feedback) = &field.feedback
                && feedback.owner == owner
            {
                semantics.state |= feedback.state();
                feedback.merge(&mut semantics);
            }
        }
        tree.set_control_semantic_feedback(
            owner,
            (semantics != ControlSemantics::default()).then_some(semantics),
        );
    }

    fn edit_field(&self, tree: &UiTree, edit: ControlId) -> Option<ControlId> {
        let control = &self.controls[edit];
        if control.spec.kind == ControlKind::Field {
            Some(edit)
        } else {
            self.field_at(tree, control.root).filter(|&field| {
                self.field_target(tree, &self.controls[field])
                    .and_then(|target| target.control)
                    .is_some_and(|nested| nested.id == edit)
            })
        }
    }

    /// Notifies Base after the host applies a text replacement outside the input dispatcher.
    /// Native accessibility replacements commit number editors and Field-owned text ports.
    /// PRIMARY paste commits Field-owned text ports.
    pub fn notify_text_edited(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        editor: NodeId,
        source: ChangeSource,
    ) {
        if !self.owns(tree, store) || tree.marked_range_utf16(editor).is_some() {
            return;
        }
        if source == ChangeSource::Programmatic {
            let _ = self.update_number_text(
                tree,
                store,
                EditOrigin {
                    target: editor,
                    surface,
                    seat: SeatId::PRIMARY,
                    source,
                },
                true,
                ChangeReason::Typing,
            );
        }
        if let Some(id) = self.text_field_at(tree, editor)
            && let Some(edit) = tree.text_edit(editor)
            && self.controls[id]
                .displayed_value()
                .as_str()
                .unwrap_or_default()
                != edit.draft()
        {
            let value = UiValue::from(edit.draft());
            self.handle_with_reason(
                tree,
                store,
                surface,
                ControlInput {
                    target: editor,
                    seat: SeatId::PRIMARY,
                    source,
                    event: ControlEvent::Commit(value),
                },
                ChangeReason::Typing,
            );
        } else if source == ChangeSource::Mouse
            && let Some(owner) = self.part_owner(editor)
        {
            self.semantic_collection_edit(tree, surface, SeatId::PRIMARY, owner.control, editor);
        }
        for field in self.fields_at(tree, editor) {
            self.refresh_field(tree, field, true, false);
        }
    }

    pub(super) fn route_text_field(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let (Some(node), SeatId::PRIMARY) = (input.before, input.event.seat()) else {
            return false;
        };
        let Some(id) = self.text_field_at(input.tree, node) else {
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
        let multiline = tree
            .text_edit(node)
            .and_then(|edit| edit.config())
            .is_some_and(|config| config.multiline);
        let primary_submit = !input.composing && primary_multiline_submit(tree, node, input.event);
        let enter = primary_submit
            || !multiline
                && !input.composing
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
        let submit = primary_submit
            || match policy {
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

    pub(super) fn route_form(&mut self, input: &mut RoutedInput<'_>, action_start: usize) -> bool {
        let seat = input.event.seat();
        let source = input.source();
        let tree = &mut *input.tree;
        let focused = tree.focused_for_seat(seat);
        if input.before == focused && matches!(input.event, InputEvent::PointerMove { .. }) {
            return false;
        }
        let before = input
            .before
            .map_or_else(SmallVec::new, |node| self.fields_at(tree, node));
        let edited = matches!(input.event, InputEvent::TextCommit(_))
            || !input.composing && matches!(input.event, InputEvent::KeyDown { .. });
        for &field in &before {
            let blurred = focused != input.before
                && !tree
                    .pseudo_state(self.controls[field].root)
                    .contains(P::FOCUS_WITHIN);
            self.refresh_field(tree, field, edited, blurred);
        }
        if focused != input.before
            && let Some(node) = focused
        {
            for field in self
                .fields_at(tree, node)
                .into_iter()
                .filter(|field| !before.contains(field))
            {
                self.refresh_field(tree, field, false, false);
            }
        }
        let Some(editor) = input.before else {
            return false;
        };
        let primary_submit = primary_multiline_submit(tree, editor, input.event);
        let single_line_submit = !input.confirmed_field_edit
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
                if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut())
            && tree
                .text_edit(editor)
                .and_then(|edit| edit.config())
                .is_some_and(|config| !config.multiline);
        if input.composing || !(primary_submit || single_line_submit) {
            return false;
        }
        let Some((field_id, form, native_write)) = before.into_iter().find_map(|id| {
            let Behavior::Form(behavior) = &self.controls[id].behavior else {
                return None;
            };
            let FormBehavior::Field(field) = behavior.as_ref() else {
                return None;
            };
            if !field
                .target
                .is_some_and(|target| target.editor == Some(editor))
                || field.explicit_submit_editor == Some(editor)
            {
                return None;
            }
            let form = *field.containers.last()?;
            self.controls
                .get(form)
                .is_some_and(|control| control.spec.kind == ControlKind::Form)
                .then_some((id, form, field.native_write))
        }) else {
            return false;
        };
        let control = &self.controls[form];
        let target = control.part(TRIGGER).unwrap_or(control.root);
        let Some(route) = self.control_action_route(form, target, SUBMIT) else {
            return false;
        };
        let origin = EditOrigin {
            target,
            surface: input.surface,
            seat,
            source,
        };
        let dependency = primary_submit
            .then(|| {
                if let Some(id) = self.text_field_at(tree, editor)
                    && self.controls[id].waiting_for_receipt()
                    && let Some(write) = self.controls[id].edit_key()
                {
                    return Some((id, SubmitWrite::Field(write)));
                }
                // Core's native editor owns its write and queues it during this input dispatch.
                let (owner, binding) = native_write?;
                if owner != editor {
                    return None;
                }
                tree.pending_actions()
                    .get(action_start..)?
                    .iter()
                    .rev()
                    .find_map(|action| {
                        let UiAction::SetPath {
                            source,
                            path,
                            seat: write_seat,
                            surface,
                            phase: EditPhase::Commit,
                            tx,
                            ..
                        } = *action
                        else {
                            return None;
                        };
                        ((source, path, write_seat, surface.root)
                            == (editor, binding.path, seat, input.surface))
                            .then_some((field_id, SubmitWrite::NativeText(tx)))
                    })
            })
            .flatten();
        if let Some((id, write)) = dependency {
            if let SubmitWrite::NativeText(tx) = write
                && native_write.is_some_and(|(_, binding)| {
                    matches!(
                        input.store.writer_authority(binding.path),
                        WriterAuthority::MountedLocalPath(_)
                    )
                })
            {
                if let Some(occupant) = tree.occupant_id(editor)
                    && self.validate_form_submit(tree, form, origin)
                {
                    self.emit_control_action_with_receipt(
                        tree,
                        form,
                        origin,
                        SUBMIT,
                        None,
                        Some(EditReceiptDependency { occupant, tx }),
                    );
                }
                return true;
            }
            if let Behavior::Form(behavior) = &mut self.controls[id].behavior
                && let FormBehavior::Field(field) = behavior.as_mut()
                && let Some(editor) = tree.occupant_id(editor)
                && let Some(trigger) = tree.occupant_id(target)
                && let Some(surface) = tree.occupant_id(input.surface)
            {
                field.pending_submit = Some(PendingSubmit {
                    write,
                    outcome: None,
                    form,
                    origin,
                    editor,
                    trigger,
                    surface,
                    seat_generation: tree.input_seat_generation(seat),
                    route,
                });
            }
        } else {
            self.submit_form(tree, form, origin);
        }
        true
    }

    fn settle_field_submit(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let generation = control.generation;
        let Behavior::Form(behavior) = &mut control.behavior else {
            return;
        };
        let FormBehavior::Field(field) = behavior.as_mut() else {
            return;
        };
        let Some(pending) = field
            .pending_submit
            .take_if(|pending| pending.outcome.is_some())
        else {
            return;
        };
        if matches!(pending.outcome, Some(SettlementOutcome::Applied { .. }))
            && !matches!(pending.write, SubmitWrite::Field(key) if generation != key.generation)
            && field.editor_occupant == Some(pending.editor)
            && pending.editor.is_live_in(tree)
            && pending.trigger.is_live_in(tree)
            && pending.surface.is_live_in(tree)
            && tree.input_seat_generation(pending.origin.seat) == pending.seat_generation
            && field.containers.contains(&pending.form)
            && self.control_action_route(pending.form, pending.origin.target, SUBMIT)
                == Some(pending.route)
        {
            self.submit_form(tree, pending.form, pending.origin);
        }
    }

    pub(super) fn mark_field_submit_receipt(&mut self, key: EditKey, outcome: SettlementOutcome) {
        if let Some(control) = self.controls.get_mut(key.control)
            && let Behavior::Form(behavior) = &mut control.behavior
            && let FormBehavior::Field(field) = behavior.as_mut()
            && let Some(pending) = &mut field.pending_submit
            && pending.write == SubmitWrite::Field(key)
        {
            pending.outcome = Some(outcome);
        }
    }

    /// Settles a native editor commit used by Form submit after canonical values are published.
    /// Pass the editor occupant and transaction captured with the commit action.
    pub fn settle_native_text_commit(
        &mut self,
        tree: &mut UiTree,
        editor: OccupantId,
        tx: TransactionId,
        outcome: SettlementOutcome,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) || editor.tree != tree.id() {
            return false;
        }
        for id in self.fields_at(tree, editor.node) {
            if let Some((field, _)) = self.live_field(tree, id)
                && let Some(pending) = &mut field.pending_submit
                && pending.editor == editor
                && pending.write == SubmitWrite::NativeText(tx)
            {
                pending.outcome = Some(outcome);
                self.refresh_field(tree, id, false, false);
                self.settle_field_submit(tree, id);
                return true;
            }
        }
        false
    }
}
