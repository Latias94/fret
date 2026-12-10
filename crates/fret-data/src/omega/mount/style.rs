//! Projection of verified expression results into the retained presentation.

use fret_core::{
    ModFrameUsage, NodeId, NodeKind, NodeStyle, PseudoState, Transform2d, UiTree,
    layout::{
        ContainerTopology, Direction, DisplayMode, EdgeInsets, LayoutDirection, Length, Overflow,
    },
    semantics::{SemanticsFlags, SemanticsRole},
    text::{EnterKeyHint, ImePurpose, InputMode, TextEditConfig},
};
use fret_loader::{
    EXTERN_FLAG_CONTAINS_SECRET, EXTERN_FLAG_IS_OUTER_SECRET, MountProfile, OP_CONST_SCALAR,
    OP_IS_PROVIDED, OP_LOAD_CONTAINER, OP_LOAD_CONTEXT, OP_LOAD_EXTERN, OP_LOAD_I18N,
    OP_LOAD_PARAM, OP_LOAD_PSEUDO_STATE, OP_LOAD_STATE, OP_LOAD_TOKEN, TAINT_CONTAINS_SECRET,
    TAINT_OUTER_SECRET, TAINT_PUBLIC, blake3_64,
};

use crate::{PathPrivacy, UiValue, motion::Effects, patch::configuration::DragConfig};

use super::{
    Binding, DataStore, LiveBinding, ModLayer, MountedOmegaBundle, OmegaBundle, OmegaLoadError,
    QUOTA, Retained, motion, mount_error, paint, pools, rom, tree_error, typography, vm,
};

#[derive(Clone, Copy)]
pub(super) struct Inputs<'a> {
    pub(super) mount: &'a MountedOmegaBundle,
    store: &'a DataStore,
    instance: Option<usize>,
    node: Option<usize>,
    pub(super) layer: Option<&'a ModLayer>,
    pseudo: u16,
    rtl: bool,
    reduced_motion: bool,
    skin_params: Option<&'a [(u16, UiValue)]>,
    skin_guards: Option<&'a std::collections::BTreeMap<u32, bool>>,
}

impl<'a> Inputs<'a> {
    pub(super) fn app(
        mount: &'a MountedOmegaBundle,
        store: &'a DataStore,
        instance: Option<usize>,
        node: Option<usize>,
        tree: Option<&UiTree>,
    ) -> Self {
        let retained = node.and_then(|index| mount.nodes.get(index));
        let rtl = tree.is_some_and(|tree| tree.root_direction() == Direction::Rtl);
        let pseudo = tree.zip(retained).map_or(0, |(tree, retained)| {
            let mut pseudo = if tree.kind(retained.node).is_some() {
                pseudo_bits(tree, retained.node)
            } else {
                0
            };
            for source in &retained.visual_sources {
                if let Some(target) = mount.instances.get(source.instance).and_then(|instance| {
                    instance.handles.iter().find_map(|(name, &id)| {
                        (blake3_64(name.as_bytes()) == source.target && tree.kind(id).is_some())
                            .then_some(id)
                    })
                }) {
                    pseudo = (pseudo & !source.mask) | (pseudo_bits(tree, target) & source.mask);
                }
            }
            pseudo
        });
        let reduced_motion = mount
            .environment
            .and_then(|env| env.reduced_motion)
            .unwrap_or_else(|| tree.is_some_and(UiTree::reduced_motion));
        Self {
            mount,
            store,
            instance,
            node,
            layer: None,
            pseudo,
            rtl,
            reduced_motion,
            skin_params: None,
            skin_guards: None,
        }
    }

    fn with_mod(mut self, layer: &'a ModLayer) -> Self {
        self.layer = Some(layer);
        self
    }

    pub(super) fn image(&self) -> (&'a OmegaBundle, &'a rom::Templates) {
        self.layer
            .map_or((&self.mount.bundle, &self.mount.rom), |layer| {
                (&layer.bundle, &layer.rom)
            })
    }

    fn handle(&self, value: vm::ValueRef<'_>) -> Option<NodeId> {
        let hash = value.as_u64()?;
        self.mount
            .instances
            .get(self.instance?)?
            .handles
            .iter()
            .find_map(|(name, &id)| (blake3_64(name.as_bytes()) == hash).then_some(id))
    }

    pub(super) fn motion_units(&self) -> (f32, f32) {
        let positive = |value: f32, default| {
            if value.is_finite() && value > 0.0 {
                value
            } else {
                default
            }
        };
        self.mount.environment.map_or((1.0, 16.0), |env| {
            (
                positive(env.scale, 1.0),
                positive(env.viewport.root_font_size, 16.0),
            )
        })
    }

    pub(super) fn token(
        &self,
        schema: u16,
        slot: u16,
    ) -> Option<(pools::Token, &'a OmegaBundle, &'a pools::Pools)> {
        let (schema, slot) = if let Some(layer) = self.layer {
            if schema != 2 {
                return Some((
                    layer.pools.value(schema, slot, None)?,
                    &layer.bundle,
                    &layer.pools,
                ));
            }
            *layer.imports.get(&slot)?
        } else {
            (schema, slot)
        };
        let mut index = self.node;
        while let Some(node) = index.and_then(|index| self.mount.nodes.get(index)) {
            for &name in node.themes.iter().rev() {
                for layer in self.mount.mods.iter().rev().filter(|layer| layer.active) {
                    if let Some(theme) = layer.pools.themes.get(&name)
                        && let Some(value) = theme.values.iter().find_map(|(local, token)| {
                            (theme.schema == 2 && layer.imports.get(local) == Some(&(schema, slot)))
                                .then_some(*token)
                        })
                    {
                        return Some((value, &layer.bundle, &layer.pools));
                    }
                }
                if let Some(value) = self
                    .mount
                    .pools
                    .themes
                    .get(&name)
                    .filter(|theme| theme.schema == schema)
                    .and_then(|theme| theme.values.get(&slot))
                {
                    return Some((*value, &self.mount.bundle, &self.mount.pools));
                }
            }
            index = node.theme_parent;
        }
        Some((
            self.mount.pools.value(schema, slot, None)?,
            &self.mount.bundle,
            &self.mount.pools,
        ))
    }

    fn builtin(&self, schema: u16, slot: u16) -> Option<vm::Input<'a>> {
        let env = self.mount.environment;
        let safe = env.map(|env| env.viewport.safe_area).unwrap_or_default();
        let number = |n: f32| vm::Input::Bits(f64::from(n).to_bits());
        let boolean = |value| vm::Input::Bits(u64::from(value));
        let length = |n: f32| {
            vm::Input::Bits(u64::from(fret_loader::LEN_TAG_PX) << 32 | u64::from(n.to_bits()))
        };
        Some(match (schema, slot) {
            (0, 0) => length(env.map_or(0.0, |env| env.viewport.size[0])),
            (0, 1) => length(env.map_or(0.0, |env| env.viewport.size[1])),
            (0, 2) => length(safe.top),
            (0, 3) => length(safe.bottom),
            (0, 4) => length(if self.rtl { safe.right } else { safe.left }),
            (0, 5) => length(if self.rtl { safe.left } else { safe.right }),
            (0, 6) => number(env.map_or(1.0, |env| env.scale)),
            (0, 7) => number(env.map_or(1.0, |env| env.font_scale)),
            (0, 8) => boolean(self.rtl),
            (1, 0) => number(env.map_or(1.0, |env| env.hdr_headroom)),
            (1, 1) => number(1.0),
            (1, 2) => boolean(self.reduced_motion),
            (1, 3) => boolean(env.is_some_and(|env| env.high_contrast)),
            (1, 4) => boolean(env.is_some_and(|env| env.pointer_coarse)),
            (1, 5) => length(env.map_or(0.0, |env| env.keyboard_inset())),
            _ => return None,
        })
    }
}

