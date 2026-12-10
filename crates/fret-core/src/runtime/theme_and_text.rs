use core::num::{NonZeroU16, NonZeroU32};

use bitflags::bitflags;

use super::CachedLeafText;
use crate::{
    layout::{DEFAULT_ROOT_FONT_SIZE, Length},
    text::{Alignment, FontStyle, OverflowWrap},
};

/// Identifies one of the 256 token schemas addressable by a theme scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenSchemaId(pub u8);

/// Read-only viewport token schema.
pub const VIEW_TOKEN_SCHEMA: TokenSchemaId = TokenSchemaId(0);
/// Read-only environment token schema.
pub const ENV_TOKEN_SCHEMA: TokenSchemaId = TokenSchemaId(1);

/// Identifies a slot within a token schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TokenSlotId(pub u16);

/// Host token values used by retained layout and text shaping.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum ThemeMetricValue {
    /// A self-contained logical length.
    Length(Length),
    /// A font weight or line-height multiplier.
    Number(f32),
    /// A font family registered with the tree.
    FontFamily(u32),
    /// Inline alignment.
    Alignment(Alignment),
    /// Font slant.
    FontStyle(FontStyle),
    /// An OpenType numeric feature selection.
    Bool(bool),
    /// A language registered with the tree, or no language.
    Locale(Option<u16>),
    /// The text's overflow wrapping policy.
    OverflowWrap(OverflowWrap),
}

/// The affected property classes and schema masks for a theme context switch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ThemeScopeDiff {
    /// Paint depends on the switched context.
    pub paint: bool,
    /// Schemas with changed shaping or measurement tokens.
    pub metrics: [u64; 4],
    /// Schemas with changed layout tokens.
    pub layout: [u64; 4],
}

impl ThemeScopeDiff {
    /// Affects only paint. Direct paint tokens are resolved during extraction.
    pub const PAINT: Self = Self {
        paint: true,
        metrics: [0; 4],
        layout: [0; 4],
    };

    pub(crate) fn has_geometry(self) -> bool {
        self.metrics != [0; 4] || self.layout != [0; 4]
    }

    pub(crate) fn exclude_schemas(&mut self, schemas: [u64; 4]) {
        for (index, excluded) in schemas.into_iter().enumerate() {
            self.metrics[index] &= !excluded;
            self.layout[index] &= !excluded;
        }
    }
}

impl TokenSchemaId {
    /// Tests this schema's bit in a theme schema mask.
    pub const fn is_in(self, mask: [u64; 4]) -> bool {
        mask[(self.0 >> 6) as usize] & (1 << (self.0 & 63)) != 0
    }
}

const TOKEN_INK_BIT: u32 = 1 << 30;
const DYNAMIC_INK_BIT: u32 = 1 << 31;
const INK_TAG_MASK: u32 = TOKEN_INK_BIT | DYNAMIC_INK_BIT;
const GRADIENT_DYNAMIC_BIT: u32 = 1 << 29;
const GRADIENT_INDEX_MASK: u32 = GRADIENT_DYNAMIC_BIT - 1;
const INK_INDEX_MASK: u32 = !INK_TAG_MASK;

/// A four-byte paint reference tagged as static RGBA, a theme token, dynamic RGBA, or a gradient.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct InkSlotId(pub u32);

impl InkSlotId {
    /// References a static RGBA entry using the low 30 bits of `index`.
    pub const fn from_static_rgba(index: u32) -> Self {
        Self(index & INK_INDEX_MASK)
    }

    /// References a dynamic RGBA slot using the low 30 bits of `index`.
    pub const fn from_dynamic_slot(index: u32) -> Self {
        Self(DYNAMIC_INK_BIT | (index & INK_INDEX_MASK))
    }

    /// References a direct token, resolved against the presenting lexical scope.
    pub const fn from_token(schema: TokenSchemaId, slot: TokenSlotId) -> Self {
        Self(TOKEN_INK_BIT | ((schema.0 as u32) << 16) | slot.0 as u32)
    }

    /// References a static or dynamic gradient using the low 29 bits of `index`.
    pub const fn from_gradient(index: u32, dynamic: bool) -> Self {
        Self(INK_TAG_MASK | ((dynamic as u32) << 29) | (index & GRADIENT_INDEX_MASK))
    }

    /// Returns whether the reference names a static RGBA entry.
    pub const fn is_static(self) -> bool {
        self.0 & INK_TAG_MASK == 0
    }

