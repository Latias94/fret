//! Projection of verified expression results into the retained presentation.

use fret_core::{
    ModFrameUsage, NodeId, NodeKind, NodeStyle, PseudoState, Transform2d, UiTree,
    behaviors::MotionProperty,
    layout::{
        ContainerQueryLayout, ContainerTopology, Direction, DisplayMode, EdgeInsets,
        LayoutDirection, Length, Overflow,
    },
    semantics::{
        AriaCurrent, Orientation, SemanticsFlags, SemanticsNumeric, SemanticsRole, SortDirection,
    },
    text::{EnterKeyHint, ImePurpose, InputMode, TextEditConfig},
};
use fret_loader::{
    EXTERN_FLAG_CONTAINS_SECRET, EXTERN_FLAG_IS_OUTER_SECRET, MountProfile, NULLABLE_TYPE_BIT,
    NominalTypeKind, OP_CONST_SCALAR, OP_IS_PROVIDED, OP_LOAD_CONTAINER, OP_LOAD_CONTEXT,
    OP_LOAD_EXTERN, OP_LOAD_I18N, OP_LOAD_PARAM, OP_LOAD_PSEUDO_STATE, OP_LOAD_STATE,
    OP_LOAD_TOKEN, TAINT_CONTAINS_SECRET, TAINT_OUTER_SECRET, TAINT_PUBLIC, TY_NULL_LITERAL,
    TY_U64_ID, blake3_64,
};

use crate::{PathPrivacy, UiValue, motion::Effects, patch::configuration::DragConfig};

