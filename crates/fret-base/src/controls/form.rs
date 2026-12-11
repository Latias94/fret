use std::{borrow::Cow, fmt, ops::Range, sync::Arc};

use fret_core::{
    ChangeReason, ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, FocusMode,
    InputEvent, InputResponse, KeyCode, NodeId, OccupantId, PseudoState as P, SeatId,
    TransactionId, UiAction, UiTree, WriteBinding,
    behaviors::{InputRoutePolicy, Interaction},
    input::{
        ClipboardRequest, ControlKeys, EditReceiptDependency, InputRoutingVerdict, InputSample,
    },
    semantics::{ControlSemantics, SemanticsFlags, SemanticsProperties, SemanticsRole as Role},
    text::TextContent,
    text::TextEditState,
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
    ControlState, EditKey, EditOrigin, EditProposal, PartCardinality as Count, PartId, PortKind,
    ValuePort, WriteIssue, WriteRejection,
    controls::Behavior,
    pending_intent::{PendingIntent, PendingIntentSlot},
    projector::{Projection, activatable, activation},
    registry::{INPUT, TRIGGER, action_port, project, schema_parts, value_ports},
};

const SUBMIT: &str = "submit";
const COMPLETE: &str = "complete";
const LABEL: PartId = PartId("label");
const ERROR: PartId = PartId("error");
const ERROR_TEXT: PartId = PartId("error_text");
const SLOT: PartId = PartId("slot");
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
const PIN_PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(INPUT.0, Count::One),
    ControlPartSpec::new(SLOT.0, Count::ZeroOrMore),
];
const PIN_SLOT_ATTRS: &[&str] = &["data-filled", "data-active", "data-caret"];
const DEFAULT_PIN_LENGTH: i64 = 6;
const MAX_PIN_LENGTH: usize = 64;
const PIN_BULLET: &str = "•";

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
    metadata: crate::spec::TagMetadata::EMPTY,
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

pub(crate) const PIN_INPUT: ControlSpec = ControlSpec {
    tag: "pin_input",
    kind: ControlKind::PinInput,
    sandbox_tag: SandboxTags::BOX,
    parts: &PIN_PARTS,
    ports: &[
        value_ports(TEXT_VALUE)[0],
        value_ports(TEXT_VALUE)[1],
        action_port(COMPLETE),
    ],
    schema_parts: &schema_parts(PIN_PARTS),
    properties: &[
        TEXT_VALUE.value_properties()[0],
        TEXT_VALUE.value_properties()[1],
        PropSpec::new("length", PropType::Value(fret_data::ValueKind::I64)),
        PropSpec::new(
            "pattern",
            PropType::Enum(&["numeric", "alphanumeric", "any"]),
        ),
        PropSpec::new("mask", PropType::Bool),
    ],
    projections: &[
        project(None, Role::Group, P::empty(), &[]),
        project(
            Some(INPUT),
            Role::TextInput,
            P::READ_ONLY.union(P::INVALID),
            &["data-pin-pattern", "data-pin-length"],
        ),
        project(Some(SLOT), Role::Auto, P::empty(), PIN_SLOT_ATTRS),
    ],
    focus_owner: Some(INPUT),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: &[],
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
};

#[derive(Debug)]
pub(crate) enum FormBehavior {
    Field(Box<Field>),
    Group(FieldGroup),
    PinInput(PinInput),
}

#[derive(Debug, Default)]
pub(crate) struct PinInput {
    length: usize,
    pattern: PinPattern,
    mask: bool,
    editor: Option<PinEditor>,
    private_editor: bool,
    last_accepted: UiValue,
    queued: Option<PendingIntent<PinEdit>>,
}

struct PinEdit {
    text: SmolStr,
    source: ChangeSource,
    reason: ChangeReason,
}

impl fmt::Debug for PinEdit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("PinEdit").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy)]
struct PinEditor {
    occupant: OccupantId,
    max_length: Option<usize>,
    added_secret: bool,
}

#[derive(Clone, Copy)]
pub(super) struct PinPasteSnapshot {
    editor: OccupantId,
    incarnation: u64,
    content_revision: u64,
    selection: [usize; 2],
    draft_len: usize,
}

impl fmt::Debug for PinPasteSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PinPasteSnapshot")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default, Clone, Copy)]
enum PinPattern {
    Numeric,
    Alphanumeric,
    #[default]
    Any,
}

impl PinPattern {
    fn as_str(self) -> &'static str {
        match self {
            Self::Numeric => "numeric",
            Self::Alphanumeric => "alphanumeric",
            Self::Any => "any",
        }
    }

    fn accepts(self, ch: char) -> bool {
        match self {
            Self::Numeric => ch.is_ascii_digit(),
            Self::Alphanumeric => ch.is_ascii_alphanumeric(),
            Self::Any => !matches!(
                ch,
                '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{85}' | '\u{b}' | '\u{c}'
            ),
        }
    }

    fn filter(self, text: &str) -> Cow<'_, str> {
        if text.chars().all(|ch| self.accepts(ch)) {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(text.chars().filter(|&ch| self.accepts(ch)).collect())
        }
    }
}

impl PinInput {
    fn is_private(&self, tree: &UiTree, control: &ControlState) -> bool {
        control.secret
            || self.private_editor
            || self.editor.is_some_and(|editor| {
                !editor.added_secret
                    && editor.occupant.is_live_in(tree)
                    && tree
                        .semantic_flags(editor.occupant.node)
                        .contains(SemanticsFlags::SECRET)
            })
    }

    fn max_length(&self) -> usize {
        self.editor
            .and_then(|editor| editor.max_length)
            .map_or(self.length, |maximum| maximum.min(self.length))
    }

    fn accepts(&self, text: &str) -> bool {
        text.chars().count() <= self.max_length() && text.chars().all(|ch| self.pattern.accepts(ch))
    }

    fn is_partial(&self, tree: &UiTree, control: &ControlState) -> bool {
        !self.is_private(tree, control)
            && self.input(tree).is_some()
            && control
                .draft_value()
                .unwrap_or_else(|| control.accepted_value())
                .as_str()
                .is_some_and(|text| !text.is_empty() && text.chars().count() < self.length)
    }

