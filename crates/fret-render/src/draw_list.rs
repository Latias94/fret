//! Flat, capacity-reusing frame [`DrawList`] and [`DrawCmd`] definitions.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    num::NonZeroU32,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{
    BackgroundClip, BgImagePayloadIndex, BlendMode, BorderStyle, BoxShadow, ClipContour,
    ClipPolygon, ClipShape, ColorMatrix, GradientPayloadIndex, GradientStop, GradientView, Icon,
    NineSliceStyle, PaintPayloadBuffer, PixelSnap, QuadDecoration, QuadDecorationView,
    SpriteRadialFill,
    types::{
        BorderColors, BorderWidths, Color, Corners, MaterialId, NineSliceInsets, PositionedGlyph,
        Rect, TextureFit, TextureId, TextureSampling, UvRect,
    },
    visual::GradientData,
};

pub use crate::types::GlyphModulation;

static DRAW_LIST_IDS: AtomicU64 = AtomicU64::new(0);
static FONT_NAMESPACES: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_id(counter: &AtomicU64) -> u64 {
    let mut id = counter.load(Ordering::Relaxed);
    loop {
        let next = id.checked_add(1).expect("render identity space exhausted");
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

fn push_side_record<T>(table: &mut Vec<T>, record: T) -> NonZeroU32 {
    let id = u32::try_from(table.len() + 1)
        .ok()
        .and_then(NonZeroU32::new)
        .expect("draw list side table exhausted");
    table.push(record);
    id
}

/// The frame-local source of a draw in the shared glyph atlas pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GlyphRunSource {
    /// Contiguous range into [`DrawList::glyphs`].
    Text {
        /// Index of the first glyph in the range.
        start: u32,
        /// Number of stored glyphs in the range.
        count: u32,
    },
    /// A text range from a secret presentation. Uses isolated glyph residency.
    PrivateText {
        /// Index of the first glyph in the range.
        start: u32,
        /// Number of stored glyphs in the range.
        count: u32,
    },
    /// A shared vector icon fitted into a destination rectangle.
    Icon {
        /// Index into [`DrawList::icons`].
        index: u32,
        /// Destination rectangle for the icon's view box, in logical pixels.
        bounds: Rect,
    },
}

/// Frame-local reference to optional paint data in the same [`DrawList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuadDecorationId(NonZeroU32);

/// Frame-local reference to a layer filter in the same [`DrawList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorMatrixId(NonZeroU32);

#[derive(Debug, Clone, Copy)]
struct SideRange {
    start: u32,
    count: u32,
}

impl SideRange {
    fn append<T: Copy>(table: &mut Vec<T>, items: &[T]) -> Self {
        let start = u32::try_from(table.len()).expect("draw list side table exhausted");
        let count = u32::try_from(items.len()).expect("draw list side table exhausted");
        table.extend_from_slice(items);
        Self { start, count }
    }

    fn get<T>(self, table: &[T]) -> &[T] {
        let start = self.start as usize;
        &table[start..start + self.count as usize]
    }
}

#[derive(Debug, Clone, Copy)]
struct QuadDecorationRecord {
    ring_width: f32,
    ring_offset: f32,
    ring_color: Color,
    shadows: SideRange,
    gradient: Option<GradientData<SideRange>>,
    border_style: BorderStyle,
    border_colors: Option<BorderColors>,
    background_clip: BackgroundClip,
}

/// Additional paint for quads that use borders, rounded corners, shadows, or decorations.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct QuadPaint {
    /// Straight linear border color before command opacity.
    pub border_color: Color,
    /// Outer corner radii in logical pixels.
    pub corners: Corners,
    /// Optional decoration in the same draw list.
    pub decoration: Option<QuadDecorationId>,
}

/// Frame-local reference to additional quad paint in the same [`DrawList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuadPaintId(NonZeroU32);

#[derive(Debug, Clone, Copy)]
struct QuadPaintRecord {
    paint: QuadPaint,
    gradient: Option<GradientPayloadIndex>,
}

/// Optional texture clipping, filtering, and sprite source insets.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TexturePaint {
    /// Corner radii of the destination rectangle in logical pixels.
    pub corners: Corners,
    /// Source texel insets. Divide by `inset_scale` for destination logical borders.
    pub nine_slice: Option<NineSliceInsets>,
    /// Slice repetition and center drawing options.
    pub nine_slice_style: NineSliceStyle,
    /// Optional restriction to a radial sweep of the sprite.
    pub radial_fill: Option<SpriteRadialFill>,
    /// Per-draw texture filtering.
    pub sampling: TextureSampling,
}

/// Frame-local reference to texture paint and fitting mode in the same [`DrawList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TexturePaintId(NonZeroU32);

/// Indexed background image and the draw-local properties needed to sample it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BgImagePaint {
    /// Background image row in the same draw list.
    pub index: BgImagePayloadIndex,
    /// Effective opacity to apply to the sampled and tinted image.
    pub opacity: f32,
    /// Resolves the logical start inset to the right side.
    pub rtl: bool,
}

/// Frame-local reference to a clip polygon in the same [`DrawList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipPolygonId(NonZeroU32);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct TexturePaintRecord {
    paint: TexturePaint,
    fit: TextureFit,
    bg_image: Option<BgImagePaint>,
}

/// Byte range of the material payload inside its draw list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialPayload {
    offset: u32,
    len: u16,
}

/// Matrix index inside its draw list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransformId(u32);

/// Screen pixel placement for drawing commands inside a transform scope.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SnapMode {
    /// Use automatic pixel snapping where the transform supports it.
    #[default]
    Pixel,
    /// Preserve supplied edges and glyph run translations. Inherited by nested scopes.
    Preserve,
}

impl SnapMode {
    /// Composes the policy of a nested scope with its parent's policy.
    pub fn inherit(self, local: Self) -> Self {
        if self == Self::Preserve { self } else { local }
    }
}

#[derive(Debug, Clone, Copy)]
struct TransformRecord {
    matrix: [[f32; 4]; 4],
    snap: SnapMode,
}

