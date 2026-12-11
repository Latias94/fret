use std::{collections::BTreeMap, iter::successors, sync::Arc};

use fret_base::{CONTROL_TAGS, DraftPhase, EditKey, PartId, WriteOutcome};
use fret_core::{
    EditPhase, InputEvent, InputResponse, NodeId, NodeKind, PointerButton, PointerId, SeatId,
    UiAction, UiTree, UiValue,
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, PathId, UiBlueprint, WriterAuthority,
    frame::PublishedAction,
    patch::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint},
    runtime::BundleMaterialBinding,
    schema::{UniformDescriptor, UniformType},
};
use fret_host::session::HostedSurface;
use fret_inspector::{
    ColorEditTarget, FieldView, InspectorAction, InspectorController, InspectorParts, InspectorPin,
    InspectorTargets, TargetId, WriteRejection,
    asset::ASSET_PICKER_TAG,
    color::{
        ColorEdit, ColorEditKind, ColorPicker, ColorPickerController, ColorPickerEvent,
        EyedropperRequest,
    },
};
use fret_render::{Color, MaterialId};

use super::{
    Result,
    model::{DOCUMENT, Document, SIZE, SIZE_SOFT_LIMITS},
};

const NUMBER_INPUT: PartId = PartId("input");
const COLOR_MATERIAL_PATH: &str = "editor.color_plane_material";

pub(super) fn compile_skin(
    skin: UiBlueprint,
) -> std::result::Result<Arc<CompiledModule>, BlueprintError> {
    let tags = [CONTROL_TAGS, &[InspectorParts::TAG_SPEC, ASSET_PICKER_TAG]].concat();
    skin.compile(&tags)
}

pub(super) struct WorkbenchInspector {
    mount: MountedBlueprint,
    parts: InspectorParts,
    controller: InspectorController,
    pin: NodeId,
    color: Option<ColorBinding>,
    previous_picker: Option<ColorPicker>,
    sampling_press: Option<(PointerId, EyedropperRequest)>,
    material: BundleMaterialBinding,
}

struct ColorBinding {
    controller: ColorPickerController,
    trigger: NodeId,
    popup: NodeId,
    open: PathId,
    committed: Color,
    target: ColorEditTarget,
    active: bool,
    sample: Option<EyedropperRequest>,
}

impl WorkbenchInspector {
    pub fn new(
        ui: &mut HostedSurface,
        slot: NodeId,
        skin: UiBlueprint,
        document: &Document,
        selected: &[TargetId],
    ) -> Result<Self> {
        let material_path = ui.store.path(COLOR_MATERIAL_PATH);
        let _ = ui.store.set(material_path, 0.into());
        let uniforms = [
            ("mode", UniformType::Float, 0),
            ("hue", UniformType::Float, 4),
            ("linear", UniformType::Vec4, 16),
        ]
        .map(|(name, kind, offset)| UniformDescriptor {
            name: name.into(),
            kind,
            offset,
            required: true,
            semantic: None,
            default: None,
        });
        let material = BundleMaterialBinding::new("editor.color_plane", material_path, &uniforms)?;
        let rows = ui.store.path("editor.inspector_rows");
        let _ = ui.store.set(rows, UiValue::List(Default::default()));
        let module = compile_skin(skin)?;
        let mount = MountOptions {
            track_changes: true,
            environment: EnvironmentScope::Shared(ui.root),
            ..Default::default()
        }
        .with_materials(vec![material.clone()])
        .mount(&module, &mut ui.tree, &mut ui.store, "PropertyInspector")?;
        let mount_root = mount.root();
        ui.tree.node_mut(mount_root)?.edit_style(|style| {
            style.width = Length::Percent(100.0);
            style.height = Length::Percent(100.0);
            style.min_width = Length::Px(0.0);
            style.min_height = Length::Px(0.0);
        })?;
        ui.tree.append_child(slot, mount_root)?;
        let root = ui
            .tree
            .find_by_key(mount_root, "property-inspector")
            .ok_or("Missing inspector root")?;
        let pin = ui
            .tree
            .find_by_key(root, "inspector-pin")
            .ok_or("Missing inspector pin")?;
        let parts = InspectorParts::attach(&ui.tree, &ui.store, &mount, root)?;
        ui.store
            .register_transactional_row_source(&mount, parts.rows);
        ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
        let mut controller = InspectorController::default();
        controller.folds = document.inspector_folds.clone();
        let mut inspector = Self {
            mount,
            parts,
            controller,
            pin,
            color: None,
            previous_picker: None,
            sampling_press: None,
            material,
        };
        inspector.set_selection(ui, document, selected)?;
        Ok(inspector)
    }

    pub fn skin_mount(&mut self) -> &mut MountedBlueprint {
        &mut self.mount
    }

    pub fn publish_material(&self, store: &mut DataStore, id: MaterialId) -> Result<()> {
        let path = store.path(COLOR_MATERIAL_PATH);
        if store.get(path).and_then(UiValue::as_i64) != Some(i64::from(id.0)) {
            let generation = store
                .material_registry_mut()
                .register(id, self.material.layout().clone())?;
            store.set_registered_material(path, id, generation)?;
        }
        Ok(())
    }

    pub fn retire_closed_color(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if self.color.is_some() && !self.color_is_current(tree, store) {
            self.retire_color(tree, store);
        }
    }

    pub fn capture_color_text_commits(&mut self, tree: &UiTree, store: &DataStore) {
        if let Some(color) = &mut self.color {
            color.controller.capture_text_commits(tree, store);
        }
    }