    /// Returns whether the reference names a dynamic RGBA slot.
    pub const fn is_dynamic(self) -> bool {
        self.0 & INK_TAG_MASK == DYNAMIC_INK_BIT
    }

    /// Returns whether the reference names a direct token.
    pub const fn is_token(self) -> bool {
        self.0 & INK_TAG_MASK == TOKEN_INK_BIT
    }

    /// Returns whether the reference names a gradient.
    pub const fn is_gradient(self) -> bool {
        self.0 & INK_TAG_MASK == INK_TAG_MASK
    }

    /// Returns the gradient's dynamic-slot bit and pool index when applicable.
    pub const fn gradient_slot(self) -> Option<(bool, usize)> {
        if self.is_gradient() {
            Some((
                self.0 & GRADIENT_DYNAMIC_BIT != 0,
                (self.0 & GRADIENT_INDEX_MASK) as usize,
            ))
        } else {
            None
        }
    }

    /// Returns the schema and slot for a direct token reference.
    pub const fn as_token(self) -> Option<(TokenSchemaId, TokenSlotId)> {
        if self.is_token() {
            Some((
                TokenSchemaId((self.0 >> 16) as u8),
                TokenSlotId(self.0 as u16),
            ))
        } else {
            None
        }
    }

    /// Returns the low 30 bits, which hold the pool index for an RGBA reference.
    pub const fn pool_index(self) -> usize {
        (self.0 & INK_INDEX_MASK) as usize
    }

    /// Returns the dynamic RGBA slot's bit in a 64-bit dependency bloom filter.
    pub const fn bloom_bit(self) -> u64 {
        if self.is_dynamic() {
            1 << (self.pool_index() & 63)
        } else {
            0
        }
    }
}

/// The only per-node typography payload. Leaf options and scope ownership live elsewhere.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct NodeTypographySlots {
    /// Deduplicated inheritable metrics in the text metrics pool.
    pub metrics_id: u32,
    /// Inherited foreground paint.
    pub color_ink: InkSlotId,
}

/// Leaf-only glyph outline in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextOutline {
    /// Outline width in logical pixels.
    pub width: f32,
    /// Outline paint reference.
    pub color: InkSlotId,
}

/// Leaf-only glyph shadow in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextShadow {
    /// Horizontal and vertical shadow displacement.
    pub offset: [f32; 2],
    /// Shadow blur radius.
    pub blur: f32,
    /// Shadow paint reference.
    pub color: InkSlotId,
}

/// Text options and cached bytes stored only on text leaves.
#[derive(Debug, Default)]
pub struct TextLeafPayload {
    /// Ellipsizes text when it exceeds the measured line limit.
    pub truncate: bool,
    /// Maximum number of shaped lines, when capped.
    pub max_lines: Option<NonZeroU16>,
    /// Optional paint-only outline.
    pub text_outline: Option<TextOutline>,
    /// Optional paint-only shadow.
    pub text_shadow: Option<TextShadow>,
    /// Last text bytes used by the leaf's shaping cache.
    pub cached_text: CachedLeafText,
}

/// A typography field with either a literal value or a lexical token reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetricField<T> {
    /// Value independent of the active theme.
    Literal(T),
    /// Schema and slot to resolve in the active lexical theme scope.
    Token(TokenSchemaId, TokenSlotId),
}

/// The ten inheritable fields used for shaping and measuring text.
/// Token references retain their identity across theme changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextMetrics {
    /// Interned font family index.
    pub font_family: MetricField<u32>,
    /// Authored font size.
    pub font_size: MetricField<Length>,
    /// Numeric font weight.
    pub font_weight: MetricField<f32>,
    /// Line height as a multiplier of the font's metrics.
    pub line_height: MetricField<f32>,
    /// Inline alignment of shaped lines.
    pub text_align: MetricField<Alignment>,
    /// Font slant selection.
    pub font_style: MetricField<FontStyle>,
    /// Enables OpenType tabular numerals when true.
    pub font_numeric: MetricField<bool>,
    /// Extra spacing between letters.
    pub letter_spacing: MetricField<Length>,
    /// Interned locale index, when a language is specified.
    pub lang: MetricField<Option<u16>>,
    /// Breaking policy for otherwise unbreakable text.
    pub overflow_wrap: MetricField<OverflowWrap>,
}