/// Single command inside a flat [`DrawList`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum DrawCmd {
    /// Analytical SDF rounded rectangle with an optional border and decorations.
    SdfQuad {
        /// Outer rectangle in local logical pixels.
        bounds: Rect,
        /// Straight linear fill color before command opacity.
        fill: Color,
        /// Painted widths on the four sides of the quad.
        border_width: BorderWidths,
        /// Optional paint record in the same draw list.
        paint: Option<QuadPaintId>,
        /// Applied once to the composited fill, border, and decorations.
        opacity: f32,
    },
    /// Textured sprite or 9-slice panel referencing an atlas (`tex-packer` compatible).
    Sprite {
        /// Destination rectangle in local logical pixels.
        bounds: Rect,
        /// Registered texture or atlas to sample.
        texture: TextureId,
        /// Source UV rectangle within the sampled texture.
        uv: UvRect,
        /// Straight linear multiplier for the sampled color and alpha.
        tint: Color,
        /// Optional texture paint record in the same draw list.
        paint: Option<TexturePaintId>,
    },
    /// Text or a vector icon batched in the shared glyph atlas pass.
    GlyphRun {
        /// Frame-local glyph range or icon reference.
        source: GlyphRunSource,
        /// Straight linear text or icon color.
        color: Color,
        /// Additional offset in logical pixels for a text pass.
        offset: [f32; 2],
        /// Full outline thickness in logical pixels. Zero draws a filled glyph.
        stroke_width: f32,
        /// When true, color bitmap glyphs render as silhouettes tinted by `color` (e.g. shadows).
        tint_color_glyphs: bool,
    },
    /// Zero-copy external `wgpu::TextureView` slot (live 3D viewport or offscreen vector layer).
    ExternalTexture {
        /// Destination rectangle in local logical pixels.
        bounds: Rect,
        /// Registered texture view to sample.
        texture: TextureId,
        /// Source UV rectangle within the sampled view.
        uv: UvRect,
        /// Straight linear multiplier for the sampled color and alpha.
        tint: Color,
        /// Optional texture paint record in the same draw list.
        paint: Option<TexturePaintId>,
    },
    /// Custom WGSL UI shader instance. The payload is stored by the draw list.
    CustomMaterial {
        /// Logical coverage bounds in the active transform.
        bounds: Rect,
        /// Registered material to shade this draw.
        material: MaterialId,
        /// Frame-local byte range for the material's instance data.
        payload: MaterialPayload,
        /// Effective subtree opacity for the material shader.
        opacity: f32,
        /// Use 4 for procedural quads or the vertex count for a vertex-pulled draw.
        vertex_count: u32,
    },
    /// Intersect subsequent draws with a clip shape in the current transform.
    PushClip(ClipShape),
    /// Composites the blurred backdrop of a 2D surface region.
    /// The backend captures earlier commands in a pre-pass.
    BackdropBlur {
        /// Affected rectangle in local logical pixels.
        bounds: Rect,
        /// Corner radii of the affected rectangle.
        corners: Corners,
        /// Blur radius in logical pixels.
        radius: f32,
        /// Fraction of the captured backdrop replaced by the blur.
        opacity: f32,
        /// Linear RGB saturation of the blurred backdrop. One leaves the color unchanged.
        saturation: f32,
    },
    /// Pop the most recent clip shape.
    PopClip,
    /// Push a column-major 4x4 local transform. Each clip retains its own coordinate space.
    PushTransform(TransformId),
    /// Pop the most recent transform.
    PopTransform,
    /// Paint subsequent commands into an isolated layer. The layer includes visible overflow.
    PushLayer {
        /// Opacity applied to the composited layer.
        opacity: f32,
        /// Mode used to blend the layer with its destination.
        blend_mode: BlendMode,
        /// Sizing hint for the layer in local logical pixels.
        bounds: Rect,
        /// Optional linear color filter in the same draw list.
        color_matrix: Option<ColorMatrixId>,
    },
    /// Composite the most recent isolated layer once, in paint order.
    PopLayer,
    /// Paint-order barrier where the caller can record its own draws.
    RenderSlot {
        /// Caller-assigned slot identifier.
        id: u32,
        /// Slot rectangle in the current transform's local coordinates.
        bounds: Rect,
    },
}

const _: () = assert!(size_of::<DrawCmd>() <= 64);

/// Flat, reusable frame draw list. Calling [`DrawList::clear`] preserves heap capacity
/// so steady-state frames incur zero heap allocations.
#[derive(Debug)]
pub struct DrawList {
    commands: Vec<DrawCmd>,
    glyphs: Vec<PositionedGlyph>,
    glyph_modulations: Vec<GlyphModulation>,
    icons: Vec<Icon>,
    decorations: Vec<QuadDecorationRecord>,
    box_shadows: Vec<BoxShadow>,
    gradient_stops: Vec<GradientStop>,
    color_matrices: Vec<ColorMatrix>,
    quad_paint: Vec<QuadPaintRecord>,
    texture_paint: Vec<TexturePaintRecord>,
    clip_polygons: Vec<ClipPolygon>,
    material_bytes: Vec<u8>,
    transforms: Vec<TransformRecord>,
    themed_paint: Option<Box<ThemedPaint>>,
    id: u64,
    revision_base: u64,
    font_scope: FontScope,
    pixel_origin: [f32; 2],
    capacity_window: crate::capacity::CapacityWindow<13>,
    reserved_commands: usize,
    reserved_glyphs: usize,
}

#[derive(Debug, Default, Clone)]
struct ThemedPaint {
    payloads: PaintPayloadBuffer,
    active: bool,
}

/// Identifies the font cache and its current database revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontScope {
    /// Namespace of the database that assigned the font IDs.
    pub namespace: u64,
    /// Database generation within the namespace.
    pub revision: u64,
}

impl FontScope {
    /// Combines a database namespace with its current revision.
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
    /// Identity of the draw list. Cloning creates a new identity.
    pub id: u64,
    /// Revision of the frame data within the list.
    pub revision: u64,
    /// Font namespace and revision for the list's glyphs.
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
            glyph_modulations: self.glyph_modulations.clone(),
            icons: self.icons.clone(),
            decorations: self.decorations.clone(),
            box_shadows: self.box_shadows.clone(),
            gradient_stops: self.gradient_stops.clone(),
            color_matrices: self.color_matrices.clone(),
            quad_paint: self.quad_paint.clone(),
            texture_paint: self.texture_paint.clone(),
            clip_polygons: self.clip_polygons.clone(),
            material_bytes: self.material_bytes.clone(),
            transforms: self.transforms.clone(),
            themed_paint: self.themed_paint.clone(),
            id: next_id(&DRAW_LIST_IDS),
            revision_base: self.revision_base,
            font_scope: self.font_scope,
            pixel_origin: self.pixel_origin,
            capacity_window: Default::default(),
            reserved_commands: self.reserved_commands,
            reserved_glyphs: self.reserved_glyphs,
        }
    }
}

impl DrawList {
    /// Creates an empty draw list with its own default font namespace.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a list with reserved capacity for commands and positioned glyphs.
    pub fn with_capacity(commands: usize, glyphs: usize) -> Self {
        Self {
            commands: Vec::with_capacity(commands),
            glyphs: Vec::with_capacity(glyphs),
            glyph_modulations: Vec::new(),
            icons: Vec::new(),
            decorations: Vec::new(),
            box_shadows: Vec::new(),
            gradient_stops: Vec::new(),
            color_matrices: Vec::new(),
            quad_paint: Vec::new(),
            texture_paint: Vec::new(),
            clip_polygons: Vec::new(),
            material_bytes: Vec::new(),
            transforms: Vec::new(),
            themed_paint: None,
            id: next_id(&DRAW_LIST_IDS),
            revision_base: 0,
            font_scope: FontScope::new(next_font_namespace(), 0),
            pixel_origin: [0.0; 2],
            capacity_window: Default::default(),
            reserved_commands: 0,
            reserved_glyphs: 0,
        }
    }

    /// Creates a list whose reserved command and glyph capacities act as a permanent floor
    /// that [`Self::recycle_frame`] will not reclaim below across quiet frames.
    pub fn with_reserved_floor(commands: usize, glyphs: usize) -> Self {
        let mut list = Self::with_capacity(commands, glyphs);
        list.reserved_commands = commands;
        list.reserved_glyphs = glyphs;
        list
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

    /// Optional color scales parallel to `glyphs`. Icon and unmodulated frames return `None`.
    pub fn glyph_modulations(&self, source: GlyphRunSource) -> Option<&[GlyphModulation]> {
        if self.glyph_modulations.is_empty() {
            return None;
        }
        let (GlyphRunSource::Text { start, count } | GlyphRunSource::PrivateText { start, count }) =
            source
        else {
            return None;
        };
        let start = start as usize;
        self.glyph_modulations
            .get(start..start.checked_add(count as usize)?)
    }

    /// Returns immutable icon data referenced by glyph-run commands.
    pub fn icons(&self) -> &[Icon] {
        &self.icons
    }

    /// Returns additional paint data for a decorated quad in this frame.
    pub fn decoration(&self, id: QuadDecorationId) -> Option<QuadDecorationView<'_>> {
        let record = self.decorations.get(id.0.get() as usize - 1)?;
        Some(QuadDecorationView {
            ring_width: record.ring_width,
            ring_offset: record.ring_offset,
            ring_color: record.ring_color,
            shadows: record.shadows.get(&self.box_shadows),
            gradient: record
                .gradient
                .as_ref()
                .map(|gradient| gradient.map_stops(|range| range.get(&self.gradient_stops))),
            border_style: record.border_style,
            border_colors: record.border_colors,
            background_clip: record.background_clip,
        })
    }

