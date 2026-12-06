use super::{BaseRuntime, ControlId, DataStore, MountedBlueprint, UiValue};

impl BaseRuntime {
    pub(super) fn queue_value_output(&mut self, id: ControlId) {
        let control = &self.controls[id];
        if let Some(instance) = control.mount_instance.filter(|_| control.has_value_output) {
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
            let Some(control) = self.controls.get(id).filter(|control| {
                control.mount_instance == Some(instance) && control.has_value_output
            }) else {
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
