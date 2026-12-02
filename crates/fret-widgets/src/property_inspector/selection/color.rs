use fret_core::{
    EditMode, EditPhase, InputEvent, InputResponse, KeyCode, NodeId, NodeKind, PointerButton,
    PointerId, SeatId, UiAction, UiTree, behaviors::Interaction, input::PointerCapture,
    value::VectorChannel,
};
use fret_data::{DataStore, FieldKind, FieldMeta, UiReflect, UiValue as Value};
use fret_render::Color;
use smol_str::SmolStr;

use crate::{
    EditHistory, Widgets,
    color::{ColorPickerController, Hsv, parse_hex, srgb, unit},
    property_inspector::{
        BuiltInspector, InspectTarget, InspectorEdit, InspectorError,
        document::{FieldState, Snapshot, SnapshotKind},
        is_color,
    },
};

use super::{EditOwner, Selection, TargetId, field_states, live_targets, record};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gesture {
    Plane(PointerId),
    Binding(EditOwner),
}

#[derive(Debug)]
pub(super) struct ColorPreview {
    sv: NodeId,
    panel: NodeId,
    pub(super) field: SmolStr,
    gesture: Gesture,
    channel: Option<VectorChannel>,
    before: Vec<ColorState>,
    latest: Option<Vec<ColorState>>,
}

#[derive(Debug)]
struct ColorState {
    field: FieldState,
    hsv: Hsv,
}

impl ColorState {
    fn decode(field: FieldState, hint: Hsv) -> Option<Self> {
        let Value::Color(color) = field.value else {
            return None;
        };
        Some(Self {
            field,
            hsv: Hsv::with_hint(color, hint),
        })
    }
}

#[derive(Clone, Copy)]
enum Change<'a> {
    Plane([f32; 2]),
    Number(usize, &'a EditMode),
    Hex(Color),
}

impl Change<'_> {
    fn channel(self) -> Option<VectorChannel> {
        match self {
            Self::Number(index, _) => color_channel(index),
            _ => None,
        }
    }

    fn apply(self, before: &ColorState, current: Color, has_alpha: bool) -> Option<(Color, Hsv)> {
        let Value::Color(baseline) = before.field.value else {
            return None;
        };
        let hint = before.hsv;
        let [h, s, v] = hint.components();
        let hsv = match self {
            Self::Plane([saturation, value]) => Hsv::new(h, saturation, value),
            Self::Hex(color) => {
                let alpha = if has_alpha { color.a } else { current.a };
                return Some((Color { a: alpha, ..color }, hint));
            }
            Self::Number(index, mode) => {
                let component = match index {
                    0..=2 => [h, s, v][index],
                    3..=5 => srgb(baseline)[index - 3],
                    6 => unit(baseline.a),
                    _ => return None,
                };
                let max = if index == 0 { 360.0 } else { 1.0 };
                let value = mode
                    .apply_to(&Value::F64(component.into()))?
                    .as_f64()?
                    .clamp(0.0, max) as f32;
                match index {
                    0 => Hsv::new(value, s, v),
                    1 => Hsv::new(h, value, v),
                    2 => Hsv::new(h, s, value),
                    3..=5 => {
                        let mut color = current;
                        let axis = index - 3;
                        let linear = if value == component {
                            baseline.to_array()[axis]
                        } else {
                            Color::from_srgb(value, 0.0, 0.0, 1.0).r
                        };
                        *[&mut color.r, &mut color.g, &mut color.b][axis] = linear;
                        return Some((color, hint));
                    }
                    6 => {
                        return Some((
                            Color {
                                a: value,
                                ..current
                            },
                            hint,
                        ));
                    }
                    _ => return None,
                }
            }
        };
        let [_, saturation, value] = hsv.components();
        let rgb = if hsv == hint
            || (value == 0.0 && v == 0.0)
            || (saturation == 0.0 && s == 0.0 && value == v)
        {
            baseline
        } else {
            hsv.to_color(current.a)
        };
        Some((
            Color {
                a: current.a,
                ..rgb
            },
            hsv,
        ))
    }
}

fn color_channel(index: usize) -> Option<VectorChannel> {
    VectorChannel::from_index(index.checked_sub(3)?)
}