impl Default for TextMetrics {
    fn default() -> Self {
        use MetricField::Literal;
        Self {
            font_family: Literal(0),
            font_size: Literal(Length::Px(DEFAULT_ROOT_FONT_SIZE)),
            font_weight: Literal(400.0),
            line_height: Literal(1.0),
            text_align: Literal(Alignment::Start),
            font_style: Literal(FontStyle::Normal),
            font_numeric: Literal(false),
            letter_spacing: Literal(Length::Px(0.0)),
            lang: Literal(None),
            overflow_wrap: Literal(OverflowWrap::Normal),
        }
    }
}

impl TextMetrics {
    pub(crate) fn depends_on(self, mask: [u64; 4]) -> bool {
        fn changed(field: MetricField<impl Copy>, mask: [u64; 4]) -> bool {
            matches!(field, MetricField::Token(schema, _) if schema.is_in(mask))
        }
        changed(self.font_family, mask)
            || changed(self.font_size, mask)
            || changed(self.font_weight, mask)
            || changed(self.line_height, mask)
            || changed(self.text_align, mask)
            || changed(self.font_style, mask)
            || changed(self.font_numeric, mask)
            || changed(self.letter_spacing, mask)
            || changed(self.lang, mask)
            || changed(self.overflow_wrap, mask)
    }

    /// Inherits each unoverridden field from the parent, including its token provenance.
    pub fn inherit(self, parent: Self, overrides: LayoutNodeFlags) -> Self {
        macro_rules! field {
            ($field:ident, $flag:ident) => {
                if overrides.contains(LayoutNodeFlags::$flag) {
                    self.$field
                } else {
                    parent.$field
                }
            };
        }
        Self {
            font_family: field!(font_family, OVERRIDE_FONT_FAMILY),
            font_size: field!(font_size, OVERRIDE_FONT_SIZE),
            font_weight: field!(font_weight, OVERRIDE_FONT_WEIGHT),
            line_height: field!(line_height, OVERRIDE_LINE_HEIGHT),
            text_align: field!(text_align, OVERRIDE_TEXT_ALIGN),
            font_style: field!(font_style, OVERRIDE_FONT_STYLE),
            font_numeric: field!(font_numeric, OVERRIDE_FONT_NUMERIC),
            letter_spacing: field!(letter_spacing, OVERRIDE_LETTER_SPACING),
            lang: field!(lang, OVERRIDE_LANG),
            overflow_wrap: field!(overflow_wrap, OVERRIDE_OVERFLOW_WRAP),
        }
    }

    fn is_pool_valid(self) -> bool {
        [self.font_size, self.letter_spacing]
            .into_iter()
            .all(|field| {
                !matches!(
                    field,
                    MetricField::Literal(value) if !value.is_finite() || matches!(value, Length::Calc(_))
                )
            })
            && [self.font_weight, self.line_height]
                .into_iter()
                .all(|field| !matches!(field, MetricField::Literal(value) if !value.is_finite()))
            && !matches!(self.font_style, MetricField::Literal(FontStyle::Oblique(Some(angle))) if !angle.is_finite())
    }
}

/// Interns structurally equal typography records. Existing records retain their indices.
#[derive(Debug, Default)]
pub struct TextMetricsPool {
    entries: Vec<(TextMetrics, LayoutNodeFlags)>,
}

impl TextMetricsPool {
    /// Returns the index for these metrics, inserting a record only when no equal one exists.
    /// Non-finite literals, node-local `Length::Calc` handles, and allocation failures return `None`.
    pub fn intern(&mut self, metrics: TextMetrics) -> Option<u32> {
        self.intern_masked(metrics, LayoutNodeFlags::TYPOGRAPHY_OVERRIDES)
    }

    pub(crate) fn intern_masked(
        &mut self,
        metrics: TextMetrics,
        present: LayoutNodeFlags,
    ) -> Option<u32> {
        if !metrics.is_pool_valid() {
            return None;
        }
        let entry = (metrics, present);
        if let Some(index) = self.entries.iter().position(|existing| *existing == entry) {
            return Some(index as u32);
        }
        let index = u32::try_from(self.entries.len()).ok()?;
        self.entries.try_reserve(1).ok()?;
        self.entries.push(entry);
        Some(index)
    }

    /// Reads an interned metrics record by its pool index.
    pub fn get(&self, id: u32) -> Option<&TextMetrics> {
        self.entries.get(id as usize).map(|entry| &entry.0)
    }

    pub(crate) fn present(&self, id: u32) -> LayoutNodeFlags {
        self.entries
            .get(id as usize)
            .map_or_else(LayoutNodeFlags::empty, |entry| entry.1)
    }