use super::dirty::{Features, Invalidation};
use super::{
    Binding, BundleError, DataStore, FretBundle, LiveBinding, ModLayer, MountedBundle, QUOTA,
    Retained,
    inspection::{ControlProperty, PropertyReads, PropertySample, PublishedValue, StyleOrigin},
    material, motion, mount_error, paint, pools, rom, tree_error, typography, vm,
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
    skin_guards: Option<&'a std::collections::BTreeMap<u32, bool>>,
    container: [Option<f32>; 2],
    container_units: bool,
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
            skin_guards: None,
            container_units: false,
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

    fn with_preview(mut self, tree: &UiTree, preview: bool) -> Self {
        if preview && let Some(node) = self.node.and_then(|index| self.mount.nodes.get(index)) {
            self.pseudo = projected_pseudo(self.mount, tree, node, true);
        }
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

    fn builtin(&self, schema: u16, slot: u16) -> Option<vm::Input<'a>> {
        let env = self.environment;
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
            (1, 2) => boolean(
                env.and_then(|env| env.reduced_motion)
                    .unwrap_or(self.reduced_motion),
            ),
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
            self.container_units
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
    let mut mask = (u16::from(layout_direction(tree, id).is_rtl()) << 6)
        | pseudo_mask(tree.pseudo_state(id) | forced);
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

fn pseudo_bits(mount: &MountedBundle, tree: &UiTree, id: NodeId, preview: bool) -> u16 {
    let forced = if preview {
        mount.preview_pseudo(tree, id)
    } else {
        PseudoState::empty()
    };
    pseudo_bits_for_node(tree, id, forced)
}

fn visual_source_bits(mount: &MountedBundle, tree: &UiTree, id: NodeId, preview: bool) -> u16 {
    let mut mask = pseudo_bits(mount, tree, id, preview);
    let state = tree.pseudo_state(id)
        | if preview {
            mount.preview_pseudo(tree, id)
        } else {
            PseudoState::empty()
        };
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
    let mut pseudo = if tree.kind(node.node).is_some() {
        pseudo_bits(mount, tree, node.node, preview)
    } else {
        0
    };
    for source in &node.visual_sources {
        if let Some(target) = mount
            .scoped_handle(source.instance, source.target)
            .filter(|&id| tree.kind(id).is_some())
        {
            pseudo = (pseudo & !source.mask)
                | (visual_source_bits(mount, tree, target, preview) & source.mask);
        }
    }
    if preview {
        pseudo |= pseudo_mask(mount.preview_pseudo(tree, node.node));
    }
    pseudo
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

pub(super) fn primitive(symbol: &str, flags: u16) -> (NodeKind, NodeStyle) {
    let mut style = NodeStyle::default();
    style.topology = Some(match symbol {
        "row" | "menu_bar" => ContainerTopology::Row,
        "col" | "scroll" | "scroll_view" | "toast_viewport" => ContainerTopology::Col,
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
    } else if matches!(symbol, "sprite" | "nine_slice") {
        NodeKind::Sprite {
            texture: fret_render::TextureId(0),
            uv: fret_render::UvRect::FULL,
            nine_slice: None,
        }
    } else if symbol == "viewport" {
        NodeKind::viewport(None, fret_render::UvRect::FULL, false)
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

impl MountedBundle {
    pub(super) fn style_image(&self) -> Image<'_> {
        Image {
            bundle: &self.bundle,
            rom: &self.rom,
            pools: &self.pools,
        }
    }

    pub(super) fn scoped_handle(&self, instance: usize, hash: u64) -> Option<NodeId> {
        let frame = self.instances.get(instance)?;
        let handles = &frame.handles;
        let outer =
            (frame.state_scope != instance).then(|| &self.instances[frame.state_scope].handles);
        handles
            .iter()
            .chain(outer.into_iter().flatten())
            .find_map(|(name, &id)| (blake3_64(name.as_bytes()) == hash).then_some(id))
    }

    pub(super) fn refresh_globals(&mut self, tree: &mut UiTree, store: &DataStore, initial: bool) {
        for &id in &self.rom.globals {
            let owner = &self.rom.owners[&id];
            let declaration = &owner.records[0];
            if declaration.tag == rom::EXTERN || !initial && declaration.tag == rom::STATE {
                continue;
            }
            for binding in owner.refs(declaration) {
                if let Some(slot) = binding.slot
                    && (declaration.tag != rom::STATE || !self.globals.contains_key(&slot))
                {
                    let inputs = Inputs::app(self, store, None, None, Some(tree));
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
    ) -> Result<(), BundleError> {
        self.refresh_values(tree, store)?;
        self.publish_nodes(tree, store)
    }

    pub(super) fn refresh_values(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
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
    ) -> Result<(), BundleError> {
        self.publish_projection(tree, store, None)?;
        self.refresh_event_inputs();
        Ok(())
    }

    pub(super) fn prepare_presentation_node(
        &self,
        index: usize,
        image: Image<'_>,
        tree: &UiTree,
        store: &DataStore,
        scratch: &mut fret_core::runtime::FrameScratchBytes,
    ) -> Result<PreparedNode, BundleError> {
        let node = &self.nodes[index];
        let mut reads = PropertyReads::new();
        let capture = self.capture_properties
            || self
                .inspected_node
                .is_some_and(|id| id.node == node.node && id.is_live_in(tree));
        let mut projection = Projection::new(
            node,
            self,
            tree,
            capture.then(Vec::new),
            None,
            &mut reads,
            false,
        );
        projection.staged_text = Some(None);
        scratch.reset_frame();
        let mut staging = vm::Scratch::Detached(tree, scratch);
        let visible = self.project_node(
            index,
            store,
            &mut staging,
            &mut [],
            &mut projection,
            NodePass {
                present: true,
                preview: false,
                image,
            },
        )?;
        if visible != node.visible {
            return Err(rom::INVALID.into());
        }
        projection.complete_style();
        let gradient = projection.complete_motion(node)?;
        Ok(PreparedNode {
            index,
            style: projection.style,
            density: projection.density,
            computed: projection.computed,
            typography: projection.typography,
            text: projection.staged_text.flatten(),
            properties: projection.properties.unwrap_or_default(),
            gradient,
            transform: projection.transform,
            motion: projection.motion,
            origin: projection.origin,
            max_lines: projection.max_lines,
            truncate: projection.truncate,
            text_reveal: projection.text_reveal,
            sprite: projection.sprite,
            sprite_fit: projection.sprite_fit,
            inline_icon: projection.inline_icon,
            texture_fallback: projection.texture_fallback,
            bg_image: projection.bg_image,
            color_matrix: projection.color_matrix,
            backdrop_saturation: projection.backdrop_saturation,
        })
    }

    pub(super) fn publish_presentation_nodes(
        &mut self,
        tree: &mut UiTree,
        nodes: Vec<PreparedNode>,
    ) -> Result<(), BundleError> {
        self.last_flush_nodes = nodes.len();
        for PreparedNode {
            index,
            style,
            density,
            computed,
            mut typography,
            text,
            properties,
            gradient,
            transform,
            motion,
            origin,
            max_lines,
            truncate,
            text_reveal,
            sprite,
            sprite_fit,
            inline_icon,
            texture_fallback,
            bg_image,
            color_matrix,
            backdrop_saturation,
        } in nodes
        {
            let node = &mut self.nodes[index];
            let id = node.node;
            let split_lead = style.w == Some(fret_core::layout::AxisSizing::SplitLead);
            let empty = Effects::default();
            let old = node
                .motion
                .as_deref()
                .map_or(&empty, |motion| &motion.effects);
            motion
                .effects
                .remove_replaced_animations(tree, id, old, origin);
            motion.effects.set_transitions(tree, id, old);
            if node.host_slot.is_some() {
                let resolved = computed.resolve_style(style, density);
                if node.host_slot_style.as_deref() != Some(&resolved) {
                    tree.node_mut(id)
                        .map_err(tree_error)?
                        .set_style(resolved.clone())
                        .map_err(tree_error)?;
                    node.host_slot_style = Some(Box::new(resolved));
                }
                self.computed_styles.remove(&id);
            } else {
                let authored_display = style.display_mode;
                let current_display = tree.layout_display(id);
                computed.publish(
                    style,
                    density,
                    node.authored_display,
                    current_display,
                    &mut tree.node_mut(id).map_err(tree_error)?,
                    &mut self.computed_styles,
                )?;
                node.authored_display = Some(authored_display);
            }
            if node.transform || transform.is_some() {
                tree.node_mut(id)
                    .map_err(tree_error)?
                    .set_transform(transform.unwrap_or_default())
                    .map_err(tree_error)?;
            }
            node.transform = transform.is_some();
            node.gradient = gradient;
            tree.set_split_lead(id, split_lead).map_err(tree_error)?;
            typography.publish_names(tree);
            tree.project_node_typography(id, typography.metrics, typography.overrides);
            tree.set_node_text_paints(id, typography.stroke, typography.shadow);
            if let Some(text) = text {
                let reference = fret_core::runtime::StrRef::from_rom(0, text.len() as u32)
                    .ok_or(rom::INVALID)?;
                tree.set_node_text_from_str_ref(id, text.as_bytes(), reference);
            }
            if max_lines.is_some() || truncate {
                tree.set_node_text_leaf_options(
                    id,
                    fret_core::runtime::TextLeafPayload {
                        max_lines,
                        truncate,
                        ..Default::default()
                    },
                );
            } else {
                tree.clear_node_text_leaf_options(id);
            }
            node.text_reveal_mask = text_reveal.publish(tree, id, node.text_reveal_mask)?;
            node.media_mask = MediaProjection {
                sprite,
                sprite_fit,
                inline_icon,
                texture_fallback,
                bg_image,
                color_matrix,
                backdrop_saturation,
            }
            .publish(tree, id, node.media_mask)?;
            motion.effects.apply_exit_animations(tree, id, old);
            let deferred = tree.layer_placement(id).is_none() && tree.portal_host(id).is_some();
            motion
                .effects
                .play_animations(tree, id, Some(old), deferred, origin);
            settle_motion(node, motion, &mut self.motion_faults);
            if !properties.is_empty() || self.properties.contains_key(&id) {
                let previous = self.properties.remove(&id).unwrap_or_default();
                if self.capture_properties && previous != properties {
                    self.changed_properties.insert(id);
                }
                if !properties.is_empty() {
                    self.properties.insert(id, properties);
                }
            }
        }
        Ok(())
    }

    pub(super) fn recycled_editor_text(
        &self,
        index: usize,
        tree: &UiTree,
        store: &DataStore,
        scratch: &mut fret_core::runtime::FrameScratchBytes,
    ) -> Result<smol_str::SmolStr, BundleError> {
        let node = &self.nodes[index];
        let mut reads = PropertyReads::new();
        let mut projection = Projection::new(node, self, tree, None, None, &mut reads, false);
        projection.staged_text = Some(None);
        scratch.reset_frame();
        self.project_node(
            index,
            store,
            &mut vm::Scratch::Detached(tree, scratch),
            &mut [],
            &mut projection,
            NodePass {
                present: node.visible,
                preview: false,
                image: self.style_image(),
            },
        )?;
        Ok(projection.staged_text.flatten().unwrap_or_default())
    }

    pub(super) fn bind_invalidation(&mut self, tree: &mut UiTree, store: &mut DataStore) {
        self.sync_visual_links(tree);
        let invalidation = Invalidation::build(self, tree, store);
        invalidation.watch_state_attrs(tree);
        self.invalidation = Some(invalidation);
        self.presentation_sites = super::presentation_reload::Sites::build(self);
    }

    fn sync_visual_links(&self, tree: &mut UiTree) {
        for node in &self.nodes {
            if tree.kind(node.node).is_none() {
                continue;
            }
            let mut target = None;
            let mut mask = 0u16;
            for source in &node.visual_sources {
                let Some(id) = self
                    .scoped_handle(source.instance, source.target)
                    .filter(|&id| id != node.node && tree.kind(id).is_some())
                else {
                    continue;
                };
                match target {
                    None => {
                        target = Some(id);
                        mask |= source.mask;
                    }
                    Some(existing) if existing == id => mask |= source.mask,
                    Some(_) => {}
                }
            }
            let states = visual_state_bits(mask);
            if let Some(source) = target.filter(|_| !states.is_empty()) {
                tree.bind_visual_state(source, node.node, states);
            } else {
                tree.unbind_visual_state(node.node);
            }
        }
    }

    pub(super) fn refresh_dirty(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), BundleError> {
        let Some(mut dirty) = self.invalidation.take() else {
            self.refresh_values(tree, store)?;
            self.update_choreography(tree, store, None)?;
            return self.publish_nodes(tree, store);
        };
        let nodes = &self.control_changes;
        self.frozen_bindings.retain(|&node| {
            if tree.is_exiting_snapshot(node) {
                true
            } else {
                if let Some(index) = nodes.node_index(node) {
                    dirty.mark_node(index);
                }
                false
            }
        });
        #[cfg(feature = "source")]
        if let Some(owner) = self.binding_owner()
            && store
                .mount_changes(owner)
                .is_some_and(|changes| !changes.resumed_bindings.is_empty())
        {
            for node in std::mem::take(&mut store.mount_changes_mut(owner).resumed_bindings) {
                let Some(index) = self.node_index(node) else {
                    continue;
                };
                dirty.mark_node(index);
                for (child, _) in self
                    .nodes
                    .iter()
                    .enumerate()
                    .skip(index + 1)
                    .take_while(|(_, child)| child.parent.is_some_and(|parent| parent >= index))
                {
                    dirty.mark_node(child);
                }
            }
        }
        dirty.collect(self, store, tree);
        self.queries.collect_matches(tree, &mut dirty);
        dirty.update_values(self, store, tree);
        let result = self.update_choreography(tree, store, None).and_then(|()| {
            dirty.collect_pseudo(self, tree);
            self.publish_projection(tree, store, Some(&mut dirty))?;
            dirty.collect_query_definitions(&mut self.queries);
            self.refresh_query_scopes(tree, store, |index| dirty.mark_node(index))
        });
        self.invalidation = Some(dirty);
        result
    }

    fn publish_projection(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        dirty: Option<&mut Invalidation>,
    ) -> Result<(), BundleError> {
        let mut usage = std::mem::take(&mut self.mod_frame_usage);
        let mut computed = std::mem::take(&mut self.computed_styles);
        let result = self.refresh_nodes(tree, store, &mut usage, &mut computed, dirty);
        self.closing_layers.clear();
        self.mod_frame_usage = usage;
        self.computed_styles = computed;
        result?;
        if !self.pseudo_previews.is_empty() {
            self.refresh_pseudo_preview(tree, store)?;
        }
        Ok(())
    }

    fn refresh_nodes(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        usage: &mut [ModFrameUsage],
        computed: &mut ComputedStyles,
        mut dirty: Option<&mut Invalidation>,
    ) -> Result<(), BundleError> {
        for (layer, sample) in self.mods.iter().zip(usage.iter_mut()) {
            *sample = ModFrameUsage::default();
            sample.resources.font_atlas_bytes = u64::from(layer.summary.font_atlas_bytes);
            sample.resources.texture_atlas_bytes = u64::from(layer.summary.texture_atlas_bytes);
        }
        let mut reads = PropertyReads::new();
        let mut next = 0;
        self.last_flush_nodes = 0;
        self.motion_faults = [0; 2];
        while let Some(index) = match &mut dirty {
            Some(dirty) => dirty.next_node(next),
            None => (next < self.nodes.len()).then_some(next),
        } {
            next = index + 1;
            self.last_flush_nodes += 1;
            let previous = &self.nodes[index];
            let (visible, context) = (previous.visible, previous.theme_context);
            let previous_direction = tree.authored_layout_direction(previous.node);
            self.refresh_one_node(index, tree, store, usage, computed, &mut reads)?;
            if let Some(dirty) = &mut dirty {
                let node = &self.nodes[index];
                dirty.mark_effects(node, index);
                if node.visible != visible {
                    for (child, _) in self
                        .nodes
                        .iter()
                        .enumerate()
                        .skip(next)
                        .take_while(|(_, child)| child.parent.is_some_and(|parent| parent >= index))
                    {
                        dirty.mark_node(child);
                    }
                }
                if node.exiting {
                    dirty.mark_node(index);
                }
                if node.theme_context != context {
                    dirty.theme_changed(index);
                }
                if tree.authored_layout_direction(node.node) != previous_direction {
                    dirty.direction_changed(tree, node.node);
                }
                dirty.collect_pseudo(self, tree);
                dirty.update_values(self, store, tree);
            }
        }
        for (layer, &sample) in self.mods.iter().zip(usage.iter()) {
            tree.record_mod_runtime_usage(layer.id, sample);
        }
        Ok(())
    }

    fn refresh_one_node(
        &mut self,
        index: usize,
        tree: &mut UiTree,
        store: &DataStore,
        usage: &mut [ModFrameUsage],
        computed: &mut ComputedStyles,
        reads: &mut PropertyReads,
    ) -> Result<(), BundleError> {
        let node = self.nodes.get(index).ok_or(rom::INVALID)?.node;
        #[cfg(feature = "source")]
        if let Some(changes) = self
            .binding_owner()
            .and_then(|owner| store.mount_changes(owner))
            && changes.has_subtree_bindings()
            && std::iter::successors(Some(index), |&index| self.nodes[index].parent)
                .any(|index| changes.suspends_bindings(self.nodes[index].node))
        {
            return Ok(());
        }
        if tree.kind(node).is_none() {
            self.record_control_node(node, index, false);
            return Ok(());
        }
        if !self.nodes[index].exiting && tree.is_exiting_snapshot(node)
            || crate::store::in_closing_layer(tree, node, &self.closing_layers)
            || (self.tree == tree.id()
                && crate::store::in_closing_layer(tree, node, store.closing_layers()))
        {
            self.frozen_bindings.insert(node);
            if std::iter::successors(self.nodes[index].parent, |&parent| {
                self.nodes[parent].parent
            })
            .any(|parent| self.nodes[parent].exiting)
            {
                self.record_control_node(node, index, false);
            }
            return Ok(());
        }
        if self.nodes[index]
            .parent
            .is_some_and(|parent| !self.nodes[parent].visible)
        {
            self.nodes[index].visible = false;
            self.record_control_node(node, index, true);
            return Ok(());
        }
        let present = gates_pass(self, &self.nodes[index].gates, store, tree, index);
        if self.nodes[index].features.has(Features::COMMAND_CONTEXT) {
            self.refresh_command_context(index, tree, store, present);
        }
        if self.nodes[index].exiting {
            if present {
                self.cancel_portal_exit(tree, node);
                self.nodes[index].visible = true;
            } else if tree.animation_running(node) {
                self.record_control_node(node, index, false);
                return Ok(());
            } else {
                tree.clear_completed_exit(node);
            }
            self.nodes[index].exiting = false;
        }
        let retained = &mut self.nodes[index];
        if tree.is_exiting_snapshot(node) {
            self.record_control_node(node, index, false);
            return Ok(());
        }
        if !present && retained.visible && tree.can_retain_exit(node) && tree.bounds(node).is_some()
        {
            retained.visible = false;
            if tree.start_branch_exit(node) {
                retained.exiting = true;
                self.record_control_node(node, index, false);
                return Ok(());
            }
            tree.clear_completed_exit(node);
        }
        self.record_control_node(node, index, true);
        self.refresh_theme(index, store, tree)?;
        let open = if tree.layers().paint_order().next().is_some() {
            self.presence_property(index).filter(|&property| {
                self.active_property(store, node, property)
                    .and_then(UiValue::as_bool)
                    == Some(true)
            })
        } else {
            None
        };
        let retained = &self.nodes[index];
        let control = (retained.host_container && retained.host_slot.is_none())
            || retained.part_name.is_some();
        let mut controller_properties =
            control.then(|| std::mem::take(self.control_properties.entry(node).or_default()));
        let capture = self.capture_properties
            || self
                .inspected_node
                .is_some_and(|id| id.node == node && id.is_live_in(tree));
        let samples = capture.then(|| std::mem::take(&mut self.property_scratch));
        let result = self.refresh_node(
            index,
            store,
            tree,
            usage,
            present,
            ProjectionOutput {
                control: controller_properties.as_mut(),
                samples,
                reads,
                computed,
            },
        );
        if let Some(properties) = controller_properties {
            if properties.iter().any(|property| {
                property.previous.as_ref() != property.active.then_some(&property.published.value)
            }) {
                self.changed_properties.insert(node);
            }
            *self.control_properties.get_mut(&node).ok_or(rom::INVALID)? = properties;
        }
        let Published {
            visible,
            transform,
            gradient,
            material,
            text_reveal_mask,
            media_mask,
            authored_pseudo_mask,
            authored_display,
            projected_text_hash,
            motion,
            drag,
            properties,
            host_slot_style,
        } = result?;
        if capture {
            let mut previous = self.properties.insert(node, properties).unwrap_or_default();
            if self.capture_properties && previous != self.properties[&node] {
                self.changed_properties.insert(node);
            }
            previous.clear();
            if previous.capacity() > self.property_scratch.capacity() {
                self.property_scratch = previous;
            }
        }
        if open.is_some_and(|property| {
            self.active_property(store, node, property)
                .and_then(UiValue::as_bool)
                == Some(false)
        }) {
            // The controller owns the close and its focus recovery. Its payload
            // stays frozen until that close has settled.
            self.freeze_closing_layers(tree, index);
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
        node.material = material;
        node.text_reveal_mask = text_reveal_mask;
        node.media_mask = media_mask;
        node.authored_pseudo_mask = authored_pseudo_mask;
        node.authored_display = Some(authored_display);
        node.projected_text_hash = projected_text_hash;
        if let Some(style) = host_slot_style {
            node.host_slot_style = Some(style);
        }
        settle_motion(node, motion, &mut self.motion_faults);
        Ok(())
    }

    fn refresh_instance(
        &mut self,
        index: usize,
        store: &DataStore,
        tree: &mut UiTree,
    ) -> Result<(), BundleError> {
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
    ) -> Result<(), BundleError> {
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
            if let Ok(result) =
                vm::evaluate_with(&self.bundle, prop.binding.dag, &input, tree, |result, _| {
                    let value = result.value();
                    let mut next = smallvec::SmallVec::<[u64; 4]>::new();
                    if let Some(name) = value.as_u64() {
                        next.push(name);
                    }
                    if let Some(n) = value.len() {
                        if n > 254 {
                            return Err(QUOTA.into());
                        }
                        next.extend((0..n).filter_map(|i| value.field(i)?.as_u64()));
                    }
                    Ok::<_, BundleError>(next)
                })
            {
                themes = result?;
            }
        }
        if themes == node.themes {
            return Ok(());
        }
        let mut diff = super::ThemeScopeDiff::default();
        for name in themes.iter().chain(&node.themes) {
            if let Some(theme) = self.pools.themes.get(name) {
                theme.include_diff(&mut diff);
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
        ProjectionOutput {
            control,
            samples,
            reads,
            computed,
        }: ProjectionOutput<'_>,
    ) -> Result<Published, BundleError> {
        let node = self.nodes.get(index).ok_or(rom::INVALID)?;
        if node.features.has(Features::DISABLED) {
            for (names, flag) in [
                (&["disabled"][..], PseudoState::DISABLED),
                (&["read_only", "readonly"][..], PseudoState::READ_ONLY),
                (&["selected"][..], PseudoState::SELECTED),
                (&["checked"][..], PseudoState::CHECKED),
            ] {
                if let Some(property) = node.props.iter().rev().find(|prop| {
                    prop.guards.is_empty()
                        && self
                            .bundle
                            .string(prop.binding.name)
                            .is_some_and(|name| names.contains(&name))
                }) {
                    let input = Inputs::app(
                        self,
                        store,
                        Some(property.instance),
                        Some(index),
                        Some(tree),
                    );
                    let enabled = owned(&self.bundle, property.binding, &input, tree)
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                    tree.set_pseudo_state(node.node, flag, enabled);
                }
            }
        }
        if node.features.has(Features::INVALID)
            && let Some(property) = node.props.iter().rev().find(|prop| {
                prop.guards.is_empty()
                    && matches!(
                        self.bundle.string(prop.binding.name),
                        Some("aria_invalid" | "a11y_invalid")
                    )
            })
        {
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
                tree.set_pseudo_state(node.node, PseudoState::INVALID, invalid);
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
        let mut projection = Projection::new(node, self, tree, samples, control, reads, false);
        let visible = self.project_node(
            index,
            store,
            &mut vm::Scratch::Live(tree),
            usage,
            &mut projection,
            NodePass {
                present,
                preview: false,
                image: self.style_image(),
            },
        )?;
        // Core masks secret editors at presentation time. Writing the mask into
        // their document would replace the draft and retire its IME and undo state.
        if node.secret
            && node.defaults.editor.is_none()
            && matches!(tree.kind(node.node), Some(NodeKind::Text(_)))
        {
            tree.node_mut(node.node)
                .map_err(tree_error)?
                .set_text("••••")
                .map_err(tree_error)?;
        }
        let deferred = tree.layer_placement(node.node).is_none()
            && (tree.portal_host(node.node).is_some() || node.features.has(Features::PORTAL));
        projection.publish(node, visible, deferred, tree, computed)
    }

    fn project_node(
        &self,
        index: usize,
        store: &DataStore,
        tree: &mut vm::Scratch<'_>,
        usage: &mut [ModFrameUsage],
        projection: &mut Projection<'_>,
        NodePass {
            present,
            preview,
            image,
        }: NodePass<'_>,
    ) -> Result<bool, BundleError> {
        let node = &self.nodes[index];
        let mut scope = Inputs::app(self, store, None, Some(index), Some(tree.tree()))
            .with_preview(tree.tree(), preview);
        scope.image = image;
        scope.probe = projection.probe;
        let bundle = image.bundle;
        projection.property_origin = StyleOrigin::Skin;
        if node.features.has(Features::SKIN) {
            for (property, prop) in node
                .props
                .iter()
                .enumerate()
                .filter(|(_, prop)| bundle.string(prop.binding.name) == Some("skin"))
            {
                let (_, matched) = self.queries.projection(index, property, tree.tree());
                if !query_gates_pass(&prop.guards, scope, tree, matched) {
                    continue;
                }
                scope.instance = Some(prop.instance);
                if let Ok(collected) =
                    vm::evaluate_in_with(bundle, prop.binding.dag, &scope, tree, |result, tree| {
                        let mut skins = smallvec::SmallVec::<[SkinCall; 4]>::new();
                        collect_skins(result.value(), &scope, tree, &mut skins)?;
                        Ok::<_, BundleError>(skins)
                    })
                {
                    projection.capture_guards(&node.gates, &prop.guards);
                    if projection.captures_values() {
                        projection
                            .property_reads
                            .push((scope.instance, prop.binding.dag));
                    }
                    for (id, params) in collected? {
                        projection.skin(id, &params, &scope, node, tree, 0)?;
                    }
                }
            }
        }
        projection.property_origin = StyleOrigin::Inline;
        for (property, prop) in node.props.iter().enumerate() {
            let (native_layout, matched) = self.queries.projection(index, property, tree.tree());
            if native_layout
                || (node.features.has(Features::SKIN)
                    && bundle.string(prop.binding.name) == Some("skin"))
                || !query_gates_pass(&prop.guards, scope, tree, matched)
            {
                continue;
            }
            scope.instance = Some(prop.instance);
            if let Some(record) = prop.directive
                && matches!(
                    bundle.string(prop.binding.name),
                    Some("@transition:prop" | "@animation:track" | "@material:")
                )
            {
                let owner = self
                    .instances
                    .get(prop.instance)
                    .and_then(|instance| image.rom.owners.get(&instance.owner))
                    .ok_or(rom::INVALID)?;
                projection.directive(owner, record, &scope, node, tree)?;
            } else {
                projection.capture_guards(&node.gates, &prop.guards);
                projection.bind(bundle, prop.binding, &scope, node, tree)?;
                match projection.style.direction {
                    LayoutDirection::Rtl => scope.pseudo |= 1u16 << 6,
                    LayoutDirection::Ltr => scope.pseudo &= !(1u16 << 6),
                    LayoutDirection::Inherit => {}
                }
            }
        }
        let visible = present && projection.style.display_mode != DisplayMode::None;
        projection.capture_guards(&node.gates, &[]);
        projection.property_origin = StyleOrigin::Caller;
        for caller in self.caller_styles.get(&index).into_iter().flatten() {
            let owner = &image.rom.owners[&self.instances[caller.instance].owner];
            let mut input = Inputs::app(
                self,
                store,
                Some(caller.instance),
                caller.theme_parent,
                Some(tree.tree()),
            );
            input.image = image;
            input.probe = projection.probe;
            input.pseudo = projected_pseudo(self, tree.tree(), node, preview);
            match projection.style.direction {
                LayoutDirection::Rtl => input.pseudo |= 1u16 << 6,
                LayoutDirection::Ltr => input.pseudo &= !(1u16 << 6),
                LayoutDirection::Inherit => {}
            }
            projection.apply_body(owner, caller.record, &input, node, tree, 0)?;
        }
        projection.property_origin = StyleOrigin::Mod;
        if !node.parts.is_empty() && (visible || projection.inspect_only) {
            for (layer_index, layer) in self.mods.iter().enumerate() {
                if !layer.active
                    || tree.tree().mod_runtime_state(layer.id)
                        != Some(super::ModRuntimeState::Active)
                {
                    continue;
                }
                scope.instance = Some(node.instance);
                let inputs = scope.with_mod(layer);
                projection.mod_usage = ModFrameUsage::default();
                for part in &node.parts {
                    for entry in layer.overrides.iter().filter(|entry| &entry.part == part) {
                        projection.apply_body(&entry.owner, 0, &inputs, node, tree, 0)?;
                    }
                }
                projection.mod_usage.resources.total_anim_tracks =
                    projection.motion.take_mod_claims();
                if let Some(sample) = usage.get_mut(layer_index) {
                    charge(sample, projection.mod_usage);
                }
            }
        }
        if !visible {
            projection.style.display_mode = DisplayMode::None;
            projection.motion = motion::Projection::default();
            projection.material = None;
        }
        if let Some(placement) = self.virtual_placements.get(&node.node) {
            placement.apply(&mut projection.style);
        }
        if self.virtual_scrolls.contains_key(&node.node) {
            projection.style.overflow_anchor = fret_core::layout::OverflowAnchor::None;
        }
        Ok(visible)
    }

    pub(super) fn capture_inspected_node(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        node: NodeId,
    ) -> Result<(), BundleError> {
        if let Some(index) = self.node_index(node) {
            let samples = self.sample_node(index, tree, store, false)?;
            self.properties.insert(node, samples);
        }
        Ok(())
    }

    #[cfg(feature = "source")]
    pub(crate) fn projected_property(
        &self,
        tree: &UiTree,
        store: &DataStore,
        node: NodeId,
        name: &str,
    ) -> Option<UiValue> {
        let index = self.live_node_index(node)?;
        if !self
            .invalidation
            .as_ref()
            .is_some_and(|dirty| dirty.has_pending_values(store))
        {
            return self.active_property(store, node, name).cloned();
        }
        let retained = &self.nodes[index];
        let mut dags = Vec::new();
        for property in &retained.props {
            dags.push((property.instance, property.binding.dag));
            dags.extend(
                property
                    .guards
                    .iter()
                    .map(|guard| (guard.instance, guard.dag)),
            );
        }
        dags.extend(
            retained
                .gates
                .iter()
                .map(|guard| (guard.instance, guard.dag)),
        );
        for caller in self.caller_styles.get(&index).into_iter().flatten() {
            let owner = &self.rom.owners[&self.instances[caller.instance].owner];
            for record in &owner.records[caller.record..owner.records[caller.record].end] {
                dags.extend(
                    owner
                        .refs(record)
                        .map(|binding| (caller.instance, binding.dag)),
                );
                if record.tag == rom::WHEN
                    && let Some(&dag) = owner.payload(record).first()
                {
                    dags.push((caller.instance, dag));
                }
            }
        }
        let probe = super::ports::BranchProbe::new(self, &dags).ok()?;
        let mut bytes = fret_core::runtime::FrameScratchBytes::default();
        probe.with_values(
            self,
            store,
            &mut vm::Scratch::Detached(tree, &mut bytes),
            self.environment,
            |scratch, values| {
                let mut reads = PropertyReads::new();
                let mut projection = Projection::new(
                    retained,
                    self,
                    tree,
                    Some(Vec::new()),
                    None,
                    &mut reads,
                    true,
                );
                projection.staged_text = Some(None);
                projection.probe = values;
                self.project_node(
                    index,
                    store,
                    scratch,
                    &mut [],
                    &mut projection,
                    NodePass {
                        present: retained.visible,
                        preview: false,
                        image: self.style_image(),
                    },
                )
                .ok()?;
                let samples = projection.properties?;
                let sample = samples
                    .iter()
                    .find(|sample| property_matches(&retained.tag, name, &sample.key))?;
                self.public_property_sample(store, sample).cloned()
            },
        )
    }

    pub(super) fn refresh_pseudo_preview(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let mut samples = std::collections::BTreeMap::new();
        let mut paint = Vec::new();
        if !self.pseudo_previews.is_empty() {
            for (index, node) in self.nodes.iter().enumerate() {
                if tree.kind(node.node).is_none() || tree.is_exiting_snapshot(node.node) {
                    continue;
                }
                if projected_pseudo(self, tree, node, true)
                    != projected_pseudo(self, tree, node, false)
                {
                    let preview = self.sample_node(index, tree, store, true)?;
                    let live = self.sample_node(index, tree, store, false)?;
                    for sample in &preview {
                        let Some(channel) =
                            MotionProperty::from_name(&sample.key).filter(|channel| {
                                matches!(
                                    channel,
                                    MotionProperty::Background
                                        | MotionProperty::BorderColor
                                        | MotionProperty::TextColor
                                        | MotionProperty::Tint
                                        | MotionProperty::Opacity
                                )
                            })
                        else {
                            continue;
                        };
                        if live
                            .iter()
                            .find(|live| live.key == sample.key)
                            .is_some_and(|live| live.published.value == sample.published.value)
                        {
                            continue;
                        }
                        if let Some(value) = self
                            .public_property_sample(store, sample)
                            .and_then(|value| channel.encode_sample(value))
                        {
                            paint.push((node.node, channel, value));
                        }
                    }
                    samples.insert(node.node, preview);
                }
            }
        }
        self.release_preview_paint(tree);
        for (node, channel, value) in paint {
            // Preview shares the paint compositor with motion. Active live writers keep ownership.
            if let Some(lease) = tree.lease_motion_sample(node, channel) {
                if tree.write_leased_motion_sample(lease, Some(value)) {
                    self.preview_paint.push(lease);
                } else {
                    tree.release_motion_sample(lease);
                }
            }
        }
        self.preview_properties = samples;
        Ok(())
    }

    pub(super) fn release_preview_paint(&mut self, tree: &mut UiTree) {
        for lease in self.preview_paint.drain(..) {
            tree.release_motion_sample(lease);
        }
    }

    fn sample_node(
        &self,
        index: usize,
        tree: &mut UiTree,
        store: &DataStore,
        preview: bool,
    ) -> Result<Vec<PropertySample>, BundleError> {
        let node = &self.nodes[index];
        let mut reads = PropertyReads::new();
        let mut projection =
            Projection::new(node, self, tree, Some(Vec::new()), None, &mut reads, true);
        self.project_node(
            index,
            store,
            &mut vm::Scratch::Live(tree),
            &mut [],
            &mut projection,
            NodePass {
                present: node.visible,
                preview,
                image: self.style_image(),
            },
        )?;
        Ok(projection.properties.unwrap_or_default())
    }
}

fn settle_motion(node: &mut Retained, mut motion: motion::Projection, faults: &mut [usize; 2]) {
    for fault in motion.delay_faults.drain(..) {
        let channel = usize::from(matches!(fault, motion::DelayFault::ZeroDivisor));
        faults[channel] += 1;
    }
    if motion.is_empty() {
        node.motion = None;
    } else if let Some(current) = &mut node.motion {
        **current = motion;
    } else {
        node.motion = Some(Box::new(motion));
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

fn resolved_image(
    bundle: &FretBundle,
    input: &Inputs<'_>,
    value: vm::ValueRef<'_>,
) -> Option<fret_render::TextureId> {
    let asset = bundle.asset(value.as_asset()?)?;
    (asset.kind == 2)
        .then(|| input.mount.textures.get(&asset.digest).copied())
        .flatten()
        .filter(|texture| texture.0 != 0)
}

struct NodePass<'a> {
    present: bool,
    preview: bool,
    image: Image<'a>,
}

struct ProjectionOutput<'a> {
    control: Option<&'a mut Vec<ControlProperty>>,
    samples: Option<Vec<PropertySample>>,
    reads: &'a mut PropertyReads,
    computed: &'a mut ComputedStyles,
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
    density: f32,
    root_font: f32,
    reduced_transparency: bool,
    split: Option<fret_core::runtime::SplitScopeConfig>,
    editor: Option<TextEditConfig>,
    max_lines: Option<std::num::NonZeroU16>,
    truncate: bool,
    projected_text_hash: Option<u64>,
    text_reveal: TextReveal,
    selectable: bool,
    hit: Option<fret_core::PointerFilter>,
    sprite_fit: fret_render::TextureFit,
    sprite: Option<SpriteProjection>,
    inline_icon: paint::InlineIcon,
    texture_fallback: TextureFallback,
    bg_image: Option<Option<BgImageProjection>>,
    color_matrix: Option<Option<fret_render::ColorMatrix>>,
    backdrop_saturation: Option<f32>,
    viewport: Option<(NodeKind, f32)>,
    material: Option<material::Projection>,
    transform: Option<Transform2d>,
    semantic_role: Option<SemanticsRole>,
    semantic_label: Option<Option<smol_str::SmolStr>>,
    semantic_description: Option<Option<smol_str::SmolStr>>,
    semantic_test_id: Option<Option<smol_str::SmolStr>>,
    semantic_value: Option<Option<smol_str::SmolStr>>,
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

pub(super) struct PreparedNode {
    pub(super) index: usize,
    style: NodeStyle,
    density: f32,
    computed: ComputedLengths,
    typography: typography::Typography,
    pub(super) text: Option<smol_str::SmolStr>,
    properties: Vec<PropertySample>,
    gradient: bool,
    transform: Option<Transform2d>,
    motion: motion::Projection,
    origin: (fret_core::ChangeSource, fret_core::SeatId),
    max_lines: Option<std::num::NonZeroU16>,
    truncate: bool,
    text_reveal: TextReveal,
    sprite: Option<SpriteProjection>,
    sprite_fit: fret_render::TextureFit,
    inline_icon: paint::InlineIcon,
    texture_fallback: TextureFallback,
    bg_image: Option<Option<BgImageProjection>>,
    color_matrix: Option<Option<fret_render::ColorMatrix>>,
    backdrop_saturation: Option<f32>,
}

#[derive(Clone, Copy)]
struct SpriteProjection {
    texture: fret_render::TextureId,
    uv: fret_render::UvRect,
    nine_slice: Option<fret_render::NineSliceInsets>,
    inset_scale: Option<f32>,
    nine_slice_style: Option<fret_render::NineSliceStyle>,
    radial_fill: Option<Option<f32>>,
    radial_start_angle: f32,
    radial_clockwise: bool,
}

impl Default for SpriteProjection {
    fn default() -> Self {
        Self {
            texture: fret_render::TextureId(0),
            uv: fret_render::UvRect::FULL,
            nine_slice: None,
            inset_scale: None,
            nine_slice_style: None,
            radial_fill: None,
            radial_start_angle: 0.0,
            radial_clockwise: true,
        }
    }
}

#[derive(Clone, Copy)]
struct BgImageProjection {
    texture: fret_render::TextureId,
    tint: fret_render::Color,
    fit: u8,
    repeat: u8,
    sampling: u8,
    slice_insets: [f32; 4],
}

#[derive(Default)]
struct TextureFallback {
    texture: Option<Option<fret_render::TextureId>>,
    color: Option<Option<fret_render::Color>>,
}

const MEDIA_NINE_SLICE_STYLE: u8 = 1 << 0;
const MEDIA_RADIAL_FILL: u8 = 1 << 1;
const MEDIA_BG_IMAGE: u8 = 1 << 2;
const MEDIA_COLOR_MATRIX: u8 = 1 << 3;
const MEDIA_BACKDROP_SATURATION: u8 = 1 << 4;
const MEDIA_FALLBACK_TEXTURE: u8 = 1 << 5;
const MEDIA_FALLBACK_COLOR: u8 = 1 << 6;
const MEDIA_INLINE_ICON: u8 = 1 << 7;

struct MediaProjection {
    sprite: Option<SpriteProjection>,
    sprite_fit: fret_render::TextureFit,
    inline_icon: paint::InlineIcon,
    texture_fallback: TextureFallback,
    bg_image: Option<Option<BgImageProjection>>,
    color_matrix: Option<Option<fret_render::ColorMatrix>>,
    backdrop_saturation: Option<f32>,
}

impl MediaProjection {
    fn publish(self, tree: &mut UiTree, id: NodeId, previous_mask: u8) -> Result<u8, BundleError> {
        let Self {
            sprite,
            sprite_fit,
            inline_icon,
            texture_fallback,
            bg_image,
            color_matrix,
            backdrop_saturation,
        } = self;
        use slotmap::Key as _;

        let mut mask = 0u8;
        if inline_icon.has_icon() {
            inline_icon.publish(tree, id)?;
            mask |= MEDIA_INLINE_ICON;
        } else if let Some(sprite) = sprite {
            let mut nine_slice = sprite.nine_slice;
            if let Some(scale) = sprite.inset_scale {
                nine_slice.get_or_insert_default().inset_scale = scale;
            }
            let kind = NodeKind::Sprite {
                texture: sprite.texture,
                uv: sprite.uv,
                nine_slice,
            };
            if tree.kind(id) != Some(&kind) {
                tree.node_mut(id)
                    .map_err(tree_error)?
                    .set_kind(kind)
                    .map_err(tree_error)?;
            }
            let _ = tree.set_sprite_fit(id, sprite_fit);
            if let Some(style) = sprite.nine_slice_style {
                mask |= MEDIA_NINE_SLICE_STYLE;
                if tree.nine_slice_style(id) != style {
                    tree.set_nine_slice_style(id, style).map_err(tree_error)?;
                }
            } else if previous_mask & MEDIA_NINE_SLICE_STYLE != 0 {
                let default = fret_render::NineSliceStyle::default();
                if tree.nine_slice_style(id) != default {
                    tree.set_nine_slice_style(id, default).map_err(tree_error)?;
                }
            }
            if let Some(amount) = sprite.radial_fill {
                mask |= MEDIA_RADIAL_FILL;
                let fill = amount
                    .filter(|amount| amount.is_finite() && *amount < 1.0)
                    .map(|amount| {
                        fret_render::SpriteRadialFill {
                            amount,
                            start_angle: sprite.radial_start_angle,
                            clockwise: sprite.radial_clockwise,
                        }
                        .sanitized()
                    });
                if tree.sprite_radial_fill(id) != fill {
                    tree.set_sprite_radial_fill(id, fill).map_err(tree_error)?;
                }
            } else if previous_mask & MEDIA_RADIAL_FILL != 0
                && tree.sprite_radial_fill(id).is_some()
            {
                tree.set_sprite_radial_fill(id, None).map_err(tree_error)?;
            }
        } else if previous_mask & MEDIA_INLINE_ICON != 0
            || matches!(tree.kind(id), Some(NodeKind::Sprite { .. }))
        {
            tree.node_mut(id)
                .map_err(tree_error)?
                .set_kind(NodeKind::Box)
                .map_err(tree_error)?;
        }
        mask |= texture_fallback.publish(tree, id, previous_mask)?;
        if let Some(bg_image) = bg_image {
            match bg_image {
                Some(bg) => {
                    mask |= MEDIA_BG_IMAGE;
                    let slot = (id.data().as_ffi() as u32) & 0x3fff_ffff;
                    let template_id = fret_render::PaintTemplateId(0x8000_0000 | slot);
                    let ink_ref = fret_render::PaintInkRef(slot);
                    tree.set_themed_paint_ink(None, ink_ref, bg.tint);
                    tree.set_bg_image_template(
                        template_id,
                        fret_render::BgImageRomTemplate {
                            asset_id: bg.texture.0,
                            tint: ink_ref,
                            fit: bg.fit,
                            repeat: bg.repeat,
                            sampling: bg.sampling,
                            flags: 0,
                            slice_insets: bg.slice_insets,
                        },
                    );
                    let themed = fret_core::ThemedBackground {
                        image: Some(template_id),
                        ..Default::default()
                    };
                    tree.set_node_themed_background(id, themed);
                }
                None => {
                    if previous_mask & MEDIA_BG_IMAGE != 0 {
                        tree.set_node_themed_background(id, fret_core::ThemedBackground::default());
                    }
                }
            }
        } else if previous_mask & MEDIA_BG_IMAGE != 0 {
            tree.set_node_themed_background(id, fret_core::ThemedBackground::default());
        }
        if let Some(matrix) = color_matrix {
            mask |= MEDIA_COLOR_MATRIX;
            if tree.color_matrix(id) != matrix.as_ref() {
                tree.set_color_matrix(id, matrix).map_err(tree_error)?;
            }
        } else if previous_mask & MEDIA_COLOR_MATRIX != 0 && tree.color_matrix(id).is_some() {
            tree.set_color_matrix(id, None).map_err(tree_error)?;
        }
        if let Some(saturation) = backdrop_saturation {
            mask |= MEDIA_BACKDROP_SATURATION;
            if tree.backdrop_saturation(id) != saturation {
                tree.set_backdrop_saturation(id, saturation)
                    .map_err(tree_error)?;
            }
        } else if previous_mask & MEDIA_BACKDROP_SATURATION != 0
            && tree.backdrop_saturation(id) != 1.0
        {
            tree.set_backdrop_saturation(id, 1.0).map_err(tree_error)?;
        }
        Ok(mask)
    }
}

impl TextureFallback {
    fn publish(self, tree: &mut UiTree, id: NodeId, previous_mask: u8) -> Result<u8, BundleError> {
        let mut mask = 0;
        if self.texture.is_some() {
            mask |= MEDIA_FALLBACK_TEXTURE;
        }
        if self.color.is_some() {
            mask |= MEDIA_FALLBACK_COLOR;
        }
        let apply = (mask | previous_mask) & (MEDIA_FALLBACK_TEXTURE | MEDIA_FALLBACK_COLOR);
        if apply != 0 {
            let mut resource = tree.texture_resource(id).copied().unwrap_or_default();
            if apply & MEDIA_FALLBACK_TEXTURE != 0 {
                resource.fallback_texture = self.texture.flatten();
            }
            if apply & MEDIA_FALLBACK_COLOR != 0 {
                resource.fallback_color = self.color.flatten();
            }
            tree.set_texture_resource(id, resource)
                .map_err(tree_error)?;
        }
        Ok(mask)
    }
}

#[derive(Default, Clone, Copy)]
struct TextReveal {
    visible_chars: Option<Option<u32>>,
    visible_ratio: Option<Option<f32>>,
    visible_chars_mode: Option<fret_core::text::VisibleCharsMode>,
    text_effect: Option<Option<fret_core::text::TextEffect>>,
    caret_color: Option<Option<fret_render::Color>>,
    selection_color: Option<Option<fret_render::Color>>,
    placeholder_color: Option<Option<fret_render::Color>>,
}

impl TextReveal {
    const CHARS: u8 = 1 << 0;
    const RATIO: u8 = 1 << 1;
    const MODE: u8 = 1 << 2;
    const EFFECT: u8 = 1 << 3;
    const CARET: u8 = 1 << 4;
    const SELECTION: u8 = 1 << 5;
    const PLACEHOLDER: u8 = 1 << 6;

    fn mask(&self) -> u8 {
        (u8::from(self.visible_chars.is_some()) * Self::CHARS)
            | (u8::from(self.visible_ratio.is_some()) * Self::RATIO)
            | (u8::from(self.visible_chars_mode.is_some()) * Self::MODE)
            | (u8::from(self.text_effect.is_some()) * Self::EFFECT)
            | (u8::from(self.caret_color.is_some()) * Self::CARET)
            | (u8::from(self.selection_color.is_some()) * Self::SELECTION)
            | (u8::from(self.placeholder_color.is_some()) * Self::PLACEHOLDER)
    }

    fn publish(self, tree: &mut UiTree, id: NodeId, previous_mask: u8) -> Result<u8, BundleError> {
        let mask = self.mask();
        if mask == 0 && previous_mask == 0 {
            return Ok(0);
        }
        if tree.text_content(id).is_none() {
            return Ok(0);
        }
        let mut style = tree.text_style(id).cloned().unwrap_or_default();
        if let Some(chars) = self.visible_chars {
            style.visible_chars = chars;
        } else if previous_mask & Self::CHARS != 0 {
            style.visible_chars = None;
        }
        if let Some(ratio) = self.visible_ratio {
            style.visible_ratio = ratio;
        } else if previous_mask & Self::RATIO != 0 {
            style.visible_ratio = None;
        }
        if let Some(mode) = self.visible_chars_mode {
            style.visible_chars_mode = mode;
        } else if previous_mask & Self::MODE != 0 {
            style.visible_chars_mode = fret_core::text::VisibleCharsMode::AfterShaping;
        }
        if let Some(effect) = self.text_effect {
            style.text_effect = effect;
        } else if previous_mask & Self::EFFECT != 0 {
            style.text_effect = None;
        }
        if let Some(color) = self.caret_color {
            style.caret_color = color;
        } else if previous_mask & Self::CARET != 0 {
            style.caret_color = None;
        }
        if let Some(color) = self.selection_color {
            style.selection_color = color;
        } else if previous_mask & Self::SELECTION != 0 {
            style.selection_color = None;
        }
        if let Some(color) = self.placeholder_color {
            style.placeholder_color = color;
        } else if previous_mask & Self::PLACEHOLDER != 0 {
            style.placeholder_color = None;
        }
        let next = (style != fret_core::text::TextStyle::default()).then_some(style);
        tree.node_mut(id)
            .map_err(tree_error)?
            .set_text_style(next)
            .map_err(tree_error)?;
        Ok(mask)
    }
}

struct Published {
    visible: bool,
    transform: bool,
    gradient: bool,
    material: bool,
    text_reveal_mask: u8,
    media_mask: u8,
    authored_pseudo_mask: PseudoState,
    authored_display: DisplayMode,
    projected_text_hash: Option<u64>,
    motion: motion::Projection,
    drag: DragConfig,
    properties: Vec<PropertySample>,
    host_slot_style: Option<Box<NodeStyle>>,
}

pub(super) fn property_key(tag: &str, name: &str) -> smol_str::SmolStr {
    if !name.contains('_') {
        return crate::schema::canonical_property(tag, name).into();
    }
    let mut normalized = smol_str::SmolStrBuilder::new();
    for (index, segment) in name.split('_').enumerate() {
        if index != 0 {
            normalized.push('-');
        }
        normalized.push_str(segment);
    }
    let normalized = normalized.finish();
    let canonical = crate::schema::canonical_property(tag, &normalized);
    if canonical == normalized.as_str() {
        normalized
    } else {
        canonical.into()
    }
}

pub(super) fn property_matches(tag: &str, name: &str, key: &str) -> bool {
    let name = match name {
        "color_matrix" => "color-matrix",
        "focus_mode" => "focus-mode",
        _ => name,
    };
    crate::schema::canonical_property(tag, name)
        .bytes()
        .map(|byte| if byte == b'_' { b'-' } else { byte })
        .eq(key.bytes())
}

impl<'a> Projection<'a> {
    fn new(
        node: &Retained,
        mount: &MountedBundle,
        tree: &UiTree,
        properties: Option<Vec<PropertySample>>,
        mut control: Option<&'a mut Vec<ControlProperty>>,
        reads: &'a mut PropertyReads,
        inspect_only: bool,
    ) -> Self {
        if let Some(properties) = &mut control {
            for property in properties.iter_mut() {
                property.previous = property.active.then(|| property.published.value.clone());
                property.active = false;
            }
        }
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
            computed: ComputedLengths::default(),
            key: None,
            typography: Default::default(),
            staged_text: None,
            typography_reset: tree.portal_host(node.node).is_some(),
            density: mount.environment.map_or(1.0, |env| env.scale),
            root_font: mount
                .environment
                .map_or(16.0, |env| env.viewport.root_font_size),
            reduced_transparency: mount
                .environment
                .is_some_and(|env| env.reduced_transparency),
            split: None,
            editor: node.defaults.editor,
            max_lines: None,
            truncate: false,
            projected_text_hash: node.projected_text_hash,
            text_reveal: TextReveal::default(),
            selectable: false,
            hit: None,
            sprite_fit: fret_render::TextureFit::Fill,
            inline_icon: paint::InlineIcon::default(),
            texture_fallback: TextureFallback::default(),
            sprite: matches!(node.defaults.kind, NodeKind::Sprite { .. })
                .then(SpriteProjection::default),
            bg_image: None,
            color_matrix: None,
            backdrop_saturation: None,
            viewport: matches!(node.defaults.kind, NodeKind::Viewport { .. })
                .then(|| (node.defaults.kind.clone(), 1.0)),
            material: None,
            transform: None,
            semantic_role: None,
            semantic_label: None,
            semantic_description: None,
            semantic_test_id: None,
            semantic_value: None,
            local_pseudo_mask: PseudoState::empty(),
            local_pseudo_bits: PseudoState::empty(),
            semantic_range: [None; 3],
            labelled_by: None,
            described_by: None,
            forward_focus: None,
            clear_text: None,
            semantic_hidden: false,
            semantic_invalid: None,
            semantic_busy: None,
            semantic_live: None,
            semantic_keyshortcuts: None,
            semantic_expanded: None,
            semantic_required: None,
            semantic_error_message: None,
            semantic_orientation: None,
            semantic_sort: None,
            semantic_current: None,
            semantic_role_description: None,
            drag_properties: Default::default(),
            drag_preview: None,
            properties,
            control_properties: control,
            inspect_only,
            property_origin: StyleOrigin::Inline,
            property_reads: reads,
            probe: None,
            motion: motion::Projection::default(),
            mod_usage: ModFrameUsage::default(),
            origin,
        }
    }

    fn bind(
        &mut self,
        bundle: &FretBundle,
        binding: Binding,
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut vm::Scratch<'_>,
    ) -> Result<(), BundleError> {
        let name = bundle.string(binding.name).ok_or(rom::INVALID)?;
        if binding.taint != TAINT_PUBLIC {
            if node.secret {
                self.sample_property(name, binding, input, node, None);
                if !self.inspect_only
                    && self.staged_text.is_none()
                    && node.defaults.editor.is_some()
                    && matches!(name, "text" | "value")
                {
                    let mut next_hash = self.projected_text_hash;
                    vm::evaluate_in_with(bundle, binding.dag, input, tree, |result, tree| {
                        let Some(resolved) = result
                            .value()
                            .as_secret_text()
                            .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        else {
                            return Ok(());
                        };
                        let (hash, next) = paint::changed_editor_text(
                            tree.tree(),
                            node.node,
                            resolved,
                            node.projected_text_hash,
                        );
                        if let Some(text) = next {
                            if paint::set_editor_text(
                                tree.live().ok_or(rom::INVALID)?,
                                node.node,
                                text,
                            )? {
                                next_hash = Some(hash);
                            }
                        } else {
                            next_hash = Some(hash);
                        }
                        Ok::<(), BundleError>(())
                    })
                    .unwrap_or(Ok(()))?;
                    self.projected_text_hash = next_hash;
                }
            }
            return Ok(());
        }
        if name.starts_with('@') && name != "@split_scope:apply" {
            return Ok(());
        }
        if !self.inspect_only
            && self.typography.pooled(bundle, binding, input, tree)
            && !self.captures_values()
        {
            return Ok(());
        }
        let text_binding = matches!(name, "text" | "rich" | "rich_text" | "content" | "value")
            && !node.secret
            && tree.tree().text_content(node.node).is_some();
        let evaluated = vm::evaluate_in_with(bundle, binding.dag, input, tree, |result, tree| {
            self.apply_bound_value(
                bundle,
                ProjectedBinding {
                    binding,
                    name,
                    text: text_binding,
                },
                input,
                node,
                result.value(),
                tree,
            )
        });
        match evaluated {
            Ok(outcome) => outcome,
            Err(vm::VmFault::Budget) => Ok(()),
            Err(_) => {
                self.sample_property(name, binding, input, node, None);
                if text_binding && let Some(staged) = &mut self.staged_text {
                    *staged = Some(smol_str::SmolStr::default());
                } else if !self.inspect_only
                    && text_binding
                    && tree
                        .tree()
                        .text_content(node.node)
                        .is_some_and(|text| !text.as_str().is_empty())
                {
                    tree.live()
                        .ok_or(rom::INVALID)?
                        .node_mut(node.node)
                        .map_err(tree_error)?
                        .set_text("")
                        .map_err(tree_error)?;
                }
                Ok(())
            }
        }
    }

    #[inline(never)]
    fn apply_bound_value(
        &mut self,
        bundle: &FretBundle,
        ProjectedBinding {
            binding,
            name,
            text: text_binding,
        }: ProjectedBinding<'_>,
        input: &Inputs<'_>,
        node: &Retained,
        value: vm::ValueRef<'_>,
        tree: &mut vm::Scratch<'_>,
    ) -> Result<(), BundleError> {
        if self.captures_values() && !name.starts_with('@') {
            let previous = self.control_properties.as_ref().and_then(|properties| {
                properties
                    .iter()
                    .find(|property| property_matches(&node.tag, name, &property.key))
                    .and_then(|property| property.published.value.as_ref())
            });
            let public_value = (!node.secret)
                .then(|| {
                    if self.reduced_transparency && name == "scrim_blur" {
                        Some(UiValue::F64(0.0))
                    } else {
                        control_keyword_value(name, value).or_else(|| {
                            super::events::host_value_reusing(
                                value,
                                &input.mount.record_fields,
                                tree,
                                0,
                                previous,
                            )
                        })
                    }
                })
                .flatten();
            self.sample_property(name, binding, input, node, public_value);
        }
        if self.inspect_only {
            return Ok(());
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
            if let Some(staged) = &mut self.staged_text {
                if let Some(text) = value
                    .as_text()
                    .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                {
                    *staged = Some(text.into());
                } else if value.as_span().is_some() || value.span_count().is_some() {
                    return Err(rom::INVALID.into());
                }
                return Ok(());
            }
            return paint::set_text(
                tree.live().ok_or(rom::INVALID)?,
                node.node,
                bundle,
                value,
                self.editor.is_some(),
                node.projected_text_hash,
                &mut self.projected_text_hash,
            );
        }
        match name {
            "key" if node.parent.is_some() => {
                use fret_core::value::NodeKey;

                let text = value
                    .as_text()
                    .and_then(|text| text.resolve(tree, bundle.text_bytes()));
                let previous = tree.tree().key(node.node);
                if let Some(text) = text.filter(|text| !text.starts_with('\0')) {
                    if previous != Some(text) {
                        self.key = Some(Some(NodeKey::Text(text).encode()));
                    }
                } else {
                    let key = text
                        .map(NodeKey::Text)
                        .or_else(|| value.as_u64().map(NodeKey::Unsigned))
                        .or_else(|| value.as_i64().map(NodeKey::Signed))
                        .map(NodeKey::encode);
                    if previous != key.as_deref() {
                        self.key = Some(key);
                    }
                }
            }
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
                if spacer_horizontal(node.node, tree.tree()) {
                    self.style.w = next;
                } else {
                    self.style.h = next;
                }
            }
            "split_scope" | "@split_scope:apply" => self.split = self.split_config(value),
            "role" | "a11y_role" => {
                self.semantic_role = authored_name(value, SemanticsRole::AUTHORED_NAMES)
                    .and_then(SemanticsRole::from_name)
                    .or_else(|| {
                        enum_value(
                            value,
                            &[
                                ("column_header", SemanticsRole::ColumnHeader),
                                ("list_item", SemanticsRole::ListItem),
                                ("tree_item", SemanticsRole::TreeItem),
                                ("grid_cell", SemanticsRole::GridCell),
                                ("menu_bar", SemanticsRole::MenuBar),
                                ("menu_item", SemanticsRole::MenuItem),
                                ("menu_item_checkbox", SemanticsRole::MenuItemCheckBox),
                                ("menu_item_radio", SemanticsRole::MenuItemRadio),
                                ("radio_group", SemanticsRole::RadioGroup),
                                ("tab_list", SemanticsRole::Tabs),
                                ("tab_panel", SemanticsRole::TabPanel),
                                ("spin_button", SemanticsRole::SpinButton),
                                ("alert_dialog", SemanticsRole::AlertDialog),
                                ("progress_bar", SemanticsRole::ProgressIndicator),
                            ],
                        )
                    });
            }
            "a11y_label" | "aria_label" => {
                self.semantic_label = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            "a11y_description" | "aria_description" | "description" => {
                self.semantic_description = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            "test_id" => {
                self.semantic_test_id = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            "disabled" => {
                if let Some(enabled) = value.as_bool() {
                    self.local_pseudo_mask.insert(PseudoState::DISABLED);
                    self.local_pseudo_bits.set(PseudoState::DISABLED, enabled);
                }
            }
            "read_only" | "readonly" => {
                if let Some(enabled) = value.as_bool() {
                    self.local_pseudo_mask.insert(PseudoState::READ_ONLY);
                    self.local_pseudo_bits.set(PseudoState::READ_ONLY, enabled);
                }
            }
            "selected" => {
                if let Some(enabled) = value.as_bool() {
                    self.local_pseudo_mask.insert(PseudoState::SELECTED);
                    self.local_pseudo_bits.set(PseudoState::SELECTED, enabled);
                }
            }
            "checked" => {
                if let Some(enabled) = value.as_bool() {
                    self.local_pseudo_mask.insert(PseudoState::CHECKED);
                    self.local_pseudo_bits.set(PseudoState::CHECKED, enabled);
                }
            }
            "a11y_keyshortcuts" | "aria_keyshortcuts" => {
                self.semantic_keyshortcuts = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            "a11y_live" | "aria_live" => {
                use fret_core::semantics::LiveRegion as L;
                self.semantic_live = enum_value(
                    value,
                    &[
                        ("off", None),
                        ("polite", Some(L::Polite)),
                        ("assertive", Some(L::Assertive)),
                    ],
                );
            }
            "aria_busy" => self.semantic_busy = value.as_bool(),
            "aria_expanded" => self.semantic_expanded = Some(value.as_bool()),
            "aria_required" => self.semantic_required = Some(value.as_bool()),
            "aria_errormessage" => self.semantic_error_message = Some(input.handle(value)),
            "aria_orientation" => {
                self.semantic_orientation = Some(enum_value(
                    value,
                    &[
                        ("horizontal", Orientation::Horizontal),
                        ("vertical", Orientation::Vertical),
                    ],
                ));
            }
            "aria_sort" => {
                self.semantic_sort = Some(enum_value(
                    value,
                    &[
                        ("none", SortDirection::None),
                        ("ascending", SortDirection::Ascending),
                        ("descending", SortDirection::Descending),
                        ("other", SortDirection::Other),
                    ],
                ));
            }
            "aria_current" => {
                self.semantic_current = Some(
                    value
                        .as_bool()
                        .map(|current| {
                            if current {
                                AriaCurrent::True
                            } else {
                                AriaCurrent::False
                            }
                        })
                        .or_else(|| {
                            enum_value(
                                value,
                                &[
                                    ("page", AriaCurrent::Page),
                                    ("step", AriaCurrent::Step),
                                    ("location", AriaCurrent::Location),
                                    ("date", AriaCurrent::Date),
                                    ("time", AriaCurrent::Time),
                                ],
                            )
                        }),
                );
            }
            "aria_roledescription" => {
                self.semantic_role_description = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            "aria_valuetext" => {
                self.semantic_value = Some(
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new),
                );
            }
            "aria_valuenow" | "aria_valuemin" | "aria_valuemax" => {
                let index = match name {
                    "aria_valuenow" => 0,
                    "aria_valuemin" => 1,
                    _ => 2,
                };
                self.semantic_range[index] = Some(
                    value
                        .as_f64()
                        .or_else(|| value.as_i64().map(|value| value as f64))
                        .filter(|value| value.is_finite()),
                );
            }
            "a11y" => self.semantic_hidden = variant(value, "decorative"),
            "labelled_by" | "aria_labelled_by" | "aria_labelledby" => {
                self.labelled_by = Some(input.handle(value))
            }
            "described_by" | "aria_described_by" | "aria_describedby" => {
                self.described_by = Some(input.handle(value))
            }
            "forward_focus" => self.forward_focus = Some(input.handle(value)),
            "clear_text" => self.clear_text = Some(input.handle(value)),
            "aria_hidden" => self.semantic_hidden = value.as_bool().unwrap_or(false),
            "aria_invalid" | "a11y_invalid" => {
                self.semantic_invalid = value.as_bool();
                if let Some(invalid) = value.as_bool() {
                    self.local_pseudo_mask.insert(PseudoState::INVALID);
                    self.local_pseudo_bits.set(PseudoState::INVALID, invalid);
                }
            }
            "color" => {
                if let Some(color) = value.as_color() {
                    self.style.text_color = color;
                    if node.tag == "icon" {
                        self.style.tint = color;
                    }
                    self.typography
                        .overrides
                        .insert(fret_core::runtime::LayoutNodeFlags::OVERRIDE_COLOR);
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
            "outline" => {
                // Record members are sorted by name: color, optional offset, width.
                let ring = (|| {
                    let len = value.len()?;
                    let color = value.field(0)?.as_color()?;
                    let width = self.pixels(value.field(len.checked_sub(1)?)?)?.max(0.0);
                    let offset = if len == 3 {
                        value
                            .field(1)
                            .and_then(|value| self.pixels(value))
                            .unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    let limit = if input.layer.is_some() {
                        8.0 * self.density
                    } else {
                        f32::MAX
                    };
                    Some((color, width.min(limit), offset.clamp(-limit, limit)))
                })();
                if ring.is_some() || self.style.decoration.is_some() {
                    let (color, width, offset) = ring.unwrap_or_default();
                    let paint = self.style.decoration.get_or_insert_default();
                    paint.ring_color = color;
                    paint.ring_width = width;
                    paint.ring_offset = offset;
                }
            }
            "box_shadow" => {
                let limit = input.layer.map(|layer| layer.summary.max_blur_radius_dp);
                let shadow = paint::box_shadow(value, self.density, self.root_font, limit);
                if let Some(shadow) = shadow
                    && limit.is_some()
                {
                    let radius_dp = shadow.blur / self.density.max(f32::MIN_POSITIVE);
                    self.mod_usage.blur_radius_dp = self.mod_usage.blur_radius_dp.max(radius_dp);
                    self.mod_usage.resources.offscreen_layers += u32::from(radius_dp > 0.0);
                }
                if shadow.is_some() || self.style.decoration.is_some() {
                    let paint = self.style.decoration.get_or_insert_default();
                    paint.shadows.clear();
                    paint.shadows.extend(shadow);
                }
            }
            "clip_path" => self.style.clip_path = paint::clip_path(value, self.density),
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
            "visible_chars" => {
                if value.is_null() == Ok(true) {
                    self.text_reveal.visible_chars = Some(None);
                } else if let Some(count) = value
                    .as_i64()
                    .and_then(|n| u32::try_from(n).ok())
                    .or_else(|| value.as_u64().and_then(|n| u32::try_from(n).ok()))
                {
                    self.text_reveal.visible_chars = Some(Some(count));
                }
            }
            "visible_ratio" => {
                if value.is_null() == Ok(true) {
                    self.text_reveal.visible_ratio = Some(None);
                } else if let Some(ratio) = value.as_f64().filter(|n| n.is_finite()) {
                    self.text_reveal.visible_ratio = Some(Some((ratio as f32).clamp(0.0, 1.0)));
                }
            }
            "visible_chars_mode" => {
                use fret_core::text::VisibleCharsMode as M;
                if let Some(mode) = enum_value(
                    value,
                    &[
                        ("after_shaping", M::AfterShaping),
                        ("after-shaping", M::AfterShaping),
                        ("before_shaping", M::BeforeShaping),
                        ("before-shaping", M::BeforeShaping),
                    ],
                ) {
                    self.text_reveal.visible_chars_mode = Some(mode);
                }
            }
            "text_effect" => {
                if value.is_null() == Ok(true) {
                    self.text_reveal.text_effect = Some(None);
                } else if let Some(text) = value
                    .as_text()
                    .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                    && let Some(effect) = crate::patch::parse_text_effect(text)
                {
                    self.text_reveal.text_effect = Some(effect);
                }
            }
            "caret_color" => {
                if value.is_null() == Ok(true) {
                    self.text_reveal.caret_color = Some(None);
                } else if let Some(color) = value.as_color() {
                    self.text_reveal.caret_color = Some(Some(color));
                }
            }
            "selection_color" => {
                if value.is_null() == Ok(true) {
                    self.text_reveal.selection_color = Some(None);
                } else if let Some(color) = value.as_color() {
                    self.text_reveal.selection_color = Some(Some(color));
                }
            }
            "placeholder_color" => {
                if value.is_null() == Ok(true) {
                    self.text_reveal.placeholder_color = Some(None);
                } else if let Some(color) = value.as_color() {
                    self.text_reveal.placeholder_color = Some(Some(color));
                }
            }
            "selectable" => {
                self.selectable = value.as_bool().unwrap_or(false);
            }
            "hit" => {
                use fret_core::PointerFilter as P;
                self.hit = enum_value(
                    value,
                    &[
                        ("opaque", P::Stop),
                        ("force", P::Stop),
                        ("passthrough", P::IgnoreSelf),
                        ("none", P::IgnoreTree),
                    ],
                );
            }
            "x" | "y" | "rotate" | "scale" | "scale_x" | "scale_y" | "pivot" | "origin_x"
            | "origin_y" => {
                motion::project_transform(
                    &mut self.transform,
                    name,
                    value,
                    input.motion_units(),
                    input.layer.map(|layer| layer.summary.max_blur_radius_dp),
                );
            }
            "src" | "image" | "icon" => {
                let kind = if name == "icon" { 1 } else { 2 };
                let asset = value
                    .as_asset()
                    .and_then(|id| bundle.asset(id))
                    .filter(|asset| asset.kind == kind);
                let texture =
                    asset.and_then(|asset| input.mount.textures.get(&asset.digest).copied());
                if matches!(node.tag.as_str(), "image" | "icon") {
                    if let Some(texture) = texture {
                        self.sprite.get_or_insert_default().texture = texture;
                        self.inline_icon.asset = None;
                    } else if node.tag == "icon"
                        && name == "icon"
                        && let Some(icon) = asset
                            .and_then(|asset| input.mount.icons.get(&asset.digest))
                            .cloned()
                    {
                        self.inline_icon.asset = Some(icon);
                        self.sprite = None;
                    } else {
                        self.sprite = None;
                        if name == "icon" {
                            self.inline_icon.asset = None;
                        }
                    }
                }
            }
            "fill" if node.tag == "icon" => {
                if let Some(color) = value.as_color() {
                    self.style.tint = color;
                    self.style.text_color = color;
                    self.typography
                        .overrides
                        .insert(fret_core::runtime::LayoutNodeFlags::OVERRIDE_COLOR);
                }
            }
            "path" if node.tag == "icon" => self.inline_icon.read_path(
                value
                    .as_text()
                    .and_then(|text| text.resolve(tree, bundle.text_bytes())),
                tree.tree().kind(node.node),
            ),
            "view_box" if node.tag == "icon" => {
                self.inline_icon.view_box = (|| {
                    let x = number(value.field(0)?)?;
                    let y = number(value.field(1)?)?;
                    let w = number(value.field(2)?)?;
                    let h = number(value.field(3)?)?;
                    (w > 0.0 && h > 0.0 && (x + w).is_finite() && (y + h).is_finite())
                        .then(|| fret_render::Rect::new(x, y, w, h))
                })();
            }
            "stroke_width" if node.tag == "icon" => {
                self.inline_icon.stroke_width = self.pixels(value)
            }
            "fill_rule" if node.tag == "icon" => {
                self.inline_icon.even_odd = Some(variant(value, "evenodd"))
            }
            "stroke_linecap" if node.tag == "icon" => {
                use fret_render::StrokeLineCap as Cap;
                self.inline_icon.cap = enum_value(
                    value,
                    &[
                        ("butt", Cap::Butt),
                        ("round", Cap::Round),
                        ("square", Cap::Square),
                    ],
                );
            }
            "stroke_linejoin" if node.tag == "icon" => {
                use fret_render::StrokeLineJoin as Join;
                self.inline_icon.join = enum_value(
                    value,
                    &[
                        ("miter", Join::Miter),
                        ("round", Join::Round),
                        ("bevel", Join::Bevel),
                    ],
                );
            }
            "fit" => {
                use fret_render::TextureFit as Fit;
                let fit = enum_value(
                    value,
                    &[
                        ("contain", Fit::Contain),
                        ("cover", Fit::Cover),
                        ("fill", Fit::Fill),
                        ("stretch", Fit::Fill),
                    ],
                );
                if let Some((NodeKind::Viewport { fit: current, .. }, _)) = &mut self.viewport {
                    if let Some(fit) = fit {
                        *current = fit;
                    }
                } else {
                    self.sprite_fit = fit.unwrap_or_default();
                }
            }
            "fallback_texture" => {
                self.texture_fallback.texture = Some(resolved_image(bundle, input, value));
            }
            "fallback_color" => {
                self.texture_fallback.color = Some(value.as_color());
            }
            "texture" | "uv" | "interactive" | "stretch_shrink" => {
                let resolved_uv = |value: vm::ValueRef<'_>| {
                    Some(fret_render::UvRect {
                        u0: number(value.field(0)?)?,
                        v0: number(value.field(1)?)?,
                        u1: number(value.field(2)?)?,
                        v1: number(value.field(3)?)?,
                    })
                };
                if let Some((
                    NodeKind::Viewport {
                        texture,
                        uv,
                        interactive,
                        ..
                    },
                    shrink,
                )) = &mut self.viewport
                {
                    match name {
                        "texture" => *texture = resolved_image(bundle, input, value),
                        "uv" => *uv = resolved_uv(value).unwrap_or(fret_render::UvRect::FULL),
                        "interactive" => *interactive = value.as_bool().unwrap_or_default(),
                        _ => *shrink = number(value).unwrap_or(1.0),
                    }
                } else if let Some(sprite) = &mut self.sprite {
                    match name {
                        "texture" => {
                            sprite.texture = resolved_image(bundle, input, value)
                                .unwrap_or(fret_render::TextureId(0));
                        }
                        "uv" => {
                            sprite.uv = resolved_uv(value).unwrap_or(fret_render::UvRect::FULL);
                        }
                        _ => {}
                    }
                }
            }
            "nine_slice" | "inset_scale" | "nine_slice_x" | "nine_slice_y" | "omit_center"
            | "radial_fill" | "radial_start_angle" | "radial_clockwise" => {
                let density = self.density;
                let root_font = self.root_font;
                let inset_value = |v: vm::ValueRef<'_>| {
                    v.as_length()
                        .and_then(|len| match len.to_core(density)? {
                            Length::Px(n) => Some(n),
                            Length::Rem(n) => Some(n * root_font),
                            _ => None,
                        })
                        .or_else(|| number(v))
                };
                if let Some(sprite) = &mut self.sprite {
                    match name {
                        "nine_slice" => {
                            if value.is_null() == Ok(true) {
                                sprite.nine_slice = None;
                            } else if let Some(all) = inset_value(value) {
                                sprite.nine_slice = Some(fret_render::NineSliceInsets::all(all));
                            } else if value.len() == Some(4)
                                && let (Some(left), Some(top), Some(right), Some(bottom)) = (
                                    value.field(0).and_then(inset_value),
                                    value.field(1).and_then(inset_value),
                                    value.field(2).and_then(inset_value),
                                    value.field(3).and_then(inset_value),
                                )
                            {
                                sprite.nine_slice = Some(fret_render::NineSliceInsets {
                                    left,
                                    top,
                                    right,
                                    bottom,
                                    inset_scale: sprite.inset_scale.unwrap_or(1.0),
                                });
                            }
                        }
                        "inset_scale" => {
                            sprite.inset_scale =
                                number(value).filter(|n| n.is_finite() && *n > 0.0);
                        }
                        "nine_slice_x" | "nine_slice_y" => {
                            use fret_render::AxisStretchMode as M;
                            let mode = enum_value(
                                value,
                                &[
                                    ("stretch", M::Stretch),
                                    ("tile", M::Tile),
                                    ("tile_fit", M::TileFit),
                                    ("tile-fit", M::TileFit),
                                ],
                            )
                            .or_else(|| {
                                let text = value
                                    .as_text()
                                    .and_then(|t| t.resolve(tree, bundle.text_bytes()))?;
                                match text {
                                    "stretch" => Some(M::Stretch),
                                    "tile" => Some(M::Tile),
                                    "tile-fit" | "tile_fit" => Some(M::TileFit),
                                    _ => None,
                                }
                            });
                            if let Some(mode) = mode {
                                let style = sprite.nine_slice_style.get_or_insert_default();
                                if name == "nine_slice_x" {
                                    style.horizontal_stretch = mode;
                                } else {
                                    style.vertical_stretch = mode;
                                }
                            }
                        }
                        "omit_center" => {
                            if let Some(omit) = value.as_bool() {
                                sprite.nine_slice_style.get_or_insert_default().omit_center = omit;
                            }
                        }
                        "radial_fill" => {
                            if value.is_null() == Ok(true) {
                                sprite.radial_fill = Some(None);
                            } else if let Some(amount) = number(value) {
                                sprite.radial_fill = Some(Some(amount));
                            }
                        }
                        "radial_start_angle" => {
                            if let Some(angle) = number(value) {
                                sprite.radial_start_angle = angle;
                            }
                        }
                        "radial_clockwise" => {
                            if let Some(clockwise) = value.as_bool() {
                                sprite.radial_clockwise = clockwise;
                            }
                        }
                        _ => {}
                    }
                }
            }
            "bg_image" => {
                if binding.pool == 4
                    && let Some(desc) = bundle.bg_image_template(binding.handle)
                {
                    let texture = bundle
                        .asset(desc.asset_id)
                        .filter(|asset| asset.kind == 2)
                        .and_then(|asset| input.mount.textures.get(&asset.digest).copied());
                    if let Some(texture) = texture {
                        let tint = if let Some((schema, slot)) = desc.tint.as_token() {
                            input
                                .token(u16::from(schema), slot)
                                .filter(|(token, _, _)| token.tag == 0)
                                .map(|(token, _, _)| {
                                    let [r, g, b, a] = token.words.map(f32::from_bits);
                                    fret_render::Color::from_linear(r, g, b, a)
                                })
                                .unwrap_or(fret_render::Color::WHITE)
                        } else if (desc.tint.0 & 0xC000_0000) == 0 {
                            bundle
                                .solid_ink(desc.tint.0)
                                .map(|[r, g, b, a]| fret_render::Color::from_linear(r, g, b, a))
                                .unwrap_or(fret_render::Color::WHITE)
                        } else {
                            fret_render::Color::WHITE
                        };
                        self.bg_image = Some(Some(BgImageProjection {
                            texture,
                            tint,
                            fit: desc.fit,
                            repeat: desc.repeat,
                            sampling: desc.sampling,
                            slice_insets: [
                                desc.slice_top,
                                desc.slice_bottom,
                                desc.slice_start,
                                desc.slice_end,
                            ],
                        }));
                    } else {
                        self.bg_image = Some(None);
                    }
                } else if value.is_null() == Ok(true) {
                    self.bg_image = Some(None);
                } else if let Some(count) = value.len() {
                    let mut texture = None;
                    let mut tint = fret_render::Color::WHITE;
                    let mut fit = 0u8;
                    let mut repeat = 0u8;
                    let mut sampling = 0u8;
                    let mut slice_insets = [0.0f32; 4];
                    for index in 0..count {
                        let Some(field) = value.field(index) else {
                            continue;
                        };
                        if let Some(asset_id) = field.as_asset() {
                            texture = bundle
                                .asset(asset_id)
                                .filter(|asset| asset.kind == 2)
                                .and_then(|asset| input.mount.textures.get(&asset.digest).copied());
                        } else if let Some(color) = field.as_color() {
                            tint = color;
                        } else if let Some(mode) = enum_value(
                            field,
                            &[("fill", 0), ("contain", 1), ("cover", 2), ("scale_down", 3)],
                        ) {
                            fit = mode;
                        } else if let Some(mode) =
                            enum_value(field, &[("none", 0), ("x", 1), ("y", 2), ("both", 3)])
                        {
                            repeat = mode;
                        } else if let Some(mode) =
                            enum_value(field, &[("linear", 0), ("nearest", 1)])
                        {
                            sampling = mode;
                        } else if field.len() == Some(4) {
                            // Lexical key order for { top, bottom, start, end } is [bottom, end, start, top].
                            let edge = |i| {
                                field
                                    .field(i)
                                    .and_then(|v| self.pixels(v).or_else(|| number(v)))
                                    .unwrap_or(0.0)
                                    .max(0.0)
                            };
                            slice_insets = [edge(3), edge(0), edge(2), edge(1)];
                        }
                    }
                    self.bg_image = Some(texture.map(|texture| BgImageProjection {
                        texture,
                        tint,
                        fit,
                        repeat,
                        sampling,
                        slice_insets,
                    }));
                }
            }
            "color_matrix" | "filter" => {
                if value.is_null() == Ok(true) {
                    self.color_matrix = Some(None);
                } else if let Some(text) = value
                    .as_text()
                    .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                    && let Some(matrix) = crate::patch::parse_color_matrix(text)
                {
                    self.color_matrix = Some(matrix);
                }
            }
            "backdrop_saturation" => {
                if value.is_null() == Ok(true) {
                    self.backdrop_saturation = Some(1.0);
                } else if let Some(sat) = number(value).filter(|&n| n >= 0.0) {
                    self.backdrop_saturation = Some(sat);
                }
            }
            "id" if node.tag == "render_slot" => {
                if let Some(id) = value.as_i64().and_then(|id| u32::try_from(id).ok()) {
                    let kind = NodeKind::RenderSlot { id };
                    if tree.tree().kind(node.node) != Some(&kind) {
                        tree.live()
                            .ok_or(rom::INVALID)?
                            .node_mut(node.node)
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
                if !self
                    .computed
                    .project(&mut self.style, name, value, self.density)
                {
                    project_layout_and_paint(
                        &mut self.style,
                        name,
                        value,
                        self.density,
                        self.root_font,
                    );
                }
                if let Some(config) = &mut self.editor {
                    project_editor_config(config, name, value);
                }
            }
        }
        Ok(())
    }

    fn captures_values(&self) -> bool {
        self.properties.is_some() || self.control_properties.is_some()
    }

    fn sample_property(
        &mut self,
        name: &str,
        binding: Binding,
        input: &Inputs<'_>,
        node: &Retained,
        value: Option<UiValue>,
    ) {
        if !self.captures_values() {
            return;
        }
        let app_read = matches!(
            self.property_origin,
            StyleOrigin::Caller | StyleOrigin::Inline
        );
        let extra = app_read.then_some((input.instance, binding.dag));
        let reads = self.property_reads.iter().copied().chain(extra);
        let known = input.layer.is_none_or(|layer| {
            layer.bundle.dag(binding.dag).is_some_and(|dag| {
                dag.taint == TAINT_PUBLIC
                    && dag
                        .sources()
                        .all(|source| matches!(source.opcode, OP_LOAD_TOKEN | OP_LOAD_PSEUDO_STATE))
            })
        });
        if let Some(properties) = &mut self.properties {
            let sample = PropertySample {
                key: property_key(&node.tag, name),
                name: smol_str::SmolStr::new(name),
                origin: self.property_origin,
                published: PublishedValue {
                    value: value.clone(),
                    reads: reads.clone().collect(),
                    known,
                },
            };
            if let Some(previous) = properties
                .iter_mut()
                .find(|property| property.key == sample.key)
            {
                *previous = sample;
            } else {
                properties.push(sample);
            }
        }
        if let Some(properties) = &mut self.control_properties {
            if let Some(property) = properties
                .iter_mut()
                .find(|property| property_matches(&node.tag, name, &property.key))
            {
                property.active = true;
                property.published.value = value;
                property.published.known = known;
                property.published.reads.clear();
                property.published.reads.extend(reads);
            } else {
                properties.push(ControlProperty {
                    key: property_key(&node.tag, name),
                    active: true,
                    previous: None,
                    published: PublishedValue {
                        value,
                        reads: reads.collect(),
                        known,
                    },
                });
            }
        }
    }

    fn capture_guards(&mut self, presence: &[super::Guard], guards: &[super::Guard]) {
        if self.captures_values() {
            self.property_reads.clear();
            self.property_reads.extend(
                presence
                    .iter()
                    .chain(guards)
                    .map(|guard| (Some(guard.instance), guard.dag)),
            );
        }
    }

    fn skin(
        &mut self,
        id: u32,
        values: &[(usize, UiValue)],
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut vm::Scratch<'_>,
        depth: usize,
    ) -> Result<(), BundleError> {
        if depth >= 64 {
            return Err(QUOTA.into());
        }
        let bundle = input.image.bundle;
        let Some(skin) = input.image.rom.skins.get(&id) else {
            return Err(rom::INVALID.into());
        };
        let owner = input
            .image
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
                vm::evaluate_in_with(bundle, default.dag, &defaults, tree, |v, tree| {
                    v.value().to_owned_value(tree, false).ok()
                })
                .ok()
                .flatten()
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

    fn directive(
        &mut self,
        owner: &rom::Owner,
        index: usize,
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut vm::Scratch<'_>,
    ) -> Result<(), BundleError> {
        if self.inspect_only {
            return Ok(());
        }
        let (bundle, _) = input.image();
        if bundle.string(owner.records[index].symbol) == Some("material") {
            if matches!(node.defaults.kind, NodeKind::Box) {
                let projected = material::project(
                    owner.directive_bindings(index),
                    input,
                    tree.live().ok_or(rom::INVALID)?,
                );
                if input.layer.is_none() || projected.is_some() {
                    self.material = projected;
                }
            }
            return Ok(());
        }
        self.motion.collect(owner, index, input, node, tree)
    }

    fn apply_body(
        &mut self,
        owner: &rom::Owner,
        parent: usize,
        input: &Inputs<'_>,
        node: &Retained,
        tree: &mut vm::Scratch<'_>,
        depth: usize,
    ) -> Result<(), BundleError> {
        if depth >= 128 {
            return Err(QUOTA.into());
        }
        let bundle = input
            .layer
            .map_or(input.image.bundle, |layer| &layer.bundle);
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
                            self.directive(owner, index, input, node, tree)?;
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
                            vm::evaluate_in_with(bundle, dag, input, tree, |r, _| {
                                r.value().as_bool()
                            })
                            .ok()
                            .flatten()
                                == Some(true)
                        }
                    };
                    if selected {
                        let records_reads =
                            self.captures_values() && self.property_origin == StyleOrigin::Caller;
                        if records_reads {
                            self.property_reads.push((input.instance, dag));
                        }
                        let result = self.apply_body(owner, index, input, node, tree, depth + 1);
                        if records_reads {
                            self.property_reads.pop();
                        }
                        result?;
                    }
                }
                rom::SKIN_SPREAD if input.layer.is_none() => {
                    let &[id] = owner.payload(record) else {
                        return Err(rom::INVALID.into());
                    };
                    let mut values = smallvec::SmallVec::<[(usize, UiValue); 8]>::new();
                    for binding in owner.children(index).flat_map(|(_, arg)| owner.refs(arg)) {
                        if let Some(slot) = binding.slot
                            && let Some(value) = vm::evaluate_in_with(
                                bundle,
                                binding.dag,
                                input,
                                tree,
                                |result, tree| result.value().to_owned_value(tree, true).ok(),
                            )
                            .ok()
                            .flatten()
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

    fn split_config(
        &self,
        value: vm::ValueRef<'_>,
    ) -> Option<fret_core::runtime::SplitScopeConfig> {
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
        Some(fret_core::runtime::SplitScopeConfig {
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

    fn complete_style(&mut self) {
        use fret_core::PointerFilter;
        if let Some(hit) = self.hit {
            self.style.pointer_filter = hit;
        } else if self.style.pointer_filter == PointerFilter::IgnoreSelf
            && (self.selectable
                || self.material.is_some()
                || matches!(self.bg_image, Some(Some(_)))
                || self.style.background.a > 0.0
                || self
                    .style
                    .decoration
                    .as_ref()
                    .is_some_and(|paint| paint.gradient.is_some()))
        {
            self.style.pointer_filter = PointerFilter::Pass;
        }
        if self.selectable && self.style.focus_mode == fret_core::FocusMode::None {
            self.style.focus_mode = fret_core::FocusMode::Click;
        }
        if self.reduced_transparency {
            self.style.backdrop_blur = 0.0;
        }
    }

    fn complete_motion(&mut self, retained: &Retained) -> Result<bool, BundleError> {
        use fret_core::behaviors::{Curve, TransitionSpec};

        self.motion
            .complete(&self.style, self.transform.unwrap_or_default())?;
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
        Ok(gradient)
    }

    fn publish(
        mut self,
        retained: &Retained,
        visible: bool,
        deferred: bool,
        tree: &mut UiTree,
        computed: &mut ComputedStyles,
    ) -> Result<Published, BundleError> {
        self.complete_style();
        let material = self.material.is_some();
        if let Some(material) = self.material.take() {
            material.publish(tree, retained.node)?;
        } else if retained.material {
            material::clear(tree, retained.node, &retained.defaults.kind)?;
        }
        let gradient = self.complete_motion(retained)?;
        let node = retained.node;
        let empty = Effects::default();
        let old = retained
            .motion
            .as_deref()
            .map_or(&empty, |motion| &motion.effects);
        let motion = &mut self.motion.effects;
        let origin = self.origin;
        motion.remove_replaced_animations(tree, node, old, origin);
        if retained.visible {
            motion.set_transitions(tree, node, old);
        } else {
            empty.set_transitions(tree, node, old);
        }
        let split_lead = self.style.w == Some(fret_core::layout::AxisSizing::SplitLead);
        if let Some((kind, shrink)) = self.viewport {
            if tree.kind(node) != Some(&kind) {
                tree.node_mut(node)
                    .map_err(tree_error)?
                    .set_kind(kind)
                    .map_err(tree_error)?;
            }
            tree.set_viewport_stretch_shrink(node, shrink)
                .map_err(tree_error)?;
        }
        let authored_display = self.style.display_mode;
        let current_display = tree.layout_display(node);
        let mut target = tree.node_mut(node).map_err(tree_error)?;
        let host_slot_style = if retained.host_slot.is_some() {
            let resolved = self.computed.resolve_style(self.style, self.density);
            computed.remove(&node);
            if retained.host_slot_style.as_deref() == Some(&resolved) {
                None
            } else {
                target.set_style(resolved.clone()).map_err(tree_error)?;
                Some(Box::new(resolved))
            }
        } else {
            self.computed.publish(
                self.style,
                self.density,
                retained.authored_display,
                current_display,
                &mut target,
                computed,
            )?;
            None
        };
        if let Some(key) = self.key {
            match key {
                Some(key) => target.set_key(key).map_err(tree_error)?,
                None => target.clear_key().map_err(tree_error)?,
            }
        }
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
        let cleared_pseudo = retained.authored_pseudo_mask - self.local_pseudo_mask;
        for flag in [
            PseudoState::DISABLED,
            PseudoState::READ_ONLY,
            PseudoState::SELECTED,
            PseudoState::CHECKED,
            PseudoState::INVALID,
        ] {
            if self.local_pseudo_mask.contains(flag) {
                tree.set_pseudo_state(node, flag, self.local_pseudo_bits.contains(flag));
            } else if cleared_pseudo.contains(flag) {
                tree.set_pseudo_state(node, flag, false);
            }
        }
        if let Some(target) = self.forward_focus {
            tree.set_forward_focus(node, target.map(fret_core::behaviors::NavTarget::Node));
        }
        if let Some(target) = self.clear_text {
            tree.set_text_clear_target(node, target);
        }
        tree.set_aria_hidden(node, self.semantic_hidden);
        if self.semantic_role.is_some()
            || self.semantic_label.is_some()
            || self.semantic_description.is_some()
            || self.semantic_test_id.is_some()
            || self.semantic_value.is_some()
            || self.semantic_range.iter().any(Option::is_some)
            || self.semantic_invalid.is_some()
            || self.semantic_busy.is_some()
            || self.semantic_live.is_some()
            || self.semantic_keyshortcuts.is_some()
            || self.semantic_expanded.is_some()
            || self.semantic_required.is_some()
            || self.semantic_error_message.is_some()
            || self.semantic_orientation.is_some()
            || self.semantic_sort.is_some()
            || self.semantic_current.is_some()
            || self.semantic_role_description.is_some()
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
            if let Some(description) = self.semantic_description {
                semantics.description = description;
            }
            if let Some(test_id) = self.semantic_test_id {
                semantics.test_id = test_id;
            }
            if let Some(value) = self.semantic_value {
                semantics.properties_mut().valuetext = value;
            }
            if let Some(busy) = self.semantic_busy {
                semantics.properties_mut().busy = Some(busy);
            }
            if let Some(shortcuts) = self.semantic_keyshortcuts {
                semantics.properties_mut().keyshortcuts = shortcuts;
            }
            if let Some(expanded) = self.semantic_expanded {
                semantics
                    .flags
                    .set(SemanticsFlags::EXPANDED, expanded == Some(true));
                semantics
                    .flags
                    .set(SemanticsFlags::COLLAPSED, expanded == Some(false));
            }
            if let Some(required) = self.semantic_required {
                semantics.properties_mut().required = required;
            }
            if let Some(message) = self.semantic_error_message {
                semantics.properties_mut().error_message = message;
            }
            if let Some(orientation) = self.semantic_orientation {
                semantics.orientation = orientation;
            }
            if let Some(sort) = self.semantic_sort {
                semantics.properties_mut().sort_direction = sort;
            }
            if let Some(current) = self.semantic_current {
                semantics.properties_mut().current = current;
            }
            if let Some(description) = self.semantic_role_description {
                semantics.properties_mut().role_description = description;
            }
            if let Some(live) = self.semantic_live {
                semantics.live = live;
                semantics
                    .flags
                    .set(SemanticsFlags::LIVE_OFF, live.is_none());
            }
            let [value, min, max] = self.semantic_range;
            if value.is_some() || min.is_some() || max.is_some() {
                let baseline = retained
                    .defaults
                    .semantics
                    .as_ref()
                    .and_then(|node| node.numeric);
                let value = value.unwrap_or_else(|| baseline.map(|range| range.value));
                let min = min
                    .flatten()
                    .or_else(|| baseline.map(|range| range.min))
                    .unwrap_or(0.0);
                let max = max
                    .flatten()
                    .or_else(|| baseline.map(|range| range.max))
                    .unwrap_or(100.0);
                semantics.numeric = value.filter(|_| min <= max).map(|value| SemanticsNumeric {
                    value: value.clamp(min, max),
                    min,
                    max,
                    step: baseline.map_or(0.0, |range| range.step),
                });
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
        if self.max_lines.is_some() || self.truncate {
            let text = fret_core::runtime::TextLeafPayload {
                max_lines: self.max_lines,
                truncate: self.truncate,
                ..Default::default()
            };
            tree.set_node_text_leaf_options(node, text);
        } else {
            tree.clear_node_text_leaf_options(node);
        }
        let text_reveal_mask = self
            .text_reveal
            .publish(tree, node, retained.text_reveal_mask)?;
        let media_mask = MediaProjection {
            sprite: self.sprite,
            sprite_fit: self.sprite_fit,
            inline_icon: self.inline_icon,
            texture_fallback: self.texture_fallback,
            bg_image: self.bg_image,
            color_matrix: self.color_matrix,
            backdrop_saturation: self.backdrop_saturation,
        }
        .publish(tree, node, retained.media_mask)?;
        if !retained.visible {
            motion.set_transitions(tree, node, &empty);
        }
        motion.apply_exit_animations(tree, node, old);
        motion.play_animations(
            tree,
            node,
            retained.visible.then_some(old),
            deferred,
            origin,
        );
        if !visible && let Some(properties) = self.control_properties {
            for property in properties.iter_mut() {
                property.active = false;
            }
        }
        Ok(Published {
            visible,
            transform: self.transform.is_some(),
            gradient,
            material,
            text_reveal_mask,
            media_mask,
            authored_pseudo_mask: self.local_pseudo_mask,
            authored_display,
            projected_text_hash: self.projected_text_hash,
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
            host_slot_style,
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
    bundle: &FretBundle,
    entry: &rom::Override,
    profile: &MountProfile,
) -> Result<(), BundleError> {
    for record in &entry.owner.records {
        if record.tag == rom::DIRECTIVE_ATTACHMENT {
            let name = bundle.string(record.symbol).ok_or(rom::INVALID)?;
            let required = match name {
                "material" => 1 << 2,
                "transition" | "animation" => 1 << 5,
                _ => return Err(fret_loader::LoadError::ModPolicyOrBoundsViolation.into()),
            };
            if entry.caps & required == 0 {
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
                "backdrop_blur" | "box_shadow" => 4,
                "x" | "y" | "rotate" | "scale" | "scale_x" | "scale_y" | "pivot" | "origin_x"
                | "origin_y" => 16,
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

fn control_keyword_value(name: &str, value: vm::ValueRef<'_>) -> Option<UiValue> {
    let names: &'static [&'static str] = match name {
        "orientation" => &["horizontal", "vertical"],
        "collision" => &["none", "push", "swap"],
        "activation" => &["automatic", "manual"],
        "visibility" => &["always", "hover", "scrolling"],
        "pattern" => &["numeric", "alphanumeric", "any"],
        "selection_fallback" => &["adjacent", "recent"],
        "keep_lifecycle" => &["keep", "release", "destroy"],
        "indicator_space" => &["layout", "transformed"],
        "cue_haptic" => &[
            "none",
            "light",
            "medium",
            "heavy",
            "selection",
            "success",
            "warning",
            "error",
        ],
        "side" => &["top", "right", "bottom", "left"],
        "align" => &["start", "center", "end"],
        "swipe_direction" => &["left", "right", "up", "down"],
        "selection_mode" => &["single", "multiple"],
        _ => return None,
    };
    authored_name(value, names).map(UiValue::from)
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
    use std::io::Write as _;
    use vm::LengthUnit as U;
    if let Some(length) = value.to_core(density) {
        return Some(length);
    }
    let mut buffer = [0; 512];
    let mut text = std::io::Cursor::new(&mut buffer[..]);
    text.write_all(b"calc(0px").ok()?;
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
    text.write_all(b")").ok()?;
    let len = text.position() as usize;
    style.calc_length(std::str::from_utf8(&buffer[..len]).ok()?)
}

#[derive(Default, PartialEq)]
struct ComputedLengths {
    axes: [Option<vm::SizeValue>; 2],
    offsets: [Option<vm::LengthValue>; 2],
}

pub(super) type ComputedStyles = rustc_hash::FxHashMap<NodeId, ComputedStyle>;

pub(super) struct ComputedStyle {
    lengths: ComputedLengths,
    style: NodeStyle,
    density: f32,
}

impl ComputedLengths {
    fn project(
        &mut self,
        style: &mut NodeStyle,
        name: &str,
        value: vm::ValueRef<'_>,
        density: f32,
    ) -> bool {
        match name {
            "w" | "h" | "size" => {
                let input = axis_input(value);
                let mut mixed = false;
                let axis = input.and_then(|input| {
                    sizing(input, |value| {
                        let length = value.to_core(density);
                        mixed |= length.is_none();
                        length
                    })
                });
                let deferred = if mixed { input } else { None };
                let axis = if mixed { None } else { axis };
                if name != "h" {
                    self.axes[0] = deferred;
                    style.w = axis;
                }
                if name != "w" {
                    self.axes[1] = deferred;
                    style.h = axis;
                }
            }
            "offset_x" | "offset_y" => {
                let input = value.as_length();
                let length = input.and_then(|value| value.to_core(density));
                let index = usize::from(name == "offset_y");
                self.offsets[index] = input.filter(|_| length.is_none());
                if index == 0 {
                    style.offset_x = length;
                } else {
                    style.offset_y = length;
                }
            }
            _ => return false,
        }
        true
    }

    fn resolve_style(&self, style: NodeStyle, density: f32) -> NodeStyle {
        if *self == Self::default() {
            return style;
        }
        let mut resolved = style;
        for (index, size) in self.axes.into_iter().enumerate() {
            if let Some(size) = size {
                let axis = sizing(size, |length| {
                    computed_length(&mut resolved, length, density)
                });
                if index == 0 {
                    resolved.w = axis;
                } else {
                    resolved.h = axis;
                }
            }
        }
        for (index, length) in self.offsets.into_iter().enumerate() {
            if let Some(length) = length {
                let offset = computed_length(&mut resolved, length, density);
                if index == 0 {
                    resolved.offset_x = offset;
                } else {
                    resolved.offset_y = offset;
                }
            }
        }
        resolved
    }

    fn publish(
        self,
        mut style: NodeStyle,
        density: f32,
        previous_display: Option<DisplayMode>,
        current_display: Option<fret_core::layout::Display>,
        node: &mut fret_core::NodeMut<'_>,
        cache: &mut ComputedStyles,
    ) -> Result<(), BundleError> {
        if self == Self::default() {
            cache.remove(&node.id());
            if previous_display == Some(style.display_mode)
                && style.display_mode != DisplayMode::None
                && current_display == Some(fret_core::layout::Display::None)
            {
                style.display = fret_core::layout::Display::None;
            }
            return node.set_style(style).map_err(tree_error);
        }
        if let Some(old) = cache.get_mut(&node.id())
            && old.lengths == self
            && old.density == density
            && update_computed_paint(&mut old.style, &style, node)?
        {
            return Ok(());
        }

        // The core style owns its calc table. Keep the evaluated operands so that
        // paint-only updates never need to reconstruct that table.
        let resolved = self.resolve_style(style.clone(), density);
        node.set_style(resolved).map_err(tree_error)?;
        cache.insert(
            node.id(),
            ComputedStyle {
                lengths: self,
                style,
                density,
            },
        );
        Ok(())
    }
}

fn update_computed_paint(
    old: &mut NodeStyle,
    next: &NodeStyle,
    node: &mut fret_core::NodeMut<'_>,
) -> Result<bool, BundleError> {
    let opacity = std::mem::replace(&mut old.opacity, next.opacity);
    let background = std::mem::replace(&mut old.background, next.background);
    let text_color = std::mem::replace(&mut old.text_color, next.text_color);
    let border_color = std::mem::replace(&mut old.border_color, next.border_color);
    if *old != *next {
        old.opacity = opacity;
        old.background = background;
        old.text_color = text_color;
        old.border_color = border_color;
        return Ok(false);
    }
    if opacity != next.opacity {
        node.set_opacity(next.opacity).map_err(tree_error)?;
    }
    if background != next.background {
        node.set_background(next.background).map_err(tree_error)?;
    }
    if text_color != next.text_color {
        node.set_text_color(next.text_color).map_err(tree_error)?;
    }
    if border_color != next.border_color {
        let _ = node.apply_property("border-color", &UiValue::Color(next.border_color));
    }
    Ok(true)
}

pub(super) fn project_layout_and_paint(
    style: &mut NodeStyle,
    name: &str,
    value: vm::ValueRef<'_>,
    density: f32,
    root_font: f32,
) {
    let length = |value: vm::ValueRef<'_>| value.as_length()?.to_core(density);
    let border_width = |value: vm::ValueRef<'_>| {
        let width = match length(value)? {
            Length::Px(width) => width,
            Length::Rem(width) => width * root_font,
            _ => return None,
        };
        width.is_finite().then_some(width.max(0.0))
    };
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
        "padding" | "pad" | "margin" | "inset" | "hit_slop" => {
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
                "hit_slop" => style.hit_slop = edges,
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
        "reverse" if style.topology == Some(ContainerTopology::Flow) => {
            use fret_core::layout::FlexDirection;
            style.flex_direction = if value.as_bool() == Some(true) {
                FlexDirection::RowReverse
            } else {
                FlexDirection::Row
            };
        }
        "safe_area" if style.topology == Some(ContainerTopology::Stack) => {
            style.padding = enum_value(value, &[("title", 5.0), ("action", 2.5)]).map_or(
                EdgeInsets::ZERO,
                |inset| EdgeInsets {
                    start: Length::Vw(inset),
                    end: Length::Vw(inset),
                    top: Length::Vh(inset),
                    bottom: Length::Vh(inset),
                    ..EdgeInsets::ZERO
                },
            );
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
        "tab_index" => style.tab_index = value.as_i64().and_then(|n| i32::try_from(n).ok()),
        "focusable" | "focus_mode" => {
            use fret_core::FocusMode;
            if let Some(mode) = value.as_bool().map(FocusMode::from).or_else(|| {
                enum_value(
                    value,
                    &[
                        ("none", FocusMode::None),
                        ("click", FocusMode::Click),
                        ("all", FocusMode::All),
                        ("accessibility", FocusMode::Accessibility),
                    ],
                )
            }) {
                style.focus_mode = mode;
            }
        }
        "autofocus" => style.autofocus = value.as_bool().unwrap_or_default(),
        "z_index" => {
            if let Some(index) = value.as_i64().and_then(|n| i32::try_from(n).ok()) {
                style.z_index = index;
            }
        }
        "stop_propagation" => style.stop_propagation = value.as_bool().unwrap_or_default(),
        "mirror_rtl" => style.mirror_rtl = value.as_bool().unwrap_or_default(),
        "touch_action" => {
            use fret_core::input::TouchAction as T;
            style.touch_action = enum_value(
                value,
                &[
                    ("auto", T::Auto),
                    ("none", T::None),
                    ("pan_x", T::PanX),
                    ("pan_y", T::PanY),
                    ("manipulation", T::Manipulation),
                ],
            )
            .unwrap_or_default();
        }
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
        "border" | "border_start" | "border_end" | "border_top" | "border_bottom" => {
            if let Some(count) = value.len() {
                for ordinal in 0..count {
                    if let Some(field) = value.field(ordinal) {
                        if let Some(width) = border_width(field) {
                            project_border_width(style, name, width);
                        } else if let Some(color) = field.as_color() {
                            style.border_color = color;
                        }
                    }
                }
            }
        }
        "border_color" => {
            if let Some(color) = value.as_color() {
                style.border_color = color;
            }
        }
        "bg_clip" => {
            let padding_box = variant(value, "padding_box");
            if padding_box || style.decoration.is_some() {
                style.decoration.get_or_insert_default().background_clip = if padding_box {
                    fret_render::BackgroundClip::PaddingBox
                } else {
                    fret_render::BackgroundClip::BorderBox
                };
            }
        }
        "border_style" => {
            let dashed = variant(value, "dashed");
            if dashed || style.decoration.is_some() {
                style.decoration.get_or_insert_default().border_style = if dashed {
                    fret_render::BorderStyle::Dashed
                } else {
                    fret_render::BorderStyle::Solid
                };
            }
        }
        "border_width"
        | "border_x_width"
        | "border_y_width"
        | "border_left_width"
        | "border_right_width"
        | "border_top_width"
        | "border_bottom_width"
        | "border_start_width"
        | "border_end_width" => {
            if let Some(width) = border_width(value) {
                project_border_width(style, name, width);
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

pub(super) fn is_query_layout(name: &str) -> bool {
    matches!(
        name,
        "w" | "h"
            | "size"
            | "display"
            | "dir"
            | "axis"
            | "wrap"
            | "gap"
            | "gap_x"
            | "gap_y"
            | "column_gap"
            | "row_gap"
            | "pad"
            | "padding"
            | "align"
            | "align_x"
            | "align_y"
            | "distribute"
            | "cross_stretch"
    )
}

pub(super) fn container_layout(
    base: &NodeStyle,
    name: &str,
    value: vm::ValueRef<'_>,
    density: f32,
    root_font: f32,
) -> ContainerQueryLayout {
    let mut layout = ContainerQueryLayout::default();
    if matches!(name, "w" | "h" | "size") {
        let mut mixed = false;
        let axis = axis_input(value).and_then(|input| {
            sizing(input, |value| {
                let length = value.to_core(density);
                mixed |= length.is_none();
                length
            })
        });
        if let Some(axis) = axis.filter(|_| !mixed) {
            layout.w = (name != "h").then_some(axis);
            layout.h = (name != "w").then_some(axis);
        }
        return layout;
    }
    let mut style = base.clone();
    project_layout_and_paint(&mut style, name, value, density, root_font);
    match name {
        "display" => layout.display = Some(style.display_mode),
        "dir" | "axis" if base.topology == Some(ContainerTopology::Flow) => {
            layout.flow_axis = Some(style.flow_axis);
        }
        "wrap" => layout.wrap = Some(style.flex_wrap),
        "gap" => layout.gap = Some(style.gap),
        "column_gap" | "gap_x" => layout.column_gap = style.column_gap,
        "row_gap" | "gap_y" => layout.row_gap = style.row_gap,
        "pad" | "padding" => layout.padding = Some(style.padding),
        "align" => layout.align_items = Some(style.align_items),
        "distribute" => layout.justify_content = Some(style.justify_content),
        "cross_stretch" if value.as_bool() == Some(true) => {
            layout.align_items = Some(style.align_items)
        }
        "align_x" | "align_y" => {
            let main_is_inline = match style.topology {
                Some(ContainerTopology::Row) => Some(true),
                Some(ContainerTopology::Col) => Some(false),
                Some(ContainerTopology::Flow) => {
                    Some(style.flow_axis == fret_core::layout::LayoutAxis::X)
                }
                _ => None,
            };
            let inline = name == "align_x";
            if main_is_inline == Some(inline) {
                layout.justify_content = Some(style.justify_content);
            } else if main_is_inline.is_none() && inline {
                layout.justify_items = style.justify_items;
            } else {
                layout.align_items = Some(style.align_items);
            }
        }
        _ => {}
    }
    layout
}

fn project_border_width(style: &mut NodeStyle, name: &str, width: f32) {
    match name {
        "border" | "border_width" => style.border_width = width,
        "border_x_width" => style.border_width_overrides[..2].fill(Some(width)),
        "border_y_width" => style.border_width_overrides[2..].fill(Some(width)),
        "border_left_width" => style.border_width_overrides[0] = Some(width),
        "border_right_width" => style.border_width_overrides[1] = Some(width),
        "border_top" | "border_top_width" => style.border_width_overrides[2] = Some(width),
        "border_bottom" | "border_bottom_width" => style.border_width_overrides[3] = Some(width),
        "border_start" | "border_start_width" => style.border_inline_widths[0] = Some(width),
        "border_end" | "border_end_width" => style.border_inline_widths[1] = Some(width),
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

pub(super) fn enum_value<T: Copy>(value: vm::ValueRef<'_>, variants: &[(&str, T)]) -> Option<T> {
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
    sizing(axis_input(value)?, |length| {
        computed_length(style, length, density)
    })
}

fn axis_input(value: vm::ValueRef<'_>) -> Option<vm::SizeValue> {
    value
        .as_length()
        .map(|value| vm::SizeValue::Simple(vm::SizeAtom::Length(value)))
        .or_else(|| value.as_size())
}

fn sizing(
    value: vm::SizeValue,
    mut resolve: impl FnMut(vm::LengthValue) -> Option<Length>,
) -> Option<fret_core::layout::AxisSizing> {
    use fret_core::layout::AxisSizing as A;
    use vm::{SizeAtom as S, SizeValue};
    let mut size = |length| match resolve(length)? {
        Length::Percent(n) => Some(A::Percent(n)),
        calc @ Length::Calc(_) => Some(A::Calc(calc)),
        length => Some(A::Fixed(length)),
    };
    match value {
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
                S::Length(length) => resolve(length),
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
