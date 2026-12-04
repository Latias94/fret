use fret_render::{Color, Corners, Rect, TextureFit};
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
        self.tree
            .semantics
            .entry(self.id)
            .expect("live node")
            .or_default()
            .source_span = Some(span);
    }
}

macro_rules! node_setters {
    ($($name:ident($($parameter:ident: $ty:ty),* $(,)?) -> $out:ty;)+) => {
        impl NodeMut<'_> {
            $(pub fn $name(&mut self, $($parameter: $ty),*) -> Result<$out, TreeError> {
                self.tree.$name(self.id, $($parameter),*)
            })+
        }
    };
}

node_setters! {
    set_style(style: NodeStyle) -> ();
    set_kind(kind: NodeKind) -> ();
    set_key(key: impl Into<SmolStr>) -> ();
    set_text(text: impl Into<SmolStr>) -> ();
    set_text_style(style: Option<TextStyle>) -> ();
    set_background(color: Color) -> ();
    set_text_color(color: Color) -> ();
    set_opacity(opacity: f32) -> ();
    set_border(width: f32, color: Color) -> ();
    set_corners(corners: Corners) -> ();
    set_material_parameters(payload: Option<&[u8]>) -> ();
    set_custom_vertex_count(count: u32) -> ();
    set_transform(transform: Transform2d) -> bool;
    set_viewport_content_size(size: Option<[f32; 2]>) -> ();
    set_viewport_fit(fit: TextureFit) -> bool;
    set_viewport_stretch_shrink(factor: f32) -> bool;
}

impl NodeMut<'_> {
    pub fn id(&self) -> NodeId {
        self.id
    }

    pub fn edit_style(&mut self, edit: impl FnOnce(&mut NodeStyle)) -> Result<(), TreeError> {
        self.tree.style_mut(self.id, edit)
    }

    /// Returns whether a declarative property changed. Unknown or invalid values are ignored.
    #[must_use]
    pub fn apply_property(&mut self, name: &str, value: &UiValue) -> bool {
        self.tree.apply_property(self.id, name, value)
    }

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

    pub fn set_cursor(&mut self, cursor: Option<CursorIcon>) -> Result<(), TreeError> {
        self.tree.set_cursor(self.id, cursor);
        Ok(())
    }
}