    /// Stores optional paint data outside the flat commands, retaining capacity between frames.
    pub fn push_decoration(&mut self, decoration: &QuadDecoration) -> QuadDecorationId {
        self.push_decoration_view(decoration.as_view())
    }

    /// Stores a borrowed decoration, allowing extraction to project paint-only overrides.
    pub fn push_decoration_view(&mut self, view: QuadDecorationView<'_>) -> QuadDecorationId {
        let record = QuadDecorationRecord {
            ring_width: view.ring_width,
            ring_offset: view.ring_offset,
            ring_color: view.ring_color,
            shadows: SideRange::append(&mut self.box_shadows, view.shadows),
            gradient: view.gradient.map(|gradient| {
                gradient.map_stops(|stops| SideRange::append(&mut self.gradient_stops, stops))
            }),
            border_style: view.border_style,
            border_colors: view.border_colors,
            background_clip: view.background_clip,
        };
        let id = push_side_record(&mut self.decorations, record);
        self.bump_revision();
        QuadDecorationId(id)
    }

    /// Returns the filter referenced by an isolated layer.
    pub fn color_matrix(&self, id: ColorMatrixId) -> Option<&ColorMatrix> {
        self.color_matrices.get(id.0.get() as usize - 1)
    }

    /// Stores a filter outside the compact command stream.
    pub fn push_color_matrix(&mut self, matrix: ColorMatrix) -> ColorMatrixId {
        let id = push_side_record(&mut self.color_matrices, matrix);
        self.bump_revision();
        ColorMatrixId(id)
    }

    /// Returns the quad paint referenced by this ID, if present in the list.
    pub fn quad_paint(&self, id: QuadPaintId) -> Option<&QuadPaint> {
        self.quad_paint
            .get(id.0.get() as usize - 1)
            .map(|record| &record.paint)
    }

    /// Returns the indexed gradient fill associated with this quad paint record.
    pub fn quad_gradient(&self, id: QuadPaintId) -> Option<GradientPayloadIndex> {
        self.quad_paint.get(id.0.get() as usize - 1)?.gradient
    }

    /// Returns the texture paint referenced by this ID, if present in the list.
    pub fn texture_paint(&self, id: TexturePaintId) -> Option<&TexturePaint> {
        self.texture_paint
            .get(id.0.get() as usize - 1)
            .map(|record| &record.paint)
    }

    /// Returns the fitting mode recorded for this texture paint.
    pub fn texture_fit(&self, id: TexturePaintId) -> Option<TextureFit> {
        self.texture_paint
            .get(id.0.get() as usize - 1)
            .map(|record| record.fit)
    }

    /// Returns the background image associated with this sprite paint record.
    pub fn texture_bg_image(&self, id: TexturePaintId) -> Option<BgImagePaint> {
        self.texture_paint.get(id.0.get() as usize - 1)?.bg_image
    }

    /// Borrows the themed paint rows available to the current frame.
    pub fn paint_payloads(&self) -> Option<&PaintPayloadBuffer> {
        self.themed_paint
            .as_ref()
            .filter(|paint| paint.active)
            .map(|paint| &paint.payloads)
    }

    /// Exposes the retained payload cache for the current extraction and advances the list revision.
    pub fn paint_payloads_mut(&mut self) -> &mut PaintPayloadBuffer {
        self.bump_revision();
        let paint = self.themed_paint.get_or_insert_with(Box::default);
        paint.active = true;
        &mut paint.payloads
    }

    /// Records a polygon clip in the active transform, keeping its geometry outside the command.
    pub fn push_clip_polygon(&mut self, polygon: ClipPolygon) {
        let id = ClipPolygonId(push_side_record(&mut self.clip_polygons, polygon));
        self.push(DrawCmd::PushClip(ClipShape::Polygon(id)));
    }

    /// Returns the polygon referenced by a command in this draw list.
    pub fn clip_polygon(&self, id: ClipPolygonId) -> Option<&ClipPolygon> {
        self.clip_polygons.get(id.0.get() as usize - 1)
    }

