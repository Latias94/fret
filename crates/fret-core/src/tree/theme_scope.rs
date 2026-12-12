use fret_render::Color;
use rustc_hash::FxHashMap;
use slotmap::{SlotMap, SparseSecondaryMap};

use crate::layout::{Length, ViewportMetrics};
use crate::runtime::{
    InkSlotId, LayoutNodeFlags as Flags, LexicalScopeFrame, MetricField, NodeTypographySlots,
    TextMetrics, TextMetricsPool, ThemeContextId, ThemeScopeEntry, ThemeScopeId, ThemeScopePool,
    TokenSchemaId, TokenSlotId,
};
use crate::text::{FontWeight, LineHeight, ResolvedTextStyle};
use crate::{DirtyFlags, NodeId, UiTree, UiValue};

pub use crate::runtime::{ThemeMetricValue, ThemeScopeDiff};

use super::{NodeLinks, slot_index, text_scratch::TextEffects};

type Token = (TokenSchemaId, TokenSlotId);

/// A preferred or limiting dimension read from a lexical theme token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThemeLayoutProperty {
    /// Preferred width.
    Width,
    /// Preferred height.
    Height,
    /// Minimum width.
    MinWidth,
    /// Minimum height.
    MinHeight,
    /// Maximum width.
    MaxWidth,
    /// Maximum height.
    MaxHeight,
}

#[derive(Debug, Default)]
struct ThemeGeometrySpines(Vec<u64>);

impl ThemeGeometrySpines {
    fn contains(&self, id: NodeId) -> bool {
        let index = slot_index(id);
        self.0
            .get(index / 64)
            .is_some_and(|word| word & (1 << (index % 64)) != 0)
    }

    fn insert(&mut self, id: NodeId) -> bool {
        let index = slot_index(id);
        let word = index / 64;
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        let mask = 1 << (index % 64);
        let previously_marked = self.0[word] & mask != 0;
        self.0[word] |= mask;
        !previously_marked
    }

    fn remove(&mut self, id: NodeId) {
        let index = slot_index(id);
        if let Some(word) = self.0.get_mut(index / 64) {
            *word &= !(1 << (index % 64));
        }
    }
}