impl ColorPickerController {
    /// Publishes color and channel consensus for the reflected `field`. Call when
    /// opening the popup and after outside changes such as document undo or redo.
    /// Returns whether the selection has a readable color field.
    pub fn refresh(
        &mut self,
        store: &mut DataStore,
        inspector: &BuiltInspector,
        targets: &dyn InspectTarget,
        field: &str,
    ) -> bool {
        let view = (|| {
            let (selection, meta) = color_field(inspector, field)?;
            let has_alpha = meta.kind == FieldKind::Color;
            let mut read_only = meta.read_only;
            if !self.is_current(inspector, selection, field) {
                self.selection = Some((inspector.root, selection.epoch, meta.path.clone()));
                self.invalid_hex(store, false);
            }
            let mut colors = selection.ids.iter().enumerate().map(|(index, &id)| {
                let object = targets.resolve(id)?;
                let color = read_color(object, field)?;
                let hsv = Hsv::with_hint(color, selection.color_hint(field, id, index));
                Some((color, hsv, object.read_only_reason(field).is_some()))
            });
            let (color, hsv, locked) = colors.next()??;
            read_only |= locked;
            let mut mixed = false;
            let mut shared = channels(color, hsv).map(Some);
            for next in colors {
                let (next, hsv, locked) = next?;
                read_only |= locked;
                mixed |= color
                    != Color {
                        a: if has_alpha { next.a } else { color.a },
                        ..next
                    };
                for (shared, value) in shared.iter_mut().zip(channels(next, hsv)) {
                    *shared = shared.filter(|&current| (current - value).abs() < 1e-5);
                }
            }
            Some((color, hsv, shared, mixed, read_only, has_alpha))
        })();
        if let Some((color, hsv, shared, mixed, read_only, has_alpha)) = view {
            self.hsv = hsv;
            self.publish(store, color, shared, mixed, read_only, has_alpha);
            true
        } else {
            self.selection = None;
            self.hsv = Hsv::default();
            self.invalid_hex(store, false);
            self.publish(store, Color::BLACK, [None; 7], false, true, false);
            false
        }
    }