impl vm::VmInputs for Inputs<'_> {
    fn load(&self, source: vm::Source) -> Option<vm::InputValue<'_>> {
        let vm::Source {
            opcode, a, b, ty, ..
        } = source;
        let instance = self
            .instance
            .and_then(|index| self.mount.instances.get(index));
        let value = match opcode {
            OP_LOAD_EXTERN => {
                let external = self.mount.bus.externs.get(&a)?;
                let privacy = self.store.privacy(external.path)?;
                let taint = self.mount.bundle.taint(ty)?;
                let flags = external.descriptor.flags;
                let expected = if flags & EXTERN_FLAG_IS_OUTER_SECRET != 0 {
                    TAINT_OUTER_SECRET
                } else if flags & EXTERN_FLAG_CONTAINS_SECRET != 0 {
                    TAINT_CONTAINS_SECRET
                } else {
                    TAINT_PUBLIC
                };
                if taint != expected
                    || (privacy == PathPrivacy::Secret) != (expected != TAINT_PUBLIC)
                {
                    return None;
                }
                vm::Input::Ui(self.store.get(external.path)?)
            }
            OP_LOAD_PARAM => {
                if let Some(params) = self.skin_params {
                    let value = params
                        .iter()
                        .find(|(slot, _)| *slot == a)
                        .map(|(_, value)| value)?;
                    vm::Input::Stored(value)
                } else {
                    let instance = instance?;
                    let value = self
                        .instance
                        .and_then(|index| self.mount.backing_value(self.store, index, a))
                        .or_else(|| instance.parameters.get(&a))?;
                    if instance.host_parameters.contains(&a) {
                        vm::Input::Ui(value)
                    } else {
                        vm::Input::Stored(value)
                    }
                }
            }
            OP_LOAD_STATE => vm::Input::Stored(
                self.instance
                    .and_then(|index| self.mount.event_state(self.store, index, a))
                    .or_else(|| {
                        instance
                            .and_then(|instance| instance.values.get(&a))
                            .or_else(|| self.mount.global_value(self.store, a))
                    })?,
            ),
            OP_LOAD_CONTEXT => vm::Input::Stored(instance?.contexts.get(&a)?),
            OP_IS_PROVIDED => vm::Input::Bits(u64::from(
                instance.is_some_and(|instance| instance.provided.contains(&a)),
            )),
            OP_LOAD_TOKEN if a < 2 => self.builtin(a, b)?,
            OP_LOAD_TOKEN => {
                let (token, bundle, _) = self.token(a, b)?;
                match token.tag {
                    0 => vm::Input::PremultipliedColor(token.words.map(f32::from_bits)),
                    9 => vm::Input::Text(bundle.string(token.words[0])?),
                    _ => vm::Input::Bits(token.bits()),
                }
            }
            OP_LOAD_PSEUDO_STATE => vm::Input::Bits(u64::from(self.pseudo & a == a)),
            OP_LOAD_I18N | OP_LOAD_CONTAINER => return None,
            _ => return None,
        };
        Some(vm::InputValue { ty, value })
    }

    fn record_field<'v>(&self, ty: u16, value: &'v UiValue, ordinal: usize) -> Option<&'v UiValue> {
        let key = self
            .mount
            .record_fields
            .get(&(ty & !fret_loader::NULLABLE_TYPE_BIT))?
            .get(ordinal)?;
        let UiValue::Object(record) = value else {
            return None;
        };
        record.get(key)
    }

    fn viewport(&self) -> Option<fret_core::layout::ViewportMetrics> {
        self.mount.environment.map(|env| env.viewport)
    }

    fn localize(
        &self,
        request: vm::LocaleRequest<'_>,
        writer: &mut vm::TextScratch<'_>,
    ) -> Option<vm::Localized> {
        super::localize::format(
            &self.mount.bundle,
            self.store,
            &self.mount.input_roles,
            self.mount.presentation_seat,
            request,
            writer,
        )
    }

    fn density(&self) -> f32 {
        self.mount.environment.map_or(1.0, |env| env.scale)
    }

    fn allow_mod_hdr_headroom(&self) -> bool {
        self.mount.profile.allow_mod_hdr_headroom
    }
}

fn pseudo_bits(tree: &UiTree, id: NodeId) -> u16 {
    use PseudoState as P;
    let state = tree.pseudo_state(id);
    let order = [
        P::HOVERED,
        P::ACTIVE,
        P::FOCUSED,
        P::FOCUS_VISIBLE,
        P::DISABLED,
        P::READ_ONLY,
        P::empty(),
        P::SELECTED,
        P::CHECKED,
        P::INDETERMINATE,
        P::OPEN,
        P::ACTIVE,
        P::DRAGGING,
        P::DRAG_OVER,
        P::INVALID,
    ];
    let mut mask = 0;
    for (index, bit) in order.into_iter().enumerate() {
        if if bit.is_empty() {
            tree.resolved_layout_direction(id) == Direction::Rtl
        } else {
            state.contains(bit)
        } {
            mask |= 1 << index;
        }
    }
    mask
}

#[derive(Debug)]
pub(super) struct VisualSource {
    instance: usize,
    target: u64,
    mask: u16,
}

pub(super) fn visual_sources(bundle: &OmegaBundle, props: &[super::Property]) -> Vec<VisualSource> {
    const STATES: [&str; 15] = [
        "hover",
        "pressed",
        "focused",
        "focus_visible",
        "disabled",
        "readonly",
        "rtl",
        "selected",
        "checked",
        "indeterminate",
        "open",
        "active",
        "dragging",
        "drop_target",
        "invalid",
    ];
    let mut sources: Vec<VisualSource> = Vec::new();
    let constant = |id| {
        let dag = bundle.dag(id)?;
        let &[OP_CONST_SCALAR, _, lo, hi, ..] = dag.ops else {
            return None;
        };
        if dag.ops.len() != 8 {
            return None;
        }
        let slot = u32::from(u16::from_le_bytes([lo, hi]));
        match bundle.constant(dag.const_base.checked_add(slot)?)?.value {
            super::super::bundle::ConstantValue::Bits(bits) => Some(bits),
            _ => None,
        }
    };
    let mut directive = None;
    for prop in props {
        if bundle.string(prop.binding.name) != Some("@visual_from:") {
            continue;
        }
        let Some(value) = constant(prop.binding.dag) else {
            continue;
        };
        if prop.directive != directive || sources.is_empty() {
            sources.push(VisualSource {
                instance: prop.instance,
                target: value,
                mask: 0,
            });
            directive = prop.directive;
        } else if let Some(index) = STATES
            .iter()
            .position(|state| blake3_64(state.as_bytes()) == value)
            && let Some(source) = sources.last_mut()
        {
            source.mask |= 1 << index;
        }
    }
    sources
}

pub(super) fn owned(
    bundle: &OmegaBundle,
    binding: Binding,
    inputs: &Inputs<'_>,
    tree: &mut UiTree,
) -> Option<UiValue> {
    owned_dag(bundle, binding.dag, inputs, tree)
}

pub(super) fn owned_dag(
    bundle: &OmegaBundle,
    dag: u32,
    inputs: &Inputs<'_>,
    tree: &mut UiTree,
) -> Option<UiValue> {
    let result = vm::evaluate(bundle, dag, inputs, tree).ok()?;
    result.value().to_owned_value(tree, true).ok()
}

pub(super) fn primitive(symbol: &str, flags: u16) -> (NodeKind, NodeStyle) {
    let mut style = NodeStyle::default();
    style.topology = Some(match symbol {
        "row" => ContainerTopology::Row,
        "col" | "scroll" | "scroll_view" => ContainerTopology::Col,
        "flow" => ContainerTopology::Flow,
        "grid" => ContainerTopology::Grid,
        "stack" | "hud_layer" => ContainerTopology::Stack,
        _ => ContainerTopology::Frame,
    });
    if matches!(symbol, "scroll" | "scroll_view") {
        style.overflow_y = Overflow::Scroll;
        style.overscroll_behavior = fret_core::layout::OverscrollBehavior::Contain;
    }
    if matches!(
        symbol,
        "text" | "rich" | "rich_text" | "icon" | "image" | "spacer" | "divider"
    ) {
        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
    }
    if flags & rom::NODE_SECRET != 0 {
        style.overflow_x = Overflow::Clip;
        style.overflow_y = Overflow::Clip;
    }
    if symbol == "hud_layer" {
        style.w = Some(fret_core::layout::AxisSizing::Fr(1.0));
        style.h = style.w;
        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
    }
    let editor = text_editor_config(symbol);
    if editor.is_some() || symbol == "button" {
        style.focus_mode = fret_core::FocusMode::All;
    }
    if symbol == "render_slot" {
        style.pointer_filter = fret_core::PointerFilter::IgnoreSelf;
    }
    if symbol == "host_slot" {
        style.pointer_filter = fret_core::PointerFilter::Stop;
    }
    let kind = if flags & rom::NODE_TEXT != 0
        || editor.is_some()
        || matches!(symbol, "text" | "rich" | "rich_text")
    {
        NodeKind::Text(Default::default())
    } else if matches!(symbol, "canvas" | "render_slot") {
        NodeKind::RenderSlot { id: 0 }
    } else {
        NodeKind::Box
    };
    (kind, style)
}

pub(super) fn text_editor_config(symbol: &str) -> Option<TextEditConfig> {
    let multiline = match symbol {
        "text_input" | "TextInput" => false,
        "text_area" | "TextArea" => true,
        _ => return None,
    };
    Some(TextEditConfig::default().with(|config| config.multiline = multiline))
}

fn project_editor_config(config: &mut TextEditConfig, name: &str, value: vm::ValueRef<'_>) {
    match name {
        "multiline" => config.multiline = value.as_bool().unwrap_or(config.multiline),
        "select_all_on_focus" => config.select_all_on_focus = value.as_bool().unwrap_or_default(),
        "deselect_on_focus_loss" => {
            config.deselect_on_focus_loss =
                value.as_bool().unwrap_or(config.deselect_on_focus_loss);
        }
        "middle_mouse_paste" => config.middle_mouse_paste = value.as_bool().unwrap_or_default(),
        "primary_enter_submit" => {
            config.submit_on_primary_enter = value.as_bool().unwrap_or_default()
        }
        "clear_on_escape" => config.clear_on_escape = value.as_bool().unwrap_or_default(),
        "max_length" => config.max_length = value.as_i64().and_then(|n| usize::try_from(n).ok()),
        "caret_blink_ms" => {
            config.caret_blink_interval_ms = value.as_i64().and_then(|n| u32::try_from(n).ok());
        }
        "ime_purpose" => {
            config.ime_purpose = enum_value(
                value,
                &[
                    ("normal", ImePurpose::Normal),
                    ("password", ImePurpose::Password),
                    ("number", ImePurpose::Number),
                    ("decimal", ImePurpose::Decimal),
                    ("email", ImePurpose::Email),
                    ("url", ImePurpose::Url),
                    ("phone", ImePurpose::Phone),
                    ("search", ImePurpose::Search),
                ],
            )
            .unwrap_or(config.ime_purpose);
        }
        "input_mode" => {
            config.input_mode = InputMode::AUTHORED_NAMES
                .iter()
                .copied()
                .find(|name| variant(value, name))
                .and_then(InputMode::named);
        }
        "enter_key_hint" => {
            config.enter_key_hint = EnterKeyHint::AUTHORED_NAMES
                .iter()
                .copied()
                .find(|name| variant(value, name))
                .and_then(EnterKeyHint::named);
        }
        _ => {}
    }
}