    /// Resolves a box or a frame-local polygon. Only boxes are pixel-snapped.
    pub fn resolve_clip(
        &self,
        shape: ClipShape,
        snap: Option<PixelSnap>,
    ) -> Option<ClipContour<'_>> {
        match shape {
            ClipShape::Box(clip) => Some(clip.resolve(snap)),
            ClipShape::Polygon(id) => self.clip_polygon(id).map(ClipPolygon::contour),
        }
    }

    /// Borrows the material bytes if the referenced range exists in this list.
    pub fn material_payload(&self, payload: MaterialPayload) -> Option<&[u8]> {
        let start = payload.offset as usize;
        self.material_bytes
            .get(start..start.checked_add(usize::from(payload.len))?)
    }

    /// Returns the column-major matrix referenced by a transform command.
    pub fn transform(&self, id: TransformId) -> Option<&[[f32; 4]; 4]> {
        self.transforms
            .get(id.0 as usize)
            .map(|record| &record.matrix)
    }

    /// Returns the pixel placement policy attached to a transform command.
    pub fn transform_snap(&self, id: TransformId) -> Option<SnapMode> {
        self.transforms.get(id.0 as usize).map(|record| record.snap)
    }

    /// Borrows a frame-local matrix for editing and invalidates the current revision.
    pub fn transform_mut(&mut self, id: TransformId) -> Option<&mut [[f32; 4]; 4]> {
        self.bump_revision();
        self.transforms
            .get_mut(id.0 as usize)
            .map(|record| &mut record.matrix)
    }

    /// Records a quad and stores non-default paint in the frame's side table.
    #[inline]
    pub fn push_quad(
        &mut self,
        bounds: Rect,
        fill: Color,
        border_width: BorderWidths,
        opacity: f32,
        paint: QuadPaint,
    ) {
        let paint = (paint != QuadPaint::default()).then(|| {
            QuadPaintId(push_side_record(
                &mut self.quad_paint,
                QuadPaintRecord {
                    paint,
                    gradient: None,
                },
            ))
        });
        self.push(DrawCmd::SdfQuad {
            bounds,
            fill,
            border_width,
            paint,
            opacity,
        });
    }

    /// Records a quad with a fill from the indexed gradient storage buffer.
    pub fn push_gradient_quad(
        &mut self,
        bounds: Rect,
        gradient: GradientPayloadIndex,
        border_width: BorderWidths,
        opacity: f32,
        paint: QuadPaint,
    ) {
        if let Some(themed) = &mut self.themed_paint {
            themed.active = true;
        }
        let paint = QuadPaintId(push_side_record(
            &mut self.quad_paint,
            QuadPaintRecord {
                paint,
                gradient: Some(gradient),
            },
        ));
        self.push(DrawCmd::SdfQuad {
            bounds,
            fill: Color::TRANSPARENT,
            border_width,
            paint: Some(paint),
            opacity,
        });
    }

    /// Records a sprite that samples an indexed background image across `bounds`.
    /// Returns false if the payload index does not refer to a visible row.
    pub fn push_bg_image(
        &mut self,
        bounds: Rect,
        index: BgImagePayloadIndex,
        corners: Corners,
        opacity: f32,
        rtl: bool,
    ) -> bool {
        let Some(themed) = &mut self.themed_paint else {
            return false;
        };
        let Some(row) = themed.payloads.bg_image(index) else {
            return false;
        };
        let texture = TextureId(row.asset_id);
        themed.active = true;
        let paint = TexturePaintId(push_side_record(
            &mut self.texture_paint,
            TexturePaintRecord {
                paint: TexturePaint {
                    corners,
                    ..TexturePaint::default()
                },
                fit: TextureFit::Fill,
                bg_image: Some(BgImagePaint {
                    index,
                    opacity,
                    rtl,
                }),
            },
        ));
        self.push(DrawCmd::Sprite {
            bounds,
            texture,
            uv: UvRect::FULL,
            tint: Color::WHITE,
            paint: Some(paint),
        });
        true
    }

    /// Records a sprite stretched to `bounds` with optional nine-slice and radial paint.
    pub fn push_sprite(
        &mut self,
        bounds: Rect,
        texture: TextureId,
        uv: UvRect,
        tint: Color,
        paint: TexturePaint,
    ) {
        self.push_fitted_sprite(bounds, texture, uv, tint, paint, TextureFit::Fill);
    }

    /// Records a sprite fitted to `bounds` using the sampled region's aspect ratio.
    pub fn push_fitted_sprite(
        &mut self,
        bounds: Rect,
        texture: TextureId,
        uv: UvRect,
        tint: Color,
        paint: TexturePaint,
        fit: TextureFit,
    ) {
        let paint = self.store_texture_paint(paint, fit);
        self.push(DrawCmd::Sprite {
            bounds,
            texture,
            uv,
            tint,
            paint,
        });
    }

    /// Records a registered external texture with a tint and optional rounded corners.
    pub fn push_external_texture(
        &mut self,
        bounds: Rect,
        texture: TextureId,
        uv: UvRect,
        tint: Color,
        corners: Corners,
    ) {
        self.push_external_texture_paint(
            bounds,
            texture,
            uv,
            tint,
            TexturePaint {
                corners,
                ..Default::default()
            },
        );
    }

    /// Records an external texture using the supplied corner radii and filtering.
    pub fn push_external_texture_paint(
        &mut self,
        bounds: Rect,
        texture: TextureId,
        uv: UvRect,
        tint: Color,
        paint: TexturePaint,
    ) {
        let paint = self.store_texture_paint(paint, TextureFit::Fill);
        self.push(DrawCmd::ExternalTexture {
            bounds,
            texture,
            uv,
            tint,
            paint,
        });
    }

    fn store_texture_paint(
        &mut self,
        paint: TexturePaint,
        fit: TextureFit,
    ) -> Option<TexturePaintId> {
        let record = TexturePaintRecord {
            paint,
            fit,
            bg_image: None,
        };
        (record != TexturePaintRecord::default())
            .then(|| TexturePaintId(push_side_record(&mut self.texture_paint, record)))
    }

    /// Records a draw with up to 64 bytes of custom shader data.
    pub fn push_material(
        &mut self,
        bounds: Rect,
        material: MaterialId,
        bytes: &[u8],
        opacity: f32,
        vertex_count: u32,
    ) {
        let len = bytes.len().min(64);
        let offset =
            u32::try_from(self.material_bytes.len()).expect("material payload space exhausted");
        self.material_bytes.extend_from_slice(&bytes[..len]);
        let payload = MaterialPayload {
            offset,
            len: len as u16,
        };
        self.push(DrawCmd::CustomMaterial {
            bounds,
            material,
            payload,
            opacity,
            vertex_count,
        });
    }

    /// Pushes a column-major transform for subsequent draws.
    pub fn push_transform(&mut self, matrix: [[f32; 4]; 4]) {
        self.push_transform_with_snap(matrix, SnapMode::Pixel);
    }

    /// Pushes a transform and an explicit pixel placement policy for subsequent draws.
    pub fn push_transform_with_snap(&mut self, matrix: [[f32; 4]; 4], snap: SnapMode) {
        let Ok(index) = u32::try_from(self.transforms.len()) else {
            return;
        };
        let id = TransformId(index);
        self.transforms.push(TransformRecord { matrix, snap });
        self.push(DrawCmd::PushTransform(id));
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

    /// Sets the physical pixel grid origin for screen geometry in this frame.
    pub fn set_pixel_origin(&mut self, origin: [f32; 2]) {
        if origin != self.pixel_origin && origin.into_iter().all(f32::is_finite) {
            self.pixel_origin = origin;
            self.bump_revision();
        }
    }

    /// Returns the physical pixel grid origin for screen geometry in this frame.
    pub fn pixel_origin(&self) -> [f32; 2] {
        self.pixel_origin
    }

    /// Clears the frame payload while retaining its capacities and font scope.
    pub fn clear(&mut self) {
        self.revision_base = self.revision();
        self.bump_revision();
        self.commands.clear();
        self.glyphs.clear();
        self.glyph_modulations.clear();
        self.icons.clear();
        self.decorations.clear();
        self.box_shadows.clear();
        self.gradient_stops.clear();
        self.color_matrices.clear();
        self.quad_paint.clear();
        self.texture_paint.clear();
        self.clip_polygons.clear();
        self.material_bytes.clear();
        self.transforms.clear();
        self.pixel_origin = [0.0; 2];
        if let Some(paint) = &mut self.themed_paint {
            paint.active = false;
            paint.payloads.begin_frame();
        }
    }

    /// Starts a new extraction, retaining the previous frames' capacity high-water marks.
    /// Oversized buffers are reclaimed after a full window of smaller extractions.
    pub fn recycle_frame(&mut self) {
        macro_rules! recycle {
            ($($column:ident => $floor:expr),+ $(,)?) => {{
                let peak = self.capacity_window.observe([$(self.$column.len()),+]);
                self.clear();
                if let Some(peak) = peak {
                    let mut peak = peak.into_iter();
                    $(if let Some(target) = crate::capacity::trim_target(
                        self.$column.capacity(),
                        peak.next().unwrap().max($floor),
                    ) {
                        self.$column.shrink_to(target.max($floor));
                    })+
                }
            }};
        }
        recycle!(
            commands => self.reserved_commands,
            glyphs => self.reserved_glyphs,
            glyph_modulations => 0,
            icons => 0,
            decorations => 0,
            box_shadows => 0,
            gradient_stops => 0,
            color_matrices => 0,
            quad_paint => 0,
            texture_paint => 0,
            clip_polygons => 0,
            material_bytes => 0,
            transforms => 0,
        );
    }

    /// Hashes commands and their referenced side-table contents, including exact float bits.
    /// Intended for comparing frames within a build.
    pub fn fingerprint(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.pixel_origin.map(f32::to_bits).hash(&mut hash);
        self.commands.len().hash(&mut hash);
        for command in &self.commands {
            self.hash_command_impl(command, &mut hash, false);
        }
        self.glyphs.len().hash(&mut hash);
        for glyph in &self.glyphs {
            hash_glyph(&mut hash, glyph);
        }
        hash.write(bytemuck::cast_slice(&self.glyph_modulations));
        self.icons.len().hash(&mut hash);
        for icon in &self.icons {
            icon.fingerprint().hash(&mut hash);
        }
        hash.finish()
    }

    /// Hashes a command and its referenced payloads from this list without allocating.
    /// A command retains its hash when its side-table records move to different indices.
    pub fn hash_command(&self, command: &DrawCmd, hash: &mut impl Hasher) {
        self.hash_command_impl(command, hash, true);
    }

    fn hash_command_impl(&self, command: &DrawCmd, hash: &mut impl Hasher, resolve_glyphs: bool) {
        std::mem::discriminant(command).hash(hash);
        match command {
            DrawCmd::SdfQuad {
                bounds,
                fill,
                border_width,
                paint,
                opacity,
            } => {
                hash.write(bytemuck::bytes_of(bounds));
                hash.write(bytemuck::bytes_of(fill));
                hash.write(bytemuck::bytes_of(border_width));
                opacity.to_bits().hash(hash);
                paint.is_some().hash(hash);
                let gradient = paint.and_then(|id| self.quad_gradient(id));
                gradient.is_some().hash(hash);
                if let Some(row) = gradient.and_then(|index| self.paint_payloads()?.gradient(index))
                {
                    hash.write(bytemuck::bytes_of(row));
                }
                if let Some(paint) = paint.and_then(|id| self.quad_paint(id)) {
                    hash.write(bytemuck::bytes_of(&paint.border_color));
                    hash.write(bytemuck::bytes_of(&paint.corners));
                    paint.decoration.is_some().hash(hash);
                    if let Some(decoration) = paint.decoration.and_then(|id| self.decoration(id)) {
                        hash_decoration(hash, decoration);
                    }
                }
            }
            DrawCmd::Sprite {
                bounds,
                texture,
                uv,
                tint,
                paint,
            }
            | DrawCmd::ExternalTexture {
                bounds,
                texture,
                uv,
                tint,
                paint,
            } => {
                hash_texture(hash, bounds, *texture, uv, tint);
                paint.is_some().hash(hash);
                if let Some(image) = paint.and_then(|id| self.texture_bg_image(id)) {
                    image.opacity.to_bits().hash(hash);
                    image.rtl.hash(hash);
                    if let Some(row) = self
                        .paint_payloads()
                        .and_then(|rows| rows.bg_image(image.index))
                    {
                        hash.write(bytemuck::bytes_of(row));
                    }
                }
                paint
                    .and_then(|id| self.texture_fit(id))
                    .unwrap_or_default()
                    .hash(hash);
                if let Some(paint) = paint.and_then(|id| self.texture_paint(id)) {
                    hash.write(bytemuck::bytes_of(&paint.corners));
                    paint.sampling.hash(hash);
                    paint.nine_slice.is_some().hash(hash);
                    if let Some(insets) = paint.nine_slice {
                        hash.write(bytemuck::bytes_of(&insets));
                    }
                    paint.nine_slice_style.hash(hash);
                    paint.radial_fill.is_some().hash(hash);
                    if let Some(fill) = paint.radial_fill {
                        fill.amount.to_bits().hash(hash);
                        fill.start_angle.to_bits().hash(hash);
                        fill.clockwise.hash(hash);
                    }
                }
            }
            DrawCmd::GlyphRun {
                source,
                color,
                offset,
                stroke_width,
                tint_color_glyphs,
            } => {
                std::mem::discriminant(source).hash(hash);
                match source {
                    GlyphRunSource::Text { start, count }
                    | GlyphRunSource::PrivateText { start, count } => {
                        if !resolve_glyphs {
                            start.hash(hash);
                        }
                        count.hash(hash);
                        if resolve_glyphs {
                            self.font_scope.hash(hash);
                            let start = *start as usize;
                            if let Some(glyphs) = self
                                .glyphs
                                .get(start..start.saturating_add(*count as usize))
                            {
                                for glyph in glyphs {
                                    hash_glyph(hash, glyph);
                                }
                            }
                            if let Some(scales) = self.glyph_modulations(*source)
                                && scales
                                    .iter()
                                    .any(|scale| *scale != GlyphModulation::IDENTITY)
                            {
                                hash.write(bytemuck::cast_slice(scales));
                            }
                        }
                    }
                    GlyphRunSource::Icon { index, bounds } => {
                        if resolve_glyphs {
                            self.icons
                                .get(*index as usize)
                                .map(Icon::fingerprint)
                                .hash(hash);
                        } else {
                            index.hash(hash);
                        }
                        hash.write(bytemuck::bytes_of(bounds));
                    }
                }
                hash.write(bytemuck::bytes_of(color));
                hash.write(bytemuck::bytes_of(offset));
                stroke_width.to_bits().hash(hash);
                tint_color_glyphs.hash(hash);
            }
            DrawCmd::CustomMaterial {
                bounds,
                material,
                payload,
                opacity,
                vertex_count,
            } => {
                hash.write(bytemuck::bytes_of(bounds));
                material.hash(hash);
                self.material_payload(*payload).hash(hash);
                opacity.to_bits().hash(hash);
                vertex_count.hash(hash);
            }
            DrawCmd::PushClip(shape) => {
                std::mem::discriminant(shape).hash(hash);
                match *shape {
                    ClipShape::Box(clip) => clip.fingerprint(hash),
                    ClipShape::Polygon(id) => {
                        let polygon = self.clip_polygon(id);
                        polygon.is_some().hash(hash);
                        if let Some(polygon) = polygon {
                            polygon.fingerprint(hash);
                        }
                    }
                }
            }
            DrawCmd::PushTransform(id) => {
                if let Some(matrix) = self.transform(*id) {
                    hash.write(bytemuck::bytes_of(matrix));
                    self.transform_snap(*id).hash(hash);
                }
            }
            DrawCmd::BackdropBlur {
                bounds,
                corners,
                radius,
                opacity,
                saturation,
            } => {
                hash.write(bytemuck::bytes_of(bounds));
                hash.write(bytemuck::bytes_of(corners));
                radius.to_bits().hash(hash);
                opacity.to_bits().hash(hash);
                saturation.to_bits().hash(hash);
            }
            DrawCmd::PushLayer {
                opacity,
                blend_mode,
                bounds,
                color_matrix,
            } => {
                opacity.to_bits().hash(hash);
                blend_mode.hash(hash);
                hash.write(bytemuck::bytes_of(bounds));
                color_matrix.is_some().hash(hash);
                if let Some(matrix) = color_matrix.and_then(|id| self.color_matrix(id)) {
                    hash.write(bytemuck::bytes_of(&matrix.rows));
                }
            }
            DrawCmd::RenderSlot { id, bounds } => {
                id.hash(hash);
                hash.write(bytemuck::bytes_of(bounds));
            }
            DrawCmd::PopClip | DrawCmd::PopTransform | DrawCmd::PopLayer => {}
        }
    }

    /// Appends a command in paint order. Any side-table references belong to this list.
    #[inline]
    pub fn push(&mut self, cmd: DrawCmd) {
        self.commands.push(cmd);
    }

    /// Appends commands in paint order and invalidates the revision if any were appended.
    pub fn extend_commands(&mut self, commands: impl IntoIterator<Item = DrawCmd>) {
        self.commands.extend(commands);
    }

    /// Appends a filled glyph run at the supplied pen positions.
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
        let source = self.append_glyphs_at(glyphs, [x, y]);
        self.push_glyph_pass(source, color, [0.0; 2], 0.0);
    }

    /// Stores the translated pen positions once. The returned source belongs to this draw list.
    #[inline]
    pub fn append_glyphs_at(
        &mut self,
        glyphs: &[PositionedGlyph],
        [x, y]: [f32; 2],
    ) -> GlyphRunSource {
        let start = self.glyphs.len() as u32;
        self.glyphs
            .extend(glyphs.iter().map(|glyph| PositionedGlyph {
                x: glyph.x + x,
                y: glyph.y + y,
                ..*glyph
            }));
        if !self.glyph_modulations.is_empty() {
            self.glyph_modulations
                .resize(self.glyphs.len(), GlyphModulation::IDENTITY);
        }
        GlyphRunSource::Text {
            start,
            count: glyphs.len() as u32,
        }
    }

    /// Appends one sampled run. Displacements are folded into pen positions so that clipping,
    /// damage and all backends use the same geometry. Color scales live in a parallel table.
    pub fn append_modulated_glyphs_at(
        &mut self,
        glyphs: &[PositionedGlyph],
        [x, y]: [f32; 2],
        mut sample: impl FnMut(usize) -> ([f32; 2], GlyphModulation),
    ) -> GlyphRunSource {
        let start = self.glyphs.len();
        for (ordinal, glyph) in glyphs.iter().enumerate() {
            let ([dx, dy], modulation) = sample(ordinal);
            if self.glyph_modulations.is_empty() && modulation != GlyphModulation::IDENTITY {
                self.glyph_modulations
                    .resize(start + ordinal + 1, GlyphModulation::IDENTITY);
                self.glyph_modulations[start + ordinal] = modulation;
            } else if !self.glyph_modulations.is_empty() {
                self.glyph_modulations.push(modulation);
            }
            self.glyphs.push(PositionedGlyph {
                x: glyph.x + (x + dx),
                y: glyph.y + (y + dy),
                ..*glyph
            });
        }
        GlyphRunSource::Text {
            start: start as u32,
            count: glyphs.len() as u32,
        }
    }

    /// Draws stored glyphs without copying them, optionally translating or stroking the mask.
    #[inline]
    pub fn push_glyph_pass(
        &mut self,
        source: GlyphRunSource,
        color: Color,
        offset: [f32; 2],
        stroke_width: f32,
    ) {
        self.commands.push(DrawCmd::GlyphRun {
            source,
            color,
            offset,
            stroke_width,
            tint_color_glyphs: false,
        });
    }

    /// Draws a translated shadow pass over stored glyphs, tinting color glyphs as alpha silhouettes.
    #[inline]
    pub fn push_glyph_shadow_pass(
        &mut self,
        source: GlyphRunSource,
        color: Color,
        offset: [f32; 2],
    ) {
        self.commands.push(DrawCmd::GlyphRun {
            source,
            color,
            offset,
            stroke_width: 0.0,
            tint_color_glyphs: true,
        });
    }

    /// Appends a tinted icon fitted to the supplied logical rectangle.
    /// The list holds a shared reference to the retained paths until it is cleared.
    pub fn push_icon(&mut self, icon: &Icon, bounds: Rect, color: Color) {
        let index = self.icons.len() as u32;
        self.icons.push(icon.clone());
        self.push_glyph_pass(GlyphRunSource::Icon { index, bounds }, color, [0.0; 2], 0.0);
    }

    /// Returns whether all clip, transform, and layer scopes are balanced.
    pub fn is_balanced(&self) -> bool {
        let mut depths = [0; 2];
        let mut layers = Vec::new();
        for cmd in &self.commands {
            match cmd {
                DrawCmd::PushClip(_) => depths[0] += 1,
                DrawCmd::PushTransform(_) => depths[1] += 1,
                DrawCmd::PopClip | DrawCmd::PopTransform => {
                    let axis = usize::from(matches!(cmd, DrawCmd::PopTransform));
                    if depths[axis] == layers.last().map_or(0, |layer: &[usize; 2]| layer[axis]) {
                        return false;
                    }
                    depths[axis] -= 1;
                }
                DrawCmd::PushLayer { .. } => layers.push(depths),
                DrawCmd::PopLayer if layers.pop() != Some(depths) => return false,
                _ => {}
            }
        }
        depths == [0; 2] && layers.is_empty()
    }
}