    /// Routes the SV pointer and Hex draft feedback after normal dispatch. A captured
    /// primary release commits one edit even when it lands outside the plane.
    #[expect(
        clippy::too_many_arguments,
        reason = "routes a dispatched event into the document"
    )]
    pub fn input<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        inspector: &mut BuiltInspector,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        field: &str,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Result<bool, InspectorError> {
        if tree.id() != self.tree {
            return Ok(false);
        }
        self.update_hex_feedback(tree, store, event);
        let root = inspector.root;
        let Some((selection, meta)) = color_field_mut(inspector, field) else {
            return Ok(false);
        };
        if let Some(preview) = &selection.color_preview
            && preview.sv == self.sv
            && let Gesture::Plane(pointer) = preview.gesture
        {
            let phase = match *event {
                InputEvent::PointerUp {
                    id,
                    button: PointerButton::Primary,
                    point,
                } if id == pointer && response.target == Some(self.sv) => {
                    Some((point, EditPhase::Commit))
                }
                InputEvent::PointerMove { id, point, .. }
                    if id == pointer && response.target == Some(self.sv) =>
                {
                    Some((point, EditPhase::Live))
                }
                _ => None,
            };
            let captured = tree
                .pointer_capture(pointer)
                .is_some_and(|c| c.target == self.sv);
            // Core drops its capture before returning a primary-up response.
            let released = matches!(phase, Some((_, EditPhase::Commit)));
            if preview.field != field || (!captured && !released) {
                let path = preview.field.clone();
                let result = selection.rollback_color(tree, targets);
                let published = inspector.publish_color_row(tree, store, widgets, targets, &path);
                self.refresh(store, inspector, targets, field);
                result.and(published)?;
                return Ok(true);
            }
            if let Some((point, phase)) = phase {
                response.consumed = true;
                let sample = sample_plane(tree, self.sv, point);
                if sample.is_none() && phase == EditPhase::Live {
                    return Ok(true);
                }
                let [_, saturation, value] = self.hsv.components();
                let change = Change::Plane(sample.unwrap_or([saturation, value]));
                self.apply_change(
                    tree, store, widgets, inspector, targets, history, field, phase, change,
                )?;
                return Ok(true);
            }
            return Ok(false);
        }

        let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            point,
        } = *event
        else {
            return Ok(false);
        };
        if !response
            .viewport_hit
            .is_some_and(|(node, _)| node == self.sv)
            || selection.color_preview.is_some()
            || selection.edit.owner().is_some()
            || !self.is_current_root(root, selection, field)
        {
            return Ok(false);
        }
        let Some(sv) = sample_plane(tree, self.sv, point) else {
            return Ok(false);
        };
        let Some(before) = selection.color_baseline(targets, meta) else {
            return Ok(false);
        };
        if !tree.capture_controller_edit_pointer(PointerCapture {
            id,
            button: PointerButton::Primary,
            target: self.sv,
            pointer_lock: false,
            cancel_on_escape: true,
        }) {
            return Ok(false);
        }
        response.consumed = true;
        let gesture = Gesture::Plane(id);
        selection.color_preview = Some(self.preview(meta, gesture, None, before));
        self.apply_change(
            tree,
            store,
            widgets,
            inspector,
            targets,
            history,
            field,
            EditPhase::Live,
            Change::Plane(sv),
        )?;
        Ok(true)
    }

    /// Handles the popover's own slider, number and Hex actions. Call before
    /// `DataStore::drain_actions` so the store can route the remaining actions normally.
    #[expect(
        clippy::too_many_arguments,
        reason = "routes popover actions and publishes the reflected row"
    )]
    pub fn drain_actions<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        inspector: &mut BuiltInspector,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        field: &str,
    ) -> Result<usize, InspectorError> {
        if tree.id() != self.tree {
            return Ok(0);
        }
        let mut actions = Vec::new();
        tree.retain_actions(|action| {
            if !self.owns_action(action) {
                return true;
            }
            actions.push(action.clone());
            false
        });
        let count = actions.len();
        let mut first_error = None;
        for action in actions {
            let result = self.binding_action(
                tree, store, widgets, inspector, targets, history, field, action,
            );
            if let Err(error) = result {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(count), Err)
    }

    /// Restores an active preview and discards any Hex draft before closing the picker.
    pub fn cancel(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        inspector: &mut BuiltInspector,
        targets: &mut dyn InspectTarget,
        field: &str,
    ) -> Result<(), InspectorError> {
        if tree.id() != self.tree {
            return Ok(());
        }
        let mut result = Ok(());
        if let Some(selection) = &mut inspector.selection
            && let Some(preview) = &selection.color_preview
            && preview.sv == self.sv
        {
            let path = preview.field.clone();
            result = selection.cancel_color_preview(tree, widgets, targets);
            let published = inspector.publish_color_row(tree, store, widgets, targets, &path);
            result = result.and(published);
        }
        tree.retain_actions(|action| !self.owns_action(action));
        self.refresh(store, inspector, targets, field);
        self.restore_hex(tree, store);
        result
    }

    fn update_hex_feedback(&self, tree: &mut UiTree, store: &mut DataStore, event: &InputEvent) {
        let cancelled = matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape)
            || matches!(
                event,
                InputEvent::Cancel {
                    seat: SeatId::PRIMARY,
                    ..
                }
            );
        if matches!(event, InputEvent::WindowFocus(false))
            || (cancelled && !tree.is_text_editing(self.hex))
        {
            self.restore_hex(tree, store);
        } else if let Some(edit) = tree.text_edit(self.hex) {
            self.invalid_hex(
                store,
                !edit.draft().is_empty() && parse_hex(edit.draft()).is_none(),
            );
        }
    }

    fn is_current(&self, inspector: &BuiltInspector, selection: &Selection, field: &str) -> bool {
        self.is_current_root(inspector.root, selection, field)
    }

    fn is_current_root(&self, root: NodeId, selection: &Selection, field: &str) -> bool {
        self.selection.as_ref().is_some_and(|(owner, epoch, name)| {
            *owner == root && *epoch == selection.epoch && name == field
        })
    }

    fn preview(
        &self,
        meta: &FieldMeta,
        gesture: Gesture,
        channel: Option<VectorChannel>,
        before: Vec<ColorState>,
    ) -> ColorPreview {
        ColorPreview {
            sv: self.sv,
            panel: self.panel,
            field: meta.path.clone(),
            gesture,
            channel,
            before,
            latest: None,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "routes one validated binding action"
    )]
    fn binding_action<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        inspector: &mut BuiltInspector,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        field: &str,
        action: UiAction,
    ) -> Result<(), InspectorError> {
        let UiAction::SetPath {
            source,
            path,
            mode,
            phase,
            seat,
            surface,
            tx,
            ..
        } = action
        else {
            return Ok(());
        };
        let root = inspector.root;
        let Some((selection, meta)) = color_field_mut(inspector, field) else {
            return Ok(());
        };
        let gesture = Gesture::Binding(EditOwner {
            source,
            seat,
            surface,
            tx,
        });
        let active = selection.color_preview.as_ref().filter(|preview| {
            preview.sv == self.sv && preview.gesture == gesture && preview.field == field
        });
        if phase == EditPhase::Cancel {
            if active.is_some() {
                let result = selection.rollback_color(tree, targets);
                let published = inspector.publish_color_row(tree, store, widgets, targets, field);
                self.refresh(store, inspector, targets, field);
                result.and(published)?;
            }
            return Ok(());
        }
        if !self.is_current_root(root, selection, field)
            || !std::iter::successors(tree.parent(source), |&node| tree.parent(node))
                .any(|node| node == self.panel)
            || !tree.can_interact_in(surface.root, source, Interaction::Edit)
            || selection.edit.owner().is_some()
            || (selection.color_preview.is_some() && active.is_none())
        {
            return Ok(());
        }
        let change = if let Some(index) = self.channel(path) {
            if index == 6 && meta.kind == FieldKind::Rgb {
                return Ok(());
            }
            if phase == EditPhase::Begin {
                if active.is_none()
                    && let Some(before) = selection.color_baseline(targets, meta)
                {
                    let channel = color_channel(index);
                    selection.color_preview = Some(self.preview(meta, gesture, channel, before));
                }
                return Ok(());
            }
            let valid = match &mode {
                EditMode::Absolute(value) => value.as_f64().is_some_and(f64::is_finite),
                EditMode::RelativeDelta(delta) => delta.is_finite(),
            };
            if !valid {
                return Ok(());
            }
            Change::Number(index, &mode)
        } else if source == self.hex
            && phase == EditPhase::Commit
            && let EditMode::Absolute(value) = &mode
        {
            let Some(color) = value.as_str().and_then(parse_hex) else {
                tree.set_text_editing(self.hex, true);
                self.invalid_hex(store, true);
                return Ok(());
            };
            self.invalid_hex(store, false);
            Change::Hex(color)
        } else {
            return Ok(());
        };
        if active.is_none()
            && (phase == EditPhase::Live || matches!(mode, EditMode::RelativeDelta(_)))
        {
            return Ok(());
        }
        let result = self.apply_change(
            tree, store, widgets, inspector, targets, history, field, phase, change,
        );
        if source == self.hex {
            self.restore_hex(tree, store);
        } else if result.is_ok()
            && phase == EditPhase::Live
            && let EditMode::Absolute(requested) = &mode
            && let Some(applied) = store.get(path)
        {
            let _ = widgets.acknowledge_number_preview(tree, source, requested, applied);
        }
        result
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "applies one change to a document gesture"
    )]
    fn apply_change<T: From<InspectorEdit>>(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        inspector: &mut BuiltInspector,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        field: &str,
        phase: EditPhase,
        change: Change<'_>,
    ) -> Result<(), InspectorError> {
        let Some((selection, meta)) = color_field_mut(inspector, field) else {
            return Ok(());
        };
        let result = match selection.apply_color(targets, history, meta, phase, change) {
            Ok(true) => Ok(()),
            Ok(false) => selection.rollback_color(tree, targets),
            Err(error) => selection.rollback_color(tree, targets).and(Err(error)),
        };
        let published = inspector.publish_color_row(tree, store, widgets, targets, field);
        self.refresh(store, inspector, targets, field);
        result.and(published)
    }
}

