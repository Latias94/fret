//! Projection of verified expression results into the retained presentation.

mod computed;
mod media;
mod pass;
mod props;
mod text_reveal;

use fret_core::{
    Direction, ModFrameUsage, NodeId, NodeStyle, PseudoState, Transform2d, UiTree,
    layout::LayoutDirection,
    semantics::{AriaCurrent, Orientation, SemanticsRole, SortDirection},
    text::TextEditConfig,
};
use fret_loader::{
    EXTERN_FLAG_CONTAINS_SECRET, EXTERN_FLAG_IS_OUTER_SECRET, NULLABLE_TYPE_BIT, NominalTypeKind,
    OP_CONST_SCALAR, OP_IS_PROVIDED, OP_LOAD_CONTAINER, OP_LOAD_CONTEXT, OP_LOAD_EXTERN,
    OP_LOAD_I18N, OP_LOAD_PARAM, OP_LOAD_PSEUDO_STATE, OP_LOAD_STATE, OP_LOAD_TOKEN,
    TAINT_CONTAINS_SECRET, TAINT_OUTER_SECRET, TAINT_PUBLIC, TY_NULL_LITERAL, TY_U64_ID, blake3_64,
};

use crate::{PathPrivacy, UiValue};

use self::{computed::ComputedLengths, media::MediaProjection, text_reveal::TextReveal};
use super::{
    Binding, BundleError, DataStore, FretBundle, ModLayer, MountedBundle, Retained,
    inspection::{ControlProperty, PropertyReads, PropertySample, StyleOrigin},
    material, motion, pools, rom, typography, vm,
};

pub(super) use computed::{ComputedStyles, PixelUnits};
pub(super) use pass::PreparedNode;
pub(super) use props::{
    container_layout, enum_value, is_query_layout, node_key, number, primitive, property_key,
    property_matches, text_editor_config, validate_override, variant,
};

#[derive(Clone, Copy)]
pub(super) struct Image<'a> {
    pub(super) bundle: &'a FretBundle,
    pub(super) rom: &'a rom::Templates,
    pub(super) pools: &'a pools::Pools,
}

#[derive(Clone, Copy)]
pub(super) struct Inputs<'a> {
    pub(super) mount: &'a MountedBundle,
    image: Image<'a>,
    store: &'a DataStore,
    instance: Option<usize>,
    node: Option<usize>,
    pub(super) layer: Option<&'a ModLayer>,
    pseudo: u16,
    rtl: bool,
    environment: Option<crate::SurfaceEnvironment>,
    reduced_motion: bool,
    probe: Option<&'a super::ports::ProbeValues>,
    skin_params: Option<&'a [(u16, UiValue)]>,
    skin: Option<&'a rom::Skin>,
    container: [Option<f32>; 2],
    container_units: bool,
    override_guards: Option<&'a std::collections::BTreeMap<u32, rom::OverrideGuard>>,
}

pub(super) fn layout_direction(tree: &UiTree, node: NodeId) -> Direction {
    use LayoutDirection::{Inherit, Ltr, Rtl};
    let surface = tree.interaction_root(node);
    if tree
        .local_bounds(surface)
        .is_some_and(|rect| rect.width > 0.0 || rect.height > 0.0)
    {
        return tree.resolved_layout_direction(node);
    }
    std::iter::successors(Some(node), |&node| tree.parent(node))
        .find_map(|node| match tree.authored_layout_direction(node)? {
            Ltr => Some(Direction::Ltr),
            Rtl => Some(Direction::Rtl),
            Inherit => None,
        })
        .unwrap_or_else(|| tree.root_direction())
}

impl<'a> Inputs<'a> {
    pub(super) fn app(
        mount: &'a MountedBundle,
        store: &'a DataStore,
        instance: Option<usize>,
        node: Option<usize>,
        tree: Option<&UiTree>,
    ) -> Self {
        let retained = node.and_then(|index| mount.nodes.get(index));
        let rtl = tree.is_some_and(|tree| {
            layout_direction(tree, retained.map_or(mount.root, |node| node.node)).is_rtl()
        });
        let pseudo = tree.zip(retained).map_or(0, |(tree, retained)| {
            projected_pseudo(mount, tree, retained, false)
        });
        let reduced_motion = tree.is_some_and(UiTree::reduced_motion);
        Self {
            mount,
            image: mount.style_image(),
            store,
            instance,
            node,
            layer: None,
            pseudo,
            rtl,
            environment: mount.environment,
            reduced_motion,
            probe: None,
            skin_params: None,
            skin: None,
            container_units: false,
            override_guards: None,
            container: node
                .zip(retained)
                .zip(tree)
                .map_or([None; 2], |((index, node), tree)| {
                    mount.queries.extents(index, node.identity, tree)
                }),
        }
    }

