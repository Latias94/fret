//! Interned paths, typed handles, and value keys for reactive bindings.

use std::marker::PhantomData;

pub use fret_core::input::{PathId, PathInterner, UiValue, UiValueCodec, ValueKey, ValueKind};
use smol_str::{SmolStr, format_smolstr};

pub(crate) fn value_at(values: &[UiValue], path: PathId) -> &UiValue {
    values.get(path.0 as usize).unwrap_or(&UiValue::Null)
}

/// Ownership of a path in the shared value store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PathOrigin {
    #[default]
    Host,
    Local,
    Token,
}

/// Namespace prefix for local paths in a mount, such as `mod.inventory`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MountId(pub SmolStr);

impl MountId {
    pub fn qualify(&self, path: &str) -> SmolStr {
        format_smolstr!("{}.{path}", self.0)
    }
}

/// A typed path handle with the same representation as [`PathId`].
#[derive(Debug)]
#[repr(transparent)]
pub struct PathKey<T>(PathId, PhantomData<fn() -> T>);

impl<T> Copy for PathKey<T> {}

impl<T> Clone for PathKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> PathKey<T> {
    pub(crate) const fn new(id: PathId) -> Self {
        Self(id, PhantomData)
    }

    pub const fn id(self) -> PathId {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn path_keys_preserve_ids_and_mount_paths_stay_distinct() {
        let mut paths = PathInterner::new();
        assert_eq!(paths.intern("$locale.rev"), PathId::LOCALE_REV);
        let local = paths.intern(&MountId("mod.hud".into()).qualify("tab"));
        assert_ne!(local, paths.intern("tab"));
        assert_eq!(paths.resolve(local), Some("mod.hud.tab"));
        assert_eq!(paths.id("mod.hud.tab"), Some(local));
        assert_eq!(paths.id("unregistered"), None);

        let key = PathKey::<Arc<str>>::new(local);
        let copy = key;
        assert_eq!(key.id(), copy.id());
        assert_eq!(size_of_val(&key), size_of::<PathId>());
    }
}
