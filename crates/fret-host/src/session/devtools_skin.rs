use std::sync::{Arc, OnceLock};

use fret_base::CONTROL_TAGS;
use fret_core::{NodeId, UiTree, layout::Length};
use fret_data::{
    BlueprintError, DataStore, UiValue, parse_blueprint,
    patch::{CompiledModule, MountedBlueprint},
};
use fret_devtools::{DevTools, DevToolsError, DevToolsParts, DevToolsSkin};

const ROW_HEIGHT_DP: f32 = 24.0;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct Appearance {
    theme: &'static str,
    row_height: f32,
}

impl Appearance {
    pub(crate) const BUNDLE_STYLE: &str = "host.devtools.bundle_style";

    fn read(tree: &UiTree, store: &DataStore, root: NodeId) -> Self {
        let preference = |name| {
            store
                .surface_environment_path(tree.id(), root, name)
                .and_then(|path| store.get(path))
        };
        let theme = if preference("$env.high-contrast").and_then(UiValue::as_bool) == Some(true) {
            "high-contrast"
        } else if preference("$env.color-scheme").and_then(UiValue::as_str) == Some("light") {
            "light"
        } else {
            "dark"
        };
        let density = preference("$env.scale")
            .and_then(UiValue::as_f64)
            .map(|scale| scale as f32)
            .filter(|scale| scale.is_finite() && *scale > 0.0)
            .unwrap_or(1.0);
        Self {
            theme,
            row_height: ROW_HEIGHT_DP * density,
        }
    }

    fn publish(self, store: &mut DataStore) {
        let theme = store.path("host.devtools.theme");
        let height = store.path("host.devtools.row_height");
        let _ = store.set(theme, self.theme.into());
        let _ = store.set(height, UiValue::Length(Length::Px(self.row_height)));
    }

    fn skin(self) -> Result<DevToolsSkin, BlueprintError> {
        static MODULE: OnceLock<Arc<CompiledModule>> = OnceLock::new();
        let module = if let Some(module) = MODULE.get() {
            Arc::clone(module)
        } else {
            let tags = [DevToolsParts::TAGS, CONTROL_TAGS].concat();
            let compiled = parse_blueprint(include_str!("devtools.fret"))?.compile(&tags)?;
            Arc::clone(MODULE.get_or_init(|| compiled))
        };
        Ok(DevToolsSkin::new(
            module,
            "HostDevTools",
            "HostDevToolsRow",
            self.row_height,
            32,
        ))
    }

    pub(crate) fn open(
        &mut self,
        tools: &mut DevTools,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
        parent: NodeId,
    ) -> Result<(), DevToolsError> {
        let appearance = Self::read(tree, store, root);
        let skin = appearance.skin()?;
        appearance.publish(store);
        let bundle_style = store.path(Self::BUNDLE_STYLE);
        let _ = store.set(bundle_style, UiValue::Null);
        tools.open(tree, store, root, parent, &skin)?;
        *self = appearance;
        Ok(())
    }

    pub(crate) fn refresh(
        &mut self,
        tools: &mut DevTools,
        tree: &mut UiTree,
        store: &mut DataStore,
        root: NodeId,
        mounts: &mut [&mut MountedBlueprint],
    ) -> Result<(), DevToolsError> {
        let appearance = Self::read(tree, store, root);
        if *self != appearance {
            let skin = appearance.skin()?;
            appearance.publish(store);
            // Element rows are separate mounts with a fixed stride and may be idle.
            if let Err(error) = tools.replace_skin(tree, store, mounts, &skin) {
                self.publish(store);
                return Err(error);
            }
            *self = appearance;
        }
        Ok(())
    }
}
