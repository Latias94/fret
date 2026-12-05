use std::{collections::BTreeMap, iter::successors, sync::Arc};

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, ControlInputSnapshot, DraftPhase,
    EditKey, PartId, WriteOutcome,
};
use fret_core::{
    EditPhase, InputEvent, InputResponse, NodeId, NodeKind, PointerButton, PointerId, SeatId,
    UiAction, UiTree, UiValue,
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, PathId, UiBlueprint,
    patch::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_host::session::HostedSurface;
use fret_inspector::{
    ColorEditTarget, FieldView, InspectorAction, InspectorController, InspectorParts, InspectorPin,
    InspectorTargets, TargetId, WriteRejection,
    asset::ASSET_PICKER_TAG,
    color::{
        ColorEdit, ColorEditKind, ColorPicker, ColorPickerController, ColorPickerEvent,
        ColorPickerParts, EyedropperRequest,
    },
};
use fret_render::Color;

use super::{
    Result,
    model::{DOCUMENT, Document, SIZE, SIZE_SOFT_LIMITS},
};

const COLOR_TAG: &str = "hdr_color_picker";
const NUMBER_INPUT: PartId = PartId("input");

pub(super) fn compile_skin(
    skin: UiBlueprint,
) -> std::result::Result<Arc<CompiledModule>, BlueprintError> {
    let tags = [
        CONTROL_TAGS,
        &[
            InspectorParts::TAG_SPEC,
            ColorPickerParts::tag(COLOR_TAG),
            ASSET_PICKER_TAG,
        ],
    ]
    .concat();
    skin.compile(&tags)
}

pub(super) struct WorkbenchInspector {
    mount: MountedBlueprint,
    parts: InspectorParts,
    controller: InspectorController,
    base: BaseRuntime,
    input: Option<(ControlInputSnapshot, Option<NodeId>)>,
    pin: NodeId,
    color: Option<ColorBinding>,
    previous_picker: Option<ColorPicker>,
    sampling_press: Option<(PointerId, EyedropperRequest)>,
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
        let mount = compile_skin(skin)?.mount(
            &mut ui.tree,
            &mut ui.store,
            "studio::PropertyInspector",
            MountOptions {
                track_changes: true,
                environment: EnvironmentScope::Shared(ui.root),
                ..Default::default()
            },
        )?;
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
        let mut base = BaseRuntime::default();
        base.set_transactional_row_source(parts.rows);
        base.attach(&mut ui.tree, &mut ui.store, &mount)?;
        let mut controller = InspectorController::default();
        controller.folds = document.inspector_folds.clone();
        let mut inspector = Self {
            mount,
            parts,
            controller,
            base,
            input: None,
            pin,
            color: None,
            previous_picker: None,
            sampling_press: None,
        };
        inspector.set_selection(ui, document, selected)?;
        Ok(inspector)
    }

    pub fn skin_mount(&mut self) -> &mut MountedBlueprint {
        &mut self.mount
    }

    pub fn flush_mount(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> std::result::Result<(), BlueprintError> {
        self.base.flush(tree, store, &mut self.mount)?;
        let _ = self.base.take_delta();
        if self.color.is_some() && !self.color_is_current(tree, store) {
            self.retire_color(tree, store);
            self.base.flush(tree, store, &mut self.mount)?;
            let _ = self.base.take_delta();
        }
        Ok(())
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
        self.publish(ui)?;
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
        let snapshot = self.base.capture_input(&ui.tree, event);
        if let Some(response) = self.base.pre_dispatch(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            event,
            Default::default(),
            snapshot,
        ) {
            return Some(response);
        }
        self.input = Some((snapshot, ui.tree.focused_for_seat(event.seat())));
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
        self.base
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
            self.input = None;
            response.consumed = true;
            return Ok(());
        }
        if matches!(
            event,
            InputEvent::WindowFocus(false) | InputEvent::PointerCancel { .. }
        ) {
            self.sampling_press = None;
        }
        if let Some((state, focused)) = self.input.take() {
            let seat = event.seat();
            if let Some(input) = focused
                && ui.tree.focused_for_seat(seat) != Some(input)
                && self
                    .base
                    .part_owner(input)
                    .filter(|owner| owner.part == NUMBER_INPUT)
                    .and_then(|owner| self.base.state(owner.control))
                    .is_some_and(|control| {
                        control.draft_phase() == Some(DraftPhase::Editing)
                            && control.draft_text().is_some()
                    })
            {
                let source = ui.tree.active_input_device_for_seat(seat).source();
                self.base.handle(
                    &mut ui.tree,
                    &mut ui.store,
                    ui.root,
                    ControlInput {
                        target: input,
                        source,
                        seat,
                        event: ControlEvent::Cancel,
                    },
                );
            }
            self.base
                .route_input(&mut ui.tree, &mut ui.store, ui.root, event, state, response);
            // A relative draft can carry a delta while the selected values still differ.
            if let InputEvent::PointerMove { id, .. } = *event
                && let Some(capture) = ui.tree.pointer_capture(id)
                && let Some(owner) = self.base.part_owner(capture.target)
                && owner.part == PartId("handle")
                && let Some(control) = self.base.state(owner.control)
                && control.accepted_value() == &UiValue::Null
                && control.draft_phase() == Some(DraftPhase::Editing)
                && let Some(input) = control.part(NUMBER_INPUT)
                && matches!(ui.tree.kind(input), Some(NodeKind::Text(text)) if !text.is_empty())
            {
                ui.tree.node_mut(input)?.set_text("")?;
            }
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

    pub fn drain_actions(
        &mut self,
        ui: &mut HostedSurface,
        document: &mut Document,
    ) -> Result<(bool, Vec<UiAction>)> {
        let mut changed = self.apply_color_events(ui, document)?;
        ui.store
            .resolve_authored_events(&mut ui.tree, |_, _, _| false);
        let actions: Vec<_> = ui.tree.drain_actions().collect();
        let mut forwarded = Vec::new();
        for action in actions {
            if self.handle_picker_action(ui, &action, document)? {
                changed |= self.apply_color_events(ui, document)?;
                continue;
            }
            if matches!(&action, UiAction::Trigger { source, action, .. }
                if *source == self.pin && ui.store.action_interner().resolve(*action) == Some("editor.inspector_pin"))
            {
                self.toggle_pin(ui, document)?;
                continue;
            }
            let receipt = self.base.edit_key_for_action(&action).zip(match action {
                UiAction::SetPath {
                    path,
                    phase: EditPhase::Commit,
                    ..
                } => Some(path),
                _ => None,
            });
            let result = document.edit(|sink| {
                self.parts.handle_action(
                    &mut self.controller,
                    &ui.tree,
                    &ui.store,
                    &self.mount,
                    &action,
                    sink,
                )
            });
            match result {
                InspectorAction::Forward => {
                    forwarded.extend(ui.store.route_action(ui.tree.id(), action));
                    continue;
                }
                InspectorAction::Handled => {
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
                }
                InspectorAction::Applied(edit) => {
                    changed |= !edit.applied.changes.is_empty();
                    self.feedback(ui, "");
                    self.import_targets(ui, document)?;
                }
                InspectorAction::Rejected(issue) => {
                    self.feedback(ui, issue.message.as_str());
                    if let Some((key, _)) = receipt {
                        self.reject_number(ui, key, issue);
                    }
                    self.publish(ui)?;
                    self.flush(ui)?;
                    continue;
                }
            }
            self.publish(ui)?;
            if let Some((key, path)) = receipt
                && let (Some(canonical), Some(revision)) =
                    (ui.store.get(path).cloned(), ui.store.revision(path))
            {
                self.base.acknowledge_write(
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

    fn reject_number(&mut self, ui: &mut HostedSurface, key: EditKey, issue: WriteRejection) {
        self.base.acknowledge_write(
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
        let instance = self.mount.root_instance();
        let _ = self
            .mount
            .set_local(&mut ui.store, instance, "numeric", UiValue::from(caps));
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

    fn publish(&mut self, ui: &mut HostedSurface) -> Result<()> {
        self.parts.publish(
            &mut self.controller,
            &mut ui.tree,
            &mut ui.store,
            &mut self.mount,
        )?;
        if self.color.is_some() && !self.color_is_current(&ui.tree, &ui.store) {
            self.cancel_color(ui)?;
        }
        Ok(())
    }

    fn flush(&mut self, ui: &mut HostedSurface) -> Result<()> {
        self.flush_mount(&mut ui.tree, &mut ui.store)?;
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
        if let UiAction::Trigger {
            source,
            action,
            payload,
            ..
        } = action
            && self.mount.is_live_node(*source)
        {
            match ui.store.action_interner().resolve(*action) {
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
                        .is_some_and(|color| color.controller.parts().root() == *source)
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
            .is_some_and(|color| color.controller.parts().root() == panel)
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
            .instance(panel)
            .and_then(|instance| self.mount.local_path(instance, "popup_open"))
            .ok_or("Missing color popup_open state")?;
        let picker = if let Some(mut picker) = self.previous_picker.take() {
            picker.replace_color(tint)?;
            picker
        } else {
            ColorPicker::new(tint)?
        };
        let mut controller =
            ColorPickerController::attach(&mut ui.tree, &mut ui.store, &self.mount, panel, picker)?;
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
                    color.committed = edit.after;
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
        } else if refresh || closed {
            self.publish(ui)?;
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
                ("min".into(), min.map_or(UiValue::Null, Into::into)),
                ("max".into(), max.map_or(UiValue::Null, Into::into)),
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
    use super::super::model::TINT;
    use super::*;
    use fret_core::{ChangeSource, EventKind};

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
        inspector.drain_actions(&mut ui, &mut document).unwrap();
        ui.layout(super::super::screen(super::super::SIZE), &mut text);
        assert!(
            inspector.color_is_current(&ui.tree, &ui.store),
            "swatch bounds: {:?}",
            ui.tree.visual_bounds(trigger)
        );
        (ui, inspector, document)
    }

    fn pointer(ui: &mut HostedSurface, inspector: &mut WorkbenchInspector, event: InputEvent) {
        if inspector.pre_dispatch(ui, &event).is_none() {
            let mut response = ui.tree.dispatch(ui.root, event.clone(), Default::default());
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
            assert!(!inspector.drain_actions(&mut ui, &mut document).unwrap().0);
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
                assert!(!inspector.drain_actions(&mut ui, &mut document).unwrap().0);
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
            assert!(!inspector.drain_actions(&mut ui, &mut document).unwrap().0);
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
        inspector.drain_actions(&mut ui, &mut document).unwrap();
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
        assert!(!inspector.drain_actions(&mut ui, &mut document).unwrap().0);
        assert!(inspector.color.as_ref().unwrap().active);
        let external = Color::from_linear(0.11, 0.28, 0.49, 0.84);
        document.targets.objects[0].tint = external;
        inspector.refresh(&mut ui, &document).unwrap();
        pointer(&mut ui, &mut inspector, InputEvent::PointerCancel { id });
        assert!(!inspector.drain_actions(&mut ui, &mut document).unwrap().0);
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
        inspector.drain_actions(&mut ui, &mut document).unwrap();
        pointer(
            &mut ui,
            &mut inspector,
            InputEvent::PointerUp { id, button, point },
        );
        assert!(inspector.drain_actions(&mut ui, &mut document).unwrap().0);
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
