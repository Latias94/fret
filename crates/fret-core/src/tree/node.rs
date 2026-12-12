use fret_render::{Color, Corners, Rect, TextureFit, TextureSampling};
use smol_str::SmolStr;

use crate::{CursorIcon, UiValue, semantics::SemanticsNode, text::TextStyle};

use super::{NodeId, NodeKind, NodeStyle, Transform2d, TreeError, UiTree};

/// Exclusive access to a live node. Every edit uses the tree's invalidation and lifecycle rules.
#[derive(Debug)]
pub struct NodeMut<'a> {
    tree: &'a mut UiTree,
    id: NodeId,
}

impl UiTree {
    /// Borrows a retained node or reports that its ID is no longer live.
    pub fn node_mut(&mut self, id: NodeId) -> Result<NodeMut<'_>, TreeError> {
        self.kind(id).ok_or(TreeError::MissingNode)?;
        Ok(NodeMut { tree: self, id })
    }
}

impl NodeMut<'_> {
    /// Updates authoring provenance without invalidating presentation or accessibility.
    pub fn set_source_span(&mut self, span: crate::semantics::SourceSpan) {
        if let Some(entry) = self.tree.semantics.entry(self.id) {
            entry.or_default().source_span = Some(span);
        }
    }
}

macro_rules! node_setters {
    ($($(#[$doc:meta])* $name:ident($($parameter:ident: $ty:ty),* $(,)?) -> $out:ty;)+) => {
        impl NodeMut<'_> {
            $($(#[$doc])* pub fn $name(&mut self, $($parameter: $ty),*) -> Result<$out, TreeError> {
                self.tree.$name(self.id, $($parameter),*)
            })+
        }
    };
}

node_setters! {
    /// Replaces the authored style and invalidates changed properties.
    set_style(style: NodeStyle) -> ();
    /// Replaces the primitive payload and refreshes affected layout and semantics.
    set_kind(kind: NodeKind) -> ();
    /// Sets the key used by subtree lookups.
    set_key(key: impl Into<SmolStr>) -> ();
    /// Clears any subtree lookup key on this node.
    clear_key() -> ();
    /// Replaces the text authoritatively, retiring composition and draft history.
    set_text(text: impl Into<SmolStr>) -> ();
    /// Sets the explicit text style, or restores defaults with `None`.
    set_text_style(style: Option<TextStyle>) -> ();
    /// Changes the background fill with paint invalidation.
    set_background(color: Color) -> ();
    /// Changes the default text foreground used during paint.
    set_text_color(color: Color) -> ();
    /// Sets the node opacity, clamped to `[0, 1]`.
    set_opacity(opacity: f32) -> ();
    /// Sets the uniform border width in logical pixels and its paint color.
    set_border(width: f32, color: Color) -> ();
    /// Replaces the corner radii used by drawing and rounded hit geometry.
    set_corners(corners: Corners) -> ();
    /// Replaces or clears the inline material payload. The maximum is 64 bytes.
    set_material_parameters(payload: Option<&[u8]>) -> ();
    /// Updates the vertex count for a custom material. Zero skips the draw.
    set_custom_vertex_count(count: u32) -> ();
    /// Updates the visual transform and reports whether transform state changed.
    /// Non-finite values are rejected before reaching paint or hit testing.
    set_transform(transform: Transform2d) -> bool;
    /// Sets the minimum scrollable content width and height in logical pixels, excluding padding.
    /// An extent of zero uses the measured children alone on that axis.
    set_scroll_content_extent(extent: [f32; 2]) -> ();
    /// Sets the positive logical content extent used for fitting a viewport image and its input region.
    /// Passing `None` clears the explicit extent.
    set_viewport_content_size(size: Option<[f32; 2]>) -> ();
    /// Selects how the viewport content fits its box and reports whether the fit changed.
    set_viewport_fit(fit: TextureFit) -> bool;
    /// Selects the filtering policy for a sprite or viewport texture.
    set_texture_sampling(sampling: TextureSampling) -> ();
    /// Sets the divisor used for the viewport's target extent. Invalid factors reset it to one.
    set_viewport_stretch_shrink(factor: f32) -> bool;
}

impl NodeMut<'_> {
    /// Returns the live node ID borrowed by this handle.
    pub fn id(&self) -> NodeId {
        self.id
    }

    /// Edits a style snapshot and applies the resulting per-property invalidation.
    pub fn edit_style(&mut self, edit: impl FnOnce(&mut NodeStyle)) -> Result<(), TreeError> {
        self.tree.style_mut(self.id, edit)
    }

    /// Returns whether a declarative property changed. Unknown or invalid values are ignored.
    #[must_use]
    pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool {
        self.tree.apply_property(self.id, name, value)
    }

    /// Writes finite layout bounds in surface-local logical pixels for caller-managed geometry.
    pub fn set_bounds(&mut self, bounds: Rect) -> Result<(), TreeError> {
        if ![bounds.x, bounds.y, bounds.width, bounds.height]
            .into_iter()
            .all(f32::is_finite)
        {
            return Err(TreeError::InvalidGeometry);
        }
        self.tree.set_bounds(self.id, bounds);
        Ok(())
    }

    /// Replaces or clears the authored semantics while preserving controller overrides.
    pub fn set_semantics(&mut self, semantics: Option<SemanticsNode>) -> Result<(), TreeError> {
        self.tree.set_semantics(self.id, semantics);
        Ok(())
    }

    /// Supplies text read in place of an inline-rich string's object placeholders.
    pub fn set_inline_text_alt(
        &mut self,
        alt: Option<smol_str::SmolStr>,
    ) -> Result<bool, TreeError> {
        let alt = alt.map(|alt| {
            if alt.contains('\u{fffc}') {
                alt.replace('\u{fffc}', "").into()
            } else {
                alt
            }
        });
        if self.tree.inline_text_alt.get(self.id) == alt.as_ref() {
            return Ok(false);
        }
        match alt {
            Some(alt) => {
                self.tree.inline_text_alt.insert(self.id, alt);
            }
            None => {
                self.tree.inline_text_alt.remove(self.id);
            }
        }
        self.tree.mark_semantics(self.id);
        Ok(true)
    }

    /// Sets or clears the cursor override consulted during pointer routing.
    pub fn set_cursor(&mut self, cursor: Option<CursorIcon>) -> Result<(), TreeError> {
        self.tree.set_cursor(self.id, cursor);
        Ok(())
    }
}