pub(super) fn container_condition(bundle: &OmegaBundle, dag: u32) -> bool {
    bundle.dag(dag).is_some_and(|dag| {
        dag.ops
            .as_chunks::<8>()
            .0
            .iter()
            .any(|instruction| instruction[0] == OP_LOAD_CONTAINER)
    })
}

pub(super) fn gates_pass(
    mount: &MountedOmegaBundle,
    gates: &[super::Guard],
    store: &DataStore,
    tree: &mut UiTree,
    node: usize,
) -> bool {
    gates.iter().all(|gate| {
        !container_condition(&mount.bundle, gate.dag)
            && vm::evaluate(
                &mount.bundle,
                gate.dag,
                &Inputs::app(mount, store, Some(gate.instance), Some(node), Some(tree)),
                tree,
            )
            .ok()
            .and_then(|result| result.value().as_bool())
                == Some(gate.sense)
    })
}

impl MountedOmegaBundle {
    pub(super) fn refresh_globals(&mut self, tree: &mut UiTree, store: &DataStore, initial: bool) {
        for &id in &self.rom.globals {
            let owner = &self.rom.owners[&id];
            let declaration = &owner.records[0];
            if declaration.tag == rom::EXTERN || !initial && declaration.tag == rom::STATE {
                continue;
            }
            for binding in owner.refs(declaration) {
                if let Some(slot) = binding.slot {
                    let inputs = Inputs::app(self, store, None, None, None);
                    let value = owned(&self.bundle, binding, &inputs, tree).unwrap_or_default();
                    self.globals.insert(slot, value);
                }
            }
        }
    }

    pub(super) fn refresh(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), OmegaLoadError> {
        self.refresh_values(tree, store)?;
        self.publish_nodes(tree, store)
    }

    pub(super) fn refresh_values(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), OmegaLoadError> {
        self.refresh_globals(tree, store, false);
        if self.port_schedule.is_empty() {
            for index in 0..self.instances.len() {
                self.refresh_instance(index, store, tree)?;
            }
        } else {
            self.refresh_linked_outputs(tree, store);
        }
        Ok(())
    }

    pub(super) fn publish_nodes(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), OmegaLoadError> {
        let mut usage = std::mem::take(&mut self.mod_frame_usage);
        let result = self.refresh_nodes(tree, store, &mut usage);
        self.mod_frame_usage = usage;
        self.refresh_event_inputs();
        result
    }

    fn refresh_nodes(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        usage: &mut [ModFrameUsage],
    ) -> Result<(), OmegaLoadError> {
        for (layer, sample) in self.mods.iter().zip(usage.iter_mut()) {
            *sample = ModFrameUsage::default();
            sample.resources.font_atlas_bytes = u64::from(layer.summary.font_atlas_bytes);
            sample.resources.texture_atlas_bytes = u64::from(layer.summary.texture_atlas_bytes);
        }
        for index in 0..self.nodes.len() {
            let node = self.nodes.get(index).ok_or(rom::INVALID)?.node;
            if tree.kind(node).is_none()
                || !self.nodes[index].exiting && tree.is_exiting_snapshot(node)
            {
                continue;
            }
            if self.nodes[index]
                .parent
                .is_some_and(|parent| !self.nodes[parent].visible)
            {
                self.nodes[index].visible = false;
                continue;
            }
            let present = gates_pass(self, &self.nodes[index].gates, store, tree, index);
            self.refresh_command_context(index, tree, store, present);
            let retained = &mut self.nodes[index];
            if retained.exiting {
                if present {
                    tree.cancel_exit(node);
                    retained.visible = true;
                } else if tree.animation_running(node) {
                    continue;
                } else {
                    tree.clear_completed_exit(node);
                }
                retained.exiting = false;
            }
            if tree.is_exiting_snapshot(node) {
                continue;
            }
            if !present
                && retained.visible
                && tree.can_retain_exit(node)
                && tree.bounds(node).is_some()
            {
                retained.visible = false;
                if tree.start_branch_exit(node) {
                    retained.exiting = true;
                    continue;
                }
                tree.clear_completed_exit(node);
            }
            self.refresh_theme(index, store, tree)?;
            let Published {
                visible,
                transform,
                gradient,
                motion,
                drag,
                properties,
            } = self.refresh_node(index, store, tree, usage, present)?;
            if !properties.is_empty() || self.properties.contains_key(&node) {
                let previous = self.properties.remove(&node).unwrap_or_default();
                #[cfg(feature = "source")]
                if self.capture_properties && previous != properties {
                    self.changed_properties.insert(node);
                }
                #[cfg(not(feature = "source"))]
                drop(previous);
                if !properties.is_empty() {
                    self.properties.insert(node, properties);
                }
            }
            if drag != DragConfig::default() || self.drag.contains_key(&node) {
                let previous = self.drag.remove(&node).unwrap_or_default();
                drag.apply(
                    tree,
                    node,
                    &previous,
                    std::sync::Arc::downgrade(&self.lifetime),
                );
                if drag != DragConfig::default() {
                    self.drag.insert(node, drag);
                }
            }
            let node = &mut self.nodes[index];
            node.visible = visible;
            node.transform = transform;
            node.gradient = gradient;
            if motion.is_empty() {
                node.motion = None;
            } else if let Some(current) = &mut node.motion {
                **current = motion;
            } else {
                node.motion = Some(Box::new(motion));
            }
        }
        for (layer, &sample) in self.mods.iter().zip(usage.iter()) {
            tree.record_mod_runtime_usage(layer.id, sample);
        }
        Ok(())
    }

    fn refresh_instance(
        &mut self,
        index: usize,
        store: &DataStore,
        tree: &mut UiTree,
    ) -> Result<(), OmegaLoadError> {
        let instance = self.instances.get(index).ok_or(rom::INVALID)?;
        for ordinal in 0..instance.actuals.len() {
            let &(caller, slot, binding) = self
                .instances
                .get(index)
                .and_then(|i| i.actuals.get(ordinal))
                .ok_or(rom::INVALID)?;
            let scope = self.instances[caller].theme_parent;
            let inputs = Inputs::app(self, store, Some(caller), scope, Some(tree));
            let value = owned(&self.bundle, binding, &inputs, tree).unwrap_or_default();
            self.instances
                .get_mut(index)
                .ok_or(rom::INVALID)?
                .parameters
                .insert(slot, value);
        }
        let instance = self.instances.get(index).ok_or(rom::INVALID)?;
        for ordinal in 0..instance.live_bindings.len() {
            let live = *self
                .instances
                .get(index)
                .and_then(|i| i.live_bindings.get(ordinal))
                .ok_or(rom::INVALID)?;
            self.evaluate_live(index, live, store, tree);
        }
        Ok(())
    }

    pub(super) fn evaluate_live(
        &mut self,
        target: usize,
        live: LiveBinding,
        store: &DataStore,
        tree: &mut UiTree,
    ) {
        let (source, binding, slot, context) = match live {
            LiveBinding::Value(binding) => (target, binding, binding.slot, false),
            LiveBinding::Context {
                slot,
                source,
                binding,
            } => (source, binding, Some(slot), true),
        };
        let Some(slot) = slot else { return };
        let scope = self.instances[source].theme_parent;
        let inputs = Inputs::app(self, store, Some(source), scope, Some(tree));
        let value = owned(&self.bundle, binding, &inputs, tree).unwrap_or_default();
        let instance = &mut self.instances[target];
        if context {
            instance.contexts.insert(slot, value);
        } else {
            instance.values.insert(slot, value);
        }
    }

    pub(super) fn refresh_theme(
        &mut self,
        index: usize,
        store: &DataStore,
        tree: &mut UiTree,
    ) -> Result<(), OmegaLoadError> {
        let node = self.nodes.get(index).ok_or(rom::INVALID)?;
        let Some(scope) = node.theme_scope else {
            return Ok(());
        };
        let mut themes = smallvec::SmallVec::new();
        for prop in &node.props {
            if self.bundle.string(prop.binding.name) != Some("@theme:apply")
                || !gates_pass(self, &prop.guards, store, tree, index)
            {
                continue;
            }
            let input = Inputs::app(
                self,
                store,
                Some(prop.instance),
                node.theme_parent,
                Some(tree),
            );
            if let Ok(result) = vm::evaluate(&self.bundle, prop.binding.dag, &input, tree) {
                let value = result.value();
                themes.clear();
                if let Some(name) = value.as_u64() {
                    themes.push(name);
                }
                if let Some(n) = value.len() {
                    if n > 254 {
                        return Err(QUOTA.into());
                    }
                    themes.extend((0..n).filter_map(|i| value.field(i)?.as_u64()));
                }
            }
        }
        if themes == node.themes {
            return Ok(());
        }
        let mut diff = super::ThemeScopeDiff {
            paint: true,
            ..Default::default()
        };
        for name in themes.iter().chain(&node.themes) {
            if let Some(theme) = self.pools.themes.get(name) {
                let schema = usize::from(theme.schema);
                let bit = 1 << (schema % 64);
                if theme.diff & 1 != 0 {
                    diff.layout[schema / 64] |= bit;
                }
                if theme.diff & 2 != 0 {
                    diff.metrics[schema / 64] |= bit;
                }
            }
        }
        let node = self.nodes.get_mut(index).ok_or(rom::INVALID)?;
        node.themes = themes;
        node.theme_context = node.theme_context.wrapping_add(1).max(1);
        self.motion_generation = self.motion_generation.wrapping_add(1);
        tree.switch_theme_scope(scope, super::ThemeContextId(node.theme_context), diff);
        Ok(())
    }