impl ThemeLayoutProperty {
    const ALL: [Self; 6] = [
        Self::Width,
        Self::Height,
        Self::MinWidth,
        Self::MinHeight,
        Self::MaxWidth,
        Self::MaxHeight,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Width => "width",
            Self::Height => "height",
            Self::MinWidth => "min-width",
            Self::MinHeight => "min-height",
            Self::MaxWidth => "max-width",
            Self::MaxHeight => "max-height",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Typography {
    own: NodeTypographySlots,
    effective: NodeTypographySlots,
    reset: bool,
}

#[derive(Debug)]
struct FrozenTypography {
    slots: NodeTypographySlots,
    viewport: Option<ViewportMetrics>,
    tokens: [Option<ThemeMetricValue>; 10],
    foreground: Option<Color>,
    effects: TextEffects,
}

#[derive(Debug, Default)]
pub(crate) struct ThemeScopes {
    scopes: ThemeScopePool,
    anchors: SparseSecondaryMap<NodeId, ThemeScopeId>,
    hosts: FxHashMap<ThemeScopeId, NodeId>,
    metrics: TextMetricsPool,
    typography: SparseSecondaryMap<NodeId, Typography>,
    layout: SparseSecondaryMap<NodeId, [Option<(Token, Length)>; 6]>,
    geometry_spines: ThemeGeometrySpines,
    tokens: FxHashMap<(ThemeContextId, Token), ThemeMetricValue>,
    frozen: SparseSecondaryMap<NodeId, FrozenTypography>,
    fonts: FxHashMap<u32, smol_str::SmolStr>,
    locales: FxHashMap<u16, smol_str::SmolStr>,
    walk: Vec<(NodeId, usize)>,
    revisits: Vec<(NodeId, ThemeScopeId)>,
}

fn ancestry(links: &SlotMap<NodeId, NodeLinks>, id: NodeId) -> impl Iterator<Item = NodeId> {
    std::iter::successors(Some(id), |&id| links.get(id)?.parent)
}

impl ThemeScopes {
    fn scope(&self, id: NodeId, links: &SlotMap<NodeId, NodeLinks>) -> Option<ThemeScopeId> {
        (!self.anchors.is_empty()).then_some(())?;
        ancestry(links, id).find_map(|node| self.anchors.get(node).copied())
    }

    fn inherited(&self, id: NodeId, links: &SlotMap<NodeId, NodeLinks>) -> NodeTypographySlots {
        if self.typography.is_empty() {
            return NodeTypographySlots::default();
        }
        ancestry(links, id)
            .find_map(|node| self.typography.get(node).map(|entry| entry.effective))
            .unwrap_or_default()
    }

    fn projected(&self, id: NodeId, links: &SlotMap<NodeId, NodeLinks>) -> NodeTypographySlots {
        self.frozen
            .get(id)
            .map_or_else(|| self.inherited(id, links), |frozen| frozen.slots)
    }

    fn token(&self, scope: Option<ThemeScopeId>, token: Token) -> Option<ThemeMetricValue> {
        let context = scope
            .filter(|_| token.0.0 > 1)
            .and_then(|id| self.scopes.context_for_schema(id, token.0));
        context
            .and_then(|ctx| self.tokens.get(&(ctx, token)))
            .or_else(|| self.tokens.get(&(ThemeContextId(0), token)))
            .copied()
    }

    fn release_scope(&mut self, mut id: ThemeScopeId) {
        while !self.hosts.contains_key(&id) {
            let Some(parent) = self.scopes.remove_leaf(id).and_then(|entry| entry.parent) else {
                return;
            };
            id = parent;
        }
    }

    pub(crate) fn text_relative_lengths(
        &self,
        id: NodeId,
        links: &SlotMap<NodeId, NodeLinks>,
    ) -> [bool; 2] {
        let slots = self.inherited(id, links);
        let Some(metrics) = self.metrics.get(slots.metrics_id) else {
            return [false; 2];
        };
        let mut uses = [false; 2];
        for field in [metrics.font_size, metrics.letter_spacing] {
            match field {
                // Either kind of relative unit may appear after switching the context.
                MetricField::Token(..) => return [true; 2],
                MetricField::Literal(Length::Rem(_)) => uses[0] = true,
                MetricField::Literal(
                    Length::Vw(_) | Length::Vh(_) | Length::Vmin(_) | Length::Vmax(_),
                ) => {
                    uses[1] = true;
                }
                _ => {}
            }
        }
        uses
    }

    pub(crate) fn resolve_text_style<'a>(
        &'a self,
        id: NodeId,
        links: &SlotMap<NodeId, NodeLinks>,
        viewport: ViewportMetrics,
        mut style: ResolvedTextStyle<'a>,
    ) -> ResolvedTextStyle<'a> {
        let slots = self.projected(id, links);
        let Some(metrics) = self.metrics.get(slots.metrics_id) else {
            return style;
        };
        let present = self.metrics.present(slots.metrics_id);
        let scope = self.scope(id, links);
        let frozen = self.frozen.get(id);
        let viewport = frozen.and_then(|style| style.viewport).unwrap_or(viewport);
        macro_rules! field {
            ($name:ident, $flag:ident, $variant:ident, $index:literal) => {
                if present.contains(Flags::$flag) {
                    match metrics.$name {
                        MetricField::Literal(value) => Some(value),
                        MetricField::Token(schema, slot) => match frozen.map_or_else(
                            || self.token(scope, (schema, slot)),
                            |row| row.tokens[$index],
                        ) {
                            Some(ThemeMetricValue::$variant(value)) => Some(value),
                            _ => None,
                        },
                    }
                } else {
                    None
                }
            };
        }
        if let Some(family) = field!(font_family, OVERRIDE_FONT_FAMILY, FontFamily, 0)
            && let Some(name) = self.fonts.get(&family)
        {
            style.font_family = name;
        }
        if let Some(px) = field!(font_size, OVERRIDE_FONT_SIZE, Length, 1)
            .and_then(|length| text_length(length, viewport))
        {
            style.font_size = px.max(1.0);
        }
        if let Some(weight) = field!(font_weight, OVERRIDE_FONT_WEIGHT, Number, 2) {
            style.font_weight = FontWeight::new(weight);
        }
        if let Some(height) = field!(line_height, OVERRIDE_LINE_HEIGHT, Number, 3) {
            style.line_height = LineHeight::FontSizeRelative(height.max(0.0));
        }
        if let Some(align) = field!(text_align, OVERRIDE_TEXT_ALIGN, Alignment, 4) {
            style.alignment = align;
        }
        if let Some(slant) = field!(font_style, OVERRIDE_FONT_STYLE, FontStyle, 5) {
            style.font_style = slant;
        }
        if let Some(tabular) = field!(font_numeric, OVERRIDE_FONT_NUMERIC, Bool, 6) {
            style.tabular_nums = tabular;
        }
        if let Some(px) = field!(letter_spacing, OVERRIDE_LETTER_SPACING, Length, 7)
            .and_then(|length| text_length(length, viewport))
        {
            style.letter_spacing = px;
        }
        if let Some(locale) = field!(lang, OVERRIDE_LANG, Locale, 8) {
            style.locale = locale.and_then(|locale| self.locales.get(&locale));
        }
        if let Some(wrap) = field!(overflow_wrap, OVERRIDE_OVERFLOW_WRAP, OverflowWrap, 9) {
            style.overflow_wrap = wrap;
        }
        style
    }
}

