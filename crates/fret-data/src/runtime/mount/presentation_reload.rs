//! Admission for edits that retain the linked mount program and its occupants.

#[cfg(all(test, feature = "source"))]
mod tests;

use std::{ops::Range, sync::Arc};

use fret_core::{
    NodeKind, UiTree,
    runtime::{FrameScratchBytes, InkSlotId},
};
use fret_loader::{
    BG_IMAGE_TEMPLATE_LEN, GRADIENT_TEMPLATE_LEN, OP_LOAD_TOKEN, SafeBytes, SectionKind,
    TAINT_PUBLIC,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::runtime::bundle::BundleImage;

use super::{
    BundleMountOptions, DataStore, FretBundle, MountedBundle, pools, rom, rom::ReadRecord, style,
};

pub(crate) struct PresentationReload {
    bundle: FretBundle,
    rom: Option<Arc<rom::Templates>>,
    ink_edits: InkEdits,
    reverse_dags: Option<SmallVec<[u32; 4]>>,
    pools: Option<Arc<pools::Pools>>,
    nodes: Vec<style::PreparedNode>,
    relink: bool,
}

// The expansion cap leaves these ordinals available for non-node readers.
const BLOCKED: u16 = u16::MAX;
const UNUSED: u16 = u16::MAX - 1;
const SHARED: u16 = u16::MAX - 2;
const SKIN: u16 = u16::MAX - 3;
const KEYFRAME: u16 = u16::MAX - 4;

type DagReaders = SmallVec<[u32; 2]>;

struct ReverseInkEdit {
    previous: BundleImage,
    edits: InkEdits,
    dags: SmallVec<[u32; 4]>,
}

#[derive(Clone, Default)]
struct InkEdits {
    patches: SmallVec<[InkHandlePatch; 2]>,
    bases: Option<[u32; 2]>,
}

#[derive(Clone)]
struct InkHandlePatch {
    owner: u16,
    old_handle: u32,
    new_handle: u32,
    bindings: Range<u32>,
}

impl InkEdits {
    fn reverse(mut self) -> Self {
        for patch in &mut self.patches {
            std::mem::swap(&mut patch.old_handle, &mut patch.new_handle);
        }
        self.bases = self.bases.map(|[old, new]| [new, old]);
        self
    }
}

#[derive(Default)]
pub(super) struct Sites {
    slots: Vec<u16>,
    shared: FxHashMap<u32, SmallVec<[u16; 4]>>,
    tokens: FxHashMap<(u16, u16), DagReaders>,
    reverse_ink_edit: Option<ReverseInkEdit>,
    template_inks: Option<FxHashSet<u32>>,
    metrics: FxHashMap<u32, DagReaders>,
    skins: Vec<u16>,
    motion: Vec<u16>,
}

impl Sites {
    pub(super) fn build(mount: &MountedBundle) -> Self {
        if mount.sandbox.is_some() || mount.nodes.len() >= usize::from(KEYFRAME) {
            return Self::default();
        }
        let bundle = &mount.bundle;
        let mut sites = Self {
            slots: vec![BLOCKED; bundle.dag_count()],
            template_inks: template_inks(bundle),
            ..Self::default()
        };
        for owner in mount.rom.owners.values() {
            for binding in &owner.bindings {
                if binding.slot.is_none()
                    && binding.taint == TAINT_PUBLIC
                    && bundle
                        .string(binding.name)
                        .is_some_and(presentation_property)
                {
                    sites.slots[binding.dag as usize] = match owner.records[0].tag {
                        rom::SKIN => SKIN,
                        rom::KEYFRAMES => KEYFRAME,
                        _ => UNUSED,
                    };
                }
                if binding.pool == 5 {
                    sites
                        .metrics
                        .entry(binding.handle)
                        .or_default()
                        .push(binding.dag);
                    for address in super::typography::metric_tokens(bundle, *binding) {
                        sites.tokens.entry(address).or_default().push(binding.dag);
                    }
                }
            }
        }
        for owner in mount.rom.owners.values() {
            let skin = owner.records[0].tag == rom::SKIN;
            for binding in &owner.bindings {
                if binding.slot.is_some()
                    || binding.taint != TAINT_PUBLIC
                    || !bundle
                        .string(binding.name)
                        .is_some_and(presentation_property)
                {
                    sites.slots[binding.dag as usize] = BLOCKED;
                }
            }
            for record in &owner.records {
                let payload = owner.payload(record);
                let dags = match record.tag {
                    rom::WHEN if skin => {
                        if let Some(&dag) = payload.first()
                            && let Some(slot) = sites.slots.get_mut(dag as usize)
                        {
                            *slot = SKIN;
                        }
                        &[]
                    }
                    rom::IF
                    | rom::MATCH
                    | rom::ARM
                    | rom::WHEN
                    | rom::IF_HANDLER
                    | rom::MATCH_HANDLER
                    | rom::HANDLER_ARM
                    | rom::CHOREO
                    | rom::HANDOFF => payload.get(..1).unwrap_or_default(),
                    rom::FOR | rom::SET => payload.get(..2).unwrap_or_default(),
                    rom::EMIT | rom::MOTION_CUE => payload,
                    _ => &[],
                };
                for &dag in dags {
                    if let Some(slot) = sites.slots.get_mut(dag as usize) {
                        *slot = BLOCKED;
                    }
                }
            }
        }
        for (index, node) in mount.nodes.iter().enumerate() {
            let index = index as u16;
            use super::dirty::Features;
            if node.features.has(Features::SKIN) {
                sites.skins.push(index);
            }
            if node.features.has(Features::MOTION) || node.motion.is_some() {
                sites.motion.push(index);
            }
            for prop in &node.props {
                if prop
                    .guards
                    .iter()
                    .any(|guard| style::container_condition(bundle, guard.dag))
                {
                    sites.slots[prop.binding.dag as usize] = BLOCKED;
                } else {
                    sites.add(prop.binding.dag, index);
                }
            }
            for caller in mount
                .caller_styles
                .get(&usize::from(index))
                .into_iter()
                .flatten()
            {
                let owner = &mount.rom.owners[&mount.instances[caller.instance].owner];
                for record in &owner.records[caller.record..owner.records[caller.record].end] {
                    for binding in owner.refs(record) {
                        sites.add(binding.dag, index);
                    }
                }
            }
        }
        for id in 0..bundle.dag_count() as u32 {
            if let Some(dag) = bundle.dag(id) {
                for source in dag
                    .sources()
                    .filter(|source| source.opcode == OP_LOAD_TOKEN && source.a >= 2)
                {
                    sites
                        .tokens
                        .entry((source.a, source.b))
                        .or_default()
                        .push(id);
                }
            }
        }
        sites
    }

    fn add(&mut self, dag: u32, index: u16) {
        let slot = &mut self.slots[dag as usize];
        match *slot {
            BLOCKED | SKIN | KEYFRAME => {}
            UNUSED => *slot = index,
            SHARED => {
                let Some(readers) = self.shared.get_mut(&dag) else {
                    *slot = BLOCKED;
                    return;
                };
                if readers.last() != Some(&index) {
                    readers.push(index);
                }
            }
            first if first != index => {
                self.shared
                    .insert(dag, SmallVec::from_slice(&[first, index]));
                *slot = SHARED;
            }
            _ => {}
        }
    }

    fn check_ink_templates(&self, before: SolidInks<'_>, after: SolidInks<'_>) -> Option<()> {
        let template_inks = self.template_inks.as_ref()?;
        (before.templates == after.templates
            && template_inks
                .iter()
                .all(|&slot| before.rgba.get(slot as usize) == after.rgba.get(slot as usize)))
        .then_some(())
    }

    fn extend_ink_changes(
        rom: &rom::Templates,
        before: SolidInks<'_>,
        after: SolidInks<'_>,
        changed: &mut SmallVec<[u32; 4]>,
    ) -> Option<()> {
        for owner in rom.owners.values() {
            for binding in &owner.bindings {
                if binding.pool == 3 && InkSlotId(binding.handle).is_static() {
                    let slot = binding.handle as usize;
                    let prior = before.rgba.get(slot)?;
                    let next = after.rgba.get(slot)?;
                    if prior != next {
                        changed.push(binding.dag);
                    }
                }
            }
        }
        Some(())
    }

    fn affected(
        &self,
        dags: &[u32],
        styles_changed: bool,
        has_choreography: bool,
    ) -> Option<SmallVec<[u16; 8]>> {
        let mut nodes = SmallVec::new();
        let mut skins = styles_changed;
        let mut motion = styles_changed;
        for &dag in dags {
            match *self.slots.get(dag as usize)? {
                BLOCKED => return None,
                UNUSED => {}
                SKIN => skins = true,
                KEYFRAME => motion = true,
                SHARED => nodes.extend_from_slice(self.shared.get(&dag)?),
                index => nodes.push(index),
            }
        }
        if skins {
            nodes.extend_from_slice(&self.skins);
        }
        if motion {
            if has_choreography {
                return None;
            }
            nodes.extend_from_slice(&self.motion);
        }
        nodes.sort_unstable();
        nodes.dedup();
        Some(nodes)
    }
}

fn template_inks(bundle: &FretBundle) -> Option<FxHashSet<u32>> {
    let mut inks = FxHashSet::default();
    let InkTemplates { gradients, images } =
        parse_solid_inks(bundle.section(SectionKind::InkAndGradient))?.templates;

    let mut record_ink = |raw| {
        if InkSlotId(raw).is_static() {
            inks.insert(raw);
        }
    };
    // FretBundle has verified the descriptor records. Use only the occupied stops.
    for gradient in gradients {
        let gradient = SafeBytes(gradient);
        for stop in 0..usize::from(gradient.u8_at(1)?) {
            record_ink(gradient.u32_le(16 + 4 * stop)?);
        }
    }
    for image in images {
        record_ink(SafeBytes(image).u32_le(4)?);
    }
    Some(inks)
}

impl MountedBundle {
    pub(super) fn prepare_presentation_reload(
        &self,
        bundle: &FretBundle,
        entry: &str,
        tree: &UiTree,
        store: &DataStore,
        options: BundleMountOptions<'_>,
    ) -> Option<PresentationReload> {
        let dirty = self.invalidation.as_ref()?;
        if entry != self.entry.name
            || !self.same_mount_options(options)
            || !self.same_linkage(bundle)
            || dirty.paths_changed()
            || self.has_structure && dirty.structure_inputs_changed(self, tree)
            || !self.pseudo_previews.is_empty()
            || self.bus.externs.values().any(|external| {
                store.privacy(external.path)
                    != Some(if external.contract.secret {
                        crate::PathPrivacy::Secret
                    } else {
                        crate::PathPrivacy::Public
                    })
                    || !store.can_bind_bundle_extern(external.path, &external.contract, true)
            })
        {
            return None;
        }
        let old = &self.bundle;
        let exclusive_rom = Arc::strong_count(&self.rom) == 1 && Arc::weak_count(&self.rom) == 0;
        let (expressions_changed, styles_changed, mut changed, ink_edits) = if let Some(reverse) =
            &self.presentation_sites.reverse_ink_edit
            && reverse.previous.matches(bundle)
        {
            if reverse.edits.bases.is_some() && !self.mods.is_empty() {
                return None;
            }
            (false, false, reverse.dags.clone(), reverse.edits.clone())
        } else {
            let expressions_changed = !old.same_expression_layout(bundle)
                || old.section(SectionKind::FlatExprDag)
                    != bundle.section(SectionKind::FlatExprDag);
            let styles_changed = old.section(SectionKind::SkinAndKeyframe)
                != bundle.section(SectionKind::SkinAndKeyframe);
            let mut changed = changed_dags(old, bundle, expressions_changed)?;
            let ink_edits = self.prepare_ink_changes(bundle, &mut changed)?;
            (expressions_changed, styles_changed, changed, ink_edits)
        };
        let rom = if styles_changed {
            if !self.choreography.is_empty() {
                return None;
            }
            let rom = rom::Templates::read(bundle).ok()?;
            if !self.rom.same_style_sites(&rom) {
                return None;
            }
            Some(Arc::new(rom))
        } else if !ink_edits.patches.is_empty() && !exclusive_rom {
            // Event snapshots can share the parsed ROM. Replace the mount's ROM
            // without mutating shared snapshots so presentation reload stays local.
            Some(Arc::new(rom::Templates::read(bundle).ok()?))
        } else {
            None
        };
        let rom_view = rom.as_deref().unwrap_or(&self.rom);
        let pools = if old.section(SectionKind::RawTokenTables)
            != bundle.section(SectionKind::RawTokenTables)
        {
            // Active Mods keep their existing pool relocation and import admission.
            if !self.mods.is_empty() {
                return None;
            }
            let pools = pools::Pools::read(bundle, rom_view, options.schema_names, true).ok()?;
            for address in self.pools.changed_tokens(&pools)? {
                if let Some(readers) = self.presentation_sites.tokens.get(&address) {
                    changed.extend_from_slice(readers);
                }
            }
            Some(Arc::new(pools))
        } else {
            None
        };
        let before = old.section(SectionKind::TextMetricsPool);
        let after = bundle.section(SectionKind::TextMetricsPool);
        let metrics_changed = before != after;
        if metrics_changed {
            let (before, after) = before.zip(after)?;
            if before.len() != after.len() || before.get(..16) != after.get(..16) {
                return None;
            }
            let (before, before_tail) = before.get(16..)?.as_chunks::<80>();
            let (after, after_tail) = after.get(16..)?.as_chunks::<80>();
            if !before_tail.is_empty() || !after_tail.is_empty() {
                return None;
            }
            for (index, (prior, next)) in before.iter().zip(after).enumerate() {
                if prior != next
                    && let Some(readers) = self.presentation_sites.metrics.get(&(index as u32))
                {
                    changed.extend_from_slice(readers);
                }
            }
        }
        let image = style::Image {
            bundle,
            rom: rom_view,
            pools: pools.as_deref().unwrap_or(&self.pools),
        };
        let mut scratch = FrameScratchBytes::default();
        let affected = self.presentation_sites.affected(
            &changed,
            styles_changed,
            !self.choreography.is_empty(),
        )?;
        // Reject ineligible nodes before reserving the PreparedNode staging buffer.
        for &index in &affected {
            let index = usize::from(index);
            let node = self.nodes.get(index)?;
            if !matches!(
                tree.kind(node.node),
                Some(NodeKind::Box | NodeKind::Text(_))
            ) || !node.visible
                || node.exiting
                || tree.is_exiting_subtree(node.node)
                || node.secret
                || node.defaults.editor.is_some()
                || tree.text_edit(node.node).is_some()
                || node.part_name.is_some()
                || node.self_part.is_some()
                || node.host_container
                || node.material
                || self.caller_styles.contains_key(&index)
                || self.event_sites.iter().any(|site| site.node == index)
                || (!self.mods.is_empty() && !node.parts.is_empty())
            {
                return None;
            }
        }
        let mut nodes = Vec::with_capacity(affected.len());
        for index in affected.into_iter().map(usize::from) {
            nodes.push(
                self.prepare_presentation_node(index, image, tree, store, &mut scratch)
                    .ok()?,
            );
        }
        if dirty.has_missing_nodes(self, tree) {
            return None;
        }
        let relink = expressions_changed || styles_changed || metrics_changed;
        let reverse_dags = (!relink
            && rom.is_none()
            && pools.is_none()
            && !ink_edits.patches.is_empty()
            && !ink_edits.patches.spilled()
            && !changed.spilled())
        .then_some(changed);
        Some(PresentationReload {
            bundle: bundle.clone(),
            rom,
            ink_edits,
            reverse_dags,
            pools,
            nodes,
            relink,
        })
    }

    fn prepare_ink_changes(
        &self,
        bundle: &FretBundle,
        changed: &mut SmallVec<[u32; 4]>,
    ) -> Option<InkEdits> {
        let old_rom = self.bundle.section(SectionKind::TemplateRom);
        let new_rom = bundle.section(SectionKind::TemplateRom);
        let old_ink = self.bundle.section(SectionKind::InkAndGradient);
        let new_ink = bundle.section(SectionKind::InkAndGradient);
        let inks_changed = old_ink != new_ink;
        if !inks_changed && old_rom == new_rom {
            return Some(InkEdits::default());
        }
        let before = parse_solid_inks(old_ink)?;
        let after = parse_solid_inks(new_ink)?;
        let resized = before.rgba.len() != after.rgba.len();
        // Active Mods were relocated against the old static pool size.
        if resized && !self.mods.is_empty() {
            return None;
        }
        self.presentation_sites.check_ink_templates(before, after)?;
        let mut edits = InkEdits {
            bases: resized.then_some([
                u32::try_from(before.rgba.len()).ok()?,
                u32::try_from(after.rgba.len()).ok()?,
            ]),
            ..InkEdits::default()
        };
        if inks_changed && old_rom == new_rom {
            Sites::extend_ink_changes(&self.rom, before, after, changed)?;
            return Some(edits);
        }
        diff_template_rom_solid_inks(self, old_rom?, new_rom?, before, after, changed, &mut edits)?;
        if inks_changed {
            // Skins and keyframes are outside TemplateRom and still use the original slots.
            for owner in self
                .rom
                .owners
                .values()
                .filter(|owner| matches!(owner.records[0].tag, rom::SKIN | rom::KEYFRAMES))
            {
                for binding in &owner.bindings {
                    if binding.pool == 3 && InkSlotId(binding.handle).is_static() {
                        let slot = binding.handle as usize;
                        if before.rgba.get(slot)? != after.rgba.get(slot)? {
                            changed.push(binding.dag);
                        }
                    }
                }
            }
        }
        Some(edits)
    }

    fn same_mount_options(&self, options: BundleMountOptions<'_>) -> bool {
        let BundleMountOptions {
            parent: _,
            extern_paths,
            actions,
            tags,
            parameters,
            record_fields,
            package,
            schema_names,
            inherited_row_themes,
            host_schema_hash: _,
            environment,
            input_roles,
            presentation_seat,
            textures,
            icons,
            materials,
            virtual_adapters,
            profile,
            sandbox,
            namespace,
            capture_properties,
        } = options;
        self.sandbox.is_none()
            && sandbox.is_none()
            && namespace.is_none()
            && self.tags.is_empty()
            && tags.is_empty()
            && self.textures.len() == textures.len()
            && textures
                .iter()
                .all(|(digest, texture)| self.textures.get(digest) == Some(texture))
            && self.icons.len() == icons.len()
            && icons
                .iter()
                .all(|(digest, icon)| self.icons.get(digest) == Some(icon))
            && self.bus.material_bindings.is_empty()
            && materials.is_empty()
            && self.virtual_revisions.keys().all(|adapter| {
                let old = self.virtual_adapters.get(adapter);
                let next = virtual_adapters.and_then(|adapters| adapters.get(adapter));
                match (old, next) {
                    (Some(old), Some(next)) => old.same_admitted_snapshot(next),
                    (None, None) => true,
                    _ => false,
                }
            })
            && self.profile == profile
            && self.environment == environment
            && self.input_roles == input_roles
            && self.presentation_seat == presentation_seat
            && self.capture_properties == capture_properties
            && self.entry.package_name.as_deref() == package
            && self.inherited_row_themes.as_slice() == inherited_row_themes
            && self
                .entry
                .schema_names
                .iter()
                .map(smol_str::SmolStr::as_str)
                .eq(schema_names.iter().copied())
            && self
                .entry
                .parameters
                .iter()
                .map(|(name, value)| (name.as_str(), value))
                .eq(parameters.iter().map(|(name, value)| (*name, value)))
            && self.record_fields.len() == record_fields.len()
            && record_fields.iter().all(|(ty, names)| {
                self.record_fields.get(ty).is_some_and(|fields| {
                    fields
                        .iter()
                        .map(smol_str::SmolStr::as_str)
                        .eq(names.iter().copied())
                })
            })
            && self.bus.externs.len() == extern_paths.len()
            && self
                .bus
                .externs
                .values()
                .all(|external| extern_paths.contains(&external.path))
            && self.bus.action_keys.len() == actions.len()
            && actions
                .iter()
                .all(|name| self.bus.action_keys.contains_key(*name))
    }

    fn same_linkage(&self, bundle: &FretBundle) -> bool {
        use SectionKind::*;

        let old = &self.bundle;
        if old.header().binding_hash != bundle.header().binding_hash
            || old.admission() != bundle.admission()
            || old.header().uses_hdr_color != bundle.header().uses_hdr_color
            || old.section(TemplateRom).map(<[u8]>::len)
                != bundle.section(TemplateRom).map(<[u8]>::len)
            || ![
                TypeAndSchemaTable,
                AssetAndFontTable,
                SizingAndCalcPool,
                HostBusBindings,
                I18nCatalog,
                ModOverrides,
            ]
            .into_iter()
            .all(|section| old.section(section) == bundle.section(section))
        {
            return false;
        }
        let symbols = if old.asset_count() != 0
            || old.font_count() != 0
            || self.schema_count != 0
            || old.section(I18nCatalog).is_some()
            || self.pools.counts.text_metrics_base != 0
        {
            old.symbol_count()
        } else {
            self.rom.symbol_limit
        };
        old.same_symbol_prefix(bundle, symbols) && old.same_locales(bundle)
    }

    pub(crate) fn publish_presentation_reload(
        &mut self,
        prepared: PresentationReload,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> Result<(), super::BundleError> {
        let PresentationReload {
            bundle,
            rom,
            ink_edits,
            reverse_dags,
            pools,
            nodes,
            relink,
        } = prepared;
        // Preflight every fallible target before mutating mount or tree state.
        if rom.is_none() && !ink_edits.patches.is_empty() {
            if Arc::strong_count(&self.rom) != 1 || Arc::weak_count(&self.rom) != 0 {
                return Err(rom::INVALID.into());
            }
            for patch in &ink_edits.patches {
                let owner = self.rom.owners.get(&patch.owner).ok_or(rom::INVALID)?;
                if patch.bindings.start > patch.bindings.end
                    || patch.bindings.end as usize > owner.bindings.len()
                {
                    return Err(rom::INVALID.into());
                }
            }
        }
        for prepared_node in &nodes {
            let node = self.nodes.get(prepared_node.index).ok_or(rom::INVALID)?;
            if tree.kind(node.node).is_none() {
                return Err(super::tree_error(fret_core::TreeError::MissingNode));
            }
            if let Some(text) = &prepared_node.text {
                let len = u32::try_from(text.len()).map_err(|_| rom::INVALID)?;
                fret_core::runtime::StrRef::from_rom(0, len).ok_or(rom::INVALID)?;
            }
        }
        if let Some(rom) = rom {
            self.rom = rom;
        } else if !ink_edits.patches.is_empty() {
            let rom = Arc::get_mut(&mut self.rom).ok_or(rom::INVALID)?;
            let mut cursor = 0;
            while cursor < ink_edits.patches.len() {
                let owner_id = ink_edits.patches[cursor].owner;
                let mut end = cursor + 1;
                while end < ink_edits.patches.len() && ink_edits.patches[end].owner == owner_id {
                    end += 1;
                }
                let group = &ink_edits.patches[cursor..end];
                let owner = rom.owners.get_mut(&owner_id).ok_or(rom::INVALID)?;
                if let [patch] = group {
                    for binding in &mut owner.bindings
                        [patch.bindings.start as usize..patch.bindings.end as usize]
                    {
                        if binding.pool == 3 && binding.handle == patch.old_handle {
                            binding.handle = patch.new_handle;
                        }
                    }
                } else {
                    let min_start = group
                        .iter()
                        .map(|patch| patch.bindings.start)
                        .min()
                        .unwrap_or(0);
                    let max_end = group
                        .iter()
                        .map(|patch| patch.bindings.end)
                        .max()
                        .unwrap_or(0);
                    for (offset, binding) in owner.bindings[min_start as usize..max_end as usize]
                        .iter_mut()
                        .enumerate()
                    {
                        if binding.pool == 3 {
                            let idx = min_start + offset as u32;
                            for patch in group {
                                if idx >= patch.bindings.start
                                    && idx < patch.bindings.end
                                    && binding.handle == patch.old_handle
                                {
                                    binding.handle = patch.new_handle;
                                    break;
                                }
                            }
                        }
                    }
                }
                cursor = end;
            }
        }
        let static_ink_base = ink_edits.bases.map(|[_, next]| next);
        // The reverse of this exact image pair has the same changed DAGs. The weak
        // identity keeps the proof tied to the verified bytes without retaining them.
        self.presentation_sites.reverse_ink_edit = reverse_dags.map(|dags| ReverseInkEdit {
            previous: self.bundle.image_ref(),
            edits: ink_edits.reverse(),
            dags,
        });
        self.bundle = bundle;
        if let Some(pools) = pools {
            self.pools = pools;
        } else if let Some(base) = static_ink_base {
            Arc::make_mut(&mut self.pools).counts.static_ink_base = base;
        }
        if let Some(base) = static_ink_base {
            self.end.static_ink_base = base;
        }
        self.publish_presentation_nodes(tree, nodes)?;
        self.publish_motion_faults(store);
        if relink {
            let previous = self.invalidation.take();
            self.bind_invalidation(tree, store);
            if let (Some(next), Some(previous)) = (&mut self.invalidation, previous) {
                next.inherit_pending(previous);
            }
        }
        Ok(())
    }
}

// These values project appearance without rebinding a node's routes or identity.
fn presentation_property(name: &str) -> bool {
    matches!(
        name,
        "bg" | "color"
            | "border_color"
            | "tint"
            | "opacity"
            | "w"
            | "h"
            | "size"
            | "pad"
            | "pad_x"
            | "pad_y"
            | "padding"
            | "gap"
            | "gap_x"
            | "gap_y"
            | "row_gap"
            | "column_gap"
            | "margin"
            | "radius"
            | "border"
            | "border_width"
            | "text"
            | "content"
            | "font_size"
            | "font_family"
            | "font_weight"
            | "letter_spacing"
            | "line_height"
            | "text_style"
            | "font_style"
            | "font_numeric"
            | "text_align"
            | "lang"
            | "overflow_wrap"
            | "text_stroke"
            | "text_shadow"
            | "max_lines"
            | "truncate"
            | "visible_chars"
            | "visible_ratio"
            | "visible_chars_mode"
            | "text_effect"
            | "x"
            | "y"
            | "rotate"
            | "scale"
            | "scale_x"
            | "scale_y"
            | "pivot"
            | "skin"
            | "@transition:duration"
            | "@transition:curve"
    )
}

fn changed_dags(old: &FretBundle, next: &FretBundle, relink: bool) -> Option<SmallVec<[u32; 4]>> {
    if old.dag_count() != next.dag_count() {
        return None;
    }
    let before = old.constant_rows()?;
    let after = next.constant_rows()?;
    let text_changed = old.text_bytes() != next.text_bytes();
    let mut changed = SmallVec::new();
    if relink {
        for id in 0..old.dag_count() as u32 {
            let prior = old.dag(id)?;
            let new = next.dag(id)?;
            if (prior.owner, prior.kind, prior.result_ty, prior.taint)
                != (new.owner, new.kind, new.result_ty, new.taint)
            {
                return None;
            }
            let prior_rows = old.dag_constants(id)?;
            let next_rows = next.dag_constants(id)?;
            if prior.ops != new.ops
                || !prior.same_sources(&new)
                || prior_rows.len() != next_rows.len()
                || prior_rows
                    .iter()
                    .zip(next_rows)
                    .any(|(a, b)| !same_constant(old, next, a, b, text_changed))
            {
                changed.push(id);
            }
        }
        return Some(changed);
    }
    if before.len() != after.len() {
        return None;
    }
    for (block, (before, after)) in before.chunks(64).zip(after.chunks(64)).enumerate() {
        if before == after {
            continue;
        }
        for (index, (before, after)) in before.iter().zip(after).enumerate() {
            if !same_constant(old, next, before, after, text_changed) {
                let dag = next.dag_using_constant((block * 64 + index) as u32)?;
                if changed.last() != Some(&dag) {
                    changed.push(dag);
                }
            }
        }
    }
    if text_changed {
        for &constant in next.string_constants() {
            let (before, after) = (&before[constant as usize], &after[constant as usize]);
            if before == after && literal_text(old, before) != literal_text(next, after) {
                changed.push(next.dag_using_constant(constant)?);
            }
        }
    }
    changed.sort_unstable();
    changed.dedup();
    Some(changed)
}

fn same_constant(
    old: &FretBundle,
    next: &FretBundle,
    a: &[u8; 24],
    b: &[u8; 24],
    text_changed: bool,
) -> bool {
    if a[2] == 1 && a[..8] == b[..8] && (text_changed || a != b) {
        literal_text(old, a) == literal_text(next, b)
    } else {
        a == b
    }
}

fn literal_text<'a>(bundle: &'a FretBundle, raw: &[u8; 24]) -> Option<&'a str> {
    bundle.string(SafeBytes(raw).u32_le(8)?)
}