    /// Interns the ten effective metrics and inherits the parent's ink unless color is overridden.
    pub fn inherit(
        &mut self,
        own: NodeTypographySlots,
        parent: NodeTypographySlots,
        overrides: LayoutNodeFlags,
    ) -> Option<NodeTypographySlots> {
        let own_metrics = *self.get(own.metrics_id)?;
        let parent_metrics = *self.get(parent.metrics_id)?;
        let metrics_id = self.intern(own_metrics.inherit(parent_metrics, overrides))?;
        let color_ink = if overrides.contains(LayoutNodeFlags::OVERRIDE_COLOR) {
            own.color_ink
        } else {
            parent.color_ink
        };
        Some(NodeTypographySlots {
            metrics_id,
            color_ink,
        })
    }
}

/// Identifies a resolved set of theme token tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemeContextId(pub u16);

/// Two-byte scope reference stored on lexical frames.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemeScopeId(pub u16);

/// Tokens and typography resolved at a lexical theme boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeScopeEntry {
    /// Token tables for schemas overridden by this scope.
    pub ctx: ThemeContextId,
    /// Lexically enclosing scope, if any.
    pub parent: Option<ThemeScopeId>,
    /// Exact override mask with one bit per token schema.
    pub overridden_schemas: [u64; 4],
    /// Typography captured at this boundary for resetting inheritance.
    pub theme_baseline: NodeTypographySlots,
    /// First intrusive subscriber for derived paint, gradients, or motion.
    pub paint_dynamic_subs: Option<NonZeroU32>,
}

impl ThemeScopeEntry {
    /// Tests the override bit for a token schema.
    pub const fn overrides_schema(&self, schema: TokenSchemaId) -> bool {
        schema.is_in(self.overridden_schemas)
    }

    /// Returns whether this scope masks every changed schema in its lexical parent.
    pub fn masks_all(&self, changed: &[u64; 4]) -> bool {
        self.overridden_schemas
            .iter()
            .zip(changed)
            .all(|(own, changed)| own & changed == *changed)
    }
}

/// Mount-owned lexical theme scopes, addressed through frames with zero per-node storage.
#[derive(Debug, Default)]
pub struct ThemeScopePool {
    entries: Vec<ThemeScopeSlot>,
    free: Option<ThemeScopeId>,
    free_count: usize,
}

#[derive(Debug)]
enum ThemeScopeSlot {
    Live {
        entry: ThemeScopeEntry,
        active_refs: u32,
    },
    Free(Option<ThemeScopeId>),
}

impl ThemeScopePool {
    pub(crate) fn reserve_replacement(
        &mut self,
        count: usize,
        released_host: impl Fn(ThemeScopeId) -> bool,
        released_refs: impl Fn(ThemeScopeId) -> u32,
    ) -> bool {
        const CAPACITY: usize = u16::MAX as usize + 1;
        let available = CAPACITY - self.entries.len() + self.free_count;
        let mut reclaimed = 0;
        if count > available {
            // Surviving holders keep their scopes and every parent scope live.
            let mut kept = vec![false; self.entries.len()];
            for (index, slot) in self.entries.iter().enumerate() {
                let ThemeScopeSlot::Live { active_refs, .. } = slot else {
                    continue;
                };
                let id = ThemeScopeId(index as u16);
                if released_host(id) && *active_refs <= released_refs(id) {
                    continue;
                }
                let mut current = Some(id);
                while let Some(id) = current {
                    let seen = &mut kept[usize::from(id.0)];
                    if core::mem::replace(seen, true) {
                        break;
                    }
                    current = self.get(id).and_then(|entry| entry.parent);
                }
            }
            reclaimed =
                self.entries.len() - self.free_count - kept.into_iter().filter(|v| *v).count();
        }
        count <= available + reclaimed
            && self
                .entries
                .try_reserve(count.saturating_sub(self.free_count + reclaimed))
                .is_ok()
    }

    /// Adds a scope with a live parent, or a root scope with no parent.
    /// Returns `None` on an unknown parent, index exhaustion, or allocation failure.
    pub fn insert(&mut self, entry: ThemeScopeEntry) -> Option<ThemeScopeId> {
        if entry
            .parent
            .is_some_and(|parent| self.get(parent).is_none())
        {
            return None;
        }
        if let Some(id) = self.free {
            let slot = self.entries.get_mut(usize::from(id.0))?;
            let ThemeScopeSlot::Free(next) = *slot else {
                return None;
            };
            self.free = next;
            self.free_count -= 1;
            *slot = ThemeScopeSlot::Live {
                entry,
                active_refs: 0,
            };
            return Some(id);
        }
        let id = ThemeScopeId(u16::try_from(self.entries.len()).ok()?);
        self.entries.try_reserve(1).ok()?;
        self.entries.push(ThemeScopeSlot::Live {
            entry,
            active_refs: 0,
        });
        Some(id)
    }