fn text_length(length: Length, viewport: ViewportMetrics) -> Option<f32> {
    let [width, height] = viewport.size;
    let px = match length {
        Length::Px(px) => px,
        Length::Rem(rem) => viewport.root_font_size * rem,
        Length::Vw(part) => width * (part / 100.0),
        Length::Vh(part) => height * (part / 100.0),
        Length::Vmin(part) => width.min(height) * (part / 100.0),
        Length::Vmax(part) => width.max(height) * (part / 100.0),
        _ => return None,
    };
    px.is_finite().then_some(px)
}

impl UiTree {
    /// Returns the winning font size with its authored unit, after typography inheritance
    /// and lexical theme resolution.
    pub fn effective_font_size(&self, id: NodeId) -> Option<Length> {
        let scopes = &self.theme_scopes;
        let slots = scopes.projected(id, &self.links);
        let length = scopes.metrics.get(slots.metrics_id).and_then(|metrics| {
            scopes
                .metrics
                .present(slots.metrics_id)
                .contains(Flags::OVERRIDE_FONT_SIZE)
                .then_some(())?;
            match metrics.font_size {
                MetricField::Literal(size) => Some(size),
                MetricField::Token(schema, slot) => match scopes.frozen.get(id).map_or_else(
                    || scopes.token(scopes.scope(id, &self.links), (schema, slot)),
                    |row| row.tokens[1],
                ) {
                    Some(ThemeMetricValue::Length(size)) => Some(size),
                    _ => None,
                },
            }
        });
        length.or_else(|| self.text_style(id).map(|style| style.font_size))
    }

    /// Returns the winning font family stack after typography inheritance and lexical theme
    /// resolution.
    pub fn effective_font_family(&self, id: NodeId) -> Option<&str> {
        let scopes = &self.theme_scopes;
        let slots = scopes.projected(id, &self.links);
        let family = scopes.metrics.get(slots.metrics_id).and_then(|metrics| {
            scopes
                .metrics
                .present(slots.metrics_id)
                .contains(Flags::OVERRIDE_FONT_FAMILY)
                .then_some(())?;
            let font_id = match metrics.font_family {
                MetricField::Literal(font_id) => font_id,
                MetricField::Token(schema, slot) => match scopes.frozen.get(id).map_or_else(
                    || scopes.token(scopes.scope(id, &self.links), (schema, slot)),
                    |row| row.tokens[0],
                ) {
                    Some(ThemeMetricValue::FontFamily(font_id)) => font_id,
                    _ => return None,
                },
            };
            scopes.fonts.get(&font_id).map(smol_str::SmolStr::as_str)
        });
        family.or_else(|| self.text_style(id).map(|style| style.font_family.as_str()))
    }

    /// Reserves room for new lexical scopes, including slots released by retiring nodes.
    /// A scope borrowed by a survivor remains charged until its last holder leaves.
    pub fn reserve_theme_scope_replacement(
        &mut self,
        count: usize,
        retires: impl Fn(NodeId) -> bool,
    ) -> bool {
        let theme = &mut self.theme_scopes;
        let mut released_refs = FxHashMap::<ThemeScopeId, u32>::default();
        for (node, &scope) in &theme.anchors {
            if theme.hosts.get(&scope) != Some(&node) && retires(node) {
                *released_refs.entry(scope).or_default() += 1;
            }
        }
        theme.scopes.reserve_replacement(
            count,
            |scope| theme.hosts.get(&scope).is_some_and(|&node| retires(node)),
            |scope| released_refs.get(&scope).copied().unwrap_or_default(),
        )
    }

    /// Installs a theme boundary under the nearest enclosing lexical scope.
    /// The host supplies the already composed token table and its exact override mask.
    pub fn mount_theme_scope(
        &mut self,
        root: NodeId,
        context: ThemeContextId,
        overridden_schemas: [u64; 4],
    ) -> Option<ThemeScopeId> {
        self.kind(root)?;
        if self.theme_scopes.anchors.contains_key(root)
            || self.is_exiting_snapshot(root)
            || overridden_schemas[0] & 3 != 0
        {
            return None;
        }
        let parent = self
            .parent(root)
            .and_then(|node| self.node_theme_scope(node));
        let id = self.theme_scopes.scopes.insert(ThemeScopeEntry {
            ctx: context,
            parent,
            overridden_schemas,
            theme_baseline: self.theme_scopes.inherited(root, &self.links),
            paint_dynamic_subs: None,
        })?;
        self.theme_scopes.hosts.insert(id, root);
        self.theme_scopes.anchors.insert(root, id);
        self.reserve_theme_anchor_walk();
        self.refresh_theme_subtree_if_used(root);
        Some(id)
    }

