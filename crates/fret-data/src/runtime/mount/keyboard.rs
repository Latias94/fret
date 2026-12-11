use std::{collections::BTreeMap, sync::Arc};

use fret_core::input::{ContextSlotValue, KeyBinding, KeyChord, KeyRoutePolicy};
use fret_loader::{TAINT_PUBLIC, blake3_64};
use smol_str::SmolStr;

use super::{BundleError, DataStore, MountedBundle, UiTree, UiValue, events, rom, style, vm};

impl MountedBundle {
    pub(super) fn install_shortcuts(
        &self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<(), BundleError> {
        let mut shortcuts = Vec::new();
        for owner in self.rom.globals.iter().map(|id| &self.rom.owners[id]) {
            if owner.records[0].tag != rom::KEYMAP {
                continue;
            }
            for record in owner.records.iter().filter(|record| {
                record.tag == rom::DIRECTIVE_ATTACHMENT
                    && self.bundle.string(record.symbol) == Some("shortcut")
            }) {
                let mut values = BTreeMap::new();
                let mut fields = BTreeMap::new();
                for binding in owner.refs(record) {
                    if binding.taint != TAINT_PUBLIC {
                        return Err(rom::INVALID.into());
                    }
                    let name = self.bundle.string(binding.name).ok_or(rom::INVALID)?;
                    let input = style::Inputs::app(self, store, None, None, None);
                    let value = vm::evaluate_with(
                        &self.bundle,
                        binding.dag,
                        &input,
                        tree,
                        |result, tree| {
                            events::host_value(result.value(), &self.record_fields, tree, 0)
                        },
                    )
                    .map_err(|_| rom::INVALID)?
                    .ok_or(rom::INVALID)?;
                    if let Some(field) = name.strip_prefix("argument:") {
                        fields.insert(SmolStr::new(field), value);
                    } else {
                        values.insert(name, value);
                    }
                }
                let key = values
                    .get("action")
                    .and_then(UiValue::as_str)
                    .ok_or(rom::INVALID)?;
                let Some(action) = self
                    .bus
                    .actions
                    .values()
                    .copied()
                    .find(|&id| store.action_interner().resolve(id) == Some(key))
                else {
                    continue;
                };
                let chord = values
                    .get("chord")
                    .and_then(UiValue::as_str)
                    .ok_or(rom::INVALID)?;
                let strokes = chord
                    .split_whitespace()
                    .map(crate::patch::keymap::parse_stroke)
                    .collect::<Option<Vec<_>>>()
                    .ok_or(rom::INVALID)?;
                let mut binding =
                    KeyBinding::new(KeyChord::new(strokes).ok_or(rom::INVALID)?, action);
                binding.args = if fields.is_empty() {
                    values.remove("positional")
                } else {
                    Some(UiValue::from(fields))
                };
                binding.allow_in_text_input =
                    values.get("allow_in_text_input") == Some(&UiValue::Bool(true));
                if values.get("route") == Some(&UiValue::U64(blake3_64(b"hover_then_focus"))) {
                    binding.route = KeyRoutePolicy::HoverThenFocus;
                }
                shortcuts.push(binding);
            }
        }
        tree.install_owned_keymap(self.root, shortcuts, Arc::downgrade(&self.lifetime));
        Ok(())
    }

    pub(super) fn refresh_command_context(
        &self,
        index: usize,
        tree: &mut UiTree,
        store: &DataStore,
        present: bool,
    ) {
        let node = &self.nodes[index];
        let mut context = smallvec::SmallVec::<[_; 2]>::new();
        if present {
            for prop in &node.props {
                let Some(name) = self.bundle.string(prop.binding.name) else {
                    continue;
                };
                if prop.binding.taint != TAINT_PUBLIC {
                    continue;
                }
                if let Some(key) = name.strip_prefix("@command_context:") {
                    if style::gates_pass(self, &prop.guards, store, tree, index) {
                        let input = style::Inputs::app(
                            self,
                            store,
                            Some(prop.instance),
                            Some(index),
                            Some(tree),
                        );
                        if let Some(value) = style::owned(&self.bundle, prop.binding, &input, tree)
                        {
                            context.push((key.into(), ContextSlotValue::Value(value)));
                        }
                    }
                } else if let Some(key) = name.strip_prefix("@command_mask:")
                    && style::gates_pass(self, &prop.guards, store, tree, index)
                {
                    context.push((key.into(), ContextSlotValue::Mask));
                }
            }
        }
        tree.set_owned_command_context_slots(node.node, context, Arc::downgrade(&self.lifetime));
    }
}