    fn normalized<'a>(&self, text: &'a str) -> Cow<'a, str> {
        limit_pin_replacement(self.pattern.filter(text), self.max_length())
    }

    fn replacement<'a>(
        &self,
        tree: &UiTree,
        node: NodeId,
        edit: &TextEditState,
        text: &'a str,
    ) -> Cow<'a, str> {
        let draft = edit.draft();
        let range = tree.marked_range_utf16(node).map_or_else(
            || edit.selection(),
            |range| pin_byte_at_utf16(draft, range.start)..pin_byte_at_utf16(draft, range.end),
        );
        let retained = retained_pin_characters(draft, range);
        limit_pin_replacement(
            self.pattern.filter(text),
            self.max_length().saturating_sub(retained),
        )
    }

    fn input(&self, tree: &UiTree) -> Option<NodeId> {
        let editor = self.editor?.occupant;
        editor.is_live_in(tree).then_some(editor.node)
    }

    fn project_slots(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let private = self.is_private(tree, control);
        let input = self.input(tree);
        let focus = input.is_some_and(|node| {
            tree.focused() == Some(node) && tree.window_has_focus(tree.interaction_root(node))
        });
        let edit = input
            .filter(|_| !private)
            .and_then(|node| tree.text_edit(node));
        let text = edit.map_or("", |edit| edit.draft());
        let selection = edit.map_or(0..0, |edit| edit.selection());
        let caret = edit.map_or(0, |edit| edit.caret());
        let caret_slot = text[..caret]
            .chars()
            .count()
            .min(self.length.saturating_sub(1));
        let mut chars = text
            .char_indices()
            .take(self.length)
            .collect::<SmallVec<[_; MAX_PIN_LENGTH]>>()
            .into_iter();
        for (i, slot) in control
            .parts
            .iter()
            .filter(|part| part.owner.part == SLOT)
            .enumerate()
        {
            let node = slot.node;
            let in_range = i < self.length;
            let ch = in_range.then(|| chars.next()).flatten();
            let mut projection = Projection::default();
            projection.semantics.inert = true;
            if in_range && !private {
                let show_caret = focus && selection.is_empty() && i == caret_slot;
                let selected = ch.is_some_and(|(byte, _)| selection.contains(&byte));
                projection.attr("data-filled", bool_attr(ch.is_some()));
                projection.attr("data-active", bool_attr(show_caret || focus && selected));
                projection.attr("data-caret", bool_attr(show_caret));
            }
            projector.project(tree, control.spec, node, Some(SLOT), projection);
            if let Some(target) = pin_slot_text(tree, node, input) {
                let mut encoded = [0; 4];
                let value = match ch {
                    _ if private && in_range => PIN_BULLET,
                    Some(_) if self.mask => PIN_BULLET,
                    Some((_, ch)) => ch.encode_utf8(&mut encoded),
                    _ => "",
                };
                set_pin_text(tree, target, value);
            }
        }
    }

    // A native host may have already applied a paste through Core before Base sees it.
    fn filter_pasted_editor(
        &self,
        tree: &mut UiTree,
        paste: PinPasteSnapshot,
        previous: Option<&str>,
    ) {
        let node = paste.editor.node;
        let Some(edit) = tree.text_edit(node).filter(|edit| {
            self.input(tree) == Some(node)
                && paste.editor.is_live_in(tree)
                && edit.editor_incarnation() == paste.incarnation
                && Some(edit.content_revision()) == paste.content_revision.checked_add(1)
                && !tree.text_commit_is_ime(node)
        }) else {
            return;
        };
        let draft = edit.draft();
        if self.accepts(draft) {
            return;
        }
        let [anchor, caret] = paste.selection;
        let start = anchor.min(caret);
        let suffix_len = paste.draft_len - anchor.max(caret);
        let Some((prefix_and_paste, suffix)) = draft
            .len()
            .checked_sub(suffix_len)
            .and_then(|end| draft.split_at_checked(end))
        else {
            return;
        };
        let Some((prefix, inserted)) = prefix_and_paste.split_at_checked(start) else {
            return;
        };
        let retained = prefix.chars().count() + suffix.chars().count();
        let replacement = limit_pin_replacement(
            self.pattern.filter(inserted),
            self.max_length().saturating_sub(retained),
        );
        if replacement.is_empty()
            && let Some(previous) = previous.filter(|previous| {
                previous.len() == paste.draft_len
                    && previous.starts_with(prefix)
                    && previous.ends_with(suffix)
            })
        {
            let selection = paste
                .selection
                .map(|byte| previous[..byte].encode_utf16().count());
            let _ = tree.set_text_authoritative(node, previous);
            let _ = tree.set_text_selection_utf16(node, selection);
            return;
        }
        let caret = prefix.encode_utf16().count() + replacement.encode_utf16().count();
        let text = smol_str::format_smolstr!("{prefix}{replacement}{suffix}");
        let _ = tree.set_text_authoritative(node, text);
        let _ = tree.set_text_selection_utf16(node, [caret; 2]);
    }

    // Native semantic edits and PRIMARY paste can also bypass the keyboard dispatcher.
    fn filter_editor(&self, tree: &mut UiTree, node: NodeId) {
        let Some(edit) = tree.text_edit(node) else {
            return;
        };
        let draft = edit.draft();
        let text = self.normalized(draft);
        if text == draft {
            return;
        }
        let caret = edit.caret();
        let selection = edit.selection();
        let anchor = if selection.start == caret {
            selection.end
        } else {
            selection.start
        };
        let offset = |byte| {
            draft[..byte]
                .chars()
                .filter(|&ch| self.pattern.accepts(ch))
                .take(self.max_length())
                .map(char::len_utf16)
                .sum()
        };
        let selection = [offset(anchor), offset(caret)];
        let _ = tree.set_text_authoritative(node, SmolStr::new(text.as_ref()));
        let _ = tree.set_text_selection_utf16(node, selection);
    }
}

fn limit_pin_replacement(mut text: Cow<'_, str>, maximum: usize) -> Cow<'_, str> {
    if let Some((end, _)) = text.char_indices().nth(maximum) {
        match &mut text {
            Cow::Borrowed(text) => *text = &text[..end],
            Cow::Owned(text) => text.truncate(end),
        }
    }
    text
}

fn retained_pin_characters(draft: &str, selection: Range<usize>) -> usize {
    draft[..selection.start].chars().count() + draft[selection.end..].chars().count()
}

fn pin_byte_at_utf16(text: &str, index: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units >= index {
            return byte;
        }
        units += ch.len_utf16();
    }
    text.len()
}

fn set_pin_text(tree: &mut UiTree, node: NodeId, value: &str) {
    if matches!(tree.text_content(node), Some(TextContent::Plain(current)) if current != value) {
        let _ = tree.set_text_authoritative(node, value);
    }
}

fn pin_slot_text(tree: &UiTree, slot: NodeId, input: Option<NodeId>) -> Option<NodeId> {
    let mut pending: SmallVec<[NodeId; 8]> = smallvec::smallvec![slot];
    while let Some(node) = pending.pop() {
        if Some(node) == input {
            continue;
        }
        if matches!(tree.text_content(node), Some(TextContent::Plain(_)))
            && tree
                .text_edit(node)
                .and_then(|edit| edit.config())
                .is_none()
        {
            return Some(node);
        }
        pending.extend(tree.children(node).iter().rev().copied());
    }
    None
}

fn bool_attr(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn set_pin_secret(tree: &mut UiTree, input: NodeId, secret: bool) {
    if tree
        .authored_semantics(input)
        .is_some_and(|semantics| semantics.flags.contains(SemanticsFlags::SECRET))
        == secret
    {
        return;
    }
    let mut semantics = tree.authored_semantics(input).cloned().unwrap_or_default();
    semantics.flags.set(SemanticsFlags::SECRET, secret);
    if let Ok(mut node) = tree.node_mut(input) {
        let _ = node.set_semantics((semantics != Default::default()).then_some(semantics));
    }
}

fn restore_pin_editor(tree: &mut UiTree, editor: PinEditor) {
    if editor.added_secret {
        set_pin_secret(tree, editor.occupant.node, false);
    }
}

/// Identifies one host validation request for a retained field and port binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValidationKey {
    /// Field that requested validation.
    pub control: ControlId,
    /// Binding generation observed when validation began.
    pub binding_generation: u32,
    /// Request generation that distinguishes later validations on the same binding.
    pub validation_generation: u64,
}

/// The host validation state of the current field value.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum FieldValidationState {
    /// There is no current host validation result or request.
    #[default]
    Idle,
    /// The field awaits a result for the given request key.
    Pending(ValidationKey),
    /// The host accepted the current field value.
    Valid,
    /// The host rejected the current field value with validation feedback.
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
    pending_submit: PendingIntentSlot<PendingSubmit, SubmitWrite>,
    initial: Option<(FieldValueOwner, UiValue)>,
    baseline: Option<Box<FieldValue>>,
    previous: Option<FieldValue>,
    containers: SmallVec<[ControlId; 2]>,
}