    /// Removes a lexical theme boundary while preserving its node and typography.
    pub fn unmount_theme_scope(&mut self, root: NodeId) -> bool {
        let theme = &mut self.theme_scopes;
        let Some(scope) = theme.anchors.get(root).copied() else {
            return false;
        };
        if theme.hosts.get(&scope) != Some(&root) || self.is_exiting_snapshot(root) {
            return false;
        }
        let theme = &mut self.theme_scopes;
        theme.anchors.remove(root);
        theme.hosts.remove(&scope);
        theme.release_scope(scope);
        self.refresh_theme_subtree(root);
        true
    }

    /// Applies a component or repeated body's ROM theme index at a lexical subtree entry.
    /// The resolved scope remains live while the entry exists, including during exit.
    /// The frame is valid within the mount that assigned its scope IDs.
    pub fn bind_node_theme_frame(
        &mut self,
        root: NodeId,
        frame: &LexicalScopeFrame,
        local_theme_idx: u8,
    ) -> bool {
        let Some(scope) = frame.resolve(local_theme_idx) else {
            return false;
        };
        if !self.links.contains_key(root) || self.is_exiting_snapshot(root) {
            return false;
        }
        let previous = self.theme_scopes.anchors.get(root).copied();
        if previous == Some(scope)
            || previous.is_some_and(|id| self.theme_scopes.hosts.get(&id) == Some(&root))
            || !self.theme_scopes.scopes.retain(scope)
        {
            return false;
        }
        self.theme_scopes.anchors.insert(root, scope);
        self.reserve_theme_anchor_walk();
        if let Some(previous) = previous {
            self.theme_scopes.scopes.release(previous);
            self.theme_scopes.release_scope(previous);
        }
        self.refresh_theme_subtree_if_used(root);
        true
    }

    fn reserve_theme_anchor_walk(&mut self) {
        self.theme_scopes
            .revisits
            .reserve(self.theme_scopes.anchors.len());
    }

    /// Resolves the nearest active theme scope through lexical ancestry.
    pub fn node_theme_scope(&self, node: NodeId) -> Option<ThemeScopeId> {
        self.theme_scopes.scope(node, &self.links)
    }

    /// Returns the active lexical context for template paint at this node.
    pub fn node_theme_context(&self, node: NodeId) -> Option<ThemeContextId> {
        Some(
            self.theme_scopes
                .scopes
                .get(self.node_theme_scope(node)?)?
                .ctx,
        )
    }

    /// Resolves a token schema through nested lexical theme overrides.
    pub fn node_theme_context_for_schema(
        &self,
        node: NodeId,
        schema: TokenSchemaId,
    ) -> Option<ThemeContextId> {
        if schema.0 <= 1 {
            return None;
        }
        self.theme_scopes
            .scopes
            .context_for_schema(self.node_theme_scope(node)?, schema)
    }

    /// Installs a typed token value in a host-supplied context. Publish table edits by switching
    /// the affected scopes to a new context with the corresponding diff.
    pub fn set_theme_metric_token(
        &mut self,
        context: ThemeContextId,
        schema: TokenSchemaId,
        slot: TokenSlotId,
        value: ThemeMetricValue,
    ) -> bool {
        let valid = match value {
            ThemeMetricValue::Length(length) => {
                text_length(length, ViewportMetrics::new([1.0; 2])).is_some()
            }
            ThemeMetricValue::Number(value) => value.is_finite(),
            ThemeMetricValue::FontStyle(crate::text::FontStyle::Oblique(Some(angle))) => {
                angle.is_finite()
            }
            _ => true,
        };
        if !valid || schema.0 <= 1 && context != ThemeContextId(0) {
            return false;
        }
        let key = (context, (schema, slot));
        if self.theme_scopes.tokens.get(&key) == Some(&value) {
            return false;
        }
        self.theme_scopes.tokens.insert(key, value);
        self.invalidate_global_paint();
        true
    }

    /// Installs the family name for a compiled font index. Register families before mounting text.
    pub fn register_theme_font_family(&mut self, id: u32, family: impl Into<smol_str::SmolStr>) {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.theme_scopes.fonts.entry(id)
        {
            entry.insert(family.into());
            self.invalidate_global_paint();
        }
    }

    /// Installs a language tag for a compiled locale index. Register languages before mounting text.
    pub fn register_theme_locale(&mut self, id: u16, locale: impl Into<smol_str::SmolStr>) {
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.theme_scopes.locales.entry(id)
        {
            entry.insert(locale.into());
            self.invalidate_global_paint();
        }
    }

    /// Returns a tree-local font family ID, reusing registrations for the same name.
    pub fn intern_theme_font_family(&mut self, name: &str) -> Option<u32> {
        let families = &mut self.theme_scopes.fonts;
        if let Some((&id, _)) = families
            .iter()
            .find(|(_, existing)| existing.as_str() == name)
        {
            return Some(id);
        }
        let id = families.keys().copied().max().unwrap_or(0).checked_add(1)?;
        families.insert(id, name.into());
        self.invalidate_global_paint();
        Some(id)
    }