impl BuiltInspector {
    pub(super) fn publish_color_row(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        widgets: &mut Widgets,
        targets: &dyn InspectTarget,
        path: &str,
    ) -> Result<(), InspectorError> {
        let Some(index) = self.field_nodes.iter().position(|(key, _)| key == path) else {
            return Ok(());
        };
        let selection = self.selection.as_mut().ok_or(InspectorError::NoSelection)?;
        let objects = live_targets(targets, &selection.ids);
        self.fields[index].publish_row(
            tree,
            store,
            widgets,
            &selection.rows[index],
            &selection.row_paths[index],
            &objects,
            None,
        );
        selection.flush(tree, store, widgets)?;
        Ok(())
    }
}

impl Selection {
    fn color_hint(&self, path: &str, id: TargetId, index: usize) -> Hsv {
        self.color_preview
            .as_ref()
            .filter(|preview| preview.field == path)
            .and_then(|preview| preview.latest.as_ref()?.get(index))
            .map(|color| color.hsv)
            .or_else(|| self.color_hints.get(path)?.get(&id).copied())
            .unwrap_or_default()
    }

    fn color_baseline(
        &self,
        targets: &dyn InspectTarget,
        meta: &FieldMeta,
    ) -> Option<Vec<ColorState>> {
        if meta.read_only || self.ids.is_empty() {
            return None;
        }
        self.ids
            .iter()
            .enumerate()
            .map(|(index, &id)| {
                let target = targets.resolve(id)?;
                if target.read_only_reason(&meta.path).is_some() {
                    return None;
                }
                let state = FieldState::read(target, &meta.path)?;
                ColorState::decode(state, self.color_hint(&meta.path, id, index))
            })
            .collect()
    }