    pub(super) fn with_structure_inputs(
        mut self,
        environment: Option<crate::SurfaceEnvironment>,
        probe: Option<&'a super::ports::ProbeValues>,
    ) -> Self {
        self.environment = environment;
        self.probe = probe;
        self
    }

    fn with_mod(mut self, layer: &'a ModLayer) -> Self {
        self.layer = Some(layer);
        self
    }

    pub(super) fn image(&self) -> (&'a FretBundle, &'a rom::Templates) {
        self.layer
            .map_or((self.image.bundle, self.image.rom), |layer| {
                (&layer.bundle, &layer.rom)
            })
    }

    pub(super) fn store(&self) -> &'a DataStore {
        self.store
    }

    fn handle(&self, value: vm::ValueRef<'_>) -> Option<NodeId> {
        self.mount.scoped_handle(self.instance?, value.as_u64()?)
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
    ) -> Option<(pools::Token, &'a FretBundle, &'a pools::Pools)> {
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
                    .image
                    .pools
                    .themes
                    .get(&name)
                    .filter(|theme| theme.schema == schema)
                    .and_then(|theme| theme.values.get(&slot))
                {
                    return Some((*value, self.image.bundle, self.image.pools));
                }
            }
            index = node.theme_parent;
        }
        for name in self.mount.inherited_row_themes.iter().rev() {
            if let Some(value) = self
                .image
                .pools
                .themes
                .get(name)
                .filter(|theme| theme.schema == schema)
                .and_then(|theme| theme.values.get(&slot))
            {
                return Some((*value, self.image.bundle, self.image.pools));
            }
        }
        Some((
            self.image.pools.value(schema, slot, None)?,
            self.image.bundle,
            self.image.pools,
        ))
    }

    pub(in crate::runtime::mount) fn environment_reduces_motion(&self) -> bool {
        self.environment
            .is_some_and(|env| env.reduced_motion == Some(true))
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
        if let Some(probe) = self.probe {
            let value = probe.get(&(self.instance, opcode, a)).or_else(|| {
                (opcode == OP_LOAD_STATE
                    && instance.is_none_or(|frame| !frame.values.contains_key(&a)))
                .then(|| probe.get(&(None, opcode, a)))
                .flatten()
            });
            if let Some(value) = value {
                return Some(vm::InputValue {
                    ty,
                    value: vm::Input::Stored(value),
                });
            }
        }
        let value = match opcode {
            OP_LOAD_EXTERN => {
                if let Some(adapter) = self.mount.virtual_sources.get(&a) {
                    let value = if self.mount.virtual_adapters.get(&adapter.name).is_none()
                        && ty & fret_loader::NULLABLE_TYPE_BIT != 0
                    {
                        &UiValue::Null
                    } else {
                        &adapter.handle
                    };
                    return Some(vm::InputValue {
                        ty,
                        value: vm::Input::Stored(value),
                    });
                }
                let Some(external) = self.mount.bus.externs.get(&a) else {
                    return (ty & fret_loader::NULLABLE_TYPE_BIT != 0
                        && self.image.bundle.taint(ty) == Some(TAINT_PUBLIC))
                    .then_some(vm::InputValue {
                        ty,
                        value: vm::Input::Ui(&UiValue::Null),
                    });
                };
                let privacy = self.store.privacy(external.path)?;
                let taint = self.image.bundle.taint(ty)?;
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
                match self.store.get(external.path) {
                    Some(value) => vm::Input::Ui(value),
                    None if ty & fret_loader::NULLABLE_TYPE_BIT != 0
                        && expected == TAINT_PUBLIC =>
                    {
                        vm::Input::Ui(&UiValue::Null)
                    }
                    None => return None,
                }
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
                        .or_else(|| instance.parameters.get(&a))
                        .or_else(|| self.mount.absent_output(self.instance?, a))?;
                    if instance.host_parameters.contains(&a) {
                        vm::Input::Ui(value)
                    } else {
                        vm::Input::Stored(value)
                    }
                }
            }
            OP_LOAD_STATE => vm::Input::Stored(
                self.instance
                    .and_then(|index| {
                        self.mount.event_state(
                            self.store,
                            self.mount.instances[index].state_scope,
                            a,
                        )
                    })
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
            OP_LOAD_TOKEN if a < 2 => vm::Input::Bits(crate::environment::builtin_token(
                self.environment,
                a,
                b,
                self.rtl,
                self.reduced_motion,
            )?),
            OP_LOAD_TOKEN => {
                let (token, bundle, _) = self.token(a, b)?;
                match token.tag {
                    0 => vm::Input::PremultipliedColor(token.words.map(f32::from_bits)),
                    9 => vm::Input::Text(bundle.string(token.words[0])?),
                    _ => vm::Input::Bits(token.bits()),
                }
            }
            OP_LOAD_PSEUDO_STATE => vm::Input::Bits(u64::from(self.pseudo & a == a)),
            OP_LOAD_CONTAINER => {
                let extent = self.container.get(usize::from(a)).copied().flatten()?;
                vm::Input::Bits(
                    u64::from(fret_loader::LEN_TAG_PX) << 32 | u64::from(extent.to_bits()),
                )
            }
            OP_LOAD_I18N => return None,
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
        self.environment.map(|env| env.viewport).or_else(|| {
            (self.container_units || self.container.iter().any(Option::is_some))
                .then(|| super::queries::query_units(None).0)
        })
    }

    fn localize(
        &self,
        request: vm::LocaleRequest<'_>,
        writer: &mut vm::TextScratch<'_, '_>,
    ) -> Option<vm::Localized> {
        super::localize::format(
            self.image.bundle,
            self.store,
            &self.mount.input_roles,
            self.mount.presentation_seat,
            request,
            writer,
        )
    }

    fn density(&self) -> f32 {
        self.environment.map_or(1.0, |env| env.scale)
    }

    fn sandbox_limits(&self) -> Option<&crate::SandboxLimits> {
        self.mount
            .sandbox
            .as_ref()
            .map(|sandbox| &sandbox.policy.limits)
    }

    fn allow_mod_hdr_headroom(&self) -> bool {
        self.mount.profile.allow_mod_hdr_headroom
    }
}

