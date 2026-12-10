use fret_core::{NodeId, NodeKind, UiTree};
pub use fret_core::{ResourceStatus, TextureResolution};
use fret_render::{Color, TextureId};
use smol_str::{SmolStr, format_smolstr};

use super::AssetUri;
use crate::{DataStore, PathOrigin, UiValue};

const ASSET_PATH_PREFIX: &str = "$asset::";

pub(crate) fn binding_path(uri: &AssetUri) -> SmolStr {
    format_smolstr!("{ASSET_PATH_PREFIX}{uri}")
}

pub(crate) fn binding_uri(path: &str) -> Option<&str> {
    path.strip_prefix(ASSET_PATH_PREFIX)
}

pub(crate) fn texture_id(value: &UiValue) -> Option<TextureId> {
    match *value {
        UiValue::Texture(texture) if texture.0 != 0 => Some(texture),
        _ => None,
    }
}

pub(crate) fn texture_resolution(value: Option<&UiValue>) -> TextureResolution {
    match value {
        None | Some(UiValue::Null) => TextureResolution::Loading,
        Some(value) => texture_id(value).map_or(TextureResolution::Error, TextureResolution::Ready),
    }
}

pub(crate) fn resource_color(value: &UiValue) -> Option<Color> {
    match *value {
        UiValue::Color(color) => Some(color),
        _ => None,
    }
}

pub(crate) fn patch_texture_resource_binding(
    tree: &mut UiTree,
    id: NodeId,
    name: &str,
    value: &UiValue,
) -> Option<bool> {
    if !matches!(name, "texture" | "fallback-texture" | "fallback-color")
        || !matches!(
            tree.kind(id),
            Some(NodeKind::Sprite { .. } | NodeKind::Viewport { .. })
        )
    {
        return None;
    }
    let mut resource = tree.texture_resource(id).copied().unwrap_or_default();
    match name {
        "texture" if resource.resolution.is_some() => {
            resource.resolution = Some(texture_resolution(Some(value)));
        }
        "fallback-texture" => resource.fallback_texture = texture_id(value),
        "fallback-color" => resource.fallback_color = resource_color(value),
        _ => return None,
    }
    let kind_changed = name == "texture"
        && tree
            .node_mut(id)
            .is_ok_and(|mut node| node.apply_property(name, value));
    let resource_changed = tree.set_texture_resource(id, resource).unwrap_or(false);
    Some(kind_changed || resource_changed)
}

impl DataStore {
    /// Publishes the current result of an `rt://` or `scene://` producer through
    /// the normal texture binding flush. The host registers and owns the target view.
    /// Returns `None` for other schemes and `Some(false)` for an unchanged result.
    #[must_use]
    pub fn set_render_target_resolution(
        &mut self,
        uri: &AssetUri,
        resolution: TextureResolution,
    ) -> Option<bool> {
        matches!(uri.scheme(), Some("rt" | "scene"))
            .then(|| self.set_texture_resolution(uri, resolution))
    }

    /// Publishes a caller-resolved texture to the mounts using this asset in this store.
    ///
    /// Apply the change with [`DataStore::flush`] for the tree or
    /// [`crate::patch::MountedBlueprint::flush`] for a specific mount.
    /// The caller owns the provider, any asynchronous work, and texture registration.
    /// A ready handle must already be registered with the renderer that uses it.
    #[must_use]
    pub fn set_texture_resolution(
        &mut self,
        uri: &AssetUri,
        resolution: TextureResolution,
    ) -> bool {
        let path = self.path_with_origin(&binding_path(uri), PathOrigin::Asset);
        let value = match resolution {
            TextureResolution::Loading => UiValue::Null,
            TextureResolution::Ready(texture) => UiValue::Texture(texture),
            TextureResolution::Error => UiValue::Texture(TextureId(0)),
        };
        self.set(path, value)
    }
}