    fn refresh_node(
        &self,
        index: usize,
        store: &DataStore,
        tree: &mut UiTree,
        usage: &mut [ModFrameUsage],
        present: bool,
    ) -> Result<Published, OmegaLoadError> {
        let node = self.nodes.get(index).ok_or(rom::INVALID)?;
        if let Some(property) = node.props.iter().rev().find(|prop| {
            prop.guards.is_empty() && self.bundle.string(prop.binding.name) == Some("disabled")
        }) {
            let input = Inputs::app(
                self,
                store,
                Some(property.instance),
                Some(index),
                Some(tree),
            );
            let disabled = owned(&self.bundle, property.binding, &input, tree)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            tree.set_pseudo_state(node.node, PseudoState::DISABLED, disabled);
        }
        if let Some(property) = node.props.iter().rev().find(|prop| {
            prop.guards.is_empty() && self.bundle.string(prop.binding.name) == Some("aria_invalid")
        }) {
            let input = Inputs::app(
                self,
                store,
                Some(property.instance),
                Some(index),
                Some(tree),
            );
            if let Some(invalid) = owned(&self.bundle, property.binding, &input, tree)
                .and_then(|value| value.as_bool())
            {
                let mut semantics = tree
                    .authored_semantics(node.node)
                    .cloned()
                    .unwrap_or_default();
                semantics.flags.set(SemanticsFlags::INVALID, invalid);
                tree.node_mut(node.node)
                    .map_err(tree_error)?
                    .set_semantics(Some(semantics))
                    .map_err(tree_error)?;
            }
        }
        let mut projection = Projection::new(node, self, tree);
        for prop in node
            .props
            .iter()
            .filter(|prop| self.bundle.string(prop.binding.name) == Some("skin"))
        {
            if !gates_pass(self, &prop.guards, store, tree, index) {
                continue;
            }
            let input = Inputs::app(self, store, Some(prop.instance), Some(index), Some(tree));
            if let Ok(result) = vm::evaluate(&self.bundle, prop.binding.dag, &input, tree) {
                projection.skin_value(result.value(), &input, node, tree)?;
            }
        }
        for prop in &node.props {
            if self.bundle.string(prop.binding.name) == Some("skin")
                || !gates_pass(self, &prop.guards, store, tree, index)
            {
                continue;
            }
            let input = Inputs::app(self, store, Some(prop.instance), Some(index), Some(tree));
            if let Some(record) = prop.directive
                && matches!(
                    self.bundle.string(prop.binding.name),
                    Some("@transition:prop" | "@animation:track")
                )
            {
                let owner = self
                    .instances
                    .get(prop.instance)
                    .and_then(|instance| self.rom.owners.get(&instance.owner))
                    .ok_or(rom::INVALID)?;
                projection
                    .motion
                    .collect(owner, record, &input, node, tree)?;
            } else {
                projection.bind(&self.bundle, prop.binding, &input, node, tree)?;
            }
        }
        let visible = present && projection.style.display_mode != DisplayMode::None;
        for caller in self.caller_styles.get(&index).into_iter().flatten() {
            let owner = &self.rom.owners[&self.instances[caller.instance].owner];
            let mut input = Inputs::app(
                self,
                store,
                Some(caller.instance),
                caller.theme_parent,
                Some(tree),
            );
            input.pseudo = pseudo_bits(tree, node.node);
            projection.apply_body(owner, caller.record, &input, node, tree, 0)?;
        }
        if let Some(part) = node.part.filter(|_| visible) {
            for (layer, sample) in self.mods.iter().zip(usage) {
                let inputs = Inputs::app(self, store, Some(node.instance), Some(index), Some(tree))
                    .with_mod(layer);
                projection.mod_usage = ModFrameUsage::default();
                for entry in layer.overrides.iter().filter(|entry| entry.part == part) {
                    projection.apply_body(&entry.owner, 0, &inputs, node, tree, 0)?;
                }
                projection.mod_usage.resources.total_anim_tracks =
                    projection.motion.take_mod_claims();
                charge(sample, projection.mod_usage);
            }
        }
        if !visible {
            projection.style.display_mode = DisplayMode::None;
            projection.motion = motion::Projection::default();
        }
        if node.secret && matches!(tree.kind(node.node), Some(NodeKind::Text(_))) {
            tree.node_mut(node.node)
                .map_err(tree_error)?
                .set_text("••••")
                .map_err(tree_error)?;
        }
        let deferred = tree.layer_placement(node.node).is_none()
            && (tree.portal_host(node.node).is_some()
                || node
                    .props
                    .iter()
                    .any(|prop| self.bundle.string(prop.binding.name) == Some("@portal:to")));
        projection.publish(node, visible, deferred, tree)
    }
}

fn charge(target: &mut ModFrameUsage, sample: ModFrameUsage) {
    let old = &mut target.resources;
    let next = sample.resources;
    old.dynamic_ink_slots = old.dynamic_ink_slots.saturating_add(next.dynamic_ink_slots);
    old.dynamic_gradient_slots = old
        .dynamic_gradient_slots
        .saturating_add(next.dynamic_gradient_slots);
    old.dynamic_clamp_calc_slots = old
        .dynamic_clamp_calc_slots
        .saturating_add(next.dynamic_clamp_calc_slots);
    old.offscreen_layers = old.offscreen_layers.saturating_add(next.offscreen_layers);
    old.total_anim_tracks = old.total_anim_tracks.saturating_add(next.total_anim_tracks);
    target.blur_radius_dp = target.blur_radius_dp.max(sample.blur_radius_dp);
}

struct Projection {
    style: NodeStyle,
    typography: typography::Typography,
    typography_reset: bool,
    density: f32,
    root_font: f32,
    split: Option<fret_core::omega::SplitScopeConfig>,
    editor: Option<TextEditConfig>,
    max_lines: Option<std::num::NonZeroU16>,
    truncate: bool,
    selectable: bool,
    sprite_fit: fret_render::TextureFit,
    transform: Option<Transform2d>,
    semantic_role: Option<SemanticsRole>,
    semantic_label: Option<Option<smol_str::SmolStr>>,
    labelled_by: Option<Option<NodeId>>,
    described_by: Option<Option<NodeId>>,
    semantic_hidden: bool,
    semantic_invalid: Option<bool>,
    drag_properties: smallvec::SmallVec<[(smol_str::SmolStr, UiValue); 4]>,
    drag_preview: Option<NodeId>,
    properties: Option<Vec<(smol_str::SmolStr, UiValue)>>,
    motion: motion::Projection,
    mod_usage: ModFrameUsage,
    origin: (fret_core::ChangeSource, fret_core::SeatId),
}

struct Published {
    visible: bool,
    transform: bool,
    gradient: bool,
    motion: motion::Projection,
    drag: DragConfig,
    properties: Vec<(smol_str::SmolStr, UiValue)>,
}

pub(super) fn property_key(tag: &str, name: &str) -> smol_str::SmolStr {
    let normalized = name.replace('_', "-");
    crate::schema::canonical_property(tag, &normalized).into()
}

impl Projection {
    fn new(node: &Retained, mount: &MountedOmegaBundle, tree: &UiTree) -> Self {
        use fret_core::{ChangeSource, SeatId, behaviors::FocusCause};
        let mut origin = tree.motion_origin();
        if origin == (ChangeSource::Programmatic, SeatId::PRIMARY) {
            let focused = tree
                .focused_seats()
                .filter(|(_, target)| {
                    *target == node.node
                        || node.visual_sources.iter().any(|source| {
                            mount
                                .instances
                                .get(source.instance)
                                .is_some_and(|instance| {
                                    instance.handles.iter().any(|(name, id)| {
                                        *id == *target
                                            && blake3_64(name.as_bytes()) == source.target
                                    })
                                })
                        })
                })
                .max_by_key(|(seat, _)| tree.focus_revision_for_seat(*seat));
            if let Some((seat, _)) = focused {
                let source = match tree.focus_cause_for_seat(seat) {
                    Some(FocusCause::Navigated | FocusCause::Pointer) => {
                        tree.active_input_device_for_seat(seat).source()
                    }
                    _ => ChangeSource::Programmatic,
                };
                origin = (source, seat);
            } else {
                origin.1 = node
                    .input_role
                    .as_ref()
                    .and_then(|role| {
                        mount
                            .input_roles
                            .iter()
                            .find_map(|(name, seat)| (name == role).then_some(*seat))
                    })
                    .unwrap_or(mount.presentation_seat);
            }
        }
        let mut style = node.defaults.style.clone();
        if node.tag == "spacer" {
            let horizontal = spacer_horizontal(node.node, tree);
            let zero = Some(fret_core::layout::AxisSizing::Fixed(Length::Px(0.0)));
            let fill = Some(fret_core::layout::AxisSizing::Fr(1.0));
            (style.w, style.h) = if horizontal {
                (fill, zero)
            } else {
                (zero, fill)
            };
        }
        Self {
            style,
            typography: Default::default(),
            typography_reset: tree.portal_host(node.node).is_some(),
            density: mount.environment.map_or(1.0, |env| env.scale),
            root_font: mount
                .environment
                .map_or(16.0, |env| env.viewport.root_font_size),
            split: None,
            editor: text_editor_config(&node.tag),
            max_lines: None,
            truncate: false,
            selectable: false,
            sprite_fit: fret_render::TextureFit::Fill,
            transform: None,
            semantic_role: None,
            semantic_label: None,
            labelled_by: None,
            described_by: None,
            semantic_hidden: false,
            semantic_invalid: None,
            drag_properties: Default::default(),
            drag_preview: None,
            properties: (mount.capture_properties
                || node.host_container && node.host_slot.is_none())
            .then(Vec::new),
            motion: motion::Projection::default(),
            mod_usage: ModFrameUsage::default(),
            origin,
        }
    }

