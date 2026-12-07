use crate::fuzzy::fuzzy_match_aliases;

use super::*;

impl Collection {
    /// The full result list, ordered by descending score and then by action ID.
    pub fn command_results(&self) -> &[CommandMatch] {
        &self.results
    }

    pub(super) fn palette(&self) -> bool {
        self.kind == ControlKind::CommandPalette
    }

    pub(super) fn registered_palette(&self) -> bool {
        self.palette() && !self.authored_palette
    }

    pub(super) fn refresh_commands(&mut self, tree: &UiTree) {
        let previous = self
            .active
            .and_then(|index| self.results.get(index))
            .map(|item| item.action);
        self.results.clear();
        self.command_indices.clear();
        let context = self.content.and_then(|content| {
            let context = self
                .embedded_context
                .as_ref()
                .or_else(|| tree.layer_command_context(content, self.opening_seat))?;
            Some((content, context))
        });
        let Some((content, context)) = context else {
            self.active = None;
            self.fit_command_window(false);
            return;
        };
        self.results
            .extend(tree.commands().iter().filter_map(|command| {
                let aliases = self
                    .command_aliases
                    .get(&command.action)
                    .map_or(&[][..], Vec::as_slice);
                let matched =
                    fuzzy_match_aliases(&command.label, self.filter_query.trim(), aliases)?;
                let availability = if self.embedded {
                    tree.evaluate_command(command.action, context, None)
                } else {
                    tree.evaluate_overlay_command(content, command.action, context, None)
                };
                if availability == CommandAvailability::Hidden {
                    return None;
                }
                let shortcut = tree
                    .effective_command_shortcut(command.action, context)
                    .map(|chord| chord.label(tree.shortcut_platform()).into());
                Some(CommandMatch {
                    action: command.action,
                    label: command.label.clone(),
                    availability,
                    shortcut,
                    matched,
                })
            }));
        self.results.sort_unstable_by(|left, right| {
            right
                .matched
                .score
                .cmp(&left.matched.score)
                .then_with(|| left.action.0.cmp(&right.action.0))
        });
        self.command_indices.extend(
            self.results
                .iter()
                .enumerate()
                .map(|(index, result)| (result.action, index)),
        );
        self.reveal_after_layout = true;
        self.active = previous
            .and_then(|action| self.command_indices.get(&action).copied())
            .filter(|&index| self.enabled_live(tree, index))
            .or_else(|| self.initial_active(tree));
        self.fit_command_window(true);
    }
}

impl Collection {
    pub(super) fn fit_command_window(&mut self, reveal_active: bool) -> bool {
        let previous = self.result_offset;
        let slots = self.rows.len();
        self.result_offset = self
            .result_offset
            .min(self.results.len().saturating_sub(slots));
        if reveal_active && let Some(active) = self.active {
            if active < self.result_offset {
                self.result_offset = active;
            } else if slots > 0 && active >= self.result_offset + slots {
                self.result_offset = active + 1 - slots;
            }
        }
        previous != self.result_offset
    }

    pub(super) fn sync_command_slots(&mut self, tree: &mut UiTree) {
        for row in &mut self.rows {
            let next = self
                .open
                .presented
                .then(|| self.results.get(self.result_offset + row.index))
                .flatten()
                .map(|result| result.action);
            let previous = self.result_slots.remove(&row.node);
            if previous.is_some() && previous != next {
                tree.reset_interactive_state(row.node);
                let _ = tree.retire_occupant(row.node);
                row.occupant = tree.occupant_id(row.node);
            }
            if let Some(action) = next {
                self.result_slots.insert(row.node, action);
            }
        }
    }
}

impl BaseRuntime {
    /// Re-evaluates visible commands after a caller changes registry bindings or availability.
    pub fn set_command_palette_aliases(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        action: ActionId,
        aliases: Vec<SmolStr>,
    ) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(collection) = self
            .collection_mut(id)
            .filter(|collection| collection.registered_palette())
        else {
            return false;
        };
        if aliases.is_empty() {
            collection.command_aliases.remove(&action);
        } else {
            collection.command_aliases.insert(action, aliases);
        }
        self.refresh_command_palette(tree, id);
        true
    }

    /// Re-evaluates visible commands after a caller changes registry bindings or availability.
    pub fn refresh_command_palette(&mut self, tree: &mut UiTree, id: ControlId) -> bool {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return false;
        }
        let Some(collection) = self
            .collection_mut(id)
            .filter(|collection| collection.registered_palette() && collection.open.presented)
        else {
            return false;
        };
        collection.refresh_commands(tree);
        self.project(tree, id);
        true
    }

    pub(in crate::runtime) fn is_authored_palette_option(
        &self,
        tree: &UiTree,
        target: NodeId,
    ) -> bool {
        self.target(tree, target)
            .and_then(|(id, row)| {
                let collection = self.collection(id)?;
                let &index = collection.row_nodes.get(&row)?;
                Some(
                    collection.authored_palette
                        && row == target
                        && collection.bound_node(tree, index) == Some(row),
                )
            })
            .unwrap_or(false)
    }

    pub(super) fn scroll_command_results(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        delta: f32,
    ) -> bool {
        let Some(collection) = self.collection_mut(id) else {
            return false;
        };
        let max_offset = collection
            .results
            .len()
            .saturating_sub(collection.rows.len());
        if max_offset == 0 || delta == 0.0 {
            return false;
        }
        let stride = collection
            .rows
            .first()
            .and_then(|row| tree.bounds(row.node))
            .map_or(24.0, |bounds| bounds.height.max(1.0));
        collection.wheel_remainder += delta;
        let steps = (collection.wheel_remainder / stride).trunc();
        collection.wheel_remainder %= stride;
        let offset = collection
            .result_offset
            .saturating_add_signed(steps as isize)
            .min(max_offset);
        if offset != collection.result_offset {
            collection.result_offset = offset;
            if collection
                .active
                .is_none_or(|index| index < offset || index >= offset + collection.rows.len())
            {
                collection.active = (offset..offset + collection.rows.len())
                    .find(|&index| collection.enabled_live(tree, index));
            }
            self.project(tree, id);
        }
        true
    }
}
