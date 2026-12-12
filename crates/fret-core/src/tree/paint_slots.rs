use std::mem;

use fret_render::{
    BgImagePayloadIndex, BgImageRomTemplate, Color, DrawList, GpuBgImagePayload,
    GpuGradientPayload, GradientPayloadIndex, GradientRomTemplate, MAX_GRADIENT_STOPS, PaintInkRef,
    PaintTemplateId, PaintThemeContextId,
};
use rustc_hash::FxHashMap;

use crate::{
    DirtyFlags, NodeId, UiTree,
    runtime::{InkSlotId, ThemeContextId},
};

/// References to ROM paint templates. Both layers use the node's lexical theme context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThemedBackground {
    /// Optional gradient in place of the solid fill.
    pub gradient: Option<PaintTemplateId>,
    /// Optional decorative image between the fill and border.
    pub image: Option<PaintTemplateId>,
}

#[derive(Debug)]
struct Versioned<T> {
    template: T,
    revision: u64,
}

#[derive(Debug, Default)]
pub(super) struct PaintSlots {
    gradients: FxHashMap<PaintTemplateId, Versioned<GradientRomTemplate>>,
    images: FxHashMap<PaintTemplateId, Versioned<BgImageRomTemplate>>,
    inks: FxHashMap<(Option<ThemeContextId>, PaintInkRef), Color>,
    projected_foregrounds: FxHashMap<InkSlotId, NodeId>,
    base_revision: u64,
    theme_revisions: FxHashMap<ThemeContextId, u64>,
}

impl PaintSlots {
    fn ink_revision(&self, contexts: impl IntoIterator<Item = Option<ThemeContextId>>) -> u64 {
        contexts
            .into_iter()
            .flatten()
            .filter_map(|context| self.theme_revisions.get(&context).copied())
            .fold(self.base_revision, u64::max)
    }
}

#[derive(Debug, Default)]
pub(super) struct FrozenBackground {
    gradient: Option<GpuGradientPayload>,
    image: Option<GpuBgImagePayload>,
}

impl UiTree {
    pub(super) fn projected_foreground_ink(
        &mut self,
        node: NodeId,
        current: InkSlotId,
    ) -> Option<InkSlotId> {
        let paint = &mut self.paint_slots;
        if paint.projected_foregrounds.get(&current) == Some(&node) {
            return Some(current);
        }
        let mut index = 0x3fff_ffffu32.checked_sub(u32::try_from(super::slot_index(node)).ok()?)?;
        loop {
            let ink = InkSlotId::from_dynamic_slot(index);
            if !paint.projected_foregrounds.contains_key(&ink)
                && !paint.inks.contains_key(&(None, PaintInkRef(ink.0)))
            {
                paint.projected_foregrounds.insert(ink, node);
                return Some(ink);
            }
            index = index.checked_sub(1)?;
        }
    }

    pub(super) fn owns_projected_foreground(&self, node: NodeId, ink: InkSlotId) -> bool {
        self.paint_slots.projected_foregrounds.get(&ink) == Some(&node)
    }

    pub(super) fn release_projected_foreground(&mut self, node: NodeId, ink: InkSlotId) {
        if self.paint_slots.projected_foregrounds.get(&ink) == Some(&node) {
            self.paint_slots.projected_foregrounds.remove(&ink);
            self.invalidate_global_paint();
        }
    }

    /// Registers or hot-reloads a ROM gradient template within this tree.
    pub fn set_gradient_template(&mut self, id: PaintTemplateId, template: GradientRomTemplate) {
        if self
            .paint_slots
            .gradients
            .get(&id)
            .is_some_and(|entry| entry.template == template)
        {
            return;
        }
        self.paint_slots.gradients.insert(
            id,
            Versioned {
                template,
                revision: super::next_identity(),
            },
        );
        self.dirty_themed_backgrounds(|_, _, background| background.gradient == Some(id));
    }

