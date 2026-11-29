//! Flat, capacity-reusing frame [`DrawList`] and [`DrawCmd`] definitions.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::atomic::{AtomicU64, Ordering},
};

use crate::types::{
    Color, Corners, MaterialId, NineSliceInsets, PositionedGlyph, Rect, TextureId, UvRect,
};

static DRAW_LIST_IDS: AtomicU64 = AtomicU64::new(0);
static FONT_NAMESPACES: AtomicU64 = AtomicU64::new(1);

fn next_id(counter: &AtomicU64) -> u64 {
    let mut id = counter.load(Ordering::Relaxed);
    loop {
        let next = id
            .checked_add(1)
            .expect("DrawList identity space exhausted");
        match counter.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return id,
            Err(current) => id = current,
        }
    }
}

/// Allocates a process-unique namespace for the local IDs of one font database.
pub fn next_font_namespace() -> u64 {
    next_id(&FONT_NAMESPACES)
}

/// Single command inside a flat [`DrawList`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum DrawCmd {
    /// Analytical SDF rounded rectangle with optional border and single-pass `erf7` shadow.
    SdfQuad {
        bounds: Rect,
        fill: Color,
        border_color: Color,
        border_width: NineSliceInsets,
        corners: Corners,
        /// Positive sigma casts a drop shadow. Negative sigma casts an inset shadow.
        shadow_blur: f32,
        /// Effective subtree opacity for the shadow. Fill and border already include it.
        opacity: f32,
    },
    /// Textured sprite or 9-slice panel referencing an atlas (`tex-packer` compatible).
    Sprite {
        bounds: Rect,
        texture: TextureId,
        uv: UvRect,
        tint: Color,
        /// Source texel insets, also used as the destination borders in logical pixels.
        nine_slice: Option<NineSliceInsets>,
    },
    /// Contiguous range into [`DrawList::glyphs`], batched in the shared glyph atlas pass.
    GlyphRun {
        glyph_start: u32,
        glyph_count: u32,
        color: Color,
    },
    /// Zero-copy external `wgpu::TextureView` slot (live 3D viewport or offscreen vector layer).
    ExternalTexture {
        bounds: Rect,
        texture: TextureId,
        uv: UvRect,
        tint: Color,
    },
    /// Custom WGSL UI shader instance with compact inline uniform bytes.
    CustomMaterial {
        bounds: Rect,
        material: MaterialId,
        uniform_bytes: [u8; 64],
        uniform_len: u8,
        /// Effective subtree opacity for the material shader.
        opacity: f32,
        /// Use 4 for procedural quads or the vertex count for a vertex-pulled draw.
        vertex_count: u32,
    },
    /// Push an explicit clip rectangle (updates shader `clip_rect` without unnecessary scissor splits).
    PushClip(Rect),
    /// Pop the most recent clip rectangle.
    PopClip,
    /// Push a column-major 4x4 local transform. Subsequent clips use its affine bounds.
    PushTransform([[f32; 4]; 4]),
    /// Pop the most recent transform.
    PopTransform,
}

/// Flat, reusable frame draw list. Calling [`DrawList::clear`] preserves heap capacity
/// so steady-state frames incur zero heap allocations.
#[derive(Debug)]
pub struct DrawList {
    commands: Vec<DrawCmd>,
    glyphs: Vec<PositionedGlyph>,
    id: u64,
    revision_base: u64,
    font_scope: FontScope,
}

/// Identifies the font cache and its current database revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontScope {
    pub namespace: u64,
    pub revision: u64,
}

impl FontScope {
    pub const fn new(namespace: u64, revision: u64) -> Self {
        Self {
            namespace,
            revision,
        }
    }
}

/// Identifies the command and glyph snapshot to a draw-list consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrawListCacheKey {
    pub id: u64,
    pub revision: u64,
    pub font_scope: FontScope,
}

impl Default for DrawList {
    fn default() -> Self {
        Self::with_capacity(0, 0)
    }
}

impl Clone for DrawList {
    fn clone(&self) -> Self {
        Self {
            commands: self.commands.clone(),
            glyphs: self.glyphs.clone(),
            id: next_id(&DRAW_LIST_IDS),
            revision_base: self.revision_base,
            font_scope: self.font_scope,
        }
    }
}