    /// Returns a tree-local locale ID, reusing registrations for the same language.
    pub fn intern_theme_locale(&mut self, name: &str) -> Option<u16> {
        let locales = &mut self.theme_scopes.locales;
        if let Some((&id, _)) = locales
            .iter()
            .find(|(_, existing)| existing.as_str() == name)
        {
            return Some(id);
        }
        let id = locales.keys().copied().max().unwrap_or(0).checked_add(1)?;
        locales.insert(id, name.into());
        self.invalidate_global_paint();
        Some(id)
    }

    /// Sets the eleven inheritable fields selected by `overrides` at a lexical node.
    /// The foreground slot can refer to a static, token, or dynamic ink.
    pub fn set_node_typography(
        &mut self,
        id: NodeId,
        metrics: TextMetrics,
        ink: InkSlotId,
        overrides: Flags,
    ) -> bool {
        if !self.links.contains_key(id) || self.is_exiting_snapshot(id) {
            return false;
        }
        let overrides = overrides & Flags::TYPOGRAPHY_OVERRIDES;
        if overrides.is_empty() && !self.theme_scopes.typography.contains_key(id) {
            return false;
        }
        let pool = &mut self.theme_scopes.metrics;
        if pool
            .intern_masked(TextMetrics::default(), Flags::empty())
            .is_none()
        {
            return false;
        }
        let metrics = metrics.inherit(TextMetrics::default(), overrides);
        let Some(metrics_id) = pool.intern_masked(metrics, overrides) else {
            return false;
        };
        let color_ink = if overrides.contains(Flags::OVERRIDE_COLOR) {
            ink
        } else {
            InkSlotId::default()
        };
        let next = NodeTypographySlots {
            metrics_id,
            color_ink,
        };
        let Some(entry) = self.theme_scopes.typography.entry(id) else {
            return false;
        };
        let entry = entry.or_default();
        if entry.own == next {
            return false;
        }
        let previous = entry.own.color_ink;
        entry.own = next;
        if overrides.is_empty() && !entry.reset {
            self.theme_scopes.typography.remove(id);
        }
        if previous != color_ink {
            self.release_projected_foreground(id, previous);
        }
        self.refresh_theme_subtree(id);
        true
    }

    /// Projects evaluated typography. An authored foreground follows the node's
    /// current visual color, including motion samples, through a retained dynamic ink.
    pub fn project_node_typography(
        &mut self,
        id: NodeId,
        metrics: TextMetrics,
        overrides: Flags,
    ) -> bool {
        if !self.links.contains_key(id) || self.is_exiting_snapshot(id) {
            return false;
        }
        let previous = self
            .theme_scopes
            .typography
            .get(id)
            .map_or(InkSlotId::default(), |entry| entry.own.color_ink);
        let ink = if overrides.contains(Flags::OVERRIDE_COLOR) {
            let Some(ink) = self.projected_foreground_ink(id, previous) else {
                return false;
            };
            ink
        } else {
            InkSlotId::default()
        };
        let changed = self.set_node_typography(id, metrics, ink, overrides);
        if !changed
            && self
                .theme_scopes
                .typography
                .get(id)
                .is_none_or(|entry| entry.own.color_ink != ink)
        {
            self.release_projected_foreground(id, ink);
        }
        changed
    }

    pub(super) fn ensure_projected_foreground_color(&mut self, id: NodeId) {
        if !self.links.contains_key(id) || self.is_exiting_snapshot(id) {
            return;
        }
        let Some(ink) = self.node_typography_ink(id) else {
            return;
        };
        if self.owns_projected_foreground(id, ink) {
            return;
        }
        let (metrics, overrides) = self.theme_scopes.typography.get(id).map_or(
            (TextMetrics::default(), Flags::empty()),
            |entry| {
                let id = entry.own.metrics_id;
                (
                    self.theme_scopes
                        .metrics
                        .get(id)
                        .copied()
                        .unwrap_or_default(),
                    self.theme_scopes.metrics.present(id),
                )
            },
        );
        let _ = self.project_node_typography(id, metrics, overrides | Flags::OVERRIDE_COLOR);
    }

    pub(crate) fn invalidate_projected_foreground(&mut self, id: NodeId) {
        if self
            .theme_scopes
            .typography
            .get(id)
            .is_some_and(|entry| self.owns_projected_foreground(id, entry.own.color_ink))
        {
            self.invalidate_global_paint();
        }
    }