    pub fn set_selection(
        &mut self,
        ui: &mut HostedSurface,
        document: &Document,
        selected: &[TargetId],
    ) -> Result<()> {
        let previous = self.controller.targets().to_vec();
        self.controller
            .set_selection(DOCUMENT, selected.iter().copied());
        if previous != self.controller.targets() {
            self.cancel_color(ui)?;
            self.feedback(ui, "");
        }
        self.refresh(ui, document)
    }

    pub fn refresh(&mut self, ui: &mut HostedSurface, document: &Document) -> Result<()> {
        self.import_targets(ui, document)?;
        self.publish(ui, document)?;
        self.flush(ui)
    }

    pub fn cancel_color(&mut self, ui: &mut HostedSurface) -> Result<()> {
        if self.color.is_some() {
            self.retire_color(&mut ui.tree, &mut ui.store);
            self.flush(ui)?;
        }
        Ok(())
    }

    fn color_is_current(&self, tree: &UiTree, store: &DataStore) -> bool {
        self.color.as_ref().is_some_and(|color| {
            self.mount.is_live_node(color.trigger)
                && self.mount.is_live_node(color.popup)
                && tree.layers().contains(color.popup)
                && !tree
                    .pseudo_state(color.popup)
                    .contains(fret_core::PseudoState::EXITING)
                && store.get(color.open) == Some(&UiValue::Bool(true))
                && self
                    .controller
                    .color_target_is_current(&color.target, tree, &self.mount)
        })
    }

    fn retire_color(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        if let Some(mut color) = self.color.take() {
            self.controller.retire_color_target(color.target);
            self.sampling_press = None;
            if self.mount.is_live_node(color.popup) && tree.kind(color.popup).is_some() {
                let _ = color.controller.close(tree, store);
                let _ = store.set(color.open, false.into());
            }
            self.previous_picker = Some(color.controller.detach(tree));
        }
    }

    pub fn pre_dispatch(
        &mut self,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> Option<InputResponse> {
        if let InputEvent::PointerDown {
            id,
            button: PointerButton::Primary,
            point,
        } = *event
            && self.color_is_current(&ui.tree, &ui.store)
            && let Some(color) = &self.color
            && let Some(request) = color.sample
            && !ui.tree.inspect_hit_test(ui.root, point).is_some_and(|hit| {
                successors(Some(hit), |&node| ui.tree.parent(node))
                    .any(|node| node == color.controller.parts().root())
            })
        {
            self.sampling_press = Some((id, request));
            return Some(InputResponse {
                consumed: true,
                ..Default::default()
            });
        }
        None
    }

    pub fn semantic(&mut self, ui: &mut HostedSurface, mut request: SemanticActionRequest) -> bool {
        if let Some(color) = &mut self.color
            && color
                .controller
                .dispatch_semantic(&mut ui.tree, &mut ui.store, ui.root, request)
                .unwrap_or(false)
        {
            return true;
        }
        // AccessKit supplies the proposed absolute value. BaseRuntime resolves relative steps
        // from the accepted value itself and expects no absolute argument for those actions.
        if matches!(
            request.action,
            SemanticsActions::INCREMENT | SemanticsActions::DECREMENT
        ) {
            request.numeric = None;
        }
        self.mount.is_live_node(request.target)
            && ui
                .controls
                .dispatch_semantic(
                    &mut ui.tree,
                    &mut ui.store,
                    ui.root,
                    SeatId::PRIMARY,
                    request,
                )
                .is_some()
    }

    pub fn route_input(
        &mut self,
        ui: &mut HostedSurface,
        event: &InputEvent,
        response: &mut InputResponse,
    ) -> Result<()> {
        if let InputEvent::PointerUp {
            id,
            button: PointerButton::Primary,
            point,
        } = *event
            && self
                .sampling_press
                .is_some_and(|(pointer, _)| pointer == id)
        {
            let current = self.color_is_current(&ui.tree, &ui.store);
            if !current {
                self.cancel_color(ui)?;
            }
            if let Some((_, request)) = self.sampling_press.take()
                && let Some(color) = &mut self.color
                && color.sample == Some(request)
            {
                let sample =
                    sample_ui_fill(&ui.tree, ui.root, color.controller.parts().root(), point);
                color
                    .controller
                    .resolve_eyedropper(&ui.tree, &mut ui.store, request, sample)?;
            }
            response.consumed = true;
            return Ok(());
        }
        if matches!(
            event,
            InputEvent::WindowFocus(false) | InputEvent::PointerCancel { .. }
        ) {
            self.sampling_press = None;
        }
        // A relative draft can carry a delta while the selected values still differ.
        if let InputEvent::PointerMove { id, .. } = *event
            && let Some(capture) = ui.tree.pointer_capture(id)
            && self.mount.is_live_node(capture.target)
            && let Some(owner) = ui.controls.part_owner(capture.target)
            && owner.part == PartId("handle")
            && let Some(control) = ui.controls.state(owner.control)
            && control.accepted_value() == &UiValue::Null
            && control.draft_phase() == Some(DraftPhase::Editing)
            && let Some(input) = control.part(NUMBER_INPUT)
            && ui
                .tree
                .text_content(input)
                .is_some_and(|text| !text.as_str().is_empty())
        {
            ui.tree.node_mut(input)?.set_text("")?;
        }
        if self.color.is_some() && !self.color_is_current(&ui.tree, &ui.store) {
            self.cancel_color(ui)?;
        }
        if let Some(color) = &mut self.color {
            color
                .controller
                .handle_input(&mut ui.tree, &mut ui.store, ui.root, event, response)?;
        }
        Ok(())
    }

    pub fn apply_actions(
        &mut self,
        ui: &mut HostedSurface,
        document: &mut Document,
        actions: Vec<PublishedAction>,
    ) -> Result<(bool, Vec<UiAction>)> {
        let mut changed = self.apply_color_events(ui, document)?;
        let mut forwarded = Vec::new();
        if actions.is_empty() {
            return Ok((changed, forwarded));
        }
        for item in actions {
            if !item.is_deliverable_in(&ui.tree) {
                continue;
            }
            let action = &item.action;
            if self.handle_picker_action(ui, action, document)? {
                changed |= self.apply_color_events(ui, document)?;
                continue;
            }
            if matches!(action, UiAction::Trigger { source, action, .. }
                if *source == self.pin && ui.store.action_interner().resolve(*action) == Some("editor.inspector_pin"))
            {
                self.toggle_pin(ui, document)?;
                continue;
            }
            let receipt = match (action, item.writer) {
                (
                    UiAction::SetPath {
                        phase: EditPhase::Commit,
                        ..
                    },
                    Some(WriterAuthority::ProjectedHostPath { local, host }),
                ) if host == self.parts.rows => ui
                    .controls
                    .edit_key_for_action(action)
                    .map(|key| (key, local)),
                _ => None,
            };
            let result = document.edit(|sink| {
                self.parts.handle_published_action(
                    &mut self.controller,
                    &ui.tree,
                    &ui.store,
                    &self.mount,
                    &item,
                    sink,
                )
            });
            let applied = match result {
                InspectorAction::Forward if receipt.is_none() => {
                    forwarded.push(item.action);
                    continue;
                }
                InspectorAction::Handled | InspectorAction::Forward => {
                    if document.inspector_folds != self.controller.folds {
                        document.inspector_folds = self.controller.folds.clone();
                    }
                    if let Some((key, _)) = receipt {
                        self.reject_number(
                            ui,
                            key,
                            WriteRejection {
                                code: "edit.conflict".into(),
                                message: "The property edit is no longer current".into(),
                            },
                        );
                    }
                    false
                }
                InspectorAction::Applied(edit) => {
                    changed |= !edit.applied.changes.is_empty();
                    self.feedback(ui, "");
                    self.import_targets(ui, document)?;
                    true
                }
                InspectorAction::Rejected(issue) => {
                    self.feedback(ui, issue.message.as_str());
                    if let Some((key, _)) = receipt {
                        self.reject_number(ui, key, issue);
                    }
                    false
                }
            };
            self.publish(ui, document)?;
            if applied
                && let Some((key, path)) = receipt
                && let (Some(canonical), Some(revision)) = (
                    ui.store.public_value(path).cloned(),
                    ui.store.revision(path),
                )
            {
                ui.controls.acknowledge_write(
                    &mut ui.tree,
                    &mut ui.store,
                    key,
                    WriteOutcome::Accepted {
                        canonical,
                        revision,
                    },
                );
            }
            self.flush(ui)?;
        }
        self.flush(ui)?;
        Ok((changed, forwarded))
    }

    fn reject_number(&self, ui: &mut HostedSurface, key: EditKey, issue: WriteRejection) {
        ui.controls.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            key,
            WriteOutcome::Rejected(issue),
        );
    }

