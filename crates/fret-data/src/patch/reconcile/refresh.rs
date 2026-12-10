use super::*;

impl MountedBlueprint {
    pub(super) fn refresh_configuration(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        opened_popovers: &mut SmallVec<[NodeId; 1]>,
    ) -> bool {
        let mut pending = std::mem::take(&mut store.mount_changes_mut(self.token).configuration);
        let mut layer_changes = SmallVec::<[NodeId; 4]>::new();
        let mut focus_changes = SmallVec::<[NodeId; 4]>::new();
        let mut scope_changed = false;
        let mut revealed = false;
        let changes = store.mount_changes_mut(self.token);
        let mut parts = FxHashMap::default();
        if !pending.is_empty() && !changes.proposed_parts.is_empty() {
            let proposed = changes
                .proposed_parts
                .iter()
                .map(|(&id, value)| (id, value.as_str().map(SmolStr::new)))
                .collect();
            if crate::patch::validation::validate_part_changes(
                &self.program,
                tree,
                &self.nodes,
                &self.exit_paint,
                &proposed,
            )
            .is_ok()
            {
                parts = std::mem::take(&mut changes.proposed_parts);
                for &id in parts.keys() {
                    pending.entry(id).or_insert(false);
                }
            }
        }
        for (id, layout_feedback) in pending.drain() {
            if tree.kind(id).is_none() || self.exit_paint.contains(&id) {
                continue;
            }
            if in_closing_layer(tree, id, store.closing_layers()) {
                let changes = store.mount_changes_mut(self.token);
                if let Some(value) = parts.remove(&id) {
                    changes.proposed_parts.insert(id, value);
                }
                changes.queue_configuration_from(id, layout_feedback);
                continue;
            }
            let Some(node) = self.nodes.get_mut(id) else {
                continue;
            };
            if let Some(value) = parts.remove(&id) {
                let changes = store.mount_changes_mut(self.token);
                node.style.part = value.as_str().map(SmolStr::new);
                changes.publish_binding(id, "part", &value, layout_feedback);
                changes.part_changed(id);
            }
            let changes = store.mount_changes_mut(self.token);
            let refresh_motion = node.effects.as_deref().is_some_and(|effects| {
                !effects.stagger_matches(changes.prop(id, "animation-delay"))
            });
            if refresh_motion && !tree.is_exiting_subtree(id) {
                let refresh = |tree: &mut UiTree| {
                    refresh_node(
                        tree,
                        store,
                        id,
                        node,
                        (self.token, &self.program),
                        false,
                        &mut [],
                    );
                };
                if layout_feedback {
                    tree.with_layout_feedback(refresh);
                } else {
                    let mut refresh = refresh;
                    refresh(tree);
                }
            }
            let changes = store.mount_changes(self.token).expect("live mount");
            let _ =
                tree.set_tooltip_text(id, changes.prop(id, "tooltip").and_then(UiValue::as_str));
            let values = changes.props(id);
            if values.iter().any(|(name, _)| drag_property(name)) {
                let next = DragConfig::read(tree, id, values, self.links.as_deref());
                let previous = self.drag_rules.entry(id).or_default();
                next.apply(tree, id, previous, Arc::downgrade(&self.lifetime));
                *previous = next;
            } else if let Some(previous) = self.drag_rules.remove(&id) {
                DragConfig::default().apply(tree, id, &previous, Arc::downgrade(&self.lifetime));
            }
            if let Some(context) = find_prop(values, "key-context").and_then(UiValue::as_str) {
                tree.set_owned_key_context(
                    id,
                    Some(ContextTag(context.into())),
                    Arc::downgrade(&self.lifetime),
                );
                self.key_contexts.insert(id);
            } else if self.key_contexts.remove(&id) {
                tree.set_owned_key_context(id, None, Arc::downgrade(&self.lifetime));
            }
            tree.set_owned_command_context_slots(
                id,
                values.iter().filter_map(|(name, value)| {
                    let key = context_slot_key(name)?;
                    let masked = Some(key.strip_prefix("@mask:")).flatten();
                    let value = if masked.is_some() {
                        ContextSlotValue::Mask
                    } else {
                        ContextSlotValue::Value(value.clone())
                    };
                    Some((masked.unwrap_or(key).into(), value))
                }),
                Arc::downgrade(&self.lifetime),
            );
            let previous = self.focus_rules.get(&id);
            if previous.is_some() || values.iter().any(|(name, _)| focus_property(name)) {
                focus_changes.push(id);
                scope_changed |= FocusConfig::apply_scope(tree, id, values, previous);
            }
            if self.portals.is_portal(id)
                || self.layers.contains_key(&id)
                || store
                    .mount_changes(self.token)
                    .and_then(|c| c.prop(id, "layer"))
                    .is_some()
            {
                layer_changes.push(id);
            }
        }
        store
            .mount_changes_mut(self.token)
            .configuration
            .extend(pending);
        if scope_changed {
            focus_changes.extend(self.focus_rules.keys().copied());
            focus_changes.sort_unstable();
            focus_changes.dedup();
        }
        for id in focus_changes {
            let changes = store.mount_changes(self.token).expect("live mount");
            let values = changes.props(id);
            if values.iter().any(|(name, _)| focus_property(name)) {
                let config = FocusConfig::read(tree, id, values, self.links.as_deref());
                let previous = self.focus_rules.entry(id).or_default();
                config.apply(tree, id, previous);
                *previous = config;
            } else if let Some(previous) = self.focus_rules.remove(&id) {
                FocusConfig::default().apply(tree, id, &previous);
            }
        }
        if self.layers.is_empty() && layer_changes.is_empty() && self.portals.is_empty() {
            return revealed;
        }
        let surface = tree.interaction_root(self.root);
        if self.layer_surface.replace(surface) != Some(surface) {
            layer_changes.extend(self.layers.keys().copied());
        }
        layer_changes.sort_unstable();
        layer_changes.dedup();
        revealed |= self.portals.release_removed(tree, &self.exit_paint);
        for id in layer_changes {
            revealed |= self.refresh_layer(tree, store, surface, id, opened_popovers);
        }
        let mount_root = self.root;
        let token = self.token;
        let template = &self.template;
        let program = &self.program;
        let nodes = &self.nodes;
        revealed |= self.portals.sync(tree, surface, mount_root, |tree, id| {
            let role = if id == mount_root {
                program.template_input_role(template)
            } else {
                nodes.get(id).and_then(|node| node.input_role.as_deref())
            };
            let seat = match role {
                Some(role) => store.live_mount_input_role_seat(tree, token, role)?,
                None => store.live_mount_presentation_seat(tree, token)?,
            };
            Some(tree.seat_stamp(seat))
        });
        revealed
    }