impl DrawList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(commands: usize, glyphs: usize) -> Self {
        Self {
            commands: Vec::with_capacity(commands),
            glyphs: Vec::with_capacity(glyphs),
            id: next_id(&DRAW_LIST_IDS),
            revision_base: 0,
            font_scope: FontScope::new(next_font_namespace(), 0),
        }
    }

    /// Returns the command stream in paint order.
    #[inline]
    pub fn commands(&self) -> &[DrawCmd] {
        &self.commands
    }

    /// Returns the positioned glyph storage referenced by glyph-run commands.
    #[inline]
    pub fn glyphs(&self) -> &[PositionedGlyph] {
        &self.glyphs
    }

    /// Borrows the commands for in-place edits and invalidates the current revision.
    pub fn commands_mut(&mut self) -> &mut [DrawCmd] {
        self.bump_revision();
        &mut self.commands
    }

    /// Borrows the glyphs for in-place edits and invalidates the current revision.
    pub fn glyphs_mut(&mut self) -> &mut [PositionedGlyph] {
        self.bump_revision();
        &mut self.glyphs
    }

    /// Returns the allocated command and glyph capacities, in that order.
    pub fn capacities(&self) -> (usize, usize) {
        (self.commands.capacity(), self.glyphs.capacity())
    }

    /// Returns the revision within this list. Distinct lists can share a revision.
    #[inline]
    pub fn revision(&self) -> u64 {
        // Appending advances the revision with the existing length write.
        self.revision_base
            .checked_add(self.commands.len() as u64)
            .expect("DrawList revisions exhausted")
    }

    /// Returns the font namespace and database revision for all glyphs in the list.
    #[inline]
    pub fn font_scope(&self) -> FontScope {
        self.font_scope
    }

    /// Sets the font namespace and database revision used to resolve local font IDs.
    /// A new list gets its own namespace and revision zero. Use [`next_font_namespace`] once
    /// for a font database shared by several manual lists, and stamp them with the same revision.
    /// Core extraction sets both values from its text cache.
    pub fn set_font_scope(&mut self, scope: FontScope) {
        if self.font_scope() != scope {
            self.bump_revision();
            self.font_scope = scope;
        }
    }

    /// Returns the list identity, revision, and font scope for renderer caches.
    #[inline]
    pub fn cache_key(&self) -> DrawListCacheKey {
        DrawListCacheKey {
            id: self.id,
            revision: self.revision(),
            font_scope: self.font_scope(),
        }
    }

    #[inline]
    fn bump_revision(&mut self) {
        self.revision_base = self
            .revision_base
            .checked_add(1)
            .expect("DrawList revisions exhausted");
    }

    /// Clears commands and glyphs while retaining their capacities and the font scope.
    pub fn clear(&mut self) {
        self.revision_base = self.revision();
        self.bump_revision();
        self.commands.clear();
        self.glyphs.clear();
    }

    /// Hashes the recorded commands and glyphs in order, including exact float bits.
    /// Intended for comparing frames within a build.
    pub fn fingerprint(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.commands.len().hash(&mut hash);
        for command in &self.commands {
            std::mem::discriminant(command).hash(&mut hash);
            match command {
                DrawCmd::SdfQuad {
                    bounds,
                    fill,
                    border_color,
                    border_width,
                    corners,
                    shadow_blur,
                    opacity,
                } => {
                    hash.write(bytemuck::bytes_of(bounds));
                    hash.write(bytemuck::bytes_of(fill));
                    hash.write(bytemuck::bytes_of(border_color));
                    hash.write(bytemuck::bytes_of(border_width));
                    hash.write(bytemuck::bytes_of(corners));
                    shadow_blur.to_bits().hash(&mut hash);
                    opacity.to_bits().hash(&mut hash);
                }
                DrawCmd::Sprite {
                    bounds,
                    texture,
                    uv,
                    tint,
                    nine_slice,
                } => {
                    hash_texture(&mut hash, bounds, *texture, uv, tint);
                    nine_slice.is_some().hash(&mut hash);
                    if let Some(insets) = nine_slice {
                        hash.write(bytemuck::bytes_of(insets));
                    }
                }
                DrawCmd::ExternalTexture {
                    bounds,
                    texture,
                    uv,
                    tint,
                } => {
                    hash_texture(&mut hash, bounds, *texture, uv, tint);
                }
                DrawCmd::GlyphRun {
                    glyph_start,
                    glyph_count,
                    color,
                } => {
                    glyph_start.hash(&mut hash);
                    glyph_count.hash(&mut hash);
                    hash.write(bytemuck::bytes_of(color));
                }
                DrawCmd::CustomMaterial {
                    bounds,
                    material,
                    uniform_bytes,
                    uniform_len,
                    opacity,
                    vertex_count,
                } => {
                    hash.write(bytemuck::bytes_of(bounds));
                    material.hash(&mut hash);
                    uniform_len.hash(&mut hash);
                    hash.write(&uniform_bytes[..usize::from((*uniform_len).min(64))]);
                    opacity.to_bits().hash(&mut hash);
                    vertex_count.hash(&mut hash);
                }
                DrawCmd::PushClip(bounds) => hash.write(bytemuck::bytes_of(bounds)),
                DrawCmd::PushTransform(matrix) => hash.write(bytemuck::bytes_of(matrix)),
                DrawCmd::PopClip | DrawCmd::PopTransform => {}
            }
        }
        self.glyphs.len().hash(&mut hash);
        for glyph in &self.glyphs {
            glyph.key.hash(&mut hash);
            glyph.x.to_bits().hash(&mut hash);
            glyph.y.to_bits().hash(&mut hash);
        }
        hash.finish()
    }

    #[inline]
    pub fn push(&mut self, cmd: DrawCmd) {
        self.commands.push(cmd);
    }

    /// Appends commands in paint order and invalidates the revision if any were appended.
    pub fn extend_commands(&mut self, commands: impl IntoIterator<Item = DrawCmd>) {
        self.commands.extend(commands);
    }

    pub fn push_glyph_run(&mut self, glyphs: &[PositionedGlyph], color: Color) {
        self.push_glyph_run_at(glyphs, color, (0.0, 0.0));
    }

    /// Appends a glyph run with its pen positions translated into surface coordinates.
    #[inline]
    pub fn push_glyph_run_at(
        &mut self,
        glyphs: &[PositionedGlyph],
        color: Color,
        (x, y): (f32, f32),
    ) {
        let start = self.glyphs.len() as u32;
        self.glyphs
            .extend(glyphs.iter().map(|glyph| PositionedGlyph {
                x: glyph.x + x,
                y: glyph.y + y,
                ..*glyph
            }));
        self.commands.push(DrawCmd::GlyphRun {
            glyph_start: start,
            glyph_count: glyphs.len() as u32,
            color,
        });
    }

    /// Returns whether `PushClip`/`PopClip` and `PushTransform`/`PopTransform` pairs are balanced.
    pub fn is_balanced(&self) -> bool {
        let mut clip_depth = 0isize;
        let mut transform_depth = 0isize;
        for cmd in &self.commands {
            match cmd {
                DrawCmd::PushClip(_) => clip_depth += 1,
                DrawCmd::PopClip => {
                    clip_depth -= 1;
                    if clip_depth < 0 {
                        return false;
                    }
                }
                DrawCmd::PushTransform(_) => transform_depth += 1,
                DrawCmd::PopTransform => {
                    transform_depth -= 1;
                    if transform_depth < 0 {
                        return false;
                    }
                }
                _ => {}
            }
        }
        clip_depth == 0 && transform_depth == 0
    }
}