fn hash_glyph(hash: &mut impl Hasher, glyph: &PositionedGlyph) {
    glyph.key.hash(hash);
    glyph.x.to_bits().hash(hash);
    glyph.y.to_bits().hash(hash);
}

fn hash_decoration(hash: &mut impl Hasher, decoration: QuadDecorationView<'_>) {
    hash.write(bytemuck::bytes_of(&decoration.ring_color));
    decoration.ring_width.to_bits().hash(hash);
    decoration.ring_offset.to_bits().hash(hash);
    decoration.border_style.hash(hash);
    decoration.border_colors.is_some().hash(hash);
    if let Some(colors) = decoration.border_colors {
        hash.write(bytemuck::bytes_of(&colors.to_array()));
    }
    decoration.background_clip.hash(hash);
    decoration.shadows.len().hash(hash);
    for shadow in decoration.shadows {
        hash.write(bytemuck::cast_slice(&shadow.offset));
        shadow.blur.to_bits().hash(hash);
        shadow.spread.to_bits().hash(hash);
        hash.write(bytemuck::bytes_of(&shadow.color));
        shadow.inset.hash(hash);
    }
    decoration.gradient.is_some().hash(hash);
    if let Some(gradient) = &decoration.gradient {
        std::mem::discriminant(gradient).hash(hash);
        match gradient {
            GradientView::Linear { angle, .. } => angle.to_bits().hash(hash),
            GradientView::Radial { center, radius, .. } => {
                hash.write(bytemuck::cast_slice(center));
                hash.write(bytemuck::cast_slice(radius));
            }
            GradientView::Conic {
                center,
                start_angle,
                ..
            } => {
                hash.write(bytemuck::cast_slice(center));
                start_angle.to_bits().hash(hash);
            }
        }
        gradient.color_space().hash(hash);
        gradient.stops().len().hash(hash);
        for stop in gradient.stops() {
            hash.write(bytemuck::bytes_of(&stop.color));
            stop.offset.to_bits().hash(hash);
        }
    }
}