pub(super) fn pseudo_bits_for_node(tree: &UiTree, id: NodeId, forced: PseudoState) -> u16 {
    pseudo_bits(tree, id, tree.pseudo_state(id) | forced)
}

fn pseudo_bits(tree: &UiTree, id: NodeId, state: PseudoState) -> u16 {
    let mut mask = (u16::from(layout_direction(tree, id).is_rtl()) << 6) | pseudo_mask(state);
    if tree.state_attr(id, "data-disabled") == Some("true") {
        mask |= 1 << 4;
    }
    if tree.state_attr(id, "data-autoplay") == Some("paused") {
        mask |= 1 << 8;
    }
    if matches!(tree.state_attr(id, "data-state"), Some("visible" | "peek")) {
        mask |= 1 << 10;
    }
    if tree.state_attr(id, "data-active") == Some("true") {
        mask |= 1 << 11;
    }
    if tree.state_attr(id, "data-dragging") == Some("true")
        || tree.state_attr(id, "data-scrubbing") == Some("true")
    {
        mask |= 1 << 12;
    }
    if tree.state_attr(id, "data-drop-target") == Some("true") {
        mask |= 1 << 13;
    }
    if tree.state_attr(id, "data-invalid") == Some("true") {
        mask |= 1 << 14;
    }
    mask
}

fn visual_source_bits(tree: &UiTree, id: NodeId, state: PseudoState) -> u16 {
    let mut mask = pseudo_bits(tree, id, state);
    if state.contains(PseudoState::FOCUS_WITHIN) {
        mask |= 1 << 2;
    }
    if state.contains(PseudoState::FOCUS_VISIBLE_WITHIN) {
        mask |= 1 << 3;
    }
    mask
}