    fn toggle_pin(&mut self, ui: &mut HostedSurface, document: &Document) -> Result<()> {
        self.cancel_color(ui)?;
        match self.controller.pin() {
            InspectorPin::FollowSelection => {
                if let Some(&target) = self.controller.targets().first() {
                    self.controller.pin_target(target);
                }
            }
            InspectorPin::Pinned(_) => self.controller.set_pin(InspectorPin::FollowSelection),
        }
        self.feedback(ui, "");
        self.refresh(ui, document)
    }

    fn import_targets(&mut self, ui: &mut HostedSurface, document: &Document) -> Result<()> {
        self.controller
            .set_field_driven(super::model::DRAW_DIAMETER, true);
        self.controller.refresh(&document.targets);
        self.controller
            .sync_command_context(&mut ui.tree, self.parts.root(), &document.targets);
        let instance = self.mount.root_instance();
        let _ = self.mount.set_local(
            &mut ui.store,
            instance,
            "pinned",
            (self.controller.pin() != InspectorPin::FollowSelection).into(),
        );
        let _ = self.mount.set_local(
            &mut ui.store,
            instance,
            "has_selection",
            (!self.controller.targets().is_empty()).into(),
        );
        if let Some(color) = &mut self.color
            && !color.active
            && color.sample.is_none()
            && self
                .controller
                .color_target_is_current(&color.target, &ui.tree, &self.mount)
            && let Some(tint) = selected_color(&self.controller, color.target.path(), document)
                .filter(|tint| *tint != color.committed)
        {
            color
                .controller
                .replace_color(&mut ui.tree, &mut ui.store, tint)?;
            color.committed = tint;
        }
        Ok(())
    }

    fn publish(&mut self, ui: &mut HostedSurface, document: &Document) -> Result<()> {
        self.parts.publish(
            &mut self.controller,
            &mut ui.tree,
            &mut ui.store,
            &mut self.mount,
        )?;
        let caps = self
            .controller
            .view()
            .sections
            .iter()
            .flat_map(|section| &section.fields)
            .fold(BTreeMap::new(), |mut caps, field| {
                add_numeric_caps(&mut caps, field, &self.controller, document);
                caps
            });
        let numeric = ui
            .store
            .get(self.parts.rows)
            .and_then(UiValue::as_list)
            .unwrap_or_default()
            .iter()
            .map(|row| {
                row.as_object()
                    .and_then(|row| row.get("path"))
                    .and_then(UiValue::as_str)
                    .and_then(|path| caps.get(path))
                    .cloned()
                    .unwrap_or(UiValue::Null)
            })
            .collect();
        let _ = self.mount.set_local(
            &mut ui.store,
            self.mount.root_instance(),
            "numeric",
            UiValue::List(numeric),
        );
        if self.color.is_some() && !self.color_is_current(&ui.tree, &ui.store) {
            self.cancel_color(ui)?;
        }
        Ok(())
    }