    /// Resets inheritance to the active theme host's typography, before applying this node's overrides.
    pub fn set_node_typography_reset(&mut self, id: NodeId, reset: bool) -> bool {
        if !self.links.contains_key(id) || self.is_exiting_snapshot(id) {
            return false;
        }
        if !reset && !self.theme_scopes.typography.contains_key(id) {
            return false;
        }
        let Some(entry) = self.theme_scopes.typography.entry(id) else {
            return false;
        };
        let entry = entry.or_default();
        if entry.reset == reset {
            return false;
        }
        entry.reset = reset;
        if !reset && entry.own == NodeTypographySlots::default() {
            self.theme_scopes.typography.remove(id);
        }
        self.refresh_theme_subtree(id);
        true
    }

    /// Returns the inherited foreground ink for a node that uses scoped typography.
    pub fn node_typography_ink(&self, id: NodeId) -> Option<InkSlotId> {
        let slots = self.theme_scopes.projected(id, &self.links);
        self.theme_scopes
            .metrics
            .present(slots.metrics_id)
            .contains(Flags::OVERRIDE_COLOR)
            .then_some(slots.color_ink)
    }

    /// Resolves the inherited foreground ink and its presentation fallback.
    pub fn node_foreground(&self, id: NodeId) -> Color {
        let fallback = self.styles.visual[id].text_color;
        if let Some(frozen) = self.theme_scopes.frozen.get(id) {
            return frozen.foreground.unwrap_or(fallback);
        }
        self.node_typography_ink(id)
            .and_then(|ink| self.resolve_ink(id, ink))
            .unwrap_or(fallback)
    }

    pub(crate) fn text_effects(&self, id: NodeId) -> TextEffects {
        self.theme_scopes.frozen.get(id).map_or_else(
            || self.resolve_leaf_text_effects(id),
            |frozen| frozen.effects,
        )
    }

    /// Binds a preferred or limiting dimension to a typed length token.
    /// `None` removes the binding and restores the original authored length.
    pub fn bind_node_layout_token(
        &mut self,
        id: NodeId,
        property: ThemeLayoutProperty,
        token: Option<(TokenSchemaId, TokenSlotId)>,
    ) -> bool {
        if !self.links.contains_key(id) || self.is_exiting_snapshot(id) {
            return false;
        }
        let index = property as usize;
        let old = self.theme_scopes.layout.get(id).and_then(|row| row[index]);
        if old.map(|(token, _)| token) == token {
            return false;
        }
        let fallback = old.map_or_else(
            || {
                let row = &self.styles.layout[id];
                match property {
                    ThemeLayoutProperty::Width => row.width,
                    ThemeLayoutProperty::Height => row.height,
                    ThemeLayoutProperty::MinWidth => row.min_width,
                    ThemeLayoutProperty::MinHeight => row.min_height,
                    ThemeLayoutProperty::MaxWidth => row.max_width,
                    ThemeLayoutProperty::MaxHeight => row.max_height,
                }
            },
            |(_, length)| length,
        );
        if let Some(token) = token {
            let Some(entry) = self.theme_scopes.layout.entry(id) else {
                return false;
            };
            entry.or_default()[index] = Some((token, fallback));
            self.mark_theme_geometry_spine(id);
            self.project_layout_token(id, property, token, fallback);
        } else if let Some(row) = self.theme_scopes.layout.get_mut(id) {
            row[index] = None;
            if row.iter().all(Option::is_none) {
                self.theme_scopes.layout.remove(id);
            }
            let _ = self.apply_property(id, property.name(), &UiValue::Length(fallback));
        }
        true
    }

    fn project_layout_token(
        &mut self,
        id: NodeId,
        property: ThemeLayoutProperty,
        token: Token,
        fallback: Length,
    ) {
        let value = match self.theme_scopes.token(self.node_theme_scope(id), token) {
            Some(ThemeMetricValue::Length(length)) => length,
            _ => fallback,
        };
        let _ = self.apply_property(id, property.name(), &UiValue::Length(value));
    }

    fn mark_theme_geometry_spine(&mut self, mut id: NodeId) {
        while self.theme_scopes.geometry_spines.insert(id) {
            let Some(parent) = self.parent(id) else {
                break;
            };
            id = parent;
        }
    }

    /// Packed theme, typography, layout, and exit flags for a retained node.
    pub fn node_layout_flags(&self, id: NodeId) -> Flags {
        if !self.links.contains_key(id) {
            return Flags::empty();
        }
        let mut flags = self.layout_split_flags(id);
        flags.set(Flags::IS_RTL, self.layout.direction(id).is_rtl());
        flags.set(Flags::IS_PORTAL_ROOT, self.portal_parent(id).is_some());
        flags.set(Flags::IS_EXITING_SNAPSHOT, self.is_exiting_snapshot(id));
        flags.set(
            Flags::USES_LAYOUT_TOKEN,
            self.theme_scopes.layout.contains_key(id),
        );
        flags.set(
            Flags::SUBTREE_USES_THEME_GEOM,
            self.theme_scopes.geometry_spines.contains(id),
        );
        if let Some(entry) = self.theme_scopes.typography.get(id) {
            flags |= self.theme_scopes.metrics.present(entry.own.metrics_id);
        }
        flags
    }