fn hash_texture(
    hash: &mut DefaultHasher,
    bounds: &Rect,
    texture: TextureId,
    uv: &UvRect,
    tint: &Color,
) {
    hash.write(bytemuck::bytes_of(bounds));
    texture.hash(hash);
    hash.write(bytemuck::bytes_of(uv));
    hash.write(bytemuck::bytes_of(tint));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::GlyphKey;

    #[test]
    fn draw_list_clear_preserves_capacity() {
        let mut list = DrawList::with_capacity(16, 32);
        list.push(DrawCmd::PushClip(Rect::new(0.0, 0.0, 100.0, 50.0)));
        list.push(DrawCmd::SdfQuad {
            bounds: Rect::new(4.0, 4.0, 92.0, 42.0),
            fill: Color::WHITE,
            border_color: Color::BLACK,
            border_width: NineSliceInsets::all(1.0),
            corners: Corners::all(4.0),
            shadow_blur: 0.0,
            opacity: 1.0,
        });
        list.push_glyph_run(
            &[PositionedGlyph {
                key: GlyphKey {
                    font_id: 1,
                    glyph_id: 42,
                    size_px_q4: 256,
                },
                x: 8.0,
                y: 12.0,
            }],
            Color::BLACK,
        );
        list.push(DrawCmd::PopClip);

        assert!(list.is_balanced());
        let capacities = list.capacities();

        list.clear();
        assert!(list.commands().is_empty());
        assert!(list.glyphs().is_empty());
        assert_eq!(list.capacities(), capacities);
    }

    #[test]
    fn mutations_advance_only_the_receiving_lists_revision() {
        let mut list = DrawList::new();
        let mut other = DrawList::new();
        list.push(DrawCmd::PopClip);
        other.extend_commands([DrawCmd::PopTransform]);
        assert_eq!(list.revision(), other.revision());
        assert_ne!(list.cache_key(), other.cache_key());
        let snapshot = list.clone();
        assert_eq!(snapshot.revision(), list.revision());
        assert_ne!(snapshot.cache_key(), list.cache_key());

        let initial = list.revision();
        list.extend_commands([]);
        assert_eq!(list.revision(), initial);
        list.commands_mut()[0] = DrawCmd::PopTransform;
        assert_eq!(list.revision(), initial + 1);
        list.push_glyph_run(
            &[PositionedGlyph {
                key: GlyphKey {
                    font_id: 1,
                    glyph_id: 2,
                    size_px_q4: 16,
                },
                x: 0.0,
                y: 0.0,
            }],
            Color::WHITE,
        );
        assert_eq!(list.revision(), initial + 2);
        list.glyphs_mut()[0].x = 2.0;
        assert_eq!(list.revision(), initial + 3);
        list.clear();
        assert_eq!(list.revision(), initial + 4);
        assert_eq!(snapshot.commands(), [DrawCmd::PopClip]);
        assert_eq!(other.revision(), initial);
    }

    #[test]
    fn font_scope_is_retained_and_part_of_the_cache_key() {
        let mut list = DrawList::new();
        assert_eq!(list.font_scope().revision, 0);
        assert_ne!(
            list.font_scope().namespace,
            DrawList::new().font_scope().namespace
        );
        let namespace = next_font_namespace();
        assert!(namespace > list.font_scope().namespace);
        list.set_font_scope(FontScope::new(namespace, 11));
        let key = list.cache_key();
        assert_eq!(key.font_scope, FontScope::new(namespace, 11));
        list.set_font_scope(FontScope::new(namespace, 11));
        assert_eq!(list.cache_key(), key);

        let snapshot = list.clone();
        list.set_font_scope(FontScope::new(namespace, 12));
        assert_eq!(list.cache_key().font_scope, FontScope::new(namespace, 12));
        assert_eq!(snapshot.font_scope(), FontScope::new(namespace, 11));
        list.clear();
        assert_eq!(list.font_scope(), FontScope::new(namespace, 12));
    }

    #[test]
    fn unbalanced_clip_is_detected() {
        let mut list = DrawList::new();
        list.push(DrawCmd::PopClip);
        assert!(!list.is_balanced());
    }

    #[test]
    fn fingerprint_tracks_order_glyph_positions_and_material_abi() {
        let mut list = DrawList::new();
        list.push(DrawCmd::CustomMaterial {
            bounds: Rect::new(1.0, 2.0, 3.0, 4.0),
            material: MaterialId(3),
            uniform_bytes: [7; 64],
            uniform_len: 3,
            opacity: 0.5,
            vertex_count: 4,
        });
        list.push_glyph_run(
            &[PositionedGlyph {
                key: GlyphKey {
                    font_id: 1,
                    glyph_id: 2,
                    size_px_q4: 128,
                },
                x: 0.0,
                y: 16.0,
            }],
            Color::WHITE,
        );
        let original = list.clone();
        let hash = original.fingerprint();
        assert_eq!(list.fingerprint(), hash);

        list.commands_mut().swap(0, 1);
        assert_ne!(list.fingerprint(), hash);
        list.commands_mut().swap(0, 1);
        list.glyphs_mut()[0].x = -0.0;
        assert_ne!(list.fingerprint(), hash);
        list.glyphs_mut()[0] = original.glyphs()[0];
        list.glyphs_mut()[0].key.size_px_q4 += 1;
        assert_ne!(list.fingerprint(), hash);
        list.glyphs_mut()[0] = original.glyphs()[0];

        if let DrawCmd::CustomMaterial { uniform_bytes, .. } = &mut list.commands_mut()[0] {
            uniform_bytes[3] = 9;
        }
        assert_eq!(list.fingerprint(), hash);
        if let DrawCmd::CustomMaterial { opacity, .. } = &mut list.commands_mut()[0] {
            *opacity = 0.25;
        }
        assert_ne!(list.fingerprint(), hash);
        list.commands_mut()[0] = original.commands()[0].clone();
        if let DrawCmd::CustomMaterial { vertex_count, .. } = &mut list.commands_mut()[0] {
            *vertex_count = 6;
        }
        assert_ne!(list.fingerprint(), hash);
    }
}