fn visual_state_bits(mask: u16) -> PseudoState {
    const MAP: [(u16, PseudoState); 8] = [
        (1 << 0, PseudoState::HOVERED),
        (1 << 2, PseudoState::FOCUS_WITHIN),
        (1 << 3, PseudoState::FOCUS_VISIBLE_WITHIN),
        (1 << 4, PseudoState::DISABLED),
        (1 << 7, PseudoState::SELECTED),
        (1 << 10, PseudoState::OPEN),
        (1 << 11, PseudoState::ACTIVE),
        (1 << 14, PseudoState::INVALID),
    ];
    let mut states = PseudoState::empty();
    for (bit, flag) in MAP {
        if mask & bit != 0 {
            states |= flag;
        }
    }
    states
}

fn projected_pseudo(mount: &MountedBundle, tree: &UiTree, node: &Retained, preview: bool) -> u16 {
    projected_pseudo_from(
        mount,
        tree,
        node,
        preview,
        tree.pseudo_state(node.node),
        LayoutDirection::Inherit,
    )
}

fn projected_pseudo_from(
    mount: &MountedBundle,
    tree: &UiTree,
    node: &Retained,
    preview: bool,
    local: PseudoState,
    direction_override: LayoutDirection,
) -> u16 {
    let force = |id| {
        if preview {
            mount.preview_pseudo(tree, id)
        } else {
            PseudoState::empty()
        }
    };
    let mut pseudo = if tree.kind(node.node).is_some() {
        pseudo_bits(tree, node.node, local | force(node.node))
    } else {
        0
    };
    match direction_override {
        LayoutDirection::Rtl => pseudo |= 1 << 6,
        LayoutDirection::Ltr => pseudo &= !(1 << 6),
        LayoutDirection::Inherit => {}
    }
    for source in &node.visual_sources {
        if let Some(target) = mount
            .scoped_handle(source.instance, source.target)
            .filter(|&id| tree.kind(id).is_some())
        {
            let state = if target == node.node {
                local
            } else {
                tree.pseudo_state(target)
            };
            let mut bits = visual_source_bits(tree, target, state | force(target));
            if target == node.node {
                match direction_override {
                    LayoutDirection::Rtl => bits |= 1 << 6,
                    LayoutDirection::Ltr => bits &= !(1 << 6),
                    LayoutDirection::Inherit => {}
                }
            }
            pseudo = (pseudo & !source.mask) | (bits & source.mask);
        }
    }
    if preview {
        pseudo |= pseudo_mask(mount.preview_pseudo(tree, node.node));
    }
    pseudo
}

fn resolve_authored_pseudo(
    tree: &UiTree,
    node: &Retained,
    authored_mask: PseudoState,
    authored_bits: PseudoState,
) -> PseudoState {
    let mask = node.authored_pseudo_mask | authored_mask;
    tree.resolve_pseudo_with_authored(node.node, mask, authored_bits & authored_mask)
}

fn pseudo_mask(state: PseudoState) -> u16 {
    use PseudoState as P;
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
        if !bit.is_empty() && state.contains(bit) {
            mask |= 1 << index;
        }
    }
    mask
}

#[derive(Debug)]
pub(super) struct VisualSource {
    pub(super) instance: usize,
    pub(super) target: u64,
    pub(super) mask: u16,
}

pub(super) fn visual_sources(bundle: &FretBundle, props: &[super::Property]) -> Vec<VisualSource> {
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
    bundle: &FretBundle,
    binding: Binding,
    inputs: &Inputs<'_>,
    tree: &mut UiTree,
) -> Option<UiValue> {
    owned_dag(bundle, binding.dag, inputs, tree)
}

type SkinCall = (u32, smallvec::SmallVec<[(usize, UiValue); 8]>);