    /// Switches a scope in place. Paint is resolved lazily and geometry follows lexical dependents.
    pub fn switch_theme_scope(
        &mut self,
        scope: ThemeScopeId,
        next: ThemeContextId,
        diff: ThemeScopeDiff,
    ) -> bool {
        let Some(entry) = self.theme_scopes.scopes.get(scope) else {
            return false;
        };
        if entry.ctx == next
            || self
                .theme_scopes
                .hosts
                .get(&scope)
                .is_some_and(|&root| self.is_exiting_snapshot(root))
        {
            return false;
        }
        let _ = self.theme_scopes.scopes.switch_context(scope, next);
        self.invalidate_global_paint();
        if diff.paint {
            self.dirty_visuals = true;
            self.layout.dirty_all_surfaces();
        }
        if diff.has_geometry() {
            // Frame entries can live in disjoint lexical branches. Each walk stops at the next
            // explicit frame entry and lets that entry resolve its own exact schema precedence.
            let mut anchors = std::mem::take(&mut self.theme_scopes.revisits);
            anchors.extend(
                self.theme_scopes
                    .anchors
                    .iter()
                    .map(|(root, &scope)| (root, scope)),
            );
            for (root, bound) in anchors.drain(..) {
                let mut applicable = diff;
                let mut current = Some(bound);
                while let Some(id) = current.filter(|&id| id != scope) {
                    let Some(entry) = self.theme_scopes.scopes.get(id) else {
                        break;
                    };
                    applicable.exclude_schemas(entry.overridden_schemas);
                    current = entry.parent;
                }
                if current == Some(scope) && applicable.has_geometry() {
                    self.walk_theme_subtree(root, |tree, id| {
                        if id != root && tree.theme_scopes.anchors.contains_key(id)
                            || !tree.theme_scopes.geometry_spines.contains(id)
                            || tree.is_exiting_snapshot(id)
                        {
                            return false;
                        }
                        tree.refresh_theme_geometry(id, Some(applicable));
                        true
                    });
                }
            }
            self.theme_scopes.revisits = anchors;
        }
        true
    }

    fn refresh_theme_geometry(&mut self, id: NodeId, diff: Option<ThemeScopeDiff>) {
        if let Some(row) = self.theme_scopes.layout.get(id).copied() {
            for (property, entry) in ThemeLayoutProperty::ALL.into_iter().zip(row) {
                if let Some((token, fallback)) =
                    entry.filter(|(token, _)| diff.is_none_or(|diff| token.0.is_in(diff.layout)))
                {
                    self.project_layout_token(id, property, token, fallback);
                }
            }
        }
        if self.kinds.text_content(id).is_some() {
            let slots = self.theme_scopes.inherited(id, &self.links);
            let metrics = self
                .theme_scopes
                .metrics
                .get(slots.metrics_id)
                .copied()
                .unwrap_or_default();
            if diff.is_none_or(|diff| metrics.depends_on(diff.metrics)) {
                if let Some(edit) = self.text_edits.get_mut(id) {
                    edit.invalidate_geometry();
                }
                self.mark_dirty(
                    id,
                    DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y,
                );
            }
        }
    }

    fn walk_theme_subtree(
        &mut self,
        root: NodeId,
        mut enter: impl FnMut(&mut Self, NodeId) -> bool,
    ) {
        if !enter(self, root) {
            return;
        }
        let mut stack = std::mem::take(&mut self.theme_scopes.walk);
        stack.push((root, 0));
        while let Some((node, child)) = stack.last_mut() {
            if let Some(&id) = self.children(*node).get(*child) {
                *child += 1;
                if enter(self, id) {
                    stack.push((id, 0));
                }
            } else {
                stack.pop();
            }
        }
        self.theme_scopes.walk = stack;
    }

    pub(super) fn refresh_theme_subtree_if_used(&mut self, root: NodeId) {
        let theme = &self.theme_scopes;
        if theme.anchors.is_empty() && theme.typography.is_empty() && theme.layout.is_empty() {
            return;
        }
        self.refresh_theme_subtree(root);
    }

    fn refresh_theme_subtree(&mut self, root: NodeId) {
        if self.theme_scopes.geometry_spines.contains(root)
            && let Some(parent) = self.parent(root)
        {
            self.mark_theme_geometry_spine(parent);
        }
        self.walk_theme_subtree(root, |tree, id| {
            if tree.is_exiting_snapshot(id) {
                return false;
            }
            tree.refresh_typography_node(id);
            tree.refresh_theme_geometry(id, None);
            true
        });
        self.dirty_visuals = true;
        self.layout.dirty_all_surfaces();
        self.invalidate_global_paint();
    }