    /// Returns the live scope entry for an ID.
    pub fn get(&self, id: ThemeScopeId) -> Option<&ThemeScopeEntry> {
        match self.entries.get(usize::from(id.0))? {
            ThemeScopeSlot::Live { entry, .. } => Some(entry),
            ThemeScopeSlot::Free(_) => None,
        }
    }

    /// Increments the active holder reference count (e.g., for frames or exiting snapshots).
    /// Returns `false` if the scope is not live or its reference count would overflow.
    pub fn retain(&mut self, id: ThemeScopeId) -> bool {
        let Some(ThemeScopeSlot::Live { active_refs, .. }) =
            self.entries.get_mut(usize::from(id.0))
        else {
            return false;
        };
        let Some(next) = active_refs.checked_add(1) else {
            return false;
        };
        *active_refs = next;
        true
    }

    /// Decrements the active holder reference count. Returns `false` if the scope is not live or
    /// has no active holders.
    pub fn release(&mut self, id: ThemeScopeId) -> bool {
        let Some(ThemeScopeSlot::Live { active_refs, .. }) =
            self.entries.get_mut(usize::from(id.0))
        else {
            return false;
        };
        let Some(next) = active_refs.checked_sub(1) else {
            return false;
        };
        *active_refs = next;
        true
    }

    /// Updates the theme context in place and returns the previous context.
    pub fn switch_context(
        &mut self,
        id: ThemeScopeId,
        next: ThemeContextId,
    ) -> Option<ThemeContextId> {
        let ThemeScopeSlot::Live { entry, .. } = self.entries.get_mut(usize::from(id.0))? else {
            return None;
        };
        Some(core::mem::replace(&mut entry.ctx, next))
    }

    /// Stores the typography computed at the boundary after resolving its own style.
    pub fn set_baseline(&mut self, id: ThemeScopeId, baseline: NodeTypographySlots) {
        if let Some(ThemeScopeSlot::Live { entry, .. }) = self.entries.get_mut(usize::from(id.0)) {
            entry.theme_baseline = baseline;
        }
    }

    /// Resolves a schema against the nearest overriding scope or the root token tables.
    pub fn context_for_schema(
        &self,
        id: ThemeScopeId,
        schema: TokenSchemaId,
    ) -> Option<ThemeContextId> {
        Some(self.get(self.scope_for_schema(id, schema)?)?.ctx)
    }

    pub(crate) fn scope_for_schema(
        &self,
        mut id: ThemeScopeId,
        schema: TokenSchemaId,
    ) -> Option<ThemeScopeId> {
        loop {
            let entry = self.get(id)?;
            match entry.parent {
                Some(parent) if !entry.overrides_schema(schema) => id = parent,
                _ => return Some(id),
            }
        }
    }

    pub(crate) fn set_parent(&mut self, id: ThemeScopeId, parent: Option<ThemeScopeId>) -> bool {
        let mut ancestor = parent;
        while let Some(scope) = ancestor {
            if scope == id {
                return false;
            }
            let Some(entry) = self.get(scope) else {
                return false;
            };
            ancestor = entry.parent;
        }
        let Some(ThemeScopeSlot::Live { entry, .. }) = self.entries.get_mut(usize::from(id.0))
        else {
            return false;
        };
        entry.parent = parent;
        true
    }

    /// Reclaims a scope with no child scopes and zero active holder references (`retain`/`release`).
    /// A reclaimed ID may be reused by the next insertion.
    pub fn remove_leaf(&mut self, id: ThemeScopeId) -> Option<ThemeScopeEntry> {
        let (&entry, active_refs) = match self.entries.get(usize::from(id.0))? {
            ThemeScopeSlot::Live { entry, active_refs } => (entry, *active_refs),
            ThemeScopeSlot::Free(_) => return None,
        };
        if active_refs > 0 {
            return None;
        }
        if self.entries.iter().any(
            |slot| matches!(slot, ThemeScopeSlot::Live { entry, .. } if entry.parent == Some(id)),
        ) {
            return None;
        }
        *self.entries.get_mut(usize::from(id.0))? = ThemeScopeSlot::Free(self.free);
        self.free = Some(id);
        self.free_count += 1;
        Some(entry)
    }
}