fn collect_skins(
    value: vm::ValueRef<'_>,
    input: &Inputs<'_>,
    tree: &mut vm::Scratch<'_>,
    out: &mut smallvec::SmallVec<[SkinCall; 4]>,
) -> Result<(), BundleError> {
    if value.is_null().ok() == Some(true) {
        return Ok(());
    }
    let ty = value.ty() & !NULLABLE_TYPE_BIT;
    if input.image.bundle.nominal_kind(ty) == Some(NominalTypeKind::Tuple) {
        for i in 0..value.len().ok_or(rom::INVALID)? {
            collect_skins(value.field(i).ok_or(rom::INVALID)?, input, tree, out)?;
        }
        return Ok(());
    }
    let index = |value: vm::ValueRef<'_>| -> Option<u32> {
        (value.ty() & !NULLABLE_TYPE_BIT == TY_U64_ID)
            .then(|| u32::try_from(value.as_u64()?).ok())?
    };
    if ty == TY_U64_ID {
        out.push((index(value).ok_or(rom::INVALID)?, smallvec::SmallVec::new()));
        return Ok(());
    }
    if input.image.bundle.nominal_kind(ty) != Some(NominalTypeKind::Struct) {
        return Err(rom::INVALID.into());
    }
    let count = value
        .len()
        .filter(|&count| (3..=129).contains(&count) && count % 2 == 1)
        .ok_or(rom::INVALID)?;
    let id = value.field(0).and_then(index).ok_or(rom::INVALID)?;
    let skin = input.image.rom.skins.get(&id).ok_or(rom::INVALID)?;
    let mut params = smallvec::SmallVec::<[(usize, UiValue); 8]>::new();
    for i in (1..count).step_by(2) {
        let slot = value.field(i).and_then(index).ok_or(rom::INVALID)? as usize;
        let parameter = skin.parameters.get(slot).ok_or(rom::INVALID)?;
        let argument = value.field(i + 1).ok_or(rom::INVALID)?;
        let expected = parameter.ty;
        let actual = argument.ty();
        if (actual != expected
            && !(expected & NULLABLE_TYPE_BIT != 0
                && (actual == TY_NULL_LITERAL || actual == expected & !NULLABLE_TYPE_BIT)))
            || params.last().is_some_and(|&(previous, _)| previous >= slot)
        {
            return Err(rom::INVALID.into());
        }
        let argument = argument
            .to_owned_value(tree, false)
            .map_err(|_| rom::INVALID)?;
        params.push((slot, argument));
    }
    out.push((id, params));
    Ok(())
}

pub(super) fn owned_dag(
    bundle: &FretBundle,
    dag: u32,
    inputs: &Inputs<'_>,
    tree: &mut UiTree,
) -> Option<UiValue> {
    owned_in(bundle, dag, inputs, &mut vm::Scratch::Live(tree))
}

pub(super) fn owned_in(
    bundle: &FretBundle,
    dag: u32,
    inputs: &Inputs<'_>,
    tree: &mut vm::Scratch<'_>,
) -> Option<UiValue> {
    vm::evaluate_in_with(bundle, dag, inputs, tree, |result, tree| {
        result.value().to_owned_value(tree, true).ok()
    })
    .ok()
    .flatten()
}

pub(super) fn container_condition(bundle: &FretBundle, dag: u32) -> bool {
    bundle.dag(dag).is_some_and(|dag| {
        dag.ops
            .as_chunks::<8>()
            .0
            .iter()
            .any(|instruction| instruction[0] == OP_LOAD_CONTAINER)
    })
}

pub(super) fn gates_pass(
    mount: &MountedBundle,
    gates: &[super::Guard],
    store: &DataStore,
    tree: &mut UiTree,
    node: usize,
) -> bool {
    if gates.is_empty() {
        return true;
    }
    let inputs = Inputs::app(mount, store, None, Some(node), Some(tree));
    gates_pass_in(gates, inputs, &mut vm::Scratch::Live(tree))
}

fn gates_pass_in(gates: &[super::Guard], inputs: Inputs<'_>, tree: &mut vm::Scratch<'_>) -> bool {
    query_gates_pass(gates, inputs, tree, None)
}

fn query_gates_pass(
    gates: &[super::Guard],
    inputs: Inputs<'_>,
    tree: &mut vm::Scratch<'_>,
    matched: Option<bool>,
) -> bool {
    gates.iter().all(|gate| {
        let mut guard = inputs;
        if container_condition(inputs.image.bundle, gate.dag) {
            if let Some(matched) = matched {
                return matched;
            }
            guard.container_units = true;
        }
        guard.instance = Some(gate.instance);
        vm::evaluate_in_with(inputs.image.bundle, gate.dag, &guard, tree, |result, _| {
            result.value().as_bool()
        })
        .ok()
        .flatten()
            == Some(gate.sense)
    })
}