    fn flush(&mut self, ui: &mut HostedSurface) -> Result<()> {
        ui.controls.flush_with_mount_deltas(
            &mut ui.tree,
            &mut ui.store,
            &mut self.mount,
            |tree, store, mount, delta| {
                for &node in delta.spawned.iter().chain(&delta.props_changed) {
                    if mount.tag(node) == Some("text_input") {
                        let hint = mount.active_prop(store, node, "placeholder");
                        let _ = tree.set_text_placeholder(
                            node,
                            hint.as_ref().and_then(UiValue::as_str).map(Into::into),
                        );
                    }
                }
            },
        )?;
        self.retire_closed_color(&mut ui.tree, &mut ui.store);
        Ok(())
    }

    fn feedback(&self, ui: &mut HostedSurface, message: &str) {
        let _ = self.mount.set_local(
            &mut ui.store,
            self.mount.root_instance(),
            "feedback",
            message.into(),
        );
    }

    fn handle_picker_action(
        &mut self,
        ui: &mut HostedSurface,
        action: &UiAction,
        document: &Document,
    ) -> Result<bool> {
        let UiAction::Trigger {
            source,
            action: trigger,
            payload,
            ..
        } = action
        else {
            return Ok(false);
        };
        if self.mount.is_live_node(*source) {
            match ui.store.action_interner().resolve(*trigger) {
                Some("editor.inspector_color_show") => {
                    if let Some(row) = payload.as_ref().and_then(UiValue::as_str) {
                        self.open_color(ui, *source, row, document)?;
                    }
                    return Ok(true);
                }
                Some("editor.inspector_color_dismissed") => {
                    if self
                        .color
                        .as_ref()
                        .is_some_and(|color| color.popup == *source)
                    {
                        self.cancel_color(ui)?;
                    }
                    return Ok(true);
                }
                _ => {}
            }
        }
        if let Some(color) = &mut self.color {
            return Ok(color.controller.handle_action(
                &mut ui.tree,
                &mut ui.store,
                &self.mount,
                action,
            )?);
        }
        Ok(false)
    }

    fn open_color(
        &mut self,
        ui: &mut HostedSurface,
        swatch: NodeId,
        row: &str,
        document: &Document,
    ) -> Result<()> {
        let Some(scope) = successors(Some(swatch), |&node| ui.tree.parent(node))
            .find(|&node| ui.tree.key(node) == Some("color-picker"))
        else {
            return Ok(());
        };
        let panel = ui
            .tree
            .find_by_key(scope, "color-picker-panel")
            .ok_or("Missing color panel")?;
        if self
            .color
            .as_ref()
            .is_some_and(|color| color.popup == panel)
        {
            return self.cancel_color(ui);
        }
        let Some(target) =
            self.parts
                .color_edit_target(&self.controller, &ui.tree, &self.mount, swatch, row)
        else {
            return Ok(());
        };
        let Some(tint) = selected_color(&self.controller, target.path(), document) else {
            return Ok(());
        };
        self.cancel_color(ui)?;
        let open = self
            .mount
            .instance(scope)
            .and_then(|instance| self.mount.local_path(instance, "popup_open"))
            .ok_or("Missing color popup_open state")?;
        let picker = if let Some(mut picker) = self.previous_picker.take() {
            picker.replace_color(tint)?;
            picker
        } else {
            ColorPicker::new(tint)?
        };
        let mut controller =
            ColorPickerController::attach(&mut ui.tree, &mut ui.store, &self.mount, scope, picker)?;
        controller.open(&mut ui.tree, &mut ui.store)?;
        let _ = ui.store.set(open, true.into());
        self.color = Some(ColorBinding {
            controller,
            trigger: swatch,
            popup: panel,
            open,
            committed: tint,
            target,
            active: false,
            sample: None,
        });
        self.flush(ui)
    }