#[derive(Clone, Copy)]
struct SolidInks<'a> {
    rgba: &'a [[u8; 16]],
    templates: InkTemplates<'a>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct InkTemplates<'a> {
    gradients: &'a [[u8; GRADIENT_TEMPLATE_LEN]],
    images: &'a [[u8; BG_IMAGE_TEMPLATE_LEN]],
}

fn parse_solid_inks(section: Option<&[u8]>) -> Option<SolidInks<'_>> {
    let Some(bytes) = section else {
        return Some(SolidInks {
            rgba: &[],
            templates: InkTemplates::default(),
        });
    };
    let mut reader = rom::Reader::new(bytes);
    let header = reader.record(16).ok()?;
    if header.word(12).ok()? != 0 {
        return None;
    }
    let rgba = reader.take(header.count(0).ok()?, 16).ok()?.0.as_chunks().0;
    let gradients = reader
        .take(header.count(4).ok()?, GRADIENT_TEMPLATE_LEN)
        .ok()?
        .0
        .as_chunks()
        .0;
    let images = reader
        .take(header.count(8).ok()?, BG_IMAGE_TEMPLATE_LEN)
        .ok()?
        .0
        .as_chunks()
        .0;
    reader.done().ok()?;
    Some(SolidInks {
        rgba,
        templates: InkTemplates { gradients, images },
    })
}

