//! Evaluates the cascade and publishes the resolved presentation in place.

use fret_core::{
    ModFrameUsage, NodeId, NodeKind, NodeStyle, PseudoState, Transform2d, UiTree,
    behaviors::MotionProperty,
    layout::{DisplayMode, LayoutDirection, Length},
    semantics::{SemanticsFlags, SemanticsNumeric},
};
use fret_loader::{
    OP_LOAD_PSEUDO_STATE, OP_LOAD_TOKEN, TAINT_PUBLIC, blake3_64, schema::BuiltinProp,
};

use crate::{UiValue, motion::Effects, patch::configuration::DragConfig};

use super::super::{
    Binding, BundleError, DataStore, FretBundle, LiveBinding, MountedBundle, QUOTA, Retained,
    dirty::{Features, Invalidation},
    inspection::{ControlProperty, PropertyReads, PropertySample, PublishedValue, StyleOrigin},
    material, motion, paint, rom, tree_error, typography, vm,
};
use super::{
    Image, Inputs, PixelUnits, ProjectedBinding, Projection, SkinCall, collect_skins,
    computed::{ComputedLengths, ComputedStyles},
    gates_pass, layout_direction,
    media::MediaProjection,
    owned, projected_pseudo, projected_pseudo_from,
    props::{
        authored_state, control_keyword_value, project_editor_config, property_key,
        property_matches, spacer_horizontal,
    },
    query_gates_pass, resolve_authored_pseudo,
    text_reveal::TextReveal,
    visual_state_bits,
};