    fn apply_color<T: From<InspectorEdit>>(
        &mut self,
        targets: &mut dyn InspectTarget,
        history: &mut EditHistory<T>,
        meta: &FieldMeta,
        phase: EditPhase,
        change: Change<'_>,
    ) -> Result<bool, InspectorError> {
        let Some(current) = self.color_baseline(targets, meta) else {
            return Ok(false);
        };
        let preview = self.color_preview.as_ref();
        let before = preview.map_or(current.as_slice(), |preview| preview.before.as_slice());
        let channel = change.channel();
        if preview.is_some_and(|p| p.channel != channel) {
            return Ok(false);
        }
        let path = &meta.path;
        let kind = SnapshotKind::Field(channel);
        let Some(samples) = current
            .iter()
            .zip(before)
            .map(|(now, before)| {
                let Value::Color(color) = now.field.value else {
                    return None;
                };
                change.apply(before, color, meta.kind == FieldKind::Color)
            })
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(false);
        };
        let request = InspectorEdit::new(
            path,
            kind,
            self.ids.iter().zip(current.iter().zip(&samples)).map(
                |(&id, (current, &(color, _)))| {
                    let before = current.field.snapshot();
                    let desired = if current.field.value == Value::Color(color) {
                        before.clone()
                    } else {
                        Snapshot::Field(Value::Color(color))
                    };
                    (id, before, desired)
                },
            ),
        );
        let accepted = InspectorEdit::accepted(request.apply_request(targets, None));
        if matches!(accepted, Ok(false)) {
            return Ok(false);
        }
        let Some(latest) = field_states(targets, &self.ids, path).and_then(|states| {
            states
                .into_iter()
                .zip(samples)
                .map(|(state, (_, hint))| ColorState::decode(state, hint))
                .collect::<Option<Vec<_>>>()
        }) else {
            accepted?;
            return Ok(false);
        };
        if phase == EditPhase::Live || accepted.is_err() {
            if let Some(preview) = &mut self.color_preview {
                preview.latest = Some(latest);
            }
        } else {
            let before = self
                .color_preview
                .take()
                .map_or(current, |preview| preview.before);
            self.color_hints.entry(path.clone()).or_default().extend(
                self.ids
                    .iter()
                    .zip(&latest)
                    .map(|(&id, state)| (id, state.hsv)),
            );
            let edit = InspectorEdit::new(
                path,
                kind,
                self.ids
                    .iter()
                    .zip(before.iter().zip(&latest))
                    .map(|(&id, (before, after))| {
                        (id, before.field.snapshot(), after.field.snapshot())
                    }),
            );
            record(history, meta, "Edit", edit);
        }
        accepted.map_err(InspectorError::from)
    }

    pub(super) fn cancel_color_preview(
        &mut self,
        tree: &mut UiTree,
        widgets: &mut Widgets,
        targets: &mut dyn InspectTarget,
    ) -> Result<(), InspectorError> {
        if let Some(preview) = &self.color_preview {
            widgets.suspend(tree, preview.panel);
            tree.retain_actions(|action| !matches!((preview.gesture, action),
                (Gesture::Binding(owner), UiAction::SetPath { source, seat, surface, tx, .. })
                    if (owner.source, owner.seat, owner.surface, owner.tx) == (*source, *seat, *surface, *tx)));
        }
        self.rollback_color(tree, targets)
    }

    fn rollback_color(
        &mut self,
        tree: &mut UiTree,
        targets: &mut dyn InspectTarget,
    ) -> Result<(), InspectorError> {
        let Some(ColorPreview {
            sv,
            field,
            gesture,
            channel,
            before,
            latest,
            ..
        }) = self.color_preview.take()
        else {
            return Ok(());
        };
        if let Gesture::Plane(pointer) = gesture {
            let _ = tree.release_pointer_capture(pointer, sv);
        }
        let Some(latest) = latest else {
            return Ok(());
        };
        let mut failed = Vec::new();
        let mut remaining = Vec::new();
        for (&id, (before, last)) in self.ids.iter().zip(before.iter().zip(&latest)) {
            let (before, last) = (&before.field, &last.field);
            if before.same_component(last, channel) {
                continue;
            }
            let Some(object) = targets.resolve_mut(id) else {
                continue;
            };
            let current = FieldState::read(object, &field);
            if current
                .as_ref()
                .is_some_and(|current| !current.same_component(last, channel))
            {
                continue;
            }
            let baseline = before.snapshot();
            if !baseline.restore(object, &field, channel) {
                failed.push(id);
                if let Some(after) = FieldState::read(object, &field) {
                    remaining.push((id, baseline, after.snapshot()));
                }
            }
        }
        if failed.is_empty() {
            return Ok(());
        }
        Err(InspectorError::PreviewRollback {
            remaining: InspectorEdit::new(&field, SnapshotKind::Field(channel), remaining),
            path: field,
            failed,
        })
    }
}