    fn apply_color_events(
        &mut self,
        ui: &mut HostedSurface,
        document: &mut Document,
    ) -> Result<bool> {
        if self.color.is_some() && !self.color_is_current(&ui.tree, &ui.store) {
            self.cancel_color(ui)?;
        }
        let Some(color) = &mut self.color else {
            return Ok(false);
        };
        let settled_text =
            color
                .controller
                .settle_text_commits(&mut ui.tree, &mut ui.store, &self.mount)?;
        let mut changed = false;
        let mut refresh = false;
        let mut closed = false;
        let events: Vec<_> = color.controller.drain_events().collect();
        for event in events {
            let edit = match event {
                ColorPickerEvent::Edit(edit) => edit,
                ColorPickerEvent::EyedropperRequested(request) => {
                    color.sample = Some(request);
                    sample_edit(
                        request,
                        EditPhase::Begin,
                        color.controller.picker().linear(),
                    )
                }
                ColorPickerEvent::EyedropperCancelled(request) => {
                    if color.sample != Some(request) {
                        continue;
                    }
                    color.sample = None;
                    sample_edit(
                        request,
                        EditPhase::Cancel,
                        color.controller.picker().linear(),
                    )
                }
                ColorPickerEvent::Closed => {
                    closed = true;
                    break;
                }
                _ => continue,
            };
            if matches!(edit.phase, EditPhase::Commit | EditPhase::Cancel)
                && color.sample.is_some_and(|request| request.id == edit.tx)
            {
                color.sample = None;
            }
            color.active = matches!(edit.phase, EditPhase::Begin | EditPhase::Live);
            if matches!(edit.phase, EditPhase::Begin | EditPhase::Commit) {
                self.controller.refresh(&document.targets);
            }
            let result = document.edit(|sink| {
                self.controller
                    .route_color_edit(&color.target, &ui.tree, &self.mount, edit, sink)
            });
            match result {
                Ok(Some(receipt)) => {
                    changed |= !receipt.applied.changes.is_empty();
                    let canonical = selected_color(&self.controller, color.target.path(), document)
                        .unwrap_or(edit.after);
                    color.committed = canonical;
                    if edit.phase == EditPhase::Commit {
                        let _ = color.controller.accept_edit(
                            &mut ui.tree,
                            &mut ui.store,
                            edit.tx,
                            canonical,
                        );
                    }
                    let _ = self.mount.set_local(
                        &mut ui.store,
                        self.mount.root_instance(),
                        "feedback",
                        "".into(),
                    );
                }
                Ok(None) => {
                    if edit.phase == EditPhase::Cancel
                        && let Some(tint) =
                            selected_color(&self.controller, color.target.path(), document)
                        && tint != color.controller.picker().linear()
                    {
                        color
                            .controller
                            .replace_color(&mut ui.tree, &mut ui.store, tint)?;
                        color.committed = tint;
                    }
                }
                Err(issue) => {
                    color.active = false;
                    if let Some(tint) =
                        selected_color(&self.controller, color.target.path(), document)
                    {
                        color
                            .controller
                            .replace_color(&mut ui.tree, &mut ui.store, tint)?;
                        color.committed = tint;
                    }
                    let _ = self.mount.set_local(
                        &mut ui.store,
                        self.mount.root_instance(),
                        "feedback",
                        issue.message.as_str().into(),
                    );
                }
            }
            refresh = true;
        }
        if closed {
            self.cancel_color(ui)?;
        }
        if changed {
            self.refresh(ui, document)?;
        } else {
            if refresh || closed {
                self.publish(ui, document)?;
            }
            if settled_text {
                self.flush(ui)?;
            }
        }
        Ok(changed)
    }
}

fn selected_color(
    controller: &InspectorController,
    path: &str,
    document: &Document,
) -> Option<Color> {
    controller.targets().iter().find_map(|&target| {
        document
            .targets
            .resolve(target)?
            .get_field(path)?
            .as_color()
    })
}

fn sample_edit(request: EyedropperRequest, phase: EditPhase, color: Color) -> ColorEdit {
    ColorEdit {
        tx: request.id,
        phase,
        kind: ColorEditKind::Eyedropper,
        before: color,
        after: color,
    }
}

fn sample_ui_fill(tree: &UiTree, root: NodeId, picker: NodeId, point: [f32; 2]) -> Option<Color> {
    let hit = tree.inspect_hit_test(root, point)?;
    let ancestors = successors(Some(hit), |&node| tree.parent(node));
    if ancestors.clone().any(|node| node == picker) {
        return None;
    }
    for node in ancestors {
        if matches!(
            tree.kind(node),
            Some(
                NodeKind::Custom { .. }
                    | NodeKind::RenderSlot { .. }
                    | NodeKind::Sprite { .. }
                    | NodeKind::Viewport { .. }
            )
        ) {
            return None;
        }
        let style = tree.style(node)?;
        if style.background.a == 1.0 {
            return Some(style.background);
        }
    }
    None
}

