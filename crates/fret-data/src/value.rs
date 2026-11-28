//! Interned [`PathId`], [`PathOrigin`], [`UiValue`], and [`PathInterner`].

use std::sync::Arc;

use fret_render::{Color, TextureId};
use rustc_hash::FxHashMap;
use smol_str::SmolStr;

/// Interned data-binding path handle (zero string hashing on hot update paths).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PathId(pub u32);

/// Distinguishes host/engine-owned paths from template-scoped UI-local state (`ADR-0002`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PathOrigin {
    #[default]
    Host,
    Local,
}

/// Compact value exchanged across bindings, reflection inspectors, and live patches.
#[derive(Debug, Clone, PartialEq)]
pub enum UiValue {
    Null,
    Bool(bool),
    I64(i64),
    F64(f64),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Vec4([f32; 4]),
    Color(Color),
    Str(Arc<str>),
    Texture(TextureId),
}

/// Interner converting dotted paths (`"player.hp_ratio"`) into dense [`PathId`] indices.
#[derive(Debug, Default)]
pub struct PathInterner {
    to_id: FxHashMap<SmolStr, PathId>,
    to_str: Vec<SmolStr>,
}

impl PathInterner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, path: &str) -> PathId {
        if let Some(&id) = self.to_id.get(path) {
            return id;
        }
        let id = PathId(self.to_str.len() as u32);
        let key = SmolStr::new(path);
        self.to_str.push(key.clone());
        self.to_id.insert(key, id);
        id
    }

    pub fn resolve(&self, id: PathId) -> Option<&str> {
        self.to_str.get(id.0 as usize).map(SmolStr::as_str)
    }
}