    pub(super) fn refresh_typography_node(&mut self, id: NodeId) {
        if self.theme_scopes.typography.is_empty() && self.theme_scopes.hosts.is_empty() {
            return;
        }
        let parent = self.parent(id);
        let inherited = parent.map_or_else(NodeTypographySlots::default, |parent| {
            self.theme_scopes.inherited(parent, &self.links)
        });
        let anchor = self.theme_scopes.anchors.get(id).copied();
        let host = anchor.filter(|scope| self.theme_scopes.hosts.get(scope) == Some(&id));
        let parent_scope = parent.and_then(|parent| self.node_theme_scope(parent));
        let theme = &mut self.theme_scopes;
        if let Some(host) = host {
            theme.scopes.set_parent(host, parent_scope);
        }
        let mut effective = inherited;
        if theme.typography.get(id).is_some_and(|entry| entry.reset) && host.is_none() {
            let root = ancestry(&self.links, id).last().unwrap_or(id);
            effective = anchor
                .or(parent_scope)
                .and_then(|scope| theme.scopes.get(scope))
                .map(|scope| scope.theme_baseline)
                .or_else(|| {
                    (root != id)
                        .then(|| theme.typography.get(root).map(|root| root.effective))
                        .flatten()
                })
                .unwrap_or_default();
        }
        if let Some(entry) = theme.typography.get_mut(id) {
            let overrides = theme.metrics.present(entry.own.metrics_id);
            if let Some(own) = theme.metrics.get(entry.own.metrics_id).copied() {
                let metrics = own.inherit(
                    theme
                        .metrics
                        .get(effective.metrics_id)
                        .copied()
                        .unwrap_or_default(),
                    overrides,
                );
                let present = theme.metrics.present(effective.metrics_id) | overrides;
                if let Some(metrics_id) = theme.metrics.intern_masked(metrics, present) {
                    effective.metrics_id = metrics_id;
                }
                if overrides.contains(Flags::OVERRIDE_COLOR) {
                    effective.color_ink = entry.own.color_ink;
                }
            }
            entry.effective = effective;
        }
        if let Some(host) = host {
            theme.scopes.set_baseline(host, effective);
        }
        if theme
            .metrics
            .get(effective.metrics_id)
            .is_some_and(|metrics| metrics.depends_on([u64::MAX; 4]))
        {
            self.mark_theme_geometry_spine(id);
        }
    }

    pub(super) fn remove_node_theme(&mut self, id: NodeId) {
        if let Some(entry) = self.theme_scopes.typography.get(id) {
            self.release_projected_foreground(id, entry.own.color_ink);
        }
        let theme = &mut self.theme_scopes;
        theme.typography.remove(id);
        theme.layout.remove(id);
        theme.frozen.remove(id);
        theme.geometry_spines.remove(id);
        if let Some(scope) = theme.anchors.remove(id) {
            if theme.hosts.get(&scope) == Some(&id) {
                theme.hosts.remove(&scope);
            } else {
                theme.scopes.release(scope);
            }
            theme.release_scope(scope);
        }
    }

    pub(super) fn freeze_typography_for_exit(&mut self, id: NodeId) {
        if self.theme_scopes.frozen.contains_key(id) {
            return;
        }
        let slots = self.theme_scopes.inherited(id, &self.links);
        let present = self.theme_scopes.metrics.present(slots.metrics_id);
        let effects = self.resolve_leaf_text_effects(id);
        if present.is_empty() && effects.is_empty() {
            return;
        }
        let metrics = self
            .theme_scopes
            .metrics
            .get(slots.metrics_id)
            .copied()
            .unwrap_or_default();
        let scope = self.node_theme_scope(id);
        macro_rules! freeze {
            ($($field:ident),+ $(,)?) => {[$(match metrics.$field {
                MetricField::Token(schema, slot) => self.theme_scopes.token(scope, (schema, slot)),
                MetricField::Literal(_) => None,
            }),+]};
        }
        let tokens = freeze!(
            font_family,
            font_size,
            font_weight,
            line_height,
            text_align,
            font_style,
            font_numeric,
            letter_spacing,
            lang,
            overflow_wrap
        );
        let viewport = self.layout_view(id);
        let foreground = present
            .contains(Flags::OVERRIDE_COLOR)
            .then(|| self.node_foreground(id));
        self.theme_scopes.frozen.insert(
            id,
            FrozenTypography {
                slots,
                viewport,
                tokens,
                foreground,
                effects,
            },
        );
    }

    pub(super) fn thaw_typography_for_exit(&mut self, id: NodeId) {
        self.theme_scopes.frozen.remove(id);
    }
}
