use super::{BaseRuntime, ControlId, DataStore, MountedBlueprint, UiValue};

impl BaseRuntime {
    pub(super) fn queue_value_output(&mut self, id: ControlId) {
        if let Some(instance) = self.controls[id].output_mount {
            self.pending_value_outputs
                .entry(instance)
                .or_default()
                .insert(id);
        }
    }

    pub(super) fn publish_value_outputs(
        &mut self,
        mount: &MountedBlueprint,
        store: &mut DataStore,
    ) -> bool {
        let instance = mount.root_instance();
        let Some(pending) = self.pending_value_outputs.remove(&instance) else {
            return false;
        };
        let mut changed = false;
        for id in pending {
            let Some(control) = self
                .controls
                .get(id)
                .filter(|control| control.output_mount == Some(instance))
            else {
                continue;
            };
            let Some(port) = control.spec.value_port() else {
                continue;
            };
            let value = if control.secret || control.port.is_secret(store) {
                &UiValue::Null
            } else {
                control.accepted_value()
            };
            changed |= mount.publish_controller_output(store, control.root, port.name, value);
        }
        changed
    }
}