fn diff_template_rom_solid_inks(
    mount: &MountedBundle,
    old_rom: &[u8],
    new_rom: &[u8],
    before: SolidInks<'_>,
    after: SolidInks<'_>,
    changed: &mut SmallVec<[u32; 4]>,
    edits: &mut InkEdits,
) -> Option<()> {
    let mut old = rom::Reader::new(old_rom);
    let mut new = rom::Reader::new(new_rom);
    let header = old.record(16).ok()?;
    if header.0 != new.record(16).ok()?.0 {
        return None;
    }
    let check_unchanged = !after.rgba.starts_with(before.rgba);
    for _ in 0..header.count(0).ok()? {
        diff_owner_solid_inks(
            mount,
            &mut old,
            &mut new,
            [before.rgba, after.rgba],
            check_unchanged,
            changed,
            edits,
        )?;
    }
    let tables = header.count(4).ok()?.checked_add(header.count(8).ok()?)?;
    if old.take(tables, 24).ok()?.0 != new.take(tables, 24).ok()?.0 {
        return None;
    }
    for _ in 0..header.count(12).ok()? {
        diff_owner_solid_inks(
            mount,
            &mut old,
            &mut new,
            [before.rgba, after.rgba],
            check_unchanged,
            changed,
            edits,
        )?;
    }
    old.done().ok()?;
    new.done().ok()?;
    Some(())
}

