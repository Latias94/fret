use std::{collections::BTreeMap, iter::successors, sync::Arc};

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlEvent, ControlInput, ControlInputSnapshot, DraftPhase,
    EditKey, PartId, WriteOutcome,
};
use fret_core::{
    EditPhase, InputEvent, InputResponse, NodeId, NodeKind, SeatId, UiAction, UiTree, UiValue,
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsActions},
};
use fret_data::{
    BlueprintError, DataStore, FieldKind, PathId, UiBlueprint,
    patch::{CompiledModule, EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_host::session::HostedSurface;
use fret_inspector::{
    FieldView, InspectorAction, InspectorController, InspectorParts, InspectorPin,
    InspectorTargets, TargetId, WriteRejection,
    asset::ASSET_PICKER_TAG,
    color::{ColorPicker, ColorPickerController, ColorPickerEvent, ColorPickerParts},
};
use fret_render::Color;

use super::{
    Result,
    model::{DOCUMENT, Document, SIZE, SIZE_SOFT_LIMITS, TINT},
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
}

struct ColorBinding {
    controller: ColorPickerController,
    open: PathId,
    committed: Color,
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
        if let Some(color) = &mut self.color
            && self.mount.is_live_node(color.controller.parts().root())
        {
            color.controller.close(&mut ui.tree, &mut ui.store)?;
            let _ = ui.store.set(color.open, false.into());
            color.controller.drain_events().for_each(drop);
            self.flush(ui)?;
        }
        Ok(())
    }

    pub fn pre_dispatch(
        &mut self,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> Option<InputResponse> {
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
        let tint = self.selected_color(document);
        if let Some(color) = &mut self.color
            && self.mount.is_live_node(color.controller.parts().root())
            && let Some(tint) = tint.filter(|tint| *tint != color.committed)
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
        if self
            .color
            .as_ref()
            .is_some_and(|color| !self.mount.is_live_node(color.controller.parts().root()))
        {
            self.color = None;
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

    fn selected_color(&self, document: &Document) -> Option<Color> {
        self.controller.targets().iter().find_map(|&target| {
            document
                .targets
                .resolve(target)?
                .get_field(TINT)?
                .as_color()
        })
    }

    fn handle_picker_action(
        &mut self,
        ui: &mut HostedSurface,
        action: &UiAction,
        document: &Document,
    ) -> Result<bool> {
        if let UiAction::Trigger { source, action, .. } = *action
            && self.mount.is_live_node(source)
        {
            match ui.store.action_interner().resolve(action) {
                Some("editor.inspector_color_show") => {
                    self.open_color(ui, source, document)?;
                    return Ok(true);
                }
                Some("editor.inspector_color_dismissed") => {
                    if self
                        .color
                        .as_ref()
                        .is_some_and(|color| color.controller.parts().root() == source)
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
        document: &Document,
    ) -> Result<()> {
        let Some((scope, tint)) = successors(Some(swatch), |&node| ui.tree.parent(node))
            .find(|&node| ui.tree.key(node) == Some("color-picker"))
            .zip(self.selected_color(document))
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
            .is_none_or(|color| color.controller.parts().root() != panel)
        {
            self.cancel_color(ui)?;
            let open = self
                .mount
                .write_binding(panel, "open")
                .ok_or("Missing color open binding")?
                .path;
            self.color = Some(ColorBinding {
                controller: ColorPickerController::attach(
                    &mut ui.tree,
                    &mut ui.store,
                    &self.mount,
                    panel,
                    ColorPicker::new(tint)?,
                )?,
                open,
                committed: tint,
            });
        } else if ui.tree.layers().contains(panel) {
            return self.cancel_color(ui);
        }
        if let Some(color) = &mut self.color {
            color.controller.open(&mut ui.tree, &mut ui.store)?;
            let _ = ui.store.set(color.open, true.into());
        }
        self.flush(ui)
    }

    fn apply_color_events(
        &mut self,
        ui: &mut HostedSurface,
        document: &mut Document,
    ) -> Result<bool> {
        let Some(color) = &mut self.color else {
            return Ok(false);
        };
        let mut changed = false;
        let events: Vec<_> = color.controller.drain_events().collect();
        for event in events {
            match event {
                ColorPickerEvent::Edit(edit) if edit.phase == EditPhase::Commit => {
                    match document.edit(|sink| {
                        self.controller
                            .apply_color(TINT, color.controller.picker(), sink)
                    }) {
                        Ok(receipt) => {
                            changed |= !receipt.applied.changes.is_empty();
                            color.committed = edit.after;
                        }
                        Err(issue) => {
                            color.controller.replace_color(
                                &mut ui.tree,
                                &mut ui.store,
                                color.committed,
                            )?;
                            let _ = self.mount.set_local(
                                &mut ui.store,
                                self.mount.root_instance(),
                                "feedback",
                                issue.message.as_str().into(),
                            );
                        }
                    }
                }
                ColorPickerEvent::Closed => {
                    let _ = ui.store.set(color.open, false.into());
                }
                _ => {}
            }
        }
        if changed {
            self.feedback(ui, "");
            self.refresh(ui, document)?;
        }
        Ok(changed)
    }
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