#[derive(Debug)]
struct PendingSubmit {
    outcome: Option<SettlementOutcome>,
    form: ControlId,
    source: ChangeSource,
    editor: OccupantId,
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
enum FieldValueOwner {
    Control(FieldControl),
    NativeText(OccupantId, Option<WriteBinding>),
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

#[derive(Default)]
struct FieldTargets(FxHashMap<ControlId, Option<FieldTarget>>);

#[derive(Default)]
struct FieldPreference(Option<(FieldTarget, (bool, bool))>);

impl FieldPreference {
    fn consider(&mut self, tree: &UiTree, target: FieldTarget, preferred: bool) -> bool {
        let enabled = !target.is_disabled(tree);
        // Value endpoints outrank generic focus targets. Keep the first at each priority.
        let priority = (preferred, enabled);
        if self.0.is_none_or(|(_, previous)| priority > previous) {
            self.0 = Some((target, priority));
        }
        preferred && enabled
    }

    fn target(&self) -> Option<FieldTarget> {
        self.0.map(|(target, _)| target)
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
        match kind {
            ControlKind::Field => Self::Field(Box::default()),
            ControlKind::PinInput => Self::PinInput(PinInput::default()),
            _ => Self::Group(FieldGroup::default()),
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
        } else if let Self::PinInput(pin) = self {
            pin.length = prop("length")
                .as_i64()
                .unwrap_or(DEFAULT_PIN_LENGTH)
                .clamp(1, MAX_PIN_LENGTH as i64) as usize;
            pin.pattern = match prop("pattern").as_str() {
                Some("numeric") => PinPattern::Numeric,
                Some("alphanumeric") => PinPattern::Alphanumeric,
                _ => PinPattern::Any,
            };
            pin.mask = prop("mask").as_bool().unwrap_or(false);
        }
    }