    /// Registers or hot-reloads a ROM background image template within this tree.
    pub fn set_bg_image_template(&mut self, id: PaintTemplateId, template: BgImageRomTemplate) {
        if self
            .paint_slots
            .images
            .get(&id)
            .is_some_and(|entry| entry.template == template)
        {
            return;
        }
        self.paint_slots.images.insert(
            id,
            Versioned {
                template,
                revision: super::next_identity(),
            },
        );
        self.dirty_themed_backgrounds(|_, _, background| background.image == Some(id));
    }

    /// Sets a straight linear paint ink shared by all themes or overridden in one context.
    /// Missing ink resolves to transparent.
    pub fn set_themed_paint_ink(
        &mut self,
        theme: Option<ThemeContextId>,
        ink: PaintInkRef,
        color: Color,
    ) {
        let key = (theme, ink);
        if self.paint_slots.inks.get(&key) == Some(&color) {
            return;
        }
        self.paint_slots.inks.insert(key, color);
        self.invalidate_themed_paint_inks(theme);
    }

    /// Binds the optional paint layers. The image has no intrinsic layout size.
    pub fn set_node_themed_background(&mut self, id: NodeId, background: ThemedBackground) -> bool {
        if self.kind(id).is_none() || self.is_exiting_snapshot(id) {
            return false;
        }
        let changed = super::update_sparse(
            &mut self.themed_backgrounds,
            id,
            (background != ThemedBackground::default()).then_some(background),
        );
        if changed {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        changed
    }

    pub(crate) fn themed_background(&self, id: NodeId) -> ThemedBackground {
        self.themed_backgrounds.get(id).copied().unwrap_or_default()
    }

    pub(super) fn invalidate_themed_paint_inks(&mut self, theme: Option<ThemeContextId>) {
        let revision = super::next_identity();
        if let Some(theme) = theme {
            self.paint_slots.theme_revisions.insert(theme, revision);
        } else {
            self.paint_slots.base_revision = revision;
        }
        self.dirty_themed_backgrounds(|tree, id, background| {
            theme.is_none_or(|theme| {
                let context = tree.background_ink_context(id);
                let paint = &tree.paint_slots;
                background
                    .gradient
                    .and_then(|id| paint.gradients.get(&id))
                    .is_some_and(|entry| {
                        entry
                            .template
                            .stops_ink
                            .iter()
                            .copied()
                            .take(usize::from(entry.template.stop_count))
                            .any(|ink| context(ink) == Some(theme))
                    })
                    || background
                        .image
                        .and_then(|id| paint.images.get(&id))
                        .is_some_and(|entry| context(entry.template.tint) == Some(theme))
            })
        });
        self.dirty_visuals = true;
        self.layout.dirty_all_surfaces();
        self.invalidate_global_paint();
    }

    fn dirty_themed_backgrounds(
        &mut self,
        mut matches: impl FnMut(&Self, NodeId, ThemedBackground) -> bool,
    ) {
        let backgrounds = mem::take(&mut self.themed_backgrounds);
        for (id, &background) in &backgrounds {
            if !self.is_exiting_snapshot(id) && matches(self, id, background) {
                self.mark_dirty(id, DirtyFlags::PAINT);
            }
        }
        self.themed_backgrounds = backgrounds;
    }

    fn background_ink_context(
        &self,
        id: NodeId,
    ) -> impl Fn(PaintInkRef) -> Option<ThemeContextId> + Copy + '_ {
        let nearest = self.node_theme_context(id).unwrap_or(ThemeContextId(0));
        move |ink| {
            match InkSlotId(ink.0).as_token() {
                Some((schema, _)) => self.node_theme_context_for_schema(id, schema),
                // Untagged background inks also support explicit per-context colors.
                None => Some(nearest),
            }
        }
    }

    fn ink_color(&self, theme: Option<ThemeContextId>, ink: PaintInkRef) -> Option<Color> {
        self.paint_slots
            .inks
            .get(&(theme, ink))
            .or_else(|| self.paint_slots.inks.get(&(None, ink)))
            .copied()
    }