fn diff_owner_solid_inks(
    mount: &MountedBundle,
    old: &mut rom::Reader<'_>,
    new: &mut rom::Reader<'_>,
    [before_rgba, after_rgba]: [&[[u8; 16]]; 2],
    check_unchanged: bool,
    changed: &mut SmallVec<[u32; 4]>,
    edits: &mut InkEdits,
) -> Option<()> {
    let header = old.record(16).ok()?;
    if header.0 != new.record(16).ok()?.0 {
        return None;
    }
    let owner = header.short(0).ok()?;
    let records = mount.rom.owners.get(&owner)?.record_bytes;
    if old.record(records).ok()?.0 != new.record(records).ok()?.0 {
        return None;
    }
    let count = header.count(8).ok()?;
    let old_rows = old.take(count, 20).ok()?.0.as_chunks::<20>().0;
    let new_rows = new.take(count, 20).ok()?.0.as_chunks::<20>().0;
    // Open bijective ranges for this owner: (old_handle, new_handle, patch_index).
    let mut open: SmallVec<[(u32, u32, usize); 4]> = SmallVec::new();
    const BLOCK: usize = 64;
    for (block, (old, new)) in old_rows
        .chunks(BLOCK)
        .zip(new_rows.chunks(BLOCK))
        .enumerate()
    {
        if !check_unchanged && old == new {
            open.clear();
            continue;
        }
        for (offset, (prior, next)) in old.iter().zip(new).enumerate() {
            if prior[..16] != next[..16] {
                return None;
            }
            let old_handle = SafeBytes(prior).u32_le(16)?;
            let new_handle = SafeBytes(next).u32_le(16)?;
            let static_ink = prior[13] == 3 && InkSlotId(old_handle).is_static();
            if old_handle != new_handle {
                if !static_ink || !InkSlotId(new_handle).is_static() {
                    return None;
                }
                let index = (block * BLOCK + offset) as u32;
                // Seal any open patch whose old or new handle collides with a different mapping.
                let mut matched = None;
                let mut cursor = 0;
                while cursor < open.len() {
                    let (open_old, open_new, patch_idx) = open[cursor];
                    if open_old == old_handle && open_new == new_handle {
                        matched = Some(patch_idx);
                        cursor += 1;
                    } else if open_old == old_handle || open_new == new_handle {
                        open.swap_remove(cursor);
                    } else {
                        cursor += 1;
                    }
                }
                if let Some(patch_idx) = matched {
                    edits.patches[patch_idx].bindings.end = index + 1;
                } else {
                    let patch_idx = edits.patches.len();
                    edits.patches.push(InkHandlePatch {
                        owner,
                        old_handle,
                        new_handle,
                        bindings: index..index + 1,
                    });
                    open.push((old_handle, new_handle, patch_idx));
                }
            } else {
                if static_ink {
                    open.retain(|&mut (open_old, open_new, _)| {
                        open_old != old_handle && open_new != new_handle
                    });
                }
                if !static_ink || !check_unchanged {
                    continue;
                }
            }
            if before_rgba.get(old_handle as usize)? != after_rgba.get(new_handle as usize)? {
                changed.push(SafeBytes(prior).u32_le(4)?);
            }
        }
    }
    Some(())
}