/// Resolves a ROM node's local theme index in its component or repeated lexical body.
#[derive(Debug)]
pub struct LexicalScopeFrame {
    entry_theme_scope: ThemeScopeId,
    local_scopes: Box<[ThemeScopeId]>,
}

impl LexicalScopeFrame {
    /// Creates a frame for a body without local theme boundaries. This allocates no storage.
    pub fn new(entry_theme_scope: ThemeScopeId) -> Self {
        Self {
            entry_theme_scope,
            local_scopes: Box::default(),
        }
    }

    /// Creates a frame with at most 255 local scopes in ROM index order.
    pub fn with_local_scopes(
        entry_theme_scope: ThemeScopeId,
        local_scopes: Box<[ThemeScopeId]>,
    ) -> Option<Self> {
        (local_scopes.len() <= usize::from(u8::MAX)).then_some(Self {
            entry_theme_scope,
            local_scopes,
        })
    }

    /// Resolves index zero to the entry scope and positive indices to local slots.
    pub fn resolve(&self, local_theme_idx: u8) -> Option<ThemeScopeId> {
        match local_theme_idx.checked_sub(1) {
            None => Some(self.entry_theme_scope),
            Some(index) => self.local_scopes.get(usize::from(index)).copied(),
        }
    }
}

bitflags! {
    /// Packed layout, lexical theme, lifecycle, and typography flags for a layout node.
    #[repr(transparent)]
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
    pub struct LayoutNodeFlags: u32 {
        /// Inline progression starts at the right edge.
        const IS_RTL = 1 << 0;
        /// Node layout has a token-bound input.
        const USES_LAYOUT_TOKEN = 1 << 1;
        /// Sticky indication that the lexical subtree has used theme-bound geometry.
        const SUBTREE_USES_THEME_GEOM = 1 << 2;
        /// Node is presented at a portal host outside its lexical parent.
        const IS_PORTAL_ROOT = 1 << 3;
        /// Node belongs to a detached exit presentation.
        const IS_EXITING_SNAPSHOT = 1 << 4;
        /// Node establishes a new split scope and must synchronize its cache before a probe.
        const IS_SPLIT_SCOPE_ROOT = 1 << 5;
        /// Node is on a retained spine with a split lead descendant.
        const SUBTREE_HAS_SPLIT_LEAD = 1 << 6;
        /// Node sizes its inline axis from the active split scope.
        const IS_SPLIT_LEAD = 1 << 7;
        /// An effective layout child needs its split lead width before the parent solver runs.
        const HAS_DIRECT_SPLIT_LEAD = 1 << 8;
        /// Foreground ink is overridden here.
        const OVERRIDE_COLOR = 1 << 9;
        /// Font family is overridden here.
        const OVERRIDE_FONT_FAMILY = 1 << 10;
        /// Font size is overridden here.
        const OVERRIDE_FONT_SIZE = 1 << 11;
        /// Font weight is overridden here.
        const OVERRIDE_FONT_WEIGHT = 1 << 12;
        /// Line height is overridden here.
        const OVERRIDE_LINE_HEIGHT = 1 << 13;
        /// Text alignment is overridden here.
        const OVERRIDE_TEXT_ALIGN = 1 << 14;
        /// Font style is overridden here.
        const OVERRIDE_FONT_STYLE = 1 << 15;
        /// Numeric font feature selection is overridden here.
        const OVERRIDE_FONT_NUMERIC = 1 << 16;
        /// Letter spacing is overridden here.
        const OVERRIDE_LETTER_SPACING = 1 << 17;
        /// Text language is overridden here.
        const OVERRIDE_LANG = 1 << 18;
        /// Overflow wrapping is overridden here.
        const OVERRIDE_OVERFLOW_WRAP = 1 << 19;
    }
}

impl LayoutNodeFlags {
    pub(crate) const TYPOGRAPHY_OVERRIDES: Self = Self::from_bits_retain(((1 << 11) - 1) << 9);

    /// Marks theme-dependent geometry and returns whether the lexical parent still needs marking.
    pub fn mark_subtree_uses_theme_geom(&mut self) -> bool {
        let already_marked = self.contains(Self::SUBTREE_USES_THEME_GEOM);
        self.insert(Self::SUBTREE_USES_THEME_GEOM);
        !already_marked
    }
}