fn add_numeric_caps(
    caps: &mut BTreeMap<fret_data::reflect::SmolStr, UiValue>,
    field: &FieldView,
    controller: &InspectorController,
    document: &Document,
) {
    let mut kind = &field.meta.kind;
    while let FieldKind::Optional(inner) = kind {
        kind = inner;
    }
    let (min, max, speed) = match *kind {
        FieldKind::Float {
            min,
            max,
            drag_speed,
        } => (min, max, f64::from(drag_speed)),
        FieldKind::Int { min, max } => (min.map(|n| n as f64), max.map(|n| n as f64), 1.0),
        FieldKind::Vec2 { drag_speed }
        | FieldKind::Vec3 { drag_speed }
        | FieldKind::Vec4 { drag_speed } => (None, None, f64::from(drag_speed)),
        _ => (None, None, 0.0),
    };
    if speed > 0.0 {
        let is_size = field.meta.path == SIZE;
        let [soft_min, soft_max] = if is_size {
            SIZE_SOFT_LIMITS.map(Some)
        } else {
            [min, max]
        };
        let mut mixed_range = [min.map_or(f64::MIN, |_| 0.0), max.map_or(f64::MAX, |_| 0.0)];
        if min.is_some() || max.is_some() {
            mixed_range = controller
                .targets()
                .iter()
                .filter_map(|&target| {
                    document
                        .targets
                        .resolve(target)?
                        .get_field(field.meta.path.as_str())?
                        .as_f64()
                })
                .fold([f64::MIN, f64::MAX], |[low, high], value| {
                    [
                        low.max(soft_min.map_or(f64::MIN, |bound| (bound - value).min(0.0))),
                        high.min(soft_max.map_or(f64::MAX, |bound| (bound - value).max(0.0))),
                    ]
                });
        }
        caps.insert(
            field.meta.path.clone(),
            UiValue::from(BTreeMap::from([
                ("path".into(), field.meta.path.as_str().into()),
                (
                    "soft_min".into(),
                    soft_min.map_or(UiValue::Null, Into::into),
                ),
                (
                    "soft_max".into(),
                    soft_max.map_or(UiValue::Null, Into::into),
                ),
                (
                    "mixed_min".into(),
                    soft_min.map_or(UiValue::Null, |_| mixed_range[0].into()),
                ),
                (
                    "mixed_max".into(),
                    soft_max.map_or(UiValue::Null, |_| mixed_range[1].into()),
                ),
                ("speed".into(), speed.into()),
            ])),
        );
    }
    for child in &field.children {
        add_numeric_caps(caps, child, controller, document);
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{NOTE, POSITION, TINT};
    use super::*;
    use fret_core::{
        ChangeSource, EditMode, EventKind, KeyCode, KeyStroke, Modifiers, input::PointerPhase,
        value::VectorChannel,
    };
    use fret_data::UiReflect;

    impl WorkbenchInspector {
        fn drain_actions<const N: usize>(
            &mut self,
            ui: &mut HostedSurface,
            document: &mut Document,
            mut peers: [&mut MountedBlueprint; N],
        ) -> Result<(bool, Vec<UiAction>)> {
            self.capture_color_text_commits(&ui.tree, &ui.store);
            let batch = ui.publish_with_mount_deltas(
                &mut Default::default(),
                std::iter::once(&mut self.mount).chain(peers.iter_mut().map(|peer| &mut **peer)),
                |_, _, _, _| {},
            )?;
            self.apply_actions(ui, document, batch.actions)
        }
    }

    fn opened() -> (HostedSurface, WorkbenchInspector, Document) {
        let mut text = super::super::editor_fonts(false);
        let (editor, mut ui, _, _) = super::super::Editor::new(&mut text).unwrap();
        let mut inspector = editor.workspace.inspector;
        let mut document = editor.workspace.document;
        let trigger = ui
            .tree
            .find_by_key(inspector.mount.root(), "tint-swatch")
            .unwrap();
        let _ = ui.tree.scroll_into_view(ui.root, trigger);
        ui.layout(super::super::screen(super::super::SIZE), &mut text);
        let point = center(&ui.tree, trigger);
        assert_eq!(ui.tree.hit_test(ui.root, point), Some(trigger));
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        pointer(
            &mut ui,
            &mut inspector,
            InputEvent::PointerDown { id, button, point },
        );
        pointer(
            &mut ui,
            &mut inspector,
            InputEvent::PointerUp { id, button, point },
        );
        inspector.drain_actions(&mut ui, &mut document, []).unwrap();
        ui.layout(super::super::screen(super::super::SIZE), &mut text);
        assert!(
            inspector.color_is_current(&ui.tree, &ui.store),
            "swatch bounds: {:?}",
            ui.tree.visual_bounds(trigger)
        );
        (*ui, inspector, document)
    }

    fn pointer(ui: &mut HostedSurface, inspector: &mut WorkbenchInspector, event: InputEvent) {
        if inspector.pre_dispatch(ui, &event).is_none() {
            let mut response = ui.controls.dispatch(
                &mut ui.tree,
                &mut ui.store,
                ui.root,
                event.clone(),
                Default::default(),
            );
            inspector.route_input(ui, &event, &mut response).unwrap();
        }
    }

    fn center(tree: &UiTree, node: NodeId) -> [f32; 2] {
        let bounds = tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ]
    }

    #[test]
    fn projected_scrub_settles_once_and_only_after_publication() -> Result<()> {
        super::super::with_workbench_stack(|| {
            for (external_change, invalid_publication) in
                [(false, false), (true, false), (false, true)]
            {
                let mut text = super::super::editor_fonts(false);
                let (editor, mut ui, _, _) = super::super::Editor::new(&mut text)?;
                let mut inspector = editor.workspace.inspector;
                let mut document = editor.workspace.document;
                document.targets.objects[0].position[1] = 10.0;
                document.targets.objects[1].position[1] = 30.0;
                inspector.set_selection(&mut ui, &document, &[TargetId(0), TargetId(1)])?;
                let values = |document: &Document| {
                    [0, 1].map(|index| document.targets.objects[index].position[1])
                };
                let input = inspector
                    .mount
                    .live_nodes()
                    .find(|&node| {
                        ui.tree
                            .semantic_node(node)
                            .is_some_and(|semantic| semantic.label.as_deref() == Some("Position Y"))
                    })
                    .ok_or("Missing Position Y input")?;
                let owner = ui.controls.part_owner(input).unwrap();
                let control = ui.controls.state(owner.control).unwrap();
                let handle = control.part(PartId("handle")).unwrap();
                let path = inspector
                    .mount
                    .write_binding(control.node(), "value")
                    .unwrap()
                    .path;
                ui.layout(super::super::screen(super::super::SIZE), &mut text);
                let _ = ui.tree.scroll_into_view(ui.root, handle);
                ui.layout(super::super::screen(super::super::SIZE), &mut text);
                let start = center(&ui.tree, handle);
                assert_eq!(ui.tree.hit_test(ui.root, start), Some(handle));
                ui.tree.set_input_modifiers(Modifiers {
                    ctrl: true,
                    ..Default::default()
                });
                let point_at = |total| [start[0] + total, start[1]];
                let id = PointerId::Mouse;
                let button = PointerButton::Primary;
                let mut transaction = None;
                let mut settle_scrub = |inspector: &mut WorkbenchInspector,
                                        ui: &mut HostedSurface,
                                        document: &mut Document,
                                        expected: &[(EditPhase, f64)]|
                 -> Result<bool> {
                    let batch = ui.publish_with_mount_deltas(
                        &mut text,
                        [&mut inspector.mount],
                        |_, _, _, _| {},
                    )?;
                    assert_eq!(batch.actions.len(), expected.len());
                    for (published, &(phase, delta)) in batch.actions.iter().zip(expected) {
                        let edit = published.edit.as_ref().expect("published scrub edit");
                        assert_eq!(edit.tx, *transaction.get_or_insert(edit.tx));
                        assert_eq!(edit.phase, phase);
                        assert_eq!(edit.mode, EditMode::RelativeDelta(delta));
                        assert_eq!(
                            published.writer,
                            Some(WriterAuthority::ProjectedHostPath {
                                local: path,
                                host: inspector.parts.rows,
                            })
                        );
                    }
                    Ok(inspector.apply_actions(ui, document, batch.actions)?.0)
                };
                pointer(
                    &mut ui,
                    &mut inspector,
                    PointerPhase::Down(button).at(id, start),
                );
                for (distance, total, expected) in [
                    (
                        167.0,
                        167.0,
                        &[(EditPhase::Begin, 0.0), (EditPhase::Live, 2.0)][..],
                    ),
                    (250.0, 417.0, &[(EditPhase::Live, 5.0)][..]),
                ] {
                    pointer(
                        &mut ui,
                        &mut inspector,
                        PointerPhase::Move([distance, 0.0]).at(id, point_at(total)),
                    );
                    assert!(!settle_scrub(
                        &mut inspector,
                        &mut ui,
                        &mut document,
                        expected
                    )?);
                    assert_eq!(
                        inspector
                            .controller
                            .draft(POSITION, Some(VectorChannel::Y))
                            .unwrap()
                            .mode,
                        EditMode::RelativeDelta(expected.last().unwrap().1)
                    );
                    assert_eq!(values(&document), [10.0, 30.0]);
                    assert_eq!(ui.store.get(path), Some(&UiValue::Null));
                    assert_eq!(document.history.undo_len(), 0);
                }
                if external_change {
                    document.targets.objects[1].position[1] = 40.0;
                    inspector.refresh(&mut ui, &document)?;
                }
                pointer(
                    &mut ui,
                    &mut inspector,
                    PointerPhase::Up(button).at(id, point_at(417.0)),
                );
                let commit = ui.tree.pending_actions().iter()
                    .find(|action| matches!(action, UiAction::SetPath { phase: EditPhase::Commit, path: candidate, .. } if *candidate == path))
                    .cloned();
                if invalid_publication {
                    assert!(commit.is_some());
                    let module = fret_data::parse_blueprint(
                        r#"
@fret(1)
extern readonly items: List<Int>
export component Bounded() {
    col {
        for group in [0] key group {
            for item in items key item @bounded(max: 1) {
                text(f"{item}")
            }
        }
    }
}
"#,
                    )?
                    .compile(fret_base::CONTROL_TAGS)?;
                    let items = ui.store.path("items");
                    assert!(ui.store.set(items, UiValue::List([1.into()].into())));
                    let mut bounded =
                        module.mount(&mut ui.tree, &mut ui.store, "Bounded", Default::default())?;
                    ui.store
                        .enable_ingress()
                        .submit(items, UiValue::List([1.into(), 2.into()].into()));
                    let error = inspector
                        .drain_actions(&mut ui, &mut document, [&mut bounded])
                        .unwrap_err();
                    assert!(error.to_string().contains("loop exceeds"), "{error}");
                    assert_eq!(
                        ui.store.get(items).and_then(UiValue::as_list),
                        Some([1.into()].as_slice())
                    );
                    assert!(ui.take_published_actions().is_empty());
                    assert_eq!(values(&document), [10.0, 30.0]);
                    assert_eq!(document.history.undo_len(), 0);
                } else if external_change {
                    assert!(commit.is_none(), "A superseded scrub emitted a commit");
                    assert!(!inspector.drain_actions(&mut ui, &mut document, [])?.0);
                    assert_eq!(values(&document), [10.0, 40.0]);
                    assert_eq!(document.history.undo_len(), 0);
                } else {
                    let commit = commit.expect("admitted projected write");
                    assert!(settle_scrub(
                        &mut inspector,
                        &mut ui,
                        &mut document,
                        &[(EditPhase::Commit, 5.0)],
                    )?);
                    assert_eq!(values(&document), [15.0, 35.0]);
                    assert_eq!(document.history.undo_len(), 1);
                    ui.tree.emit_action(commit);
                    assert!(!inspector.drain_actions(&mut ui, &mut document, [])?.0);
                    assert_eq!(values(&document), [15.0, 35.0]);
                    assert_eq!(document.history.undo_len(), 1);
                }
            }
            Ok(())
        })
    }

    #[test]
    fn native_text_row_commits_through_the_published_projection() -> Result<()> {
        super::super::with_workbench_stack(|| {
            let mut text = super::super::editor_fonts(false);
            let (editor, mut ui, _, _) = super::super::Editor::new(&mut text)?;
            let mut inspector = editor.workspace.inspector;
            let mut document = editor.workspace.document;
            assert!(document.targets.objects[0].set_field(NOTE, "Original".into()));
            inspector.set_selection(&mut ui, &document, &[TargetId(0)])?;
            ui.layout(super::super::screen(super::super::SIZE), &mut text);

            let (input, path) = inspector
                .mount
                .live_nodes()
                .find_map(|node| {
                    if ui.tree.semantic_node(node)?.label.as_deref() != Some("Note") {
                        return None;
                    }
                    Some((node, inspector.mount.write_binding(node, "value")?.path))
                })
                .ok_or("Missing Note editor")?;
            assert!(ui.tree.set_focus_in(ui.root, input));
            ui.tree.set_text_editing(input, true);
            assert!(ui.tree.set_text_selection_utf16(input, [0, 8]));
            for event in [
                InputEvent::TextCommit("Revised".into()),
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
                    repeat: false,
                },
            ] {
                assert!(
                    ui.controls
                        .dispatch(
                            &mut ui.tree,
                            &mut ui.store,
                            ui.root,
                            event,
                            Default::default()
                        )
                        .consumed
                );
            }
            let batch =
                ui.publish_with_mount_deltas(&mut text, [&mut inspector.mount], |_, _, _, _| {})?;
            assert!(batch.actions.iter().any(|item| {
                matches!(&item.action, UiAction::SetPath { source, phase: EditPhase::Commit, .. }
                    if *source == input)
                    && item.writer
                        == Some(WriterAuthority::ProjectedHostPath {
                            local: path,
                            host: inspector.parts.rows,
                        })
            }));
            assert_eq!(ui.store.get(path), Some(&"Original".into()));
            assert_eq!(
                document.targets.objects[0].get_field(NOTE),
                Some("Original".into())
            );
            assert!(
                inspector
                    .apply_actions(&mut ui, &mut document, batch.actions)?
                    .0
            );
            assert_eq!(
                document.targets.objects[0].get_field(NOTE),
                Some("Revised".into())
            );
            assert_eq!(ui.store.get(path), Some(&"Revised".into()));
            assert_eq!(document.history.undo_len(), 1);
            Ok(())
        })
    }

    #[test]
    fn closing_or_unmounting_popup_retires_eyedropper_with_live_opener() -> Result<()> {
        super::super::with_workbench_stack(check_eyedropper_retirement)
    }

    fn check_eyedropper_retirement() -> Result<()> {
        for unmount in [false, true] {
            let (mut ui, mut inspector, mut document) = opened();
            let baseline = document.targets.objects[0].tint;
            let color = inspector.color.as_ref().unwrap();
            let (popup, trigger) = (color.popup, color.trigger);
            let eyedropper = ui.tree.find_by_key(popup, "eyedropper").unwrap();
            assert!(
                ui.tree
                    .trigger(eyedropper, &EventKind::Click, ChangeSource::Mouse)
            );
            assert!(
                !inspector
                    .drain_actions(&mut ui, &mut document, [])
                    .unwrap()
                    .0
            );
            assert!(inspector.color.as_ref().unwrap().sample.is_some());
            assert!(inspector.controller.draft(TINT, None).is_some());
            let id = PointerId::Mouse;
            let button = PointerButton::Primary;
            let point = [550.0, 630.0];
            pointer(
                &mut ui,
                &mut inspector,
                InputEvent::PointerDown { id, button, point },
            );
            assert!(inspector.sampling_press.is_some());
            if unmount {
                assert!(ui.tree.remove_subtree(popup));
                assert!(
                    !inspector
                        .drain_actions(&mut ui, &mut document, [])
                        .unwrap()
                        .0
                );
            } else {
                assert!(ui.tree.close_layer(popup));
                inspector.flush(&mut ui).unwrap();
            }
            assert!(ui.tree.kind(trigger).is_some());
            assert!(inspector.color.is_none());
            assert!(inspector.sampling_press.is_none());
            assert!(inspector.controller.draft(TINT, None).is_none());
            pointer(
                &mut ui,
                &mut inspector,
                InputEvent::PointerUp { id, button, point },
            );
            assert!(
                !inspector
                    .drain_actions(&mut ui, &mut document, [])
                    .unwrap()
                    .0
            );
            assert_eq!(document.targets.objects[0].tint, baseline);
            assert_eq!(document.history.undo_len(), 0);
        }
        Ok(())
    }

    #[test]
    fn cancelled_drag_resyncs_document_color_before_next_alpha_edit() -> Result<()> {
        super::super::with_workbench_stack(check_cancelled_color_drag)
    }

    fn check_cancelled_color_drag() -> Result<()> {
        let (mut ui, mut inspector, mut document) = opened();
        let popup = inspector.color.as_ref().unwrap().popup;
        let swatch = ui.tree.find_by_key(popup, "save-swatch").unwrap();
        assert!(
            ui.tree
                .trigger(swatch, &EventKind::Click, ChangeSource::Mouse)
        );
        inspector.drain_actions(&mut ui, &mut document, []).unwrap();
        let saved = inspector
            .color
            .as_ref()
            .unwrap()
            .controller
            .picker()
            .saved_swatches()
            .to_vec();
        let plane = ui.tree.find_by_key(popup, "color-picker-sv").unwrap();
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        let point = center(&ui.tree, plane);
        pointer(
            &mut ui,
            &mut inspector,
            InputEvent::PointerDown { id, button, point },
        );
        assert!(
            !inspector
                .drain_actions(&mut ui, &mut document, [])
                .unwrap()
                .0
        );
        assert!(inspector.color.as_ref().unwrap().active);
        let external = Color::from_linear(0.11, 0.28, 0.49, 0.84);
        document.targets.objects[0].tint = external;
        inspector.refresh(&mut ui, &document).unwrap();
        pointer(&mut ui, &mut inspector, InputEvent::PointerCancel { id });
        assert!(
            !inspector
                .drain_actions(&mut ui, &mut document, [])
                .unwrap()
                .0
        );
        let picker = inspector.color.as_ref().unwrap().controller.picker();
        assert_eq!(picker.linear(), external);
        assert_eq!(picker.saved_swatches(), saved);
        assert_eq!(document.history.undo_len(), 0);

        let alpha = ui.tree.find_by_key(popup, "color-picker-alpha").unwrap();
        let point = center(&ui.tree, alpha);
        pointer(
            &mut ui,
            &mut inspector,
            InputEvent::PointerDown { id, button, point },
        );
        inspector.drain_actions(&mut ui, &mut document, []).unwrap();
        pointer(
            &mut ui,
            &mut inspector,
            InputEvent::PointerUp { id, button, point },
        );
        assert!(
            inspector
                .drain_actions(&mut ui, &mut document, [])
                .unwrap()
                .0
        );
        let applied = document.targets.objects[0].tint;
        assert_ne!(applied.a, external.a);
        assert_eq!(
            Color {
                a: external.a,
                ..applied
            },
            external
        );
        assert_eq!(document.history.undo_len(), 1);
        Ok(())
    }
}