    pub(crate) fn default_value(&self) -> UiValue {
        match self {
            Self::PinInput(_) => UiValue::from(""),
            _ => UiValue::Null,
        }
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        match self {
            Self::Field(field) => {
                field.text_port.is_some() && matches!(value, UiValue::Str(_) | UiValue::Null)
            }
            Self::PinInput(pin) => {
                pin.editor.is_some() && value.as_str().is_some_and(|text| pin.accepts(text))
            }
            Self::Group(_) => false,
        }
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
            Self::PinInput(_) => return,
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
            Self::Group(_) | Self::PinInput(_) => None,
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
            && matches!(tree.text_content(error), Some(TextContent::Plain(text)) if text != feedback)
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
    partial_pin: bool,
) -> Option<WriteRejection> {
    issue
        .or_else(|| field.external_error.clone())
        .or_else(|| match &field.validation {
            FieldValidationState::Invalid(rejection) => Some(rejection.clone()),
            _ => None,
        })
        .or_else(|| {
            if field.status.disabled || !(field.edited || field.submitted) {
                return None;
            }
            if partial_pin {
                return Some(WriteRejection {
                    code: "tooShort".into(),
                    message: "Enter the complete PIN.".into(),
                });
            }
            (!private && field.required && !field.status.filled).then(|| WriteRejection {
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
            field.pending_submit.clear();
        }
    }

    pub(super) fn configure_text_field(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) -> bool {
        match self.controls[id].spec.kind {
            ControlKind::PinInput => {
                let editor_changed = self.configure_pin_input(tree, store, mount, id);
                if !editor_changed
                    && let Some(pin) = self.pin_input(id)
                    && let Some(draft) = self.controls[id].draft_value().and_then(UiValue::as_str)
                    && !pin.accepts(draft)
                {
                    self.cancel(tree, id, true);
                }
                return editor_changed;
            }
            ControlKind::Field => {}
            _ => return false,
        }
        let target = self.field_target(tree, id);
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
                .get()
                .is_some_and(|pending| matches!(pending.key, SubmitWrite::NativeText(_)))
        {
            field.pending_submit.clear();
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
                && mount.active_prop(store, node, "value").is_none()
                && mount.write_binding(node, "value").is_none()
                && ["value", "default-value"].into_iter().any(|prop| {
                    mount.property_source(control.root, prop).is_some()
                        || mount.active_prop(store, control.root, prop).is_some()
                })
        });
        let changed = std::mem::replace(&mut field.text_port, next) != next;
        if changed {
            field.accepted_text = None;
        }
        if next.is_none()
            && target.is_some_and(|target| target.control.is_none())
            && let Some(editor) = editor
            && !tree.semantic_flags(editor).contains(SemanticsFlags::SECRET)
            && let Some(occupant) = tree.occupant_id(editor)
        {
            let owner = FieldValueOwner::NativeText(occupant, native_write.map(|(_, write)| write));
            if field
                .initial
                .as_ref()
                .is_none_or(|(first, _)| *first != owner)
                && let Some(value) = mount.active_prop(store, editor, "value").or_else(|| {
                    tree.text_edit(editor)
                        .map(|edit| UiValue::from(edit.draft()))
                })
            {
                field.initial = Some((owner, value));
            }
        }
        changed
    }

    fn configure_pin_input(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        id: ControlId,
    ) -> bool {
        let control = &mut self.controls[id];
        let root = control.root;
        let input = control.part(INPUT);
        let initialized = control.initialized;
        let Behavior::Form(behavior) = &mut control.behavior else {
            return false;
        };
        let FormBehavior::PinInput(pin) = behavior.as_mut() else {
            return false;
        };
        let bound = input.and_then(|node| {
            let occupant = tree.occupant_id(node)?;
            let config = tree.text_edit(node)?.config()?;
            Some((occupant, config))
        });
        let previous = pin.editor.take();
        let changed = previous.map(|editor| editor.occupant) != bound.map(|(occupant, _)| occupant);
        if changed && let Some(editor) = previous.filter(|editor| editor.occupant.is_live_in(tree))
        {
            restore_pin_editor(tree, editor);
        }
        pin.private_editor = tree.semantic_flags(root).contains(SemanticsFlags::SECRET);
        if let Some((occupant, config)) = bound {
            let input = occupant.node;
            let previous = previous.filter(|editor| editor.occupant == occupant);
            let authored_secret = mount
                .active_prop(store, input, "secret")
                .and_then(|value| value.as_bool());
            pin.private_editor |= tree
                .parent(input)
                .is_some_and(|node| tree.semantic_flags(node).contains(SemanticsFlags::SECRET))
                || authored_secret.unwrap_or_else(|| {
                    !previous.is_some_and(|editor| editor.added_secret)
                        && tree.semantic_flags(input).contains(SemanticsFlags::SECRET)
                });
            pin.editor = Some(PinEditor {
                occupant,
                max_length: config.max_length,
                added_secret: previous.is_some_and(|editor| editor.added_secret)
                    && authored_secret != Some(true),
            });
            if pin.private_editor
                && (changed || !initialized)
                && mount.property_source(input, "value").is_none()
                && mount.active_prop(store, input, "value").is_none()
                && mount.write_binding(input, "value").is_none()
                && let Some(value) = mount
                    .active_prop(store, root, "value")
                    .or_else(|| mount.active_prop(store, root, "default-value"))
                && let Some(value) = value.as_str()
            {
                set_pin_text(tree, input, &pin.normalized(value));
            }
        }
        changed
    }

    fn pin_input(&self, id: ControlId) -> Option<&PinInput> {
        let Behavior::Form(behavior) = &self.controls.get(id)?.behavior else {
            return None;
        };
        let FormBehavior::PinInput(pin) = behavior.as_ref() else {
            return None;
        };
        Some(pin)
    }

    pub(super) fn pin_input_has_private_editor(&self, id: ControlId) -> bool {
        self.pin_input(id).is_some_and(|pin| pin.private_editor)
    }

    pub(super) fn normalize_pin_input_value(&self, id: ControlId, value: UiValue) -> UiValue {
        if let Some(pin) = self.pin_input(id)
            && let Some(text) = value.as_str()
            && !pin.accepts(text)
        {
            return UiValue::from(pin.normalized(text).as_ref());
        }
        value
    }

    pub(super) fn normalize_edited_pin_input(&mut self, id: ControlId) {
        let Some(pin) = self.pin_input(id) else {
            return;
        };
        let control = &self.controls[id];
        if control.secret || !control.local_edited || !matches!(control.port, ValuePort::Local(_)) {
            return;
        }
        let Some(text) = control
            .accepted_value()
            .as_str()
            .filter(|text| !pin.accepts(text))
        else {
            return;
        };
        let value = UiValue::from(pin.normalized(text).as_ref());
        self.publish_value(
            id,
            value,
            control.revision().wrapping_add(1),
            ChangeSource::Programmatic,
        );
    }

    pub(super) fn pin_input_is_complete(&self, id: ControlId) -> bool {
        self.pin_input(id).is_some_and(|pin| {
            !self.controls[id].secret
                && !pin.private_editor
                && self.controls[id]
                    .accepted_value()
                    .as_str()
                    .is_some_and(|value| {
                        value.chars().count() == pin.length
                            && value.chars().all(|ch| pin.pattern.accepts(ch))
                    })
        })
    }

    pub(super) fn emit_pin_input_complete(
        &self,
        tree: &mut UiTree,
        key: EditKey,
        source: ChangeSource,
    ) {
        if !self.pin_input_is_complete(key.control) {
            return;
        }
        let control = &self.controls[key.control];
        if self
            .pin_input(key.control)
            .is_some_and(|pin| pin.is_private(tree, control))
        {
            return;
        }
        self.emit_control_action(
            tree,
            key.control,
            EditOrigin {
                target: control.root,
                surface: tree.interaction_root(control.root),
                seat: key.seat,
                source,
            },
            COMPLETE,
            Some(control.accepted_value().clone()),
        );
    }

    pub(super) fn pin_input_at(&self, tree: &UiTree, node: NodeId) -> Option<ControlId> {
        let owner = self.part_owner(node)?;
        (owner.part == INPUT && self.pin_input(owner.control)?.input(tree) == Some(node))
            .then_some(owner.control)
    }

    fn sync_pin_input(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let accepted = control.accepted_value().clone();
        let value = control.draft_value().unwrap_or(&accepted).clone();
        let writable = control.writable();
        let private = control.secret;
        let local = matches!(control.port, ValuePort::Local(_));
        let invalid = control.issue().is_some();
        let key = control.edit_key();
        let Behavior::Form(behavior) = &mut control.behavior else {
            return;
        };
        let FormBehavior::PinInput(pin) = behavior.as_mut() else {
            return;
        };
        pin.queued.take_if(|queued| {
            !key.is_some_and(|key| queued.matches_key(&key)) || !queued.is_live(tree)
        });
        let Some(projector) = &self.projector else {
            return;
        };
        let root = control.root;
        tree.set_control_focus_mode(root, Some(FocusMode::None));
        projector.project(tree, control.spec, root, None, Projection::default());
        if let Some(editor) = pin
            .editor
            .as_mut()
            .filter(|editor| editor.occupant.is_live_in(tree))
        {
            let input = editor.occupant.node;
            let mask = pin.mask || private;
            if mask && !tree.semantic_flags(input).contains(SemanticsFlags::SECRET) {
                set_pin_secret(tree, input, true);
                editor.added_secret = true;
            } else if !mask && std::mem::take(&mut editor.added_secret) {
                set_pin_secret(tree, input, false);
            }
            tree.set_control_focus_mode(input, Some(FocusMode::All));
            let mut projection = Projection::default();
            projection
                .pseudo
                .set(P::READ_ONLY, !(writable || pin.private_editor && local));
            projection.pseudo.set(P::INVALID, invalid && !private);
            // Native accessibility edits need the PIN policy before Core limits the draft.
            projection.attr("data-pin-pattern", pin.pattern.as_str());
            projection.attr(
                "data-pin-length",
                smol_str::format_smolstr!("{}", pin.length),
            );
            projector.project(tree, control.spec, input, Some(INPUT), projection);
            if !pin.private_editor && pin.queued.is_none() {
                let composing = tree.text_commit_is_ime(input);
                let text = pin.normalized(value.as_str().unwrap_or_default());
                if composing && pin.last_accepted != accepted {
                    let _ = tree.set_text_authoritative(input, text.as_ref());
                } else if !composing {
                    set_pin_text(tree, input, &text);
                }
            }
            if tree.focused() == Some(input)
                && tree.window_has_focus(tree.interaction_root(input))
                && !tree.is_text_editing(input)
                && (writable || pin.private_editor && local)
            {
                tree.set_text_editing(input, true);
            }
        }
        pin.last_accepted = accepted;
        let control = &self.controls[id];
        if let Some(pin) = self.pin_input(id) {
            pin.project_slots(projector, tree, control);
        }
    }

    pub(super) fn text_field_input(&self, id: ControlId) -> Option<NodeId> {
        match &self.controls.get(id)?.behavior {
            Behavior::Form(behavior) => match behavior.as_ref() {
                FormBehavior::Field(field) => field.text_port,
                FormBehavior::Group(_) | FormBehavior::PinInput(_) => None,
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
        let mut targets = FieldTargets::default();
        match control.spec.kind {
            ControlKind::DragNumber => self.sync_number_edit(tree, id),
            ControlKind::PinInput => self.sync_pin_input(tree, id),
            ControlKind::Field => {
                // Entering read-only can end the native text session and restore its baseline.
                self.refresh_field_with_projection(tree, id, false, false, true, &mut targets);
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
                            && matches!(tree.text_content(input), Some(TextContent::Plain(current)) if current != text || composing)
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
                            self.refresh_field_with_projection(
                                tree,
                                field,
                                false,
                                false,
                                false,
                                &mut targets,
                            );
                        }
                    }
                }
                FormBehavior::PinInput(_) => {
                    for field in self.fields_at(tree, control.root) {
                        self.refresh_field_with_projection(
                            tree,
                            field,
                            false,
                            false,
                            false,
                            &mut targets,
                        );
                    }
                }
            }
        } else {
            let fields = self.fields_at(tree, control.root);
            for field in fields {
                self.refresh_field_with_projection(tree, field, false, false, false, &mut targets);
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
        if let FormBehavior::PinInput(pin) = behavior.as_mut()
            && let Some(editor) = pin
                .editor
                .take()
                .filter(|editor| editor.occupant.is_live_in(tree))
        {
            restore_pin_editor(tree, editor);
            return;
        }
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

    fn field_candidates<'a>(
        &'a self,
        tree: &'a UiTree,
        id: ControlId,
    ) -> impl Iterator<Item = (NodeId, Option<ControlId>)> + 'a {
        let field = &self.controls[id];
        let input = primary_part(tree, field, INPUT).filter(|&node| node != field.root);
        let mut explicit = input
            .into_iter()
            .chain(field.parts.iter().filter_map(move |binding| {
                (binding.owner.part == INPUT && input.is_some_and(|node| node != binding.node))
                    .then_some(binding.node)
            }))
            .filter(|&node| !tree.layers().contains(node));
        let nested_field = |controller: Option<ControlId>| {
            controller.is_some_and(|id| self.controls[id].spec.kind == ControlKind::Field)
        };
        let mut wrappers = SmallVec::<[NodeId; 2]>::new();
        let mut next_wrapper = 0;
        let mut covered_parts = SmallVec::<[NodeId; 2]>::new();
        let mut pending = SmallVec::<[NodeId; 8]>::new();
        std::iter::from_fn(move || {
            // Explicit parts take precedence over descendants found inside wrappers.
            if let Some(node) = explicit.next() {
                let controller = self.control(node);
                if !nested_field(controller) {
                    wrappers.push(node);
                }
                return Some((node, controller));
            }
            loop {
                let Some(node) = pending.pop() else {
                    let wrapper = *wrappers.get(next_wrapper)?;
                    next_wrapper += 1;
                    if !covered_parts.contains(&wrapper) {
                        pending.extend(tree.children(wrapper).iter().rev().copied());
                    }
                    continue;
                };
                if tree.layers().contains(node) {
                    continue;
                }
                let controller = self.control(node);
                let explicit = self
                    .part_owner(node)
                    .is_some_and(|owner| owner.part == INPUT && owner.control == id);
                // A nested Field already resolved its own input parts.
                if !nested_field(controller) {
                    pending.extend(tree.children(node).iter().rev().copied());
                }
                if explicit {
                    covered_parts.push(node);
                } else {
                    return Some((node, controller));
                }
            }
        })
    }

    fn field_target(&self, tree: &UiTree, id: ControlId) -> Option<FieldTarget> {
        self.resolve_field_target(tree, id, &mut FieldTargets::default())
    }

    fn resolve_field_target(
        &self,
        tree: &UiTree,
        id: ControlId,
        targets: &mut FieldTargets,
    ) -> Option<FieldTarget> {
        if let Some(target) = targets.0.get(&id) {
            return *target;
        }

        let mut stack = SmallVec::<[_; 4]>::new();
        stack.push((
            id,
            self.field_candidates(tree, id),
            FieldPreference::default(),
        ));
        let mut returned = None;
        while let Some((field, candidates, best)) = stack.last_mut() {
            let mut complete = returned.take().is_some_and(|target: FieldTarget| {
                best.consider(
                    tree,
                    FieldTarget {
                        delegated: true,
                        ..target
                    },
                    true,
                )
            });
            if !complete {
                match candidates.next() {
                    Some((_, Some(child)))
                        if self.controls[child].spec.kind == ControlKind::Field =>
                    {
                        if let Some(target) = targets.0.get(&child) {
                            complete = target.is_some_and(|target| {
                                best.consider(
                                    tree,
                                    FieldTarget {
                                        delegated: true,
                                        ..target
                                    },
                                    true,
                                )
                            });
                        } else {
                            stack.push((
                                child,
                                self.field_candidates(tree, child),
                                FieldPreference::default(),
                            ));
                            continue;
                        }
                    }
                    Some((node, controller)) => {
                        complete = self.field_candidate(tree, node, controller).is_some_and(
                            |(target, preferred)| best.consider(tree, target, preferred),
                        );
                    }
                    None => complete = true,
                }
            }
            if complete {
                returned = best.target();
                targets.0.insert(*field, returned);
                stack.pop();
            }
        }
        returned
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
        self.refresh_field_with_projection(
            tree,
            id,
            edited,
            blurred,
            false,
            &mut FieldTargets::default(),
        );
    }

    fn refresh_field_with_projection(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        edited: bool,
        blurred: bool,
        project: bool,
        targets: &mut FieldTargets,
    ) {
        let Some(control) = self.controls.get(id) else {
            return;
        };
        let root = control.root;
        let binding_generation = control.generation;
        let input = primary_part(tree, control, INPUT);
        let focused = tree.pseudo_state(root).contains(P::FOCUS_WITHIN);
        let containers = self.form_containers(tree, root);
        let target = self.resolve_field_target(tree, id, targets);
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
        let value_control = managed.or(nested);
        let (value, issue, nested_edit) = Self::observe_field(tree, editor, value_control, private);
        let partial_pin = !control.secret && nested.is_some_and(|nested| {
            let Behavior::Form(behavior) = &nested.behavior else {
                return false;
            };
            matches!(behavior.as_ref(), FormBehavior::PinInput(pin) if pin.is_partial(tree, nested))
        });
        let Behavior::Form(behavior) = &control.behavior else {
            return;
        };
        let FormBehavior::Field(field) = behavior.as_ref() else {
            return;
        };
        let value_owner = managed
            .map(|_| FieldControl {
                id,
                root,
                generation: binding_generation,
            })
            .or_else(|| target.and_then(|target| target.control))
            .map(FieldValueOwner::Control)
            .or_else(|| {
                editor_occupant.map(|occupant| {
                    let write = field.native_write.filter(|(node, _)| *node == editor);
                    FieldValueOwner::NativeText(occupant, write.map(|(_, write)| write))
                })
            });
        let capture_initial = private
            || field
                .initial
                .as_ref()
                .is_none_or(|(first, _)| Some(*first) != value_owner);
        let initial = capture_initial
            .then_some(value_owner)
            .flatten()
            .filter(|_| !private)
            .and_then(|owner| {
                let value = if let Some(control) = value_control {
                    control
                        .initialized
                        .then(|| control.accepted_value().clone())?
                } else {
                    UiValue::from(tree.text_edit(editor)?.draft())
                };
                Some((owner, value))
            });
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
            field.pending_submit.clear();
            field.input = input;
            field.binding_generation = binding_generation;
            field.invalidate_validation();
        }
        if capture_initial {
            field.initial = initial;
        }
        if previous.disabled != disabled {
            field.invalidate_validation();
            field.pending_submit.clear();
        }
        field.pending_submit.prune_stale(tree);
        let value_changed = value
            .as_ref()
            .zip(field.previous.as_ref())
            .is_some_and(|(value, before)| value != before);
        if let Some(value) = value {
            if value_changed
                && edited
                && field
                    .pending_submit
                    .get()
                    .is_some_and(|pending| matches!(pending.key, SubmitWrite::NativeText(_)))
            {
                field.pending_submit.clear();
            }
            if field
                .validated_value
                .as_deref()
                .is_some_and(|validated| validated != &value)
            {
                field.invalidate_validation();
            }
            field.edited |= value_changed && (edited || nested_edit);
            if field.baseline.is_none() || value_changed && !field.edited {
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
        let next_issue = field_issue(field, issue, private, partial_pin);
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
                    semantics.labelled_by_targets().next().is_none()
                        && (semantics.label.is_none()
                            || semantics.label.as_ref()
                                == authored.and_then(|field| field.label.as_ref()))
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
        } else if private
            && value_changed
            && let Some(projector) = &self.projector
        {
            // A disclosure describes one revision, even when the next draft has the same status.
            for attribute in ["data-filled", "data-dirty"] {
                tree.set_state_attr(root, projector.channel(), attribute, None);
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
        let Some(fields) = self.resettable_form_fields(tree, id) else {
            return false;
        };
        self.reset_form_state(tree, &fields);
        true
    }

    /// Clears form interaction state and proposes the original value of each writable field.
    /// Captures the original value when the field binds to its current value owner.
    /// Controlled fields settle through their usual host receipts. Secret fields keep their
    /// values under the editor's privacy policy.
    pub fn reset_form_to_initial(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
    ) -> bool {
        if !self.owns(tree, store) {
            return false;
        }
        let Some(mut fields) = self.resettable_form_fields(tree, id) else {
            return false;
        };
        fields.sort_unstable();
        for &field in &fields {
            self.refresh_field(tree, field, false, false);
        }
        let pending: SmallVec<[ControlId; 8]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| self.controls[id].waiting_for_receipt())
            .collect();
        self.reset_form_state(tree, &fields);
        let mut restored = SmallVec::<[NodeId; 8]>::new();
        for field in fields {
            let Some((field, _)) = self.live_field(tree, field) else {
                continue;
            };
            if field.private {
                continue;
            }
            let Some(((owner, value), target)) = field.initial.clone().zip(field.target) else {
                continue;
            };
            if restored.contains(&target.owner) {
                continue;
            }
            let surface = tree.interaction_root(target.owner);
            match owner {
                FieldValueOwner::Control(binding) => {
                    let Some(control) = self.controls.get(binding.id) else {
                        continue;
                    };
                    if control.generation != binding.generation
                        || control.root != binding.root
                        || !control.writable()
                        || control.secret
                        || control.port.is_secret(store)
                        || !control.accepts_edit(&value)
                        || tree
                            .semantic_flags(target.owner)
                            .intersects(SemanticsFlags::SECRET | SemanticsFlags::READ_ONLY)
                        || control.accepted_value() == &value && !pending.contains(&binding.id)
                    {
                        continue;
                    }
                    let origin = EditOrigin {
                        target: target.owner,
                        surface,
                        seat: SeatId::PRIMARY,
                        source: ChangeSource::Programmatic,
                    };
                    let reason = ChangeReason::Programmatic;
                    if self.begin_edit(tree, binding.id, origin, reason).is_some() {
                        if let Some(draft) = &mut self.controls[binding.id].draft {
                            draft.intent = crate::write::EditIntent::FormReset;
                        }
                        if self
                            .preview_edit(
                                tree,
                                binding.id,
                                EditProposal::absolute(value, EditPhase::Commit, reason),
                            )
                            .is_none()
                            || self.submit(tree, store, binding.id).is_none()
                        {
                            self.cancel_edit(tree, binding.id, false, reason);
                            self.project(tree, binding.id);
                        }
                    }
                }
                FieldValueOwner::NativeText(editor, writer) => {
                    if editor.is_live_in(tree)
                        && !tree
                            .semantic_flags(editor.node)
                            .intersects(SemanticsFlags::SECRET | SemanticsFlags::READ_ONLY)
                        && field
                            .native_write
                            .filter(|(node, _)| *node == editor.node)
                            .map(|(_, write)| write)
                            == writer
                        && let Some(text) = value.as_str()
                    {
                        if tree
                            .semantic_flags(editor.node)
                            .contains(SemanticsFlags::DISABLED)
                        {
                            let can_restore = writer.is_none_or(|binding| {
                                store.writer_authority(binding.path) != WriterAuthority::ReadOnly
                                    && store.public_value(binding.path).is_some()
                                    && (store.public_value(binding.path) == Some(&value)
                                        || tree.edit_bound_value(
                                            editor.node,
                                            "value",
                                            fret_core::input::ValueEdit {
                                                mode: EditMode::Absolute(value.clone()),
                                                phase: EditPhase::Commit,
                                                trigger: binding.commit,
                                                source_kind: ChangeSource::Programmatic,
                                            },
                                        ))
                            });
                            if can_restore {
                                let _ = tree.set_text_authoritative(editor.node, text);
                            }
                        } else {
                            let _ = tree.set_semantic_text_value(surface, editor.node, text);
                        }
                        for id in self.fields_at(tree, editor.node) {
                            self.refresh_field(tree, id, false, false);
                        }
                    }
                }
            }
            restored.push(target.owner);
        }
        true
    }

    fn resettable_form_fields(
        &self,
        tree: &UiTree,
        id: ControlId,
    ) -> Option<SmallVec<[ControlId; 8]>> {
        let control = self.controls.get(id)?;
        if self.owner.is_none_or(|owner| owner.0 != tree.id())
            || control.spec.kind != ControlKind::Form
        {
            return None;
        }
        let Behavior::Form(behavior) = &control.behavior else {
            return None;
        };
        let FormBehavior::Group(group) = behavior.as_ref() else {
            return None;
        };
        Some(group.fields.keys().copied().collect())
    }

    fn reset_form_state(&mut self, tree: &mut UiTree, fields: &[ControlId]) {
        let mut targets = FieldTargets::default();
        let edits: SmallVec<[_; 8]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&edit| {
                self.edit_field(tree, edit, &mut targets)
                    .is_some_and(|field| fields.contains(&field))
            })
            .collect();
        for edit in edits {
            self.cancel(tree, edit, false);
            self.project(tree, edit);
        }
        let mut targets = FieldTargets::default();
        for &id in fields {
            if let Some(target) = self.resolve_field_target(tree, id, &mut targets) {
                if let Some(control) = target.control {
                    self.stop_number_step_hold(tree, control.id);
                }
                if let Some(editor) = target.editor {
                    let _ = tree.cancel_text_editing(editor);
                }
            }
            if let Some((field, _)) = self.live_field(tree, id) {
                field.baseline = None;
                field.previous = None;
                field.submitted = false;
                field.edited = false;
                field.pending_submit.clear();
                field.status.dirty = false;
                field.status.touched = false;
                field.invalidate_validation();
            }
            self.refresh_field_with_projection(tree, id, false, false, false, &mut targets);
            self.project(tree, id);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Controller activation signature shared with the runtime input router"
    )]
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
        let mut targets = FieldTargets::default();
        let fields: SmallVec<[_; 8]> = group
            .fields
            .keys()
            .copied()
            .filter(|&id| {
                self.resolve_field_target(tree, id, &mut targets)
                    .is_some_and(|target| !target.is_disabled(tree))
            })
            .collect();
        let edits: SmallVec<[_; 4]> = self
            .active_edits
            .iter()
            .copied()
            .filter(|&id| {
                self.edit_field(tree, id, &mut targets)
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
        if !edits.is_empty() {
            targets.0.clear();
        }
        if fields.iter().any(|&id| {
            self.resolve_field_target(tree, id, &mut targets)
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
            self.refresh_field_with_projection(tree, field, false, false, false, &mut targets);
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

    fn edit_field(
        &self,
        tree: &UiTree,
        edit: ControlId,
        targets: &mut FieldTargets,
    ) -> Option<ControlId> {
        let control = &self.controls[edit];
        if control.spec.kind == ControlKind::Field {
            Some(edit)
        } else {
            self.field_at(tree, control.root).filter(|&field| {
                self.resolve_field_target(tree, field, targets)
                    .and_then(|target| target.control)
                    .is_some_and(|nested| nested.id == edit)
            })
        }
    }

    pub(super) fn capture_pin_paste(
        &self,
        tree: &UiTree,
        event: &InputEvent,
        focus: Option<NodeId>,
    ) -> Option<PinPasteSnapshot> {
        if !matches!(event, InputEvent::KeyDown { stroke, repeat: false }
            if stroke.primary_letter_for(tree.shortcut_platform(), b'v'))
        {
            return None;
        }
        let node = focus?;
        let id = self.pin_input_at(tree, node)?;
        let editor = self.pin_input(id)?.editor?.occupant;
        let edit = tree.text_edit(node)?;
        if !edit.is_editing() || tree.marked_range_utf16(node).is_some() {
            return None;
        }
        let caret = edit.caret();
        let selection = edit.selection();
        let anchor = if caret == selection.start {
            selection.end
        } else {
            selection.start
        };
        Some(PinPasteSnapshot {
            editor,
            incarnation: edit.editor_incarnation(),
            content_revision: edit.content_revision(),
            selection: [anchor, caret],
            draft_len: edit.draft().len(),
        })
    }

    pub(super) fn filter_pin_input_sample(
        &self,
        tree: &mut UiTree,
        surface: NodeId,
        sample: &mut InputSample,
    ) -> Option<InputResponse> {
        let seat = tree.seat_for_input(&sample.event, Default::default());
        let InputEvent::TextCommit(text) = &mut sample.event else {
            return None;
        };
        let node = tree.focused_for_seat(seat)?;
        let pin = self.pin_input(self.pin_input_at(tree, node)?)?;
        if !tree.is_text_editing(node)
            || !tree.window_has_focus(surface)
            || tree.input_route_policy_for_seat(surface, seat, node) == InputRoutePolicy::EngineOnly
            || !tree.can_interact_for_seat(surface, seat, node, Interaction::Edit)
        {
            return None;
        }
        if text.is_empty() {
            return None;
        }
        let edit = tree.text_edit(node)?;
        let filtered = pin.replacement(tree, node, edit, text);
        if !filtered.is_empty() {
            if filtered != text.as_str() {
                *text = SmolStr::new(filtered.as_ref());
            }
            return None;
        }
        if tree.text_commit_is_ime(node) {
            *text = SmolStr::default();
            return None;
        }
        tree.cancel_key_chord(surface);
        Some(InputResponse {
            target: Some(node),
            consumed: true,
            ime_owned: true,
            seat,
            verdict: InputRoutingVerdict::ControlDefault,
            ..Default::default()
        })
    }

    /// Applies a keyboard clipboard request before [`Self::route_host_input`].
    /// Pass the original clipboard text so a PIN can filter it before Core
    /// applies the editor's length limit and records the edit in its undo history.
    /// A PIN paste with no matching characters leaves the editor unchanged.
    #[must_use]
    pub fn apply_clipboard_paste(
        &self,
        tree: &mut UiTree,
        request: ClipboardRequest,
        text: &str,
    ) -> bool {
        let target = request.target();
        let Some((pin, edit)) = self
            .pin_input_at(tree, target)
            .and_then(|id| self.pin_input(id))
            .zip(tree.text_edit(target))
        else {
            return tree.apply_clipboard_paste(request, text);
        };
        let text = pin.replacement(tree, target, edit, text);
        !text.is_empty() && tree.apply_clipboard_paste(request, &text)
    }

    pub(super) fn project_focused_pin_slots(
        &self,
        tree: &mut UiTree,
        seat: SeatId,
        before: Option<NodeId>,
    ) {
        if seat != SeatId::PRIMARY {
            return;
        }
        let focused = tree.focused();
        self.project_pin_slots_at(tree, before);
        if focused != before {
            self.project_pin_slots_at(tree, focused);
        }
    }

    fn project_pin_slots_at(&self, tree: &mut UiTree, node: Option<NodeId>) {
        if let Some(projector) = &self.projector
            && let Some(id) = node.and_then(|node| self.pin_input_at(tree, node))
            && let Some(pin) = self.pin_input(id)
        {
            pin.project_slots(projector, tree, &self.controls[id]);
        }
    }

    fn commit_pin_text(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        node: NodeId,
        paste: Option<PinPasteSnapshot>,
    ) -> bool {
        let source = input.source();
        let tree = &mut *input.tree;
        if tree.text_commit_is_ime(node) {
            return false;
        }
        let control = &self.controls[id];
        let Some(pin) = self.pin_input(id) else {
            return false;
        };
        let private = pin.is_private(tree, control);
        if let Some(paste) = paste.filter(|_| input.target == Some(node)) {
            let previous = if private {
                None
            } else {
                pin.queued
                    .as_ref()
                    .map(|queued| queued.payload.text.as_str())
                    .or_else(|| {
                        control
                            .draft_value()
                            .unwrap_or_else(|| control.accepted_value())
                            .as_str()
                    })
            };
            pin.filter_pasted_editor(tree, paste, previous);
        }
        if private {
            pin.filter_editor(tree, node);
            return false;
        }
        let editing = tree.is_text_editing(node);
        let blurred = tree.focused() != Some(node);
        let confirm = !input.composing
            && matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
            if matches!(stroke.key, KeyCode::Enter | KeyCode::NumpadEnter) && !stroke.modifiers.shortcut());
        let escape = !input.composing
            && (matches!(input.event, InputEvent::Cancel { .. })
                || matches!(input.event, InputEvent::KeyDown { stroke, repeat: false }
                if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut()));
        let policy = match control.port {
            ValuePort::TwoWay { write, .. } => write.commit,
            _ => CommitPolicy::Change,
        };
        if escape && !editing || blurred && policy == CommitPolicy::Enter {
            let pending = control.edit_key().is_some();
            let restore = tree
                .text_edit(node)
                .is_some_and(|edit| control.accepted_value().as_str() != Some(edit.draft()));
            self.cancel_edit(
                tree,
                id,
                false,
                if escape {
                    ChangeReason::Escape
                } else {
                    ChangeReason::Blur
                },
            );
            self.project(tree, id);
            return escape && (pending || restore);
        }
        if !control.writable() || control.port.is_secret(input.store) {
            return false;
        }
        pin.filter_editor(tree, node);
        if control.waiting_for_receipt() {
            self.queue_pin_edit(
                tree,
                id,
                node,
                input.surface,
                source,
                if input.ime_commit {
                    ChangeReason::ImeCommit
                } else {
                    ChangeReason::Typing
                },
            );
            self.sync_pin_input(tree, id);
            return confirm;
        }
        let Some(edit) = tree.text_edit(node) else {
            return false;
        };
        let draft = edit.draft();
        let pending = control.edit_key().is_some();
        let changed = control
            .draft_value()
            .unwrap_or_else(|| control.accepted_value())
            .as_str()
            .unwrap_or_default()
            != draft;
        let submit = match policy {
            CommitPolicy::Change => changed || confirm,
            CommitPolicy::Blur => blurred,
            CommitPolicy::Enter => confirm,
            CommitPolicy::Session => confirm || blurred,
        };
        if changed || pending && submit {
            let value = UiValue::from(draft);
            self.handle_with_reason(
                tree,
                input.store,
                input.surface,
                ControlInput {
                    target: node,
                    source,
                    seat: SeatId::PRIMARY,
                    event: if submit {
                        ControlEvent::Commit(value)
                    } else {
                        ControlEvent::Preview(value)
                    },
                },
                if blurred {
                    ChangeReason::Blur
                } else if input.ime_commit {
                    ChangeReason::ImeCommit
                } else {
                    ChangeReason::Typing
                },
            );
        }
        if confirm && !editing && !blurred && !self.controls[id].waiting_for_receipt() {
            tree.set_text_editing(node, true);
        }
        confirm && (changed || pending)
    }

    fn queue_pin_edit(
        &mut self,
        tree: &UiTree,
        id: ControlId,
        node: NodeId,
        surface: NodeId,
        source: ChangeSource,
        reason: ChangeReason,
    ) {
        let control = &mut self.controls[id];
        let Some(key) = control.edit_key().filter(|_| control.waiting_for_receipt()) else {
            return;
        };
        let Some(edit) = tree.text_edit(node) else {
            return;
        };
        let changed = control.draft_value().and_then(UiValue::as_str) != Some(edit.draft());
        let Behavior::Form(behavior) = &mut control.behavior else {
            return;
        };
        let FormBehavior::PinInput(pin) = behavior.as_mut() else {
            return;
        };
        pin.queued = changed
            .then(|| {
                let owner = tree.occupant_id(surface)?;
                let editor = pin.editor?.occupant;
                Some(PendingIntent::from_occupants(
                    key,
                    owner,
                    editor,
                    tree.seat_stamp(key.seat),
                    PinEdit {
                        text: edit.draft().into(),
                        source,
                        reason,
                    },
                ))
            })
            .flatten();
    }

    pub(super) fn resume_pin_edit(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        key: EditKey,
    ) {
        let private = self
            .pin_input(key.control)
            .is_none_or(|pin| pin.is_private(tree, &self.controls[key.control]));
        let control = &mut self.controls[key.control];
        let Behavior::Form(behavior) = &mut control.behavior else {
            return;
        };
        let FormBehavior::PinInput(pin) = behavior.as_mut() else {
            return;
        };
        let Some(queued) = pin.queued.take_if(|queued| queued.matches_key(&key)) else {
            return;
        };
        if !queued.is_live(tree)
            || pin.input(tree) != Some(queued.target.node)
            || private
            || control.accepted_value().as_str() == Some(queued.payload.text.as_str())
        {
            return;
        }
        if self.controls[key.control].edit_key() == Some(key) {
            self.cancel_edit(tree, key.control, false, queued.payload.reason);
        }
        self.commit_value_proposal(
            tree,
            store,
            key.control,
            EditOrigin {
                target: queued.target.node,
                surface: queued.surface.node,
                seat: key.seat,
                source: queued.payload.source,
            },
            EditProposal::absolute(
                UiValue::from(queued.payload.text.as_str()),
                EditPhase::Commit,
                queued.payload.reason,
            ),
        );
    }

    /// Notifies Base after the host applies a text replacement outside the input dispatcher.
    /// Native accessibility replacements commit number editors, Field-owned text ports, and PINs.
    /// PRIMARY paste commits Field-owned text ports and PINs.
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
        if let Some(id) = self.pin_input_at(tree, editor) {
            let control = &self.controls[id];
            if let Some(pin) = self.pin_input(id) {
                pin.filter_editor(tree, editor);
                if !pin.is_private(tree, control)
                    && !control.waiting_for_receipt()
                    && let Some(edit) = tree.text_edit(editor)
                    && control.accepted_value().as_str() != Some(edit.draft())
                {
                    let value = UiValue::from(edit.draft());
                    self.handle_with_reason(
                        tree,
                        store,
                        surface,
                        ControlInput {
                            target: editor,
                            source,
                            seat: SeatId::PRIMARY,
                            event: ControlEvent::Commit(value),
                        },
                        ChangeReason::Typing,
                    );
                }
            }
            if self.controls[id].waiting_for_receipt()
                && self
                    .pin_input(id)
                    .is_some_and(|pin| !pin.is_private(tree, &self.controls[id]))
            {
                self.queue_pin_edit(tree, id, editor, surface, source, ChangeReason::Typing);
            }
            self.project(tree, id);
        } else if let Some(id) = self.text_field_at(tree, editor)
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
        let mut targets = FieldTargets::default();
        for field in self.fields_at(tree, editor) {
            self.refresh_field_with_projection(tree, field, true, false, false, &mut targets);
        }
    }

    pub(super) fn route_text_field(
        &mut self,
        input: &mut RoutedInput<'_>,
        pin_paste: Option<PinPasteSnapshot>,
    ) -> bool {
        let before = input.before;
        if input.seat != SeatId::PRIMARY {
            return false;
        }
        if let Some(node) = before
            && let Some(id) = self.pin_input_at(input.tree, node)
        {
            let consumed = self.commit_pin_text(input, id, node, pin_paste);
            self.project_focused_pin_slots(input.tree, SeatId::PRIMARY, before);
            return consumed;
        }
        self.project_pin_slots_at(input.tree, input.tree.focused());
        let Some(node) = before else {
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
        let seat = input.seat;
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
        let mut targets = FieldTargets::default();
        for &field in &before {
            let blurred = focused != input.before
                && !tree
                    .pseudo_state(self.controls[field].root)
                    .contains(P::FOCUS_WITHIN);
            self.refresh_field_with_projection(tree, field, edited, blurred, false, &mut targets);
        }
        if focused != input.before
            && let Some(node) = focused
        {
            for field in self
                .fields_at(tree, node)
                .into_iter()
                .filter(|field| !before.contains(field))
            {
                self.refresh_field_with_projection(tree, field, false, false, false, &mut targets);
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
        if !tree.can_interact_for_seat(input.surface, seat, target, Interaction::Activate) {
            return false;
        }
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
                && let Some(pending) = PendingIntent::new(
                    tree,
                    write,
                    input.surface,
                    target,
                    seat,
                    PendingSubmit {
                        outcome: None,
                        form,
                        source,
                        editor,
                        route,
                    },
                )
            {
                field.pending_submit.replace(pending);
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
            .take_if(|pending| pending.payload.outcome.is_some())
        else {
            return;
        };
        let submit = &pending.payload;
        if matches!(submit.outcome, Some(SettlementOutcome::Applied { .. }))
            && !matches!(pending.key, SubmitWrite::Field(key) if generation != key.generation)
            && field.editor_occupant == Some(submit.editor)
            && submit.editor.is_live_in(tree)
            && pending.is_live(tree)
            && field.containers.contains(&submit.form)
            && self.control_action_route(submit.form, pending.target.node, SUBMIT)
                == Some(submit.route)
        {
            self.submit_form(
                tree,
                submit.form,
                EditOrigin {
                    target: pending.target.node,
                    surface: pending.surface.node,
                    seat: pending.seat(),
                    source: submit.source,
                },
            );
        }
    }

    pub(super) fn mark_field_submit_receipt(&mut self, key: EditKey, outcome: SettlementOutcome) {
        if let Some(control) = self.controls.get_mut(key.control)
            && let Behavior::Form(behavior) = &mut control.behavior
            && let FormBehavior::Field(field) = behavior.as_mut()
            && let Some(pending) = field.pending_submit.get_mut()
            && pending.matches_key(&SubmitWrite::Field(key))
        {
            pending.payload.outcome = Some(outcome);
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
            let Some((field, _)) = self.live_field(tree, id) else {
                continue;
            };
            field.pending_submit.prune_stale(tree);
            if let Some(pending) = field.pending_submit.get_mut()
                && pending.payload.editor == editor
                && pending.matches_key(&SubmitWrite::NativeText(tx))
            {
                pending.payload.outcome = Some(outcome);
                self.refresh_field(tree, id, false, false);
                self.settle_field_submit(tree, id);
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod pin_utf16_tests {
    use super::{pin_byte_at_utf16, retained_pin_characters};

    #[test]
    fn pin_byte_at_utf16_snaps_mid_surrogate_monotonically() {
        let text = "😀a🦀";
        let utf16_len = text.encode_utf16().count();
        assert_eq!(utf16_len, 5);
        assert_eq!(pin_byte_at_utf16(text, 0), 0);
        // Mid-surrogate offset inside '😀' (UTF-16 units 0..2, bytes 0..4) snaps forward to 'a' (byte 4),
        // never falling through to text.len() and inverting a range.
        assert_eq!(pin_byte_at_utf16(text, 1), 4);
        assert_eq!(pin_byte_at_utf16(text, 2), 4);
        assert_eq!(pin_byte_at_utf16(text, 3), 5);
        assert_eq!(pin_byte_at_utf16(text, 4), text.len());
        assert_eq!(pin_byte_at_utf16(text, 5), text.len());
        assert_eq!(pin_byte_at_utf16(text, 99), text.len());

        for start_u16 in 0..=utf16_len + 1 {
            for end_u16 in start_u16..=utf16_len + 1 {
                let start = pin_byte_at_utf16(text, start_u16);
                let end = pin_byte_at_utf16(text, end_u16);
                assert!(start <= end && end <= text.len());
                assert!(text.is_char_boundary(start) && text.is_char_boundary(end));
                assert!(retained_pin_characters(text, start..end) <= text.chars().count());
            }
        }
    }
}