fn hash_texture(
    hash: &mut impl Hasher,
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
    use crate::{Gradient, GradientColorSpace, types::GlyphKey};

    #[test]
    fn command_hash_tracks_glyph_contents_and_scope_across_side_table_relocation() {
        let glyph = PositionedGlyph {
            key: GlyphKey {
                font_id: 0,
                glyph_id: 42,
                size_px_q4: 256,
            },
            x: 8.0,
            y: 16.0,
        };
        let mut original = DrawList::new();
        original.push_glyph_run(&[glyph], Color::WHITE);
        let mut relocated = DrawList::new();
        relocated.set_font_scope(original.font_scope());
        relocated.push_glyph_run(&[glyph, glyph], Color::BLACK);
        relocated.push_glyph_run(&[glyph], Color::WHITE);
        let hash = |list: &DrawList| {
            let mut hash = DefaultHasher::new();
            list.hash_command(list.commands().last().unwrap(), &mut hash);
            hash.finish()
        };
        assert_eq!(hash(&original), hash(&relocated));

        relocated.glyphs_mut()[2].x += 1.0;
        assert_ne!(hash(&original), hash(&relocated));
        relocated.glyphs_mut()[2] = glyph;
        relocated.set_font_scope(FontScope::new(original.font_scope().namespace, 1));
        assert_ne!(hash(&original), hash(&relocated));
    }

    #[test]
    fn recycling_trims_oversized_columns_after_the_recent_peak_expires() {
        let mut list = DrawList::with_capacity(4096, 4096);
        let font_scope = list.font_scope();
        for frame in 0..600 {
            let count = if frame == 0 { 4096 } else { 16 };
            for _ in 0..count {
                list.push_quad(
                    Rect::new(0.0, 0.0, 1.0, 1.0),
                    Color::WHITE,
                    Default::default(),
                    1.0,
                    Default::default(),
                );
            }
            list.recycle_frame();
            if frame == 299 {
                assert_eq!(list.commands.capacity(), 4096);
            }
        }
        assert_eq!(list.commands.capacity(), 20);
        assert_eq!(list.glyphs.capacity(), 0);
        assert_eq!(list.font_scope(), font_scope);
    }

    #[test]
    fn polygon_clips_resolve_cloned_and_clear_reuses_their_table() {
        let mut list = DrawList::new();
        let points = [[0.25, 0.25], [8.25, 0.25], [0.25, 8.25]];
        let polygon = ClipPolygon::new(&points).unwrap();
        let revision = list.revision();
        list.push_clip_polygon(polygon.clone());
        assert!(list.revision() > revision);
        let [DrawCmd::PushClip(shape @ ClipShape::Polygon(id))] = list.commands() else {
            panic!("expected one polygon clip");
        };
        let (shape, id) = (*shape, *id);
        let snap = PixelSnap::new(1.0, crate::Affine2d::IDENTITY).unwrap();
        assert_eq!(list.clip_polygon(id), Some(&polygon));
        let resolved = list.resolve_clip(shape, Some(snap)).unwrap();
        assert_eq!(resolved.polygon(), Some(&polygon));
        assert_eq!(resolved.bounds, polygon.bounds());
        let box_shape = ClipShape::rect(polygon.bounds());
        let resolved_box = list.resolve_clip(box_shape, Some(snap)).unwrap();
        assert_eq!(resolved_box.bounds, Rect::new(0.0, 0.0, 8.0, 8.0));
        assert!(resolved_box.polygon().is_none());

        list.push(DrawCmd::PopClip);
        assert!(list.is_balanced());
        let snapshot = list.clone();
        assert_ne!(snapshot.cache_key().id, list.cache_key().id);
        assert_eq!(snapshot.clip_polygon(id), Some(&polygon));
        let capacity = list.clip_polygons.capacity();
        list.clear();
        assert_eq!(list.clip_polygons.capacity(), capacity);
        assert!(list.clip_polygon(id).is_none());
        assert!(list.resolve_clip(shape, None).is_none());
        list.push_clip_polygon(polygon);
        list.push(DrawCmd::PopClip);
        assert_eq!(list.fingerprint(), snapshot.fingerprint());
    }

    #[test]
    fn fingerprints_track_polygon_contents_and_render_slot_bounds_and_id() {
        assert!(size_of::<DrawCmd>() <= 64);
        assert_eq!(size_of::<ClipPolygonId>(), size_of::<u32>());
        let first = ClipPolygon::new(&[[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]]).unwrap();
        let second = ClipPolygon::new(&[[0.0, 0.0], [4.0, 4.0], [0.0, 4.0]]).unwrap();
        assert_eq!(first.bounds(), second.bounds());
        let bounds = Rect::new(0.0, 0.0, 2.0, 2.0);
        let tail = [DrawCmd::RenderSlot { id: 7, bounds }, DrawCmd::PopClip];
        let make = |polygon| {
            let mut list = DrawList::new();
            list.push_clip_polygon(polygon);
            list.extend_commands(tail.clone());
            list
        };
        let reference = make(first.clone());
        let changed = make(second.clone());
        assert_eq!(changed.commands(), reference.commands());
        assert_ne!(changed.fingerprint(), reference.fingerprint());

        let mut relocated = DrawList::new();
        relocated.clip_polygons.push(second);
        relocated.push_clip_polygon(first);
        relocated.extend_commands(tail);
        assert_ne!(relocated.commands(), reference.commands());
        assert_eq!(relocated.fingerprint(), reference.fingerprint());
        assert!(relocated.is_balanced());

        relocated.commands_mut()[1] = DrawCmd::RenderSlot { id: 8, bounds };
        assert_ne!(relocated.fingerprint(), reference.fingerprint());
        relocated.commands_mut()[1] = DrawCmd::RenderSlot {
            id: 7,
            bounds: Rect::new(bounds.x, bounds.y, bounds.width.next_up(), bounds.height),
        };
        assert_ne!(relocated.fingerprint(), reference.fingerprint());
    }

    #[test]
    fn isolated_blend_modes_have_distinct_fingerprints() {
        let mut fingerprints = std::collections::HashSet::new();
        let mut list = DrawList::new();
        for blend_mode in [
            BlendMode::SrcOver,
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Additive,
            BlendMode::Darken,
            BlendMode::Lighten,
            BlendMode::Subtract,
            BlendMode::DstIn,
        ] {
            list.clear();
            list.push(DrawCmd::PushLayer {
                opacity: 0.75,
                blend_mode,
                bounds: Rect::new(0.0, 0.0, 4.0, 4.0),
                color_matrix: None,
            });
            list.push(DrawCmd::PopLayer);
            assert!(list.is_balanced());
            assert!(fingerprints.insert(list.fingerprint()));
        }
    }

    #[test]
    fn draw_list_clear_preserves_capacity() {
        let mut list = DrawList::with_capacity(16, 32);
        list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
            0.0, 0.0, 100.0, 50.0,
        ))));
        list.push_quad(
            Rect::new(4.0, 4.0, 92.0, 42.0),
            Color::WHITE,
            BorderWidths::all(1.0),
            1.0,
            QuadPaint {
                border_color: Color::BLACK,
                corners: Corners::all(4.0),
                decoration: None,
            },
        );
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
    fn quad_decoration_payloads_are_frame_local_and_affect_fingerprints() {
        let mut list = DrawList::new();
        let quad = |list: &mut DrawList, decoration| {
            list.push_quad(
                Rect::new(0.0, 0.0, 8.0, 6.0),
                Color::WHITE,
                BorderWidths::default(),
                1.0,
                QuadPaint {
                    border_color: Color::TRANSPARENT,
                    corners: Corners::default(),
                    decoration: Some(decoration),
                },
            )
        };
        let decoration = QuadDecoration {
            border_colors: Some(BorderColors {
                left: Color::BLACK,
                ..BorderColors::uniform(Color::WHITE)
            }),
            shadows: smallvec::smallvec![
                BoxShadow {
                    offset: [0.0, 1.0],
                    color: Color::BLACK,
                    ..BoxShadow::default()
                },
                BoxShadow {
                    offset: [0.0, 1.0],
                    color: Color::WHITE,
                    inset: true,
                    ..BoxShadow::default()
                },
            ],
            gradient: Some(Gradient::Radial {
                center: [0.5; 2],
                radius: [0.5; 2],
                stops: smallvec::smallvec![GradientStop {
                    color: Color::WHITE,
                    offset: 0.0
                }],
                color_space: GradientColorSpace::Linear,
            }),
            ..QuadDecoration::default()
        };
        let id = list.push_decoration(&decoration);
        quad(&mut list, id);
        let old = list.clone();
        list.clear();
        assert_eq!(list.decoration(id), None);
        assert_eq!(old.decoration(id), Some(decoration.as_view()));

        let mut reordered = decoration.clone();
        reordered.shadows.swap(0, 1);
        let mut outer = decoration.clone();
        outer.shadows[1].inset = false;
        let mut gradient = decoration.clone();
        if let Some(Gradient::Radial { stops, .. }) = &mut gradient.gradient {
            stops[0].offset = 0.5;
        }
        let padding_box = QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            ..decoration.clone()
        };
        let border_colors = QuadDecoration {
            border_colors: Some(BorderColors::uniform(Color::BLACK)),
            ..decoration
        };
        for variant in [reordered, outer, gradient, padding_box, border_colors] {
            list.clear();
            let now = list.push_decoration(&variant);
            assert_eq!(id, now);
            quad(&mut list, now);
            assert_eq!(old.commands(), list.commands());
            assert_ne!(old.fingerprint(), list.fingerprint());
        }
    }

    #[test]
    fn border_colors_report_uniformity_and_visible_sides() {
        let clear = BorderColors::default();
        assert_eq!(clear, BorderColors::uniform(Color::TRANSPARENT));
        assert!(clear.is_uniform());
        assert!(!clear.any_visible());
        let one_side = BorderColors {
            bottom: Color::BLACK,
            ..clear
        };
        assert!(!one_side.is_uniform());
        assert!(one_side.any_visible());
        assert_eq!(
            one_side.to_array(),
            [
                Color::TRANSPARENT,
                Color::TRANSPARENT,
                Color::TRANSPARENT,
                Color::BLACK
            ]
        );
        assert_eq!(size_of::<QuadPaint>(), 36);
    }

    #[test]
    fn texture_sampling_affects_sprite_and_external_hashes_with_identical_commands() {
        for push in [DrawList::push_sprite, DrawList::push_external_texture_paint] {
            let make = |sampling| {
                let mut list = DrawList::new();
                push(
                    &mut list,
                    Rect::new(0.0, 0.0, 16.0, 8.0),
                    TextureId(1),
                    UvRect::FULL,
                    Color::WHITE,
                    TexturePaint {
                        corners: Corners::all(1.0),
                        sampling,
                        ..TexturePaint::default()
                    },
                );
                list
            };
            let linear = make(TextureSampling::Linear);
            let nearest = make(TextureSampling::Nearest);
            assert_eq!(linear.commands(), nearest.commands());
            let hash = |list: &DrawList| {
                let mut hash = DefaultHasher::new();
                list.hash_command(&list.commands()[0], &mut hash);
                hash.finish()
            };
            assert_ne!(hash(&linear), hash(&nearest));
        }

        let mut list = DrawList::new();
        list.push_external_texture(
            Rect::new(0.0, 0.0, 16.0, 8.0),
            TextureId(1),
            UvRect::FULL,
            Color::WHITE,
            Corners::default(),
        );
        assert!(matches!(
            list.commands(),
            [DrawCmd::ExternalTexture { paint: None, .. }]
        ));
    }

    #[test]
    fn frame_reuses_flat_decoration_ranges_and_matrix_ids() {
        let decoration = QuadDecoration {
            shadows: (0..5).map(|_| BoxShadow::default()).collect(),
            gradient: Some(Gradient::Linear {
                angle: 0.0,
                stops: (0..6)
                    .map(|offset| GradientStop {
                        offset: offset as f32 / 5.0,
                        color: Color::WHITE,
                    })
                    .collect(),
                color_space: GradientColorSpace::Linear,
            }),
            ..Default::default()
        };
        let mut list = DrawList::new();
        let first = list.push_decoration(&decoration);
        let next = list.push_decoration(&decoration);
        let matrix = ColorMatrix::brightness(1.2);
        let filter = list.push_color_matrix(matrix);
        let capacities = |list: &DrawList| {
            [
                list.decorations.capacity(),
                list.box_shadows.capacity(),
                list.gradient_stops.capacity(),
                list.color_matrices.capacity(),
            ]
        };
        let warmed = capacities(&list);
        let view = list.decoration(next).unwrap();
        assert!(std::ptr::eq(view.shadows, &list.box_shadows[5..10]));
        let gradient = view.gradient.unwrap();
        assert!(std::ptr::eq(gradient.stops(), &list.gradient_stops[6..12]));
        list.clear();
        assert_eq!(list.decoration(first), None);
        assert_eq!(list.color_matrix(filter), None);
        assert_eq!(list.push_decoration(&decoration), first);
        assert_eq!(list.push_decoration(&decoration), next);
        assert_eq!(list.push_color_matrix(matrix), filter);
        assert_eq!(list.color_matrix(filter), Some(&matrix));
        assert_eq!(capacities(&list), warmed);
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
    fn icon_commands_retain_paths_and_fingerprint_their_content() {
        use crate::{IconPath, IconStyle, StrokeLineCap, StrokeLineJoin};

        let bounds = Rect::new(0.0, 0.0, 24.0, 24.0);
        let icon = |data, width| Icon::new([IconPath::new(data, IconStyle::Stroke { width })]);
        let original = icon("M3 3L21 21", 2.0);
        let mut list = DrawList::new();
        list.push_icon(&original, bounds, Color::BLACK);
        let snapshot = list.clone();
        let fingerprint = snapshot.fingerprint();
        let capacity = list.icons.capacity();

        for (data, width, unchanged) in [
            ("M3 3L21 21", 2.0, true),
            ("M3 21L21 3", 2.0, false),
            ("M3 3L21 21", 1.0, false),
        ] {
            list.clear();
            assert!(list.icons().is_empty());
            assert_eq!(list.icons.capacity(), capacity);
            let replacement = icon(data, width);
            assert_ne!(replacement.id(), original.id());
            list.push_icon(&replacement, bounds, Color::BLACK);
            assert_eq!(list.commands(), snapshot.commands());
            assert_eq!(list.fingerprint() == fingerprint, unchanged);
        }
        let mut view_box = original.clone();
        assert!(view_box.set_view_box(Rect::new(1.0, 2.0, 24.0, 24.0)));
        let mut cap = original.clone();
        assert!(cap.set_stroke_line_cap(StrokeLineCap::Square));
        let mut join = original.clone();
        assert!(join.set_stroke_line_join(StrokeLineJoin::Bevel));
        for changed in [view_box, cap, join] {
            list.clear();
            list.push_icon(&changed, bounds, Color::BLACK);
            assert_ne!(changed.id(), original.id());
            assert_ne!(list.fingerprint(), fingerprint);
        }
        assert_eq!(snapshot.icons()[0].id(), original.id());
        assert_eq!(snapshot.icons()[0].paths()[0].data, "M3 3L21 21");
    }

    #[test]
    fn fingerprint_tracks_order_glyph_positions_and_material_abi() {
        let mut list = DrawList::new();
        list.push_material(
            Rect::new(1.0, 2.0, 3.0, 4.0),
            MaterialId(3),
            &([7; 64])[..3],
            0.5,
            4,
        );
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

        let DrawCmd::CustomMaterial { payload, .. } = original.commands()[0] else {
            unreachable!()
        };
        assert_eq!(list.material_payload(payload), Some(&[7, 7, 7][..]));
        list.material_bytes[payload.offset as usize + 1] = 9;
        assert_ne!(list.fingerprint(), hash);
        list.material_bytes[payload.offset as usize + 1] = 7;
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

    #[test]
    fn recycle_frame_preserves_reserved_floor_across_quiet_windows() {
        let mut list = DrawList::with_reserved_floor(1536, 1536);
        let initial_commands = list.commands.capacity();
        let initial_glyphs = list.glyphs.capacity();
        assert!(initial_commands >= 1536);
        assert!(initial_glyphs >= 1536);

        for _ in 0..305 {
            list.recycle_frame();
        }
        assert!(list.commands.capacity() >= 1536);
        assert!(list.glyphs.capacity() >= 1536);

        // Transient spikes far above the floor still reclaim, but never below the floor.
        list.glyphs.reserve(12_000);
        assert!(list.glyphs.capacity() >= 12_000);
        for _ in 0..300 {
            list.recycle_frame();
        }
        assert!(list.glyphs.capacity() >= 1536);
        assert!(list.glyphs.capacity() < 12_000);
    }
}