    fn paint_ink(&self, context: Option<ThemeContextId>, ink: PaintInkRef) -> [f32; 4] {
        self.ink_color(context, ink)
            .unwrap_or(Color::TRANSPARENT)
            .to_array()
    }

    pub(super) fn resolve_ink(&self, id: NodeId, ink: InkSlotId) -> Option<Color> {
        if ink.is_gradient() {
            return None;
        }
        if let Some(&owner) = self.paint_slots.projected_foregrounds.get(&ink) {
            return self.styles.visual.get(owner).map(|style| style.text_color);
        }
        let theme = ink
            .as_token()
            .and_then(|(schema, _)| self.node_theme_context_for_schema(id, schema));
        self.ink_color(theme, PaintInkRef(ink.0))
    }

    pub(crate) fn resolve_themed_background(
        &self,
        id: NodeId,
        background: ThemedBackground,
        out: &mut DrawList,
    ) -> (Option<GradientPayloadIndex>, Option<BgImagePayloadIndex>) {
        if let Some(frozen) = self.frozen_backgrounds.get(id) {
            return (
                frozen
                    .gradient
                    .and_then(|row| out.paint_payloads_mut().push_dynamic_gradient(row)),
                frozen
                    .image
                    .and_then(|row| out.paint_payloads_mut().push_dynamic_bg_image(row)),
            );
        }
        let paint = &self.paint_slots;
        let context = self.background_ink_context(id);
        let paint_context = |ctx: Option<ThemeContextId>| ctx.map(|ctx| PaintThemeContextId(ctx.0));
        let gradient = background.gradient.and_then(|id| {
            let entry = paint.gradients.get(&id)?;
            let mut contexts = [None; MAX_GRADIENT_STOPS];
            for (resolved, ink) in contexts
                .iter_mut()
                .zip(entry.template.stops_ink)
                .take(usize::from(entry.template.stop_count))
            {
                *resolved = context(ink);
            }
            out.paint_payloads_mut().resolve_gradient_with_contexts(
                id,
                contexts.map(paint_context),
                &entry.template,
                paint.ink_revision(contexts).max(entry.revision),
                |ctx, ink| self.paint_ink(ctx.map(|ctx| ThemeContextId(ctx.0)), ink),
            )
        });
        let image = background.image.and_then(|id| {
            let entry = paint.images.get(&id)?;
            let context = context(entry.template.tint);
            out.paint_payloads_mut().resolve_bg_image_with_context(
                id,
                paint_context(context),
                &entry.template,
                paint.ink_revision([context]).max(entry.revision),
                |ink| self.paint_ink(context, ink),
            )
        });
        (gradient, image)
    }

    pub(super) fn freeze_paint_for_exit(&mut self, root: NodeId) {
        for (id, background) in &self.themed_backgrounds {
            if !self.is_lexically_within(id, root) || self.frozen_backgrounds.contains_key(id) {
                continue;
            }
            let resolve = self.background_ink_context(id);
            let gradient = background.gradient.and_then(|template| {
                let entry = self.paint_slots.gradients.get(&template)?;
                entry.template.resolve(PaintThemeContextId(0), |_, ink| {
                    self.paint_ink(resolve(ink), ink)
                })
            });
            let image = background.image.and_then(|template| {
                let entry = self.paint_slots.images.get(&template)?;
                Some(
                    entry
                        .template
                        .resolve(self.paint_ink(resolve(entry.template.tint), entry.template.tint)),
                )
            });
            self.frozen_backgrounds
                .insert(id, FrozenBackground { gradient, image });
        }
    }

    pub(super) fn thaw_paint_for_exit(&mut self, root: NodeId) {
        let mut backgrounds = mem::take(&mut self.frozen_backgrounds);
        backgrounds
            .retain(|id, _| !self.is_lexically_within(id, root) || self.is_exiting_snapshot(id));
        self.frozen_backgrounds = backgrounds;
    }
}