impl MountedBundle {
    pub(in crate::runtime::mount) fn style_image(&self) -> Image<'_> {
        Image {
            bundle: &self.bundle,
            rom: &self.rom,
            pools: &self.pools,
        }
    }

    pub(in crate::runtime::mount) fn scoped_handle(
        &self,
        instance: usize,
        hash: u64,
    ) -> Option<NodeId> {
        let frame = self.instances.get(instance)?;
        let handles = &frame.handles;
        let outer =
            (frame.state_scope != instance).then(|| &self.instances[frame.state_scope].handles);
        handles
            .iter()
            .chain(outer.into_iter().flatten())
            .find_map(|(name, &id)| (blake3_64(name.as_bytes()) == hash).then_some(id))
    }

    pub(in crate::runtime::mount) fn refresh_globals(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        initial: bool,
    ) {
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

    pub(in crate::runtime::mount) fn refresh(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        self.refresh_values(tree, store)?;
        self.publish_nodes(tree, store)
    }

    pub(in crate::runtime::mount) fn refresh_values(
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

    pub(in crate::runtime::mount) fn publish_nodes(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        self.publish_projection(tree, store, None)?;
        self.refresh_event_inputs();
        Ok(())
    }

    pub(in crate::runtime::mount) fn prepare_presentation_node(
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
            density: projection.units.density,
            computed: (projection.computed != ComputedLengths::default())
                .then(|| Box::new(projection.computed)),
            typography: projection.typography,
            text: projection.staged_text.flatten(),
            properties: projection.properties.unwrap_or_default(),
            gradient,
            transform: projection.transform,
            motion: (!projection.motion.is_empty()).then(|| Box::new(projection.motion)),
            origin: projection.origin,
            max_lines: projection.max_lines,
            truncate: projection.truncate,
            text_reveal: projection.text_reveal,
            media: (!projection.media.is_empty()).then(|| Box::new(projection.media)),
            cursor_asset: projection.cursor_asset,
            split: projection.split,
            typography_reset: projection.typography_reset,
        })
    }

    pub(in crate::runtime::mount) fn publish_presentation_nodes(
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
            media,
            cursor_asset,
            split,
            typography_reset,
        } in nodes
        {
            let node = &mut self.nodes[index];
            let id = node.node;
            let split_lead = style.w == Some(fret_core::layout::AxisSizing::SplitLead);
            let motion_active = motion.is_some() || node.motion.is_some();
            let motion = motion_active.then(|| motion.map(|boxed| *boxed).unwrap_or_default());
            if let Some(motion) = &motion {
                let empty = Effects::default();
                let old = node
                    .motion
                    .as_deref()
                    .map_or(&empty, |motion| &motion.effects);
                motion
                    .effects
                    .remove_replaced_animations(tree, id, old, origin);
                motion.effects.set_transitions(tree, id, old);
            }
            let computed = computed.map(|boxed| *boxed).unwrap_or_default();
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
            tree.set_split_scope(id, split).map_err(tree_error)?;
            tree.set_split_lead(id, split_lead).map_err(tree_error)?;
            typography.publish_names(tree);
            tree.set_node_typography_reset(id, typography_reset);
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
            node.media_mask = match media {
                Some(media) => media.publish(tree, id, node.media_mask)?,
                None if node.media_mask != 0 => {
                    MediaProjection::new(&NodeKind::Box).publish(tree, id, node.media_mask)?
                }
                None => 0,
            };
            if let Some(digest) = cursor_asset {
                self.node_cursors.insert(id, digest);
            } else {
                self.node_cursors.remove(&id);
            }
            if let Some(motion) = motion {
                let empty = Effects::default();
                let old = node
                    .motion
                    .as_deref()
                    .map_or(&empty, |motion| &motion.effects);
                motion.effects.apply_exit_animations(tree, id, old);
                let deferred = tree.layer_placement(id).is_none() && tree.portal_host(id).is_some();
                motion
                    .effects
                    .play_animations(tree, id, Some(old), deferred, origin);
                settle_motion(node, motion, &mut self.motion_faults);
            }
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

    pub(in crate::runtime::mount) fn recycled_editor_text(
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

    pub(in crate::runtime::mount) fn bind_invalidation(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) {
        self.sync_visual_links(tree);
        let invalidation = Invalidation::build(self, tree, store);
        invalidation.watch_state_attrs(tree);
        self.invalidation = Some(invalidation);
        self.presentation_sites = super::super::presentation_reload::Sites::build(self);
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

    pub(in crate::runtime::mount) fn refresh_dirty(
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
        self.refresh_scroll_reveals(tree, store);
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
            self.node_cursors.remove(&node);
            self.record_control_node(node, index, false);
            return Ok(());
        }
        if !self.nodes[index].exiting && tree.is_exiting_snapshot(node)
            || crate::store::in_closing_layer(tree, node, &self.closing_layers)
            || (self.tree == tree.id()
                && crate::store::in_closing_layer(tree, node, store.closing_layers()))
        {
            self.node_cursors.remove(&node);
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
            self.node_cursors.remove(&node);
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
                self.node_cursors.remove(&node);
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
            ensure_visible,
            cursor_asset,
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
        if ensure_visible.is_some() || self.scroll_reveals.contains_key(&node) {
            self.update_scroll_reveal(tree, node, ensure_visible);
        }
        if let Some(digest) = cursor_asset.filter(|_| visible) {
            self.node_cursors.insert(node, digest);
        } else {
            self.node_cursors.remove(&node);
        }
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

    pub(in crate::runtime::mount) fn evaluate_live(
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

    pub(in crate::runtime::mount) fn refresh_theme(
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
        let mut diff = super::super::ThemeScopeDiff::default();
        for name in themes.iter().chain(&node.themes) {
            if let Some(theme) = self.pools.themes.get(name) {
                theme.include_diff(&mut diff);
            }
        }
        let node = self.nodes.get_mut(index).ok_or(rom::INVALID)?;
        node.themes = themes;
        node.theme_context = node.theme_context.wrapping_add(1).max(1);
        self.motion_generation = self.motion_generation.wrapping_add(1);
        tree.switch_theme_scope(
            scope,
            super::super::ThemeContextId(node.theme_context),
            diff,
        );
        self.refresh_event_theme(index);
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
        let mut scope = Inputs::app(self, store, None, Some(index), Some(tree.tree()));
        let mut seeded_mask = PseudoState::empty();
        let mut seeded_bits = PseudoState::empty();
        let initial_local = resolve_authored_pseudo(tree.tree(), node, seeded_mask, seeded_bits);
        scope.pseudo = projected_pseudo_from(
            self,
            tree.tree(),
            node,
            preview,
            initial_local,
            LayoutDirection::Inherit,
        );
        scope.image = image;
        scope.probe = projection.probe;
        let bundle = image.bundle;
        if node.features.has(Features::DISABLED | Features::INVALID) {
            // Unguarded state is available to skin selectors regardless of where
            // the corresponding inline declarations appear in the node body, while
            // delegating inheritance, controller ownership, and `@visual_from`
            // resolution to `UiTree::resolve_pseudo_with_authored` + `projected_pseudo_from`.
            for property in node
                .props
                .iter()
                .rev()
                .filter(|prop| prop.guards.is_empty())
            {
                let Some(flag) = bundle
                    .string(property.binding.name)
                    .and_then(BuiltinProp::from_name)
                    .and_then(authored_state)
                    .filter(|&flag| !seeded_mask.contains(flag))
                else {
                    continue;
                };
                seeded_mask.insert(flag);
                let mut input = scope;
                input.instance = Some(property.instance);
                let enabled = vm::evaluate_in_with(
                    bundle,
                    property.binding.dag,
                    &input,
                    tree,
                    |result, _| result.value().as_bool(),
                )
                .ok()
                .flatten();
                if let Some(enabled) = enabled {
                    seeded_bits.set(flag, enabled);
                } else {
                    seeded_mask.remove(flag);
                }
            }
            if !seeded_mask.is_empty() {
                let resolved = resolve_authored_pseudo(tree.tree(), node, seeded_mask, seeded_bits);
                scope.pseudo = projected_pseudo_from(
                    self,
                    tree.tree(),
                    node,
                    preview,
                    resolved,
                    LayoutDirection::Inherit,
                );
            }
        }
        projection.seeded_pseudo_mask = seeded_mask;
        projection.seeded_pseudo_bits = seeded_bits;
        projection.preview_pseudo = preview;
        projection.property_origin = StyleOrigin::Skin;
        if node.features.has(Features::SKIN) {
            for (property, prop) in node
                .props
                .iter()
                .enumerate()
                .filter(|(_, prop)| bundle.string(prop.binding.name) == Some("skin"))
            {
                let (_, matched) = self.queries.projection(index, property, tree.tree());
                let mut input = projection.projected_inputs(&scope, node, tree.tree());
                if !query_gates_pass(&prop.guards, input, tree, matched) {
                    continue;
                }
                input.instance = Some(prop.instance);
                if let Ok(collected) =
                    vm::evaluate_in_with(bundle, prop.binding.dag, &input, tree, |result, tree| {
                        let mut skins = smallvec::SmallVec::<[SkinCall; 4]>::new();
                        collect_skins(result.value(), &input, tree, &mut skins)?;
                        Ok::<_, BundleError>(skins)
                    })
                {
                    projection.capture_guards(&node.gates, &prop.guards);
                    if projection.captures_values() {
                        projection
                            .property_reads
                            .push((input.instance, prop.binding.dag));
                    }
                    for (id, params) in collected? {
                        projection.skin(id, &params, &input, node, tree, 0)?;
                    }
                }
            }
        }
        projection.property_origin = StyleOrigin::Inline;
        for (property, prop) in node.props.iter().enumerate() {
            let (native_layout, matched) = self.queries.projection(index, property, tree.tree());
            let mut input = projection.projected_inputs(&scope, node, tree.tree());
            if native_layout
                || (node.features.has(Features::SKIN)
                    && bundle.string(prop.binding.name) == Some("skin"))
                || !query_gates_pass(&prop.guards, input, tree, matched)
            {
                continue;
            }
            input.instance = Some(prop.instance);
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
                projection.directive(owner, record, &input, node, tree)?;
            } else {
                projection.capture_guards(&node.gates, &prop.guards);
                projection.bind(bundle, prop.binding, &input, node, tree)?;
            }
        }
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
            input.pseudo = scope.pseudo;
            projection.apply_body(owner, caller.record, &input, node, tree, 0)?;
        }
        projection.property_origin = StyleOrigin::Mod;
        let present_for_mods =
            present && !projection.hidden && projection.style.display_mode != DisplayMode::None;
        if !node.parts.is_empty() && (present_for_mods || projection.inspect_only) {
            for (layer_index, layer) in self.mods.iter().enumerate() {
                if !layer.active
                    || tree.tree().mod_runtime_state(layer.id)
                        != Some(super::super::ModRuntimeState::Active)
                {
                    continue;
                }
                scope.instance = Some(node.instance);
                let mut inputs = scope.with_mod(layer);
                projection.mod_usage = ModFrameUsage::default();
                for part in &node.parts {
                    for entry in layer.overrides.iter().filter(|entry| &entry.part == part) {
                        inputs.override_guards = Some(&entry.guards);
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
        let visible =
            present && !projection.hidden && projection.style.display_mode != DisplayMode::None;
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

    pub(in crate::runtime::mount) fn capture_inspected_node(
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
        let probe = super::super::ports::BranchProbe::new(self, &dags).ok()?;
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

    pub(in crate::runtime::mount) fn refresh_pseudo_preview(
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

    pub(in crate::runtime::mount) fn release_preview_paint(&mut self, tree: &mut UiTree) {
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

pub(super) fn charge(target: &mut ModFrameUsage, sample: ModFrameUsage) {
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

pub(in crate::runtime::mount) struct PreparedNode {
    pub(in crate::runtime::mount) index: usize,
    style: NodeStyle,
    density: f32,
    computed: Option<Box<ComputedLengths>>,
    typography: typography::Typography,
    pub(in crate::runtime::mount) text: Option<smol_str::SmolStr>,
    properties: Vec<PropertySample>,
    gradient: bool,
    transform: Option<Transform2d>,
    motion: Option<Box<motion::Projection>>,
    origin: (fret_core::ChangeSource, fret_core::SeatId),
    max_lines: Option<std::num::NonZeroU16>,
    truncate: bool,
    text_reveal: TextReveal,
    media: Option<Box<MediaProjection>>,
    cursor_asset: Option<[u8; 16]>,
    split: Option<fret_core::runtime::SplitScopeConfig>,
    typography_reset: bool,
}

struct Published {
    visible: bool,
    ensure_visible: Option<smol_str::SmolStr>,
    cursor_asset: Option<[u8; 16]>,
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
            units: PixelUnits {
                density: mount.environment.map_or(1.0, |env| env.scale),
                view: mount.environment.map_or_else(
                    || {
                        let size = tree
                            .local_bounds(tree.interaction_root(node.node))
                            .map_or([0.0; 2], |rect| [rect.width, rect.height]);
                        fret_core::layout::ViewportMetrics::new(size)
                    },
                    |env| env.viewport,
                ),
                percent_basis: tree
                    .local_bounds(node.node)
                    .map_or(0.0, |rect| rect.width.min(rect.height)),
            },
            hidden: false,
            parent_rtl: tree
                .parent(node.node)
                .is_some_and(|parent| layout_direction(tree, parent).is_rtl()),
            border_width_order: [0; 4],
            border_color_order: [0; 4],
            ensure_visible: None,
            cursor_asset: None,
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
            media: MediaProjection::new(&node.defaults.kind),
            material: None,
            transform: None,
            semantic_role: None,
            semantic_label: None,
            semantic_description: None,
            semantic_placeholder: None,
            semantic_test_id: None,
            semantic_value: None,
            seeded_pseudo_mask: PseudoState::empty(),
            seeded_pseudo_bits: PseudoState::empty(),
            preview_pseudo: false,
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
            && self
                .typography
                .pooled(bundle, binding, input, tree, self.units)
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
        self.capture_value(name, binding, input, node, value, tree);
        if self.inspect_only {
            if let Some(flag) = BuiltinProp::from_name(name).and_then(authored_state) {
                self.project_pseudo(flag, value.as_bool());
            }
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
                    let density = self.units.density.max(f32::MIN_POSITIVE);
                    let radius_dp = (radius / density).clamp(0.0, layer.summary.max_blur_radius_dp);
                    self.style.backdrop_blur = radius_dp * density;
                    self.mod_usage.blur_radius_dp = self.mod_usage.blur_radius_dp.max(radius_dp);
                    self.mod_usage.resources.offscreen_layers += u32::from(radius_dp > 0.0);
                } else if value.is_null() == Ok(true) {
                    self.style.backdrop_blur = node.defaults.style.backdrop_blur;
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
                (node.projected_text_hash, &mut self.projected_text_hash),
                self.units,
            );
        }
        if let Some(prop) = BuiltinProp::from_name(name)
            .or_else(|| (name == "aria_description").then_some(BuiltinProp::A11yDescription))
        {
            self.apply_builtin(prop, binding, input, node, value, tree)?;
        } else if name == "@split_scope:apply" {
            self.split = self.split_config(value);
        } else if let Some(config) = &mut self.editor {
            project_editor_config(config, name, value);
        }
        Ok(())
    }

    fn capture_value(
        &mut self,
        name: &str,
        binding: Binding,
        input: &Inputs<'_>,
        node: &Retained,
        value: vm::ValueRef<'_>,
        tree: &vm::Scratch<'_>,
    ) {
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
                        let expect_vec2 =
                            crate::schema::registered_tag(&input.mount.tags, &node.tag)
                                .and_then(|spec| {
                                    let key = property_key(&node.tag, name);
                                    spec.properties()
                                        .find(|prop| property_key(&node.tag, prop.name) == key)
                                })
                                .is_some_and(|prop| {
                                    prop.kind
                                        == crate::schema::PropType::Value(crate::ValueKind::Vec2)
                                })
                                || matches!(name, "placement_point" | "placement-point");
                        let degree_scalar = node.tag == "radial_menu"
                            && matches!(name, "start_angle" | "start-angle");
                        control_keyword_value(name, value).or_else(|| {
                            super::super::events::controller_value(
                                value,
                                &input.mount.record_fields,
                                tree,
                                input.image().0,
                                previous,
                                expect_vec2,
                                degree_scalar,
                            )
                        })
                    }
                })
                .flatten();
            self.sample_property(name, binding, input, node, public_value);
        }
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

    fn capture_guards(&mut self, presence: &[super::super::Guard], guards: &[super::super::Guard]) {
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
        let mut scope = self.projected_inputs(input, node, tree.tree());
        scope.skin_params = Some(&params);
        if skin.row(&params, scope.pseudo).is_none() {
            return Ok(());
        }
        scope.skin = Some(skin);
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
                        self.bind(
                            bundle,
                            binding,
                            &self.projected_inputs(input, node, tree.tree()),
                            node,
                            tree,
                        )?;
                    }
                }
                rom::DIRECTIVE => {
                    for (index, record) in owner.children(index) {
                        if record.tag == rom::DIRECTIVE_ATTACHMENT {
                            self.directive(
                                owner,
                                index,
                                &self.projected_inputs(input, node, tree.tree()),
                                node,
                                tree,
                            )?;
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
                    let current = self.projected_inputs(input, node, tree.tree());
                    if current
                        .override_guards
                        .and_then(|guards| guards.get(&dag))
                        .is_some_and(|guard| !guard.matches(current.pseudo))
                    {
                        continue;
                    }
                    let skin_guard = current.skin.map(|skin| {
                        skin.row(current.skin_params.unwrap_or_default(), current.pseudo)
                            .and_then(|row| row.get(&dag).copied())
                    });
                    let selected = match skin_guard {
                        Some(None) => false,
                        Some(Some(false)) => true,
                        _ => {
                            vm::evaluate_in_with(bundle, dag, &current, tree, |r, _| {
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

    fn projected_inputs<'b>(
        &self,
        input: &Inputs<'b>,
        node: &Retained,
        tree: &UiTree,
    ) -> Inputs<'b> {
        let mut input = *input;
        if !self.local_pseudo_mask.is_empty()
            || !self.seeded_pseudo_mask.is_empty()
            || self.style.direction != LayoutDirection::Inherit
        {
            let mask = self.seeded_pseudo_mask | self.local_pseudo_mask;
            let bits = (self.seeded_pseudo_bits - self.local_pseudo_mask) | self.local_pseudo_bits;
            let local = resolve_authored_pseudo(tree, node, mask, bits);
            input.pseudo = projected_pseudo_from(
                input.mount,
                tree,
                node,
                self.preview_pseudo,
                local,
                self.style.direction,
            );
        }
        input
    }

    fn complete_style(&mut self) {
        use fret_core::PointerFilter;
        if let Some(hit) = self.hit {
            self.style.pointer_filter = hit;
        } else if self.style.pointer_filter == PointerFilter::IgnoreSelf
            && (self.selectable
                || self.material.is_some()
                || self.media.has_background_image()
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
        let authored_display = self.style.display_mode;
        let current_display = tree.layout_display(node);
        let mut target = tree.node_mut(node).map_err(tree_error)?;
        let host_slot_style = if retained.host_slot.is_some() {
            let resolved = self.computed.resolve_style(self.style, self.units.density);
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
                self.units.density,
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
            || self.semantic_placeholder.is_some()
            || self.semantic_test_id.is_some()
            || self.semantic_value.is_some()
            || self.semantic_range.iter().any(Option::is_some)
            || self.semantic_invalid.is_some()
            || cleared_pseudo.contains(PseudoState::INVALID)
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
            if let Some(placeholder) = self.semantic_placeholder {
                semantics.placeholder = placeholder;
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
            if let Some(invalid) = self.semantic_invalid.or_else(|| {
                cleared_pseudo
                    .contains(PseudoState::INVALID)
                    .then_some(false)
            }) {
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
        let media_mask = self.media.publish(tree, node, retained.media_mask)?;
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
            ensure_visible: self.ensure_visible,
            cursor_asset: self.cursor_asset,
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