pub(super) fn plain_gates_pass(
    mount: &MountedBundle,
    gates: &[super::Guard],
    store: &DataStore,
    tree: &mut UiTree,
    index: usize,
) -> bool {
    let mut inputs = Inputs::app(mount, store, None, Some(index), Some(tree));
    gates
        .iter()
        .filter(|gate| !container_condition(&mount.bundle, gate.dag))
        .all(|gate| {
            inputs.instance = Some(gate.instance);
            vm::evaluate_with(&mount.bundle, gate.dag, &inputs, tree, |output, _| {
                output.value().as_bool()
            })
            .ok()
            .flatten()
                == Some(gate.sense)
        })
}

struct ProjectedBinding<'a> {
    binding: Binding,
    name: &'a str,
    text: bool,
}

struct Projection<'a> {
    style: NodeStyle,
    computed: ComputedLengths,
    key: Option<Option<smol_str::SmolStr>>,
    typography: typography::Typography,
    staged_text: Option<Option<smol_str::SmolStr>>,
    typography_reset: bool,
    units: PixelUnits,
    hidden: bool,
    parent_rtl: bool,
    border_width_order: [usize; 4],
    border_color_order: [usize; 4],
    ensure_visible: Option<smol_str::SmolStr>,
    cursor_asset: Option<[u8; 16]>,
    reduced_transparency: bool,
    split: Option<fret_core::runtime::SplitScopeConfig>,
    editor: Option<TextEditConfig>,
    max_lines: Option<std::num::NonZeroU16>,
    truncate: bool,
    projected_text_hash: Option<u64>,
    text_reveal: TextReveal,
    selectable: bool,
    hit: Option<fret_core::PointerFilter>,
    media: MediaProjection,
    material: Option<material::Projection>,
    transform: Option<Transform2d>,
    semantic_role: Option<SemanticsRole>,
    semantic_label: Option<Option<smol_str::SmolStr>>,
    semantic_description: Option<Option<smol_str::SmolStr>>,
    semantic_placeholder: Option<Option<smol_str::SmolStr>>,
    semantic_test_id: Option<Option<smol_str::SmolStr>>,
    semantic_value: Option<Option<smol_str::SmolStr>>,
    seeded_pseudo_mask: PseudoState,
    seeded_pseudo_bits: PseudoState,
    preview_pseudo: bool,
    local_pseudo_mask: PseudoState,
    local_pseudo_bits: PseudoState,
    semantic_range: [Option<Option<f64>>; 3],
    labelled_by: Option<Option<NodeId>>,
    described_by: Option<Option<NodeId>>,
    forward_focus: Option<Option<NodeId>>,
    clear_text: Option<Option<NodeId>>,
    semantic_hidden: bool,
    semantic_invalid: Option<bool>,
    semantic_busy: Option<bool>,
    semantic_live: Option<Option<fret_core::semantics::LiveRegion>>,
    semantic_keyshortcuts: Option<Option<smol_str::SmolStr>>,
    semantic_expanded: Option<Option<bool>>,
    semantic_required: Option<Option<bool>>,
    semantic_error_message: Option<Option<NodeId>>,
    semantic_orientation: Option<Option<Orientation>>,
    semantic_sort: Option<Option<SortDirection>>,
    semantic_current: Option<Option<AriaCurrent>>,
    semantic_role_description: Option<Option<smol_str::SmolStr>>,
    drag_properties: smallvec::SmallVec<[(smol_str::SmolStr, UiValue); 4]>,
    drag_preview: Option<NodeId>,
    properties: Option<Vec<PropertySample>>,
    control_properties: Option<&'a mut Vec<ControlProperty>>,
    inspect_only: bool,
    property_origin: StyleOrigin,
    property_reads: &'a mut PropertyReads,
    probe: Option<&'a super::ports::ProbeValues>,
    motion: motion::Projection,
    mod_usage: ModFrameUsage,
    origin: (fret_core::ChangeSource, fret_core::SeatId),
}
