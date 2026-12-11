//! Admission for edits that retain the linked mount program and its occupants.

use std::sync::Arc;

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

use super::{
    BundleMountOptions, DataStore, FretBundle, MountedBundle, pools, rom, rom::ReadRecord, style,
};

pub(crate) struct PresentationReload {
    bundle: FretBundle,
    rom: Option<Arc<rom::Templates>>,
    pools: Option<Arc<pools::Pools>>,
    static_ink_base: Option<u32>,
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

#[derive(Default)]
pub(super) struct Sites {
    slots: Vec<u16>,
    shared: FxHashMap<u32, SmallVec<[u16; 4]>>,
    tokens: FxHashMap<(u16, u16), DagReaders>,
    inks: FxHashMap<u32, DagReaders>,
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
                if binding.pool == 3 && InkSlotId(binding.handle).is_static() {
                    sites
                        .inks
                        .entry(binding.handle)
                        .or_default()
                        .push(binding.dag);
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

    fn extend_ink_changes(
        &self,
        before: SolidInks<'_>,
        after: SolidInks<'_>,
        changed: &mut SmallVec<[u32; 8]>,
    ) -> Option<()> {
        let template_inks = self.template_inks.as_ref()?;
        if before.templates != after.templates
            || template_inks
                .iter()
                .any(|&slot| before.rgba.get(slot as usize) != after.rgba.get(slot as usize))
        {
            return None;
        }
        for (slot, prior) in before.rgba.iter().enumerate() {
            if Some(prior) != after.rgba.get(slot)
                && let Some(readers) = self.inks.get(&(slot as u32))
            {
                changed.extend_from_slice(readers);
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
    let Some(section) = bundle.section(SectionKind::InkAndGradient) else {
        return Some(inks);
    };
    let mut reader = rom::Reader::new(section);
    let header = reader.record(16).ok()?;
    reader.take(header.count(0).ok()?, 16).ok()?;
    let gradients = reader
        .take(header.count(4).ok()?, GRADIENT_TEMPLATE_LEN)
        .ok()?;
    let images = reader
        .take(header.count(8).ok()?, BG_IMAGE_TEMPLATE_LEN)
        .ok()?;
    reader.done().ok()?;

    let mut record_ink = |raw| {
        if InkSlotId(raw).is_static() {
            inks.insert(raw);
        }
    };
    // FretBundle has verified the descriptor records. Use only the occupied stops.
    for gradient in gradients.0.as_chunks::<GRADIENT_TEMPLATE_LEN>().0 {
        let gradient = SafeBytes(gradient);
        for stop in 0..usize::from(gradient.u8_at(1)?) {
            record_ink(gradient.u32_le(16 + 4 * stop)?);
        }
    }
    for image in images.0.as_chunks::<BG_IMAGE_TEMPLATE_LEN>().0 {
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
        let expressions_changed = !old.same_expression_layout(bundle)
            || old.section(SectionKind::FlatExprDag) != bundle.section(SectionKind::FlatExprDag);
        let mut changed = changed_dags(old, bundle, expressions_changed)?;
        let before_rom = old.section(SectionKind::TemplateRom);
        let after_rom = bundle.section(SectionKind::TemplateRom);
        let rom_changed = before_rom != after_rom;
        let before_ink = old.section(SectionKind::InkAndGradient);
        let after_ink = bundle.section(SectionKind::InkAndGradient);
        let inks_changed = before_ink != after_ink;
        let static_ink_base = if rom_changed || inks_changed {
            let before = parse_solid_inks(before_ink)?;
            let after = parse_solid_inks(after_ink)?;
            if rom_changed {
                diff_template_rom_solid_inks(before_rom?, after_rom?, before, after, &mut changed)?;
                if inks_changed {
                    // The ROM diff walks component and global bindings. Skin and keyframe
                    // bindings are in a separate section and still use their original slots.
                    let template_inks = self.presentation_sites.template_inks.as_ref()?;
                    if before.templates != after.templates
                        || template_inks.iter().any(|&slot| {
                            before.rgba.get(slot as usize) != after.rgba.get(slot as usize)
                        })
                    {
                        return None;
                    }
                    for owner in
                        self.rom.owners.values().filter(|owner| {
                            matches!(owner.records[0].tag, rom::SKIN | rom::KEYFRAMES)
                        })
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
            } else {
                self.presentation_sites
                    .extend_ink_changes(before, after, &mut changed)?;
            }
            if before.rgba.len() == after.rgba.len() {
                None
            } else {
                // Active Mods were relocated against the old static pool size.
                if !self.mods.is_empty() {
                    return None;
                }
                Some(u32::try_from(after.rgba.len()).ok()?)
            }
        } else {
            None
        };
        let styles_changed = old.section(SectionKind::SkinAndKeyframe)
            != bundle.section(SectionKind::SkinAndKeyframe);
        let rom = if styles_changed || rom_changed {
            if styles_changed && !self.choreography.is_empty() {
                return None;
            }
            let rom = rom::Templates::read(bundle).ok()?;
            if !self.rom.same_style_sites(&rom) {
                return None;
            }
            Some(Arc::new(rom))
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
        let nodes = affected
            .into_iter()
            .map(|index| {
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
                self.prepare_presentation_node(index, image, tree, store, &mut scratch)
                    .ok()
            })
            .collect::<Option<_>>()?;
        if dirty.has_missing_nodes(self, tree) {
            return None;
        }
        let relink = expressions_changed || styles_changed || metrics_changed;
        Some(PresentationReload {
            bundle: bundle.clone(),
            rom,
            pools,
            static_ink_base,
            nodes,
            relink,
        })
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
            pools,
            static_ink_base,
            nodes,
            relink,
        } = prepared;
        self.bundle = bundle;
        let rebuild_sites = rom.is_some();
        if let Some(rom) = rom {
            self.rom = rom;
        }
        if let Some(pools) = pools {
            self.pools = pools;
        } else if let Some(base) = static_ink_base {
            Arc::make_mut(&mut self.pools).counts.static_ink_base = base;
        }
        self.publish_presentation_nodes(tree, nodes)?;
        self.publish_motion_faults(store);
        if relink {
            let previous = self.invalidation.take();
            self.bind_invalidation(tree, store);
            if let (Some(next), Some(previous)) = (&mut self.invalidation, previous) {
                next.inherit_pending(previous);
            }
        } else if rebuild_sites {
            self.presentation_sites = Sites::build(self);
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

fn changed_dags(old: &FretBundle, next: &FretBundle, relink: bool) -> Option<SmallVec<[u32; 8]>> {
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
    templates: &'a [u8],
}

fn parse_solid_inks(section: Option<&[u8]>) -> Option<SolidInks<'_>> {
    let Some(bytes) = section else {
        return Some(SolidInks {
            rgba: &[],
            templates: &[],
        });
    };
    let header = SafeBytes(bytes);
    let inks = header.u32_le(0)? as usize;
    if header.u32_le(12)? != 0 {
        return None;
    }
    let end = 16usize.checked_add(inks.checked_mul(16)?)?;
    let (rgba, rem) = bytes.get(16..end)?.as_chunks::<16>();
    if !rem.is_empty() {
        return None;
    }
    let tail = bytes.get(end..)?;
    Some(SolidInks {
        rgba,
        templates: tail,
    })
}

fn diff_template_rom_solid_inks(
    old_rom: &[u8],
    new_rom: &[u8],
    before: SolidInks<'_>,
    after: SolidInks<'_>,
    changed: &mut SmallVec<[u32; 8]>,
) -> Option<()> {
    let before_rgba = before.rgba;
    let after_rgba = after.rgba;
    let inks_changed = before_rgba != after_rgba;
    if old_rom.len() != new_rom.len() {
        return None;
    }
    let (old_hdr, mut old_rest) = old_rom.split_at_checked(16)?;
    let (new_hdr, mut new_rest) = new_rom.split_at_checked(16)?;
    if old_hdr != new_hdr {
        return None;
    }
    let header = SafeBytes(old_hdr);
    let components = header.u32_le(0)? as usize;
    let caps = header.u32_le(4)? as usize;
    let survivors = header.u32_le(8)? as usize;
    let globals = header.u32_le(12)? as usize;
    for _ in 0..components {
        diff_owner_solid_inks(
            &mut old_rest,
            &mut new_rest,
            before_rgba,
            after_rgba,
            inks_changed,
            changed,
        )?;
    }
    let tables_len = caps.checked_add(survivors)?.checked_mul(24)?;
    let (old_tables, o_after) = old_rest.split_at_checked(tables_len)?;
    let (new_tables, n_after) = new_rest.split_at_checked(tables_len)?;
    if old_tables != new_tables {
        return None;
    }
    old_rest = o_after;
    new_rest = n_after;
    for _ in 0..globals {
        diff_owner_solid_inks(
            &mut old_rest,
            &mut new_rest,
            before_rgba,
            after_rgba,
            inks_changed,
            changed,
        )?;
    }
    (old_rest.is_empty() && new_rest.is_empty()).then_some(())
}

fn diff_owner_solid_inks<'a>(
    old_rest: &mut &'a [u8],
    new_rest: &mut &'a [u8],
    before_rgba: &[[u8; 16]],
    after_rgba: &[[u8; 16]],
    inks_changed: bool,
    changed: &mut SmallVec<[u32; 8]>,
) -> Option<()> {
    let (old_hdr, o_after) = old_rest.split_at_checked(16)?;
    let (new_hdr, n_after) = new_rest.split_at_checked(16)?;
    if old_hdr != new_hdr {
        return None;
    }
    let hdr = SafeBytes(old_hdr);
    let binding_count = hdr.u32_le(8)? as usize;
    let record_count = hdr.u32_le(12)? as usize;
    let mut cursor = o_after;
    let mut records_bytes = 0usize;
    for _ in 0..record_count {
        let (rec, tail) = cursor.split_at_checked(20)?;
        let r = SafeBytes(rec);
        let words = usize::from(r.u16_le(2)?).checked_add(usize::from(r.u16_le(18)?))?;
        let words_bytes = words.checked_mul(4)?;
        let (_, tail) = tail.split_at_checked(words_bytes)?;
        records_bytes = records_bytes.checked_add(20)?.checked_add(words_bytes)?;
        cursor = tail;
    }
    let (old_recs, o_after) = o_after.split_at_checked(records_bytes)?;
    let (new_recs, n_after) = n_after.split_at_checked(records_bytes)?;
    if old_recs != new_recs {
        return None;
    }
    let bindings_bytes = binding_count.checked_mul(20)?;
    let (old_bindings, o_after) = o_after.split_at_checked(bindings_bytes)?;
    let (new_bindings, n_after) = n_after.split_at_checked(bindings_bytes)?;
    *old_rest = o_after;
    *new_rest = n_after;
    if !inks_changed && old_bindings == new_bindings {
        return Some(());
    }
    let (old_rows, old_tail) = old_bindings.as_chunks::<20>();
    let (new_rows, new_tail) = new_bindings.as_chunks::<20>();
    if !old_tail.is_empty() || !new_tail.is_empty() {
        return None;
    }
    for (prior, next) in old_rows.iter().zip(new_rows) {
        if prior != next {
            if prior[..16] != next[..16] || prior[13] != 3 {
                return None;
            }
            let old_handle = u32::from_le_bytes([prior[16], prior[17], prior[18], prior[19]]);
            let new_handle = u32::from_le_bytes([next[16], next[17], next[18], next[19]]);
            if !InkSlotId(old_handle).is_static() || !InkSlotId(new_handle).is_static() {
                return None;
            }
            let old_rgba = before_rgba.get(old_handle as usize)?;
            let new_rgba = after_rgba.get(new_handle as usize)?;
            if old_rgba != new_rgba {
                let dag = u32::from_le_bytes([prior[4], prior[5], prior[6], prior[7]]);
                changed.push(dag);
            }
        } else if inks_changed && prior[13] == 3 {
            let handle = u32::from_le_bytes([prior[16], prior[17], prior[18], prior[19]]);
            if InkSlotId(handle).is_static() {
                let old_rgba = before_rgba.get(handle as usize)?;
                let new_rgba = after_rgba.get(handle as usize)?;
                if old_rgba != new_rgba {
                    let dag = u32::from_le_bytes([prior[4], prior[5], prior[6], prior[7]]);
                    changed.push(dag);
                }
            }
        }
    }
    Some(())
}