    fn refresh_layer(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: NodeId,
        opened_popovers: &mut SmallVec<[NodeId; 1]>,
    ) -> bool {
        let values = store
            .mount_changes(self.token)
            .and_then(|changes| changes.values.get(&id));
        if self.portals.is_portal(id) {
            if self.layers.remove(&id).is_some() {
                self.retiring_layers.remove(&id);
                tree.unregister_layer(id);
            }
            if let Some(values) = values {
                let presence = store
                    .mount_changes(self.token)
                    .and_then(|changes| changes.presence_property(id));
                self.portals.configure(tree, surface, id, values, presence);
            }
            return false;
        }
        let request = values.and_then(|values| {
            LayerRequest::read(
                tree,
                surface,
                id,
                values,
                self.links.as_deref(),
                store
                    .mount_changes(self.token)
                    .and_then(|changes| changes.presence_property(id)),
            )
        });
        if request.is_none() {
            self.retiring_layers.remove(&id);
            if self.layers.remove(&id).is_some() {
                tree.unregister_layer(id);
            }
            return false;
        }
        if self.layers.get(&id) == Some(&request) {
            if request == Some(LayerRequest::Parked)
                && !tree.pseudo_state(id).contains(PseudoState::EXITING)
            {
                let _ = tree.close_layer(id);
            }
            return false;
        }
        let was_exiting = tree.pseudo_state(id).contains(PseudoState::EXITING);
        if !was_exiting && let Some(LayerRequest::Open(surface, layer)) = request {
            match tree.update_open_layer(surface, layer) {
                Ok(true) => {
                    self.layers.insert(id, request);
                    return false;
                }
                Err(_) => return false,
                Ok(false) => {}
            }
        }
        if request == Some(LayerRequest::Parked) && tree.retire_layer(id) {
            if tree.pseudo_state(id).contains(PseudoState::EXITING) {
                self.retiring_layers.insert(id);
            }
            self.layers.insert(id, request);
            return false;
        }
        self.retiring_layers.remove(&id);
        if !was_exiting || !matches!(request, Some(LayerRequest::Open(..))) {
            let _ = tree.close_layer(id);
        }
        match request {
            Some(LayerRequest::Open(surface, layer)) => {
                let opener = values
                    .and_then(|values| find_prop(values, "placement"))
                    .and_then(UiValue::as_str)
                    .filter(|placement| *placement == "context-menu")
                    .and(layer.anchor)
                    .and_then(|anchor| tree.context_menu_command_context(surface, anchor));
                let opened = match opener {
                    Some(opener) => tree.open_layer_with_command_context(surface, layer, opener),
                    None => tree.open_layer(surface, layer),
                };
                if opened.is_ok() {
                    if matches!(layer.kind, LayerKind::Popover | LayerKind::HoverCard) {
                        opened_popovers.push(id);
                    }
                } else {
                    let _ = tree.park_layer(id);
                    if matches!(opened, Err(fret_core::TreeError::MountOverlayLimit(_))) {
                        self.layers.insert(id, Some(LayerRequest::Parked));
                        return false;
                    }
                }
            }
            Some(LayerRequest::Parked) => {
                let _ = tree.park_layer(id);
            }
            None => {}
        }
        self.layers.insert(id, request);
        tree.layers().contains(id)
    }

    pub(super) fn refresh_semantics(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
    ) -> (usize, bool) {
        let changes = store.mount_changes_mut(self.token);
        if changes.semantics.is_empty() {
            return (0, false);
        }
        let mut pending = std::mem::take(&mut changes.semantics);
        let mut patched = 0;
        let mut revealed = false;
        for (id, fields) in pending.drain() {
            let was_hidden =
                fields.contains(&SemanticProperty::Hidden) && !tree.eligibility(id).is_painted();
            patched += self.apply_semantics(tree, id, &fields, changes);
            revealed |= was_hidden && tree.eligibility(id).is_painted();
        }
        changes.semantics = pending;
        (patched, revealed)
    }

    fn apply_semantics(
        &mut self,
        tree: &mut UiTree,
        id: NodeId,
        fields: &[SemanticProperty],
        changes: &MountChanges,
    ) -> usize {
        let defaults = self
            .nodes
            .get(id)
            .and_then(|node| self.program.tag_semantics(&node.tag));
        if let Some(links) = &mut self.links {
            links.track_relations(tree, id, fields, changes);
        }
        semantics::apply(tree, id, fields, changes, self.links.as_deref(), defaults)
    }
}
