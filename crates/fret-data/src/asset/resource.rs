pub use fret_core::{ResourceStatus, TextureResolution};
use fret_render::TextureId;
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