    fn bind(
        &mut self,
        bundle: &OmegaBundle,
        binding: Binding,
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut UiTree,
    ) -> Result<(), OmegaLoadError> {
        let name = bundle.string(binding.name).ok_or(rom::INVALID)?;
        if binding.taint != TAINT_PUBLIC || (name.starts_with('@') && name != "@split_scope:apply")
        {
            return Ok(());
        }
        if self.typography.pooled(bundle, binding, input, tree) && self.properties.is_none() {
            return Ok(());
        }
        let text_binding = matches!(name, "text" | "rich" | "rich_text" | "content" | "value")
            && !node.secret
            && tree.text_content(node.node).is_some();
        let Ok(result) = vm::evaluate(bundle, binding.dag, input, tree) else {
            if text_binding
                && tree
                    .text_content(node.node)
                    .is_some_and(|text| !text.as_str().is_empty())
            {
                tree.node_mut(node.node)
                    .map_err(tree_error)?
                    .set_text("")
                    .map_err(tree_error)?;
            }
            return Ok(());
        };
        let value = result.value();
        if let Some(properties) = &mut self.properties
            && !node.secret
            && input.layer.is_none()
            && !name.starts_with('@')
            && let Some(value) =
                super::events::host_value(value, &input.mount.record_fields, tree, 0)
        {
            let key = property_key(&node.tag, name);
            if let Some((_, current)) = properties.iter_mut().find(|(name, _)| name == &key) {
                *current = value;
            } else {
                properties.push((key, value));
            }
        }
        if let Some(layer) = input.layer {
            if let Some(&resources) = layer.dynamic.get(&binding.dag) {
                charge(
                    &mut self.mod_usage,
                    ModFrameUsage {
                        resources,
                        ..Default::default()
                    },
                );
            }
            if name == "backdrop_blur" {
                if let Some(radius) = self.pixels(value) {
                    let density = self.density.max(f32::MIN_POSITIVE);
                    let radius_dp = (radius / density).clamp(0.0, layer.summary.max_blur_radius_dp);
                    self.style.backdrop_blur = radius_dp * density;
                    self.mod_usage.blur_radius_dp = self.mod_usage.blur_radius_dp.max(radius_dp);
                    self.mod_usage.resources.offscreen_layers += u32::from(radius_dp > 0.0);
                }
                return Ok(());
            }
        }
        if text_binding {
            return paint::set_text(tree, node.node, bundle, value);
        }
        match name {
            "drag_preview" => self.drag_preview = input.handle(value),
            "draggable"
            | "drag_kind"
            | "drag_handle"
            | "drag_effect"
            | "drop_kinds"
            | "drop_zones"
            | "drop_allow_ui_descendant" => {
                let (key, value) = match name {
                    "drag_effect" => (
                        "drag-effect",
                        authored_name(value, &["move", "copy", "link"]).map(UiValue::from),
                    ),
                    "drop_zones" => (
                        "drop-zones",
                        authored_name(
                            value,
                            &[
                                "inside",
                                "horizontal",
                                "vertical",
                                "vertical_split",
                                "vertical_inset",
                            ],
                        )
                        .map(|name| UiValue::from(name.replace('_', "-"))),
                    ),
                    key => {
                        let key = match key {
                            "drag_kind" => "drag-kind",
                            "drag_handle" => "drag-handle",
                            "drop_kinds" => "drop-kinds",
                            "drop_allow_ui_descendant" => "drop-allow-ui-descendant",
                            _ => "draggable",
                        };
                        (
                            key,
                            super::events::host_value(value, &input.mount.record_fields, tree, 0),
                        )
                    }
                };
                self.drag_properties.retain(|(name, _)| name != key);
                if let Some(value) = value {
                    self.drag_properties.push((key.into(), value));
                }
            }
            "len" if node.tag == "spacer" => {
                let next = axis(&mut self.style, value, self.density);
                if spacer_horizontal(node.node, tree) {
                    self.style.w = next;
                } else {
                    self.style.h = next;
                }
            }
            "split_scope" | "@split_scope:apply" => self.split = self.split_config(value),
            "role" => {
                self.semantic_role = authored_name(value, SemanticsRole::AUTHORED_NAMES)
                    .and_then(SemanticsRole::from_name);
            }
            "a11y_label" | "aria_label" => {
                self.semantic_label = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            "a11y" => self.semantic_hidden = variant(value, "decorative"),
            "labelled_by" | "aria_labelled_by" => self.labelled_by = Some(input.handle(value)),
            "described_by" | "aria_described_by" => self.described_by = Some(input.handle(value)),
            "aria_hidden" => self.semantic_hidden = value.as_bool().unwrap_or(false),
            "aria_invalid" => self.semantic_invalid = value.as_bool(),
            "color" => {
                if let Some(color) = value.as_color() {
                    self.style.text_color = color;
                    self.typography
                        .overrides
                        .insert(fret_core::omega::OmegaNodeFlags::OVERRIDE_COLOR);
                }
            }
            "typography_boundary" => self.typography_reset = variant(value, "reset"),
            "text_outline" => {
                // Verified record members are in lexical key order.
                self.typography.stroke = (|| {
                    let mut width = self.pixels(value.field(1)?)?.max(0.0);
                    if input.layer.is_some() {
                        width = width.min(4.0 * self.density);
                    }
                    Some(fret_core::text::TextStroke {
                        width,
                        color: value.field(0)?.as_color()?,
                    })
                })();
            }
            "text_shadow" => {
                self.typography.shadow = (|| {
                    let mut offset = [self.pixels(value.field(2)?)?, self.pixels(value.field(3)?)?];
                    if input.layer.is_some() {
                        offset = offset.map(|n| n.clamp(-8.0 * self.density, 8.0 * self.density));
                    }
                    Some(fret_core::text::TextShadow {
                        offset,
                        color: value.field(1)?.as_color()?,
                    })
                })();
            }
            "cursor" => {
                self.style.cursor = authored_name(value, fret_core::CursorIcon::AUTHORED_NAMES)
                    .and_then(fret_core::CursorIcon::from_name);
            }
            "max_lines" => {
                self.max_lines = value
                    .as_i64()
                    .and_then(|n| u16::try_from(n).ok())
                    .and_then(std::num::NonZeroU16::new)
            }
            "truncate" => {
                self.truncate = value.as_bool().unwrap_or(false) || variant(value, "ellipsis")
            }
            "selectable" => {
                self.selectable = value.as_bool().unwrap_or(false);
            }
            "x" | "y" | "rotate" | "scale" | "scale_x" | "scale_y" | "pivot" => {
                motion::project_transform(
                    &mut self.transform,
                    name,
                    value,
                    input.motion_units(),
                    input.layer.is_some(),
                );
            }
            "src" | "image" | "icon" => {
                let kind = if name == "icon" { 1 } else { 2 };
                let asset = value
                    .as_asset()
                    .and_then(|id| bundle.asset(id))
                    .filter(|asset| asset.kind == kind);
                let kind = asset
                    .and_then(|asset| input.mount.textures.get(&asset.digest).copied())
                    .map_or(NodeKind::Box, paint::sprite);
                if tree.kind(node.node) != Some(&kind) {
                    tree.node_mut(node.node)
                        .map_err(tree_error)?
                        .set_kind(kind)
                        .map_err(tree_error)?;
                }
            }
            "fit" => {
                use fret_render::TextureFit as Fit;
                self.sprite_fit =
                    enum_value(value, &[("contain", Fit::Contain), ("cover", Fit::Cover)])
                        .unwrap_or_default();
            }
            "id" if node.tag == "render_slot" => {
                if let Some(id) = value.as_i64().and_then(|id| u32::try_from(id).ok()) {
                    let kind = NodeKind::RenderSlot { id };
                    if tree.kind(node.node) != Some(&kind) {
                        tree.node_mut(node.node)
                            .map_err(tree_error)?
                            .set_kind(kind)
                            .map_err(tree_error)?;
                    }
                }
            }
            _ => {
                if binding.pool != 5 {
                    self.typography.evaluated(name, value, bundle, input, tree);
                }
                project_layout_and_paint(
                    &mut self.style,
                    name,
                    value,
                    self.density,
                    self.root_font,
                );
                if let Some(config) = &mut self.editor {
                    project_editor_config(config, name, value);
                }
            }
        }
        Ok(())
    }

    fn skin_value(
        &mut self,
        value: vm::ValueRef<'_>,
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut UiTree,
    ) -> Result<(), OmegaLoadError> {
        if let Some(id) = value.as_u64().and_then(|id| u32::try_from(id).ok()) {
            return self.skin(id, &[], input, node, tree, 0);
        }
        let Some(count) = value.len().filter(|n| *n <= 129) else {
            return Ok(());
        };
        if let Some(id) = value
            .field(0)
            .and_then(|v| v.as_u64())
            .and_then(|id| u32::try_from(id).ok())
        {
            let mut params = smallvec::SmallVec::<[(usize, UiValue); 8]>::new();
            if count % 2 == 0 {
                return Err(rom::INVALID.into());
            }
            for i in (1..count).step_by(2) {
                let index = value
                    .field(i)
                    .and_then(|v| v.as_u64())
                    .and_then(|id| usize::try_from(id).ok())
                    .ok_or(rom::INVALID)?;
                let value = value
                    .field(i + 1)
                    .and_then(|v| v.to_owned_value(tree, false).ok())
                    .ok_or(rom::INVALID)?;
                params.push((index, value));
            }
            return self.skin(id, &params, input, node, tree, 0);
        }
        for i in 0..count {
            if let Some(choice) = value
                .field(i)
                .filter(|choice| choice.len().is_none_or(|n| n < count))
            {
                self.skin_value(choice, input, node, tree)?;
            }
        }
        Ok(())
    }

    fn skin(
        &mut self,
        id: u32,
        values: &[(usize, UiValue)],
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut UiTree,
        depth: usize,
    ) -> Result<(), OmegaLoadError> {
        if depth >= 64 {
            return Err(QUOTA.into());
        }
        let bundle = &input.mount.bundle;
        let Some(skin) = input.mount.rom.skins.get(&id) else {
            return Err(rom::INVALID.into());
        };
        let owner = input
            .mount
            .rom
            .owners
            .get(&skin.owner)
            .ok_or(rom::INVALID)?;
        let mut params = smallvec::SmallVec::<[(u16, UiValue); 8]>::new();
        for (index, parameter) in skin.parameters.iter().enumerate() {
            let slot = parameter.slot;
            let defaults = owner
                .records
                .iter()
                .filter(|record| record.tag == rom::SKIN_PARAM)
                .flat_map(|record| owner.refs(record));
            let value = if let Some((_, value)) = values.iter().find(|(i, _)| *i == index) {
                Some(value.clone())
            } else if let Some(default) =
                defaults.filter(|binding| binding.slot == Some(slot)).last()
            {
                let mut defaults = *input;
                defaults.skin_params = Some(&params);
                vm::evaluate(bundle, default.dag, &defaults, tree)
                    .ok()
                    .and_then(|v| v.value().to_owned_value(tree, false).ok())
            } else {
                None
            };
            if let Some(value) = value {
                params.push((slot, value));
            }
        }
        let mut scope = *input;
        scope.skin_params = Some(&params);
        let Some(row) = skin.row(&params, scope.pseudo) else {
            return Ok(());
        };
        scope.skin_guards = Some(row);
        self.apply_body(owner, 0, &scope, node, tree, depth + 1)
    }

    fn apply_body(
        &mut self,
        owner: &rom::Owner,
        parent: usize,
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut UiTree,
        depth: usize,
    ) -> Result<(), OmegaLoadError> {
        if depth >= 128 {
            return Err(QUOTA.into());
        }
        let bundle = input
            .layer
            .map_or(&input.mount.bundle, |layer| &layer.bundle);
        for (index, record) in owner.children(parent) {
            match record.tag {
                rom::PROPERTY => {
                    for binding in owner.refs(record) {
                        self.bind(bundle, binding, input, node, tree)?;
                    }
                }
                rom::DIRECTIVE => {
                    for (index, record) in owner.children(index) {
                        if record.tag == rom::DIRECTIVE_ATTACHMENT {
                            self.motion.collect(owner, index, input, node, tree)?;
                        }
                    }
                }
                rom::SKIN_BODY | rom::SKIN_LEAF_BODY => {
                    self.apply_body(owner, index, input, node, tree, depth + 1)?
                }
                rom::WHEN => {
                    let Some(&dag) = owner.payload(record).first() else {
                        continue;
                    };
                    let selected = match input.skin_guards.map(|row| row.get(&dag).copied()) {
                        Some(None) => false,
                        Some(Some(false)) => true,
                        _ => {
                            vm::evaluate(bundle, dag, input, tree)
                                .ok()
                                .and_then(|r| r.value().as_bool())
                                == Some(true)
                        }
                    };
                    if selected {
                        self.apply_body(owner, index, input, node, tree, depth + 1)?;
                    }
                }
                rom::SKIN_SPREAD if input.layer.is_none() => {
                    let &[id] = owner.payload(record) else {
                        return Err(rom::INVALID.into());
                    };
                    let mut values = smallvec::SmallVec::<[(usize, UiValue); 8]>::new();
                    for binding in owner.children(index).flat_map(|(_, arg)| owner.refs(arg)) {
                        if let Some(slot) = binding.slot
                            && let Some(value) = owned(bundle, binding, input, tree)
                        {
                            values.push((usize::from(slot), value));
                        }
                    }
                    self.skin(id, &values, input, node, tree, depth + 1)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn split_config(&self, value: vm::ValueRef<'_>) -> Option<fret_core::omega::SplitScopeConfig> {
        // Anonymous record members are serialized in lexical key order.
        // The usual scope literal contains `max`, `min`, and `ratio`.
        let count = value.len()?;
        let ratio = number(value.field(count.checked_sub(1)?)?)?;
        let (max, min, min_field, leaf_min) = match count {
            1 => (f32::MAX, 0.0, 0.0, 0.0),
            3 => (
                self.pixels(value.field(0)?)?,
                self.pixels(value.field(1)?)?,
                0.0,
                0.0,
            ),
            5 => (
                self.pixels(value.field(1)?)?,
                self.pixels(value.field(2)?)?,
                self.pixels(value.field(3)?)?,
                self.pixels(value.field(0)?)?,
            ),
            _ => return None,
        };
        Some(fret_core::omega::SplitScopeConfig {
            ratio,
            min_split: min,
            max_split: max,
            min_field,
            leaf_min,
        })
    }

    fn pixels(&self, value: vm::ValueRef<'_>) -> Option<f32> {
        match value.as_length()?.to_core(self.density)? {
            Length::Px(n) => Some(n),
            Length::Rem(n) => Some(n * self.root_font),
            _ => None,
        }
    }

    fn publish(
        mut self,
        retained: &Retained,
        visible: bool,
        deferred: bool,
        tree: &mut UiTree,
    ) -> Result<Published, OmegaLoadError> {
        use fret_core::behaviors::{Curve, MotionProperty, TransitionSpec};

        if self.selectable {
            if self.style.pointer_filter == fret_core::PointerFilter::IgnoreSelf {
                self.style.pointer_filter = fret_core::PointerFilter::Pass;
            }
            if self.style.focus_mode == fret_core::FocusMode::None {
                self.style.focus_mode = fret_core::FocusMode::Click;
            }
        }
        self.motion
            .complete(&self.style, self.transform.unwrap_or_default())?;
        let node = retained.node;
        let empty = Effects::default();
        let old = retained
            .motion
            .as_deref()
            .map_or(&empty, |motion| &motion.effects);
        let motion = &mut self.motion.effects;
        let gradient = self
            .style
            .decoration
            .as_ref()
            .is_some_and(|decoration| decoration.gradient.is_some());
        if retained.gradient || gradient {
            motion.transition(
                MotionProperty::Background,
                TransitionSpec {
                    duration: 0.0,
                    curve: Curve::Linear,
                },
            );
        }
        motion.finish();
        let origin = self.origin;
        motion.remove_replaced_animations(tree, node, old, origin);
        if retained.visible {
            motion.set_transitions(tree, node, old);
        } else {
            empty.set_transitions(tree, node, old);
        }
        let split_lead = self.style.w == Some(fret_core::layout::AxisSizing::SplitLead);
        let mut target = tree.node_mut(node).map_err(tree_error)?;
        target.set_style(self.style).map_err(tree_error)?;
        if retained.transform || self.transform.is_some() {
            target
                .set_transform(self.transform.unwrap_or_default())
                .map_err(tree_error)?;
        }
        tree.set_split_scope(node, self.split).map_err(tree_error)?;
        tree.set_split_lead(node, split_lead).map_err(tree_error)?;
        tree.project_node_typography(node, self.typography.metrics, self.typography.overrides);
        tree.set_node_typography_reset(node, self.typography_reset);
        tree.set_node_text_paints(node, self.typography.stroke, self.typography.shadow);
        let _ = tree.set_sprite_fit(node, self.sprite_fit);
        if let Some(config) = self.editor {
            tree.set_text_input(node, Some(config));
        }
        if tree.text_content(node).is_some() {
            tree.set_text_selectable(node, self.selectable);
        }
        tree.set_aria_hidden(node, self.semantic_hidden);
        if self.semantic_role.is_some()
            || self.semantic_label.is_some()
            || self.semantic_invalid.is_some()
            || self.labelled_by.is_some()
            || self.described_by.is_some()
        {
            let mut semantics = tree.authored_semantics(node).cloned().unwrap_or_default();
            if let Some(role) = self.semantic_role {
                semantics.role = role;
            }
            if let Some(label) = self.semantic_label {
                semantics.label = label;
            }
            if let Some(invalid) = self.semantic_invalid {
                semantics.flags.set(SemanticsFlags::INVALID, invalid);
            }
            if let Some(label) = self.labelled_by {
                semantics.labelled_by = label;
            }
            if let Some(description) = self.described_by {
                semantics.described_by = description;
            }
            tree.node_mut(node)
                .map_err(tree_error)?
                .set_semantics(Some(semantics))
                .map_err(tree_error)?;
        }
        if self.max_lines.is_some() || self.truncate || tree.node_text_leaf_payload(node).is_some()
        {
            let text = fret_core::omega::TextLeafPayload {
                max_lines: self.max_lines,
                truncate: self.truncate,
                ..Default::default()
            };
            tree.set_node_text_leaf_options(node, text);
        }
        if !retained.visible {
            motion.set_transitions(tree, node, &empty);
        }
        if motion.exit != old.exit {
            tree.set_exit_animation(node, motion.exit.clone());
        }
        motion.play_animations(
            tree,
            node,
            retained.visible.then_some(old),
            deferred,
            origin,
        );
        Ok(Published {
            visible,
            transform: self.transform.is_some(),
            gradient,
            motion: self.motion,
            drag: if visible {
                DragConfig::from_properties(&self.drag_properties, |_| self.drag_preview)
            } else {
                DragConfig::default()
            },
            properties: if visible {
                self.properties.unwrap_or_default()
            } else {
                Vec::new()
            },
        })
    }
}

fn spacer_horizontal(node: NodeId, tree: &UiTree) -> bool {
    use fret_core::layout::{ContainerTopology, LayoutAxis};
    tree.parent(node)
        .and_then(|parent| tree.style(parent))
        .is_some_and(|style| match style.topology {
            Some(ContainerTopology::Col) => false,
            Some(ContainerTopology::Flow) => style.flow_axis == LayoutAxis::X,
            _ => true,
        })
}

pub(super) fn validate_override(
    bundle: &OmegaBundle,
    entry: &rom::Override,
    profile: &MountProfile,
) -> Result<(), OmegaLoadError> {
    for record in &entry.owner.records {
        if record.tag == rom::DIRECTIVE_ATTACHMENT {
            let name = bundle.string(record.symbol).ok_or(rom::INVALID)?;
            if !matches!(name, "transition" | "animation") || entry.caps & 32 == 0 {
                return Err(fret_loader::LoadError::ModPolicyOrBoundsViolation.into());
            }
        }
        if record.tag != rom::PROPERTY {
            continue;
        }
        for binding in entry.owner.refs(record) {
            let property = bundle.string(binding.name).ok_or(rom::INVALID)?;
            let need = match property {
                "bg" | "opacity" | "radius" | "border_color" => 2,
                "color" | "text_style" | "font_size" | "font_weight" | "line_height"
                | "letter_spacing" | "font_family" => 8,
                "backdrop_blur" => 4,
                "x" | "y" | "rotate" | "scale" | "scale_x" | "scale_y" | "pivot" => 16,
                _ => return Err(fret_loader::LoadError::ModPolicyOrBoundsViolation.into()),
            };
            if binding.taint != TAINT_PUBLIC
                || entry.caps & need == 0
                || (property == "backdrop_blur" && profile.max_mod_blur_radius_dp == 0.0)
            {
                return Err(mount_error(
                    "W602",
                    "override property lacks its required capability",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn variant(value: vm::ValueRef<'_>, name: &str) -> bool {
    value.as_u64() == Some(blake3_64(name.as_bytes()))
}

fn authored_name(value: vm::ValueRef<'_>, names: &'static [&'static str]) -> Option<&'static str> {
    let discriminator = value.as_u64()?;
    names.iter().copied().find(|name| {
        let mut hash = fret_loader::Blake3Hasher::new();
        for (index, segment) in name.split('-').enumerate() {
            if index != 0 {
                hash.update(b"_");
            }
            hash.update(segment.as_bytes());
        }
        let [a, b, c, d, e, f, g, h, ..] = hash.finalize();
        discriminator == u64::from_le_bytes([a, b, c, d, e, f, g, h])
    })
}

pub(super) fn number(value: vm::ValueRef<'_>) -> Option<f32> {
    let n = value
        .as_f64()
        .or_else(|| value.as_i64().map(|n| n as f64))? as f32;
    n.is_finite().then_some(n)
}

fn computed_length(style: &mut NodeStyle, value: vm::LengthValue, density: f32) -> Option<Length> {
    use std::fmt::Write as _;
    use vm::LengthUnit as U;
    if let Some(length) = value.to_core(density) {
        return Some(length);
    }
    let mut text = String::from("calc(0px");
    for (unit, n) in value.terms() {
        let (suffix, n) = match unit {
            U::Px => ("px", n),
            U::Dp => ("px", n * density),
            U::Rem => ("rem", n),
            U::Percent => ("%", n),
            U::Vw => ("vw", n),
            U::Vh => ("vh", n),
            U::Vmin => ("vmin", n),
            U::Vmax => ("vmax", n),
        };
        if !n.is_finite() {
            return None;
        }
        write!(
            &mut text,
            " {} {}{suffix}",
            if n < 0.0 { '-' } else { '+' },
            n.abs()
        )
        .ok()?;
    }
    text.push(')');
    style.calc_length(&text)
}

pub(super) fn project_layout_and_paint(
    style: &mut NodeStyle,
    name: &str,
    value: vm::ValueRef<'_>,
    density: f32,
    _root_font: f32,
) {
    let length = |value: vm::ValueRef<'_>| value.as_length()?.to_core(density);
    match name {
        "w" | "h" | "size" => {
            let next = axis(style, value, density);
            if name != "h" {
                style.w = next;
            }
            if name != "w" {
                style.h = next;
            }
        }
        "display" => {
            style.display_mode = if variant(value, "none") {
                DisplayMode::None
            } else if variant(value, "contents") {
                DisplayMode::Contents
            } else {
                DisplayMode::Auto
            }
        }
        "dir" if style.topology != Some(ContainerTopology::Flow) => {}
        "direction" => {
            style.direction = if variant(value, "rtl") {
                LayoutDirection::Rtl
            } else if variant(value, "ltr") {
                LayoutDirection::Ltr
            } else {
                LayoutDirection::Inherit
            }
        }
        "aspect_ratio" => style.aspect_ratio = number(value).filter(|&n| n > 0.0),
        "gap" => {
            if let Some(gap) = length(value) {
                style.gap = gap;
            }
        }
        "row_gap" | "gap_y" => style.row_gap = length(value),
        "column_gap" | "gap_x" => style.column_gap = length(value),
        "offset_x" | "offset_y" => {
            let value = value
                .as_length()
                .and_then(|length| computed_length(style, length, density));
            if name == "offset_x" {
                style.offset_x = value;
            } else {
                style.offset_y = value;
            }
        }
        "padding" | "pad" | "margin" | "inset" => {
            let edges = if let Some(extent) = length(value) {
                EdgeInsets::all(extent)
            } else {
                let mut edges = EdgeInsets::ZERO;
                let mut sides = [
                    &mut edges.start,
                    &mut edges.end,
                    &mut edges.top,
                    &mut edges.bottom,
                ];
                for (i, side) in sides.iter_mut().enumerate() {
                    if let Some(n) = value.field(i).and_then(length) {
                        **side = n;
                    }
                }
                edges
            };
            match name {
                "padding" | "pad" => style.padding = edges,
                "margin" => style.margin = edges,
                _ => style.inset = edges,
            }
        }
        "pad_x" | "pad_y" | "pad_start" | "pad_end" | "pad_top" | "pad_bottom" | "margin_x"
        | "margin_y" | "margin_start" | "margin_end" | "margin_top" | "margin_bottom"
        | "inset_start" | "inset_end" | "inset_top" | "inset_bottom" => {
            let Some(length) = length(value) else {
                return;
            };
            let Some((property, axis)) = name.rsplit_once('_') else {
                return;
            };
            let edges = match property {
                "pad" => &mut style.padding,
                "margin" => &mut style.margin,
                _ => &mut style.inset,
            };
            match axis {
                "x" => {
                    edges.start = length;
                    edges.end = length;
                }
                "y" => {
                    edges.top = length;
                    edges.bottom = length;
                }
                "start" => edges.start = length,
                "end" => edges.end = length,
                "top" => edges.top = length,
                "bottom" => edges.bottom = length,
                _ => {}
            }
        }
        "dir" | "axis" if style.topology == Some(ContainerTopology::Flow) => {
            style.flow_axis =
                if variant(value, "col") || variant(value, "y") || variant(value, "column") {
                    fret_core::layout::LayoutAxis::Y
                } else {
                    fret_core::layout::LayoutAxis::X
                };
        }
        "axis" => match (variant(value, "x"), variant(value, "both")) {
            (true, _) => {
                style.topology = Some(ContainerTopology::Row);
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Visible;
            }
            (_, true) => {
                style.topology = Some(ContainerTopology::Grid);
                style.overflow_x = Overflow::Scroll;
                style.overflow_y = Overflow::Scroll;
            }
            _ => {
                style.topology = Some(ContainerTopology::Col);
                style.overflow_x = Overflow::Visible;
                style.overflow_y = Overflow::Scroll;
            }
        },
        "overscroll" => {
            style.overscroll_behavior = if variant(value, "propagate") {
                fret_core::layout::OverscrollBehavior::Auto
            } else {
                fret_core::layout::OverscrollBehavior::Contain
            }
        }
        "wrap" => {
            style.flex_wrap = if value.as_bool() == Some(true) {
                fret_core::layout::FlexWrap::Wrap
            } else {
                fret_core::layout::FlexWrap::NoWrap
            }
        }
        "cols" | "rows" => {
            if let Some(tracks) = grid_tracks(value, density) {
                if name == "cols" {
                    style.grid_template_columns = tracks;
                } else {
                    style.grid_template_rows = tracks;
                }
            }
        }
        "align" => style.align_items = align_items(value),
        "align_x" | "align_y" => align_axis(style, name == "align_x", value),
        "distribute" => style.justify_content = distribute(value),
        "cross_stretch" => {
            if value.as_bool() == Some(true) {
                style.align_items = fret_core::layout::AlignItems::STRETCH;
            }
        }
        "self_align_x" => style.justify_self = self_alignment(value),
        "self_align_y" | "self_cross_align" | "self_align" => {
            style.align_self = self_alignment(value)
        }
        "anchor" => apply_anchor(style, value),
        "grid_col" | "grid_row" | "col_span" | "row_span" => {
            use fret_core::layout::{GridPlacement, Line};
            let Some(n) = value.as_i64().filter(|n| (1..=64).contains(n)) else {
                return;
            };
            let target = if matches!(name, "grid_col" | "col_span") {
                &mut style.grid_column
            } else {
                &mut style.grid_row
            };
            let placement = target.get_or_insert_with(Line::default);
            if name.ends_with("span") {
                placement.end = GridPlacement::Span(n as u16);
            } else {
                placement.start = GridPlacement::Line(n as i16);
            }
        }
        "overflow" | "overflow_x" | "overflow_y" => {
            let overflow = enum_value(
                value,
                &[
                    ("visible", Overflow::Visible),
                    ("clip", Overflow::Clip),
                    ("scroll", Overflow::Scroll),
                    ("auto", Overflow::Auto),
                ],
            )
            .unwrap_or(Overflow::Visible);
            if name != "overflow_y" {
                style.overflow_x = overflow;
            }
            if name != "overflow_x" {
                style.overflow_y = overflow;
            }
        }
        "visible" if value.as_bool() == Some(false) => style.display_mode = DisplayMode::None,
        "hit" => {
            use fret_core::PointerFilter as P;
            style.pointer_filter = enum_value(
                value,
                &[
                    ("opaque", P::Stop),
                    ("force", P::Stop),
                    ("passthrough", P::IgnoreSelf),
                    ("none", P::IgnoreTree),
                ],
            )
            .unwrap_or(style.pointer_filter);
        }
        "stop_propagation" => style.stop_propagation = value.as_bool().unwrap_or_default(),
        "bg" => paint::background(style, value),
        "color" => {
            if let Some(color) = value.as_color() {
                style.text_color = color;
            }
        }
        "tint" => {
            if let Some(color) = value.as_color() {
                style.tint = color;
            }
        }
        "border_color" => {
            if let Some(color) = value.as_color() {
                style.border_color = color;
            }
        }
        "border_width" => {
            if let Some(Length::Px(n)) = length(value) {
                style.border_width = n.max(0.0);
            }
        }
        "border_left_width" | "border_right_width" | "border_top_width" | "border_bottom_width" => {
            let index = match name {
                "border_left_width" => 0,
                "border_right_width" => 1,
                "border_top_width" => 2,
                _ => 3,
            };
            if let Some(Length::Px(n)) = length(value) {
                style.border_width_overrides[index] = Some(n.max(0.0));
            }
        }
        "border_start_width" | "border_end_width" => {
            if let Some(Length::Px(n)) = length(value) {
                style.border_inline_widths[usize::from(name == "border_end_width")] =
                    Some(n.max(0.0));
            }
        }
        "opacity" => {
            if let Some(n) = number(value) {
                style.opacity = n.clamp(0.0, 1.0);
            }
        }
        "radius" => {
            if let Some(Length::Px(n)) = length(value) {
                style.corners = fret_render::Corners::all(n.max(0.0));
            }
        }
        "radius_top_start" | "radius_top_end" | "radius_bottom_end" | "radius_bottom_start" => {
            let index = match name {
                "radius_top_start" => 0,
                "radius_top_end" => 1,
                "radius_bottom_end" => 2,
                _ => 3,
            };
            if let Some(Length::Px(n)) = length(value) {
                style.logical_corners[index] = Some(n.max(0.0));
            }
        }
        "blend_mode" => {
            use fret_render::BlendMode as Blend;
            style.blend_mode = enum_value(
                value,
                &[
                    ("multiply", Blend::Multiply),
                    ("screen", Blend::Screen),
                    ("additive", Blend::Additive),
                    ("darken", Blend::Darken),
                    ("lighten", Blend::Lighten),
                    ("subtract", Blend::Subtract),
                    ("dst_in", Blend::DstIn),
                ],
            )
            .unwrap_or_default();
        }
        "isolation" => {
            style.isolation = if variant(value, "isolate") {
                fret_render::Isolation::Isolate
            } else {
                fret_render::Isolation::Auto
            };
        }
        "backdrop_blur" => {
            if let Some(Length::Px(n)) = length(value) {
                style.backdrop_blur = n.max(0.0);
            }
        }
        _ => {}
    }
}

fn align_items(value: vm::ValueRef<'_>) -> fret_core::layout::AlignItems {
    use fret_core::layout::AlignItems as A;
    enum_value(
        value,
        &[
            ("start", A::START),
            ("end", A::END),
            ("center", A::CENTER),
            ("stretch", A::STRETCH),
            ("baseline", A::BASELINE),
        ],
    )
    .unwrap_or(A::START)
}

fn self_alignment(value: vm::ValueRef<'_>) -> Option<fret_core::layout::AlignSelf> {
    use fret_core::layout::AlignSelf as A;
    enum_value(
        value,
        &[
            ("start", A::START),
            ("end", A::END),
            ("center", A::CENTER),
            ("stretch", A::STRETCH),
            ("baseline", A::BASELINE),
        ],
    )
}

fn distribute(value: vm::ValueRef<'_>) -> fret_core::layout::JustifyContent {
    use fret_core::layout::JustifyContent as J;
    enum_value(
        value,
        &[
            ("start", J::START),
            ("end", J::END),
            ("center", J::CENTER),
            ("space_between", J::SPACE_BETWEEN),
            ("space_around", J::SPACE_AROUND),
            ("space_evenly", J::SPACE_EVENLY),
        ],
    )
    .unwrap_or(J::START)
}

fn align_axis(style: &mut NodeStyle, inline: bool, value: vm::ValueRef<'_>) {
    use fret_core::layout::{ContainerTopology as T, LayoutAxis};
    let main = match style.topology {
        Some(T::Row) => Some(true),
        Some(T::Col) => Some(false),
        Some(T::Flow) => Some(style.flow_axis == LayoutAxis::X),
        _ => None,
    };
    if main == Some(inline) {
        style.justify_content = distribute(value);
    } else if main.is_none() && inline {
        style.justify_items = self_alignment(value);
    } else {
        style.align_items = align_items(value);
    }
}

fn apply_anchor(style: &mut NodeStyle, value: vm::ValueRef<'_>) {
    use fret_core::layout::AlignSelf as A;
    let Some(hash) = value.as_u64() else {
        return;
    };
    let (inline, block) = [
        ("top_start", A::START, A::START),
        ("top", A::CENTER, A::START),
        ("top_end", A::END, A::START),
        ("start", A::START, A::CENTER),
        ("center", A::CENTER, A::CENTER),
        ("end", A::END, A::CENTER),
        ("bottom_start", A::START, A::END),
        ("bottom", A::CENTER, A::END),
        ("bottom_center", A::CENTER, A::END),
        ("bottom_end", A::END, A::END),
        ("fill", A::STRETCH, A::STRETCH),
    ]
    .into_iter()
    .find_map(|(name, x, y)| (blake3_64(name.as_bytes()) == hash).then_some((x, y)))
    .unwrap_or((A::START, A::START));
    style.justify_self = Some(inline);
    style.align_self = Some(block);
}

fn enum_value<T: Copy>(value: vm::ValueRef<'_>, variants: &[(&str, T)]) -> Option<T> {
    let hash = value.as_u64()?;
    variants
        .iter()
        .find_map(|&(name, value)| (hash == blake3_64(name.as_bytes())).then_some(value))
}

fn axis(
    style: &mut NodeStyle,
    value: vm::ValueRef<'_>,
    density: f32,
) -> Option<fret_core::layout::AxisSizing> {
    use fret_core::layout::AxisSizing as A;
    use vm::{SizeAtom as S, SizeValue};
    let mut size = |length| match computed_length(style, length, density)? {
        Length::Percent(n) => Some(A::Percent(n)),
        calc @ Length::Calc(_) => Some(A::Calc(calc)),
        length => Some(A::Fixed(length)),
    };
    if let Some(length) = value.as_length() {
        return size(length);
    }
    match value.as_size()? {
        SizeValue::Simple(atom) => match atom {
            S::Auto => Some(A::Auto),
            S::Fit => Some(A::Fit),
            S::Fr(n) => Some(A::Fr(n)),
            S::SplitLead => Some(A::SplitLead),
            S::Length(length) => size(length),
            S::FlexFit(n) => Some(A::FlexFit(n)),
            S::Unbounded => None,
        },
        SizeValue::Clamp {
            min,
            preferred,
            max,
        } => {
            let mut length = |v| match v {
                S::Length(length) => computed_length(style, length, density),
                _ => None,
            };
            let min = length(min)?;
            match preferred {
                S::Fr(fr) => Some(A::ClampFr {
                    min,
                    fr,
                    max: length(max),
                }),
                S::Fit => Some(A::BoundedFit {
                    min,
                    max: length(max),
                }),
                _ => Some(A::ClampLength {
                    min,
                    pref: length(preferred)?,
                    max: length(max)?,
                }),
            }
        }
    }
}

fn grid_tracks(value: vm::ValueRef<'_>, density: f32) -> Option<Vec<fret_core::layout::GridTrack>> {
    use fret_core::layout::{GridMax, GridMin, GridTrack, TrackSize};
    use vm::TrackBreadth as B;
    let count = value.len()?;
    if count > 64 {
        return None;
    }
    let mut tracks = Vec::with_capacity(count);
    for i in 0..count {
        let vm::TrackValue { min, max, repeat } = value.field(i)?.as_track()?;
        if tracks.len() + usize::from(repeat) > 64 {
            return None;
        }
        let min = match min {
            B::Auto => GridMin::Length(Length::Auto),
            B::Fit => GridMin::MinContent,
            B::Length(v) => GridMin::Length(v.to_core(density)?),
            _ => return None,
        };
        let max = match max {
            B::Auto => GridMax::Length(Length::Auto),
            B::Fit => GridMax::MaxContent,
            B::Length(v) => GridMax::Length(v.to_core(density)?),
            B::Fraction(n) => GridMax::Fraction(n),
            B::FitContent(v) => GridMax::FitContent(v.to_core(density)?),
        };
        tracks.extend(std::iter::repeat_n(
            GridTrack::Single(TrackSize { min, max }),
            usize::from(repeat),
        ));
    }
    Some(tracks)
}