fn channels(color: Color, hsv: Hsv) -> [f32; 7] {
    let [h, s, v] = hsv.components();
    let [r, g, b] = srgb(color);
    [h, s, v, r, g, b, unit(color.a)]
}

fn read_color(object: &dyn UiReflect, field: &str) -> Option<Color> {
    let Value::Color(color) = object.get_field(field)? else {
        return None;
    };
    Some(color)
}

fn color_field<'a>(
    inspector: &'a BuiltInspector,
    field: &str,
) -> Option<(&'a Selection, &'a FieldMeta)> {
    let meta = inspector.field_meta(field)?;
    is_color(&meta.kind).then_some((inspector.selection.as_ref()?, meta))
}

fn color_field_mut<'a>(
    inspector: &'a mut BuiltInspector,
    field: &str,
) -> Option<(&'a mut Selection, &'a FieldMeta)> {
    let index = inspector
        .field_nodes
        .iter()
        .position(|(name, _)| name == field)?;
    let meta = &inspector.fields.get(index)?.meta;
    is_color(&meta.kind).then_some((inspector.selection.as_mut()?, meta))
}

fn sample_plane(tree: &UiTree, sv: NodeId, point: [f32; 2]) -> Option<[f32; 2]> {
    let rect = tree.viewport_content_rect(sv)?;
    if !(rect.width > 0.0 && rect.height > 0.0)
        || !matches!(
            tree.kind(sv),
            Some(NodeKind::Viewport {
                interactive: true,
                ..
            })
        )
    {
        return None;
    }
    let [x, y] = tree.layout_point(sv, point)?;
    if !(x.is_finite() && y.is_finite()) {
        return None;
    }
    Some([(x - rect.x) / rect.width, 1.0 - (y - rect.y) / rect.height])
}
