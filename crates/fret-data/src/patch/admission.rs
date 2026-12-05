use fret_core::behaviors::MotionProperty;
use fret_core::{NodeId, UiTree};
use fret_render::{ClipShape, DrawCmd, DrawList};
use smol_str::SmolStr;

use super::{CompiledModule, Desired, Property, PropertyValue, canonical_property};
use crate::DataStore;
use crate::SourceSpan;
use crate::blueprint::PropExpr;
use crate::expr::EvalFault;
use crate::motion::Effect;
use crate::sandbox::{
    Checked, GpuAdmissionLimits, GpuAdmissionResource as Resource, GpuSurfaceBounds, SandboxLimit,
    ValidationIssue, ValidationKind, issue,
};
use crate::value::UiValue;

/// Conservative simultaneous demand. Carry reservations forward for paint that can
/// overlap the next candidate, including exiting samples and host attachments.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct GpuAdmissionBudget {
    pub isolated_layers: u64,
    pub nesting_depth: u64,
    pub backdrop_blurs: u64,
    pub blur_radius: u64,
    pub clip_paths: u64,
    pub offscreen_samples: u64,
}

impl GpuAdmissionBudget {
    /// Combines simultaneous demands. Independent depth maxima may be added to
    /// bound a retained branch drawn inside a new or host-owned compositing scope.
    pub fn combine(self, other: Self, span: SourceSpan) -> Checked<Self> {
        Ok(Self {
            isolated_layers: add(self.isolated_layers, other.isolated_layers, span)?,
            nesting_depth: add(self.nesting_depth, other.nesting_depth, span)?,
            backdrop_blurs: add(self.backdrop_blurs, other.backdrop_blurs, span)?,
            blur_radius: self.blur_radius.max(other.blur_radius),
            clip_paths: add(self.clip_paths, other.clip_paths, span)?,
            offscreen_samples: add(self.offscreen_samples, other.offscreen_samples, span)?,
        })
    }

    pub fn check(self, limits: GpuAdmissionLimits, span: SourceSpan) -> Checked<()> {
        for (resource, requested, limit) in [
            (
                Resource::IsolatedLayers,
                self.isolated_layers,
                limits.max_isolated_layers.into(),
            ),
            (
                Resource::NestingDepth,
                self.nesting_depth,
                limits.max_nesting_depth.into(),
            ),
            (
                Resource::BackdropBlurs,
                self.backdrop_blurs,
                limits.max_backdrop_blurs.into(),
            ),
            (
                Resource::BlurRadius,
                self.blur_radius,
                limits.max_blur_radius.into(),
            ),
            (
                Resource::ClipPaths,
                self.clip_paths,
                limits.max_clip_paths.into(),
            ),
            (
                Resource::OffscreenSamples,
                self.offscreen_samples,
                u64::from(limits.max_offscreen_megapixels) * 1_000_000,
            ),
        ] {
            if requested > limit {
                return Err(issue(
                    ValidationKind::GpuLimit(resource),
                    span,
                    format!("GPU {resource:?} demand of {requested} exceeds the limit of {limit}"),
                ));
            }
        }
        Ok(())
    }

    /// Accounts for already extracted paint at a host-proved attachment extent.
    /// The caller also accounts for resource leases outside the draw list.
    pub fn from_retained_draw_list(list: &DrawList, bounds: GpuSurfaceBounds) -> Checked<Self> {
        let span = SourceSpan::default();
        let mut budget = Budget::new(Some(bounds));
        let mut layers = 0;
        let mut paths = 0;
        let mut clips = Vec::new();
        for command in list.commands() {
            match command {
                DrawCmd::PushLayer { .. } => {
                    layers = add(layers, 1, span)?;
                    budget.layer(layers, span)?;
                }
                DrawCmd::PopLayer => {
                    layers = layers
                        .checked_sub(1)
                        .ok_or_else(|| unproved(span, "balanced retained layer stack"))?
                }
                DrawCmd::PushClip(shape) => {
                    clips.push(paths);
                    let shaped = match shape {
                        ClipShape::Polygon(_) => true,
                        ClipShape::Box(shape) => shape.corners != Default::default(),
                    };
                    paths = add(paths, u64::from(shaped), span)?;
                    budget.demand.clip_paths = budget.demand.clip_paths.max(paths);
                }
                DrawCmd::PopClip => {
                    paths = clips
                        .pop()
                        .ok_or_else(|| unproved(span, "balanced retained clip stack"))?
                }
                DrawCmd::BackdropBlur { radius, .. } => budget.blur(*radius, span)?,
                _ => {}
            }
        }
        if layers != 0 || !clips.is_empty() {
            return Err(unproved(span, "balanced retained draw scopes"));
        }
        Ok(budget.demand)
    }
}

/// Preflights the expanded candidate plus simultaneous retained paint.
/// Every potential matching declaration is counted before state or layout is published.
pub(super) fn preflight_gpu(
    program: &CompiledModule,
    roots: &[Desired],
    themes: &[SmolStr],
    retained: GpuAdmissionBudget,
) -> Checked<(GpuAdmissionBudget, usize)> {
    let Some(sandbox) = program.sandbox.as_ref().filter(|_| true) else {
        return Ok((GpuAdmissionBudget::default(), 0));
    };
    let limits = sandbox.policy.limits.gpu;
    let mut budget = Budget::new(sandbox.policy.gpu_surface);
    let mut max_blur = 0.0_f32;
    let mut pending = smallvec::SmallVec::<[(_, u64, u64, bool); 16]>::new();
    pending.push((roots.iter(), 0, 0, false));
    let mut total_clips = 0;
    let mut has_portal = false;
    let mut overlays = 0_usize;
    let mut has_drag_preview = false;
    let mut span = SourceSpan::default();
    while let Some((siblings, layers, clips, faded)) = pending.last_mut() {
        let Some(desired) = siblings.next() else {
            pending.pop();
            continue;
        };
        let node = &desired.node;
        span = node.span;
        let mut visual = VisualDemand::default();
        for property in node
            .rules
            .props
            .iter()
            .chain(&node.props)
            .chain(&node.active)
        {
            visual.consider(property, span)?;
        }
        for rule in program.admission_style_rules(node, themes) {
            for (decl, effect) in &rule.properties {
                if node
                    .rules
                    .props
                    .iter()
                    .any(|prop| prop.2 == Some(decl.span))
                {
                    continue;
                }
                if let Some(effect) = effect {
                    visual.consider_effect(effect);
                } else if let Some(entry) = decl.arg(0) {
                    let value = match &entry.value {
                        PropExpr::Literal(value) => Some(value),
                        _ => None,
                    };
                    visual.consider_value(
                        canonical_property(&node.tag, &decl.tag),
                        value,
                        decl.span,
                    )?;
                }
            }
        }
        // Host attachment paint is reserved separately, including any isolation
        // or clipping that the attachment induces in its authored owner.
        let branch = !desired.children.is_empty();
        let faded = *faded || visual.faded || desired.choreography_site.is_some();
        let content = !node.button_container && crate::schema::is_text_tag(&node.tag)
            || program
                .custom_tag(&node.tag)
                .is_some_and(|tag| tag.default_kind.is_some())
            || matches!(
                node.tag.as_str(),
                "icon" | "sprite" | "nine_slice" | "viewport" | "render-slot" | "custom"
            );
        let overlapping_paint = branch
            || if content {
                visual.quad || visual.blur > 0.0
            } else {
                visual.quad && visual.blur > 0.0
            };
        let isolation = visual.isolation || faded && overlapping_paint;
        let own_clips = u64::from(visual.polygon)
            + u64::from(visual.rounded && (branch || desired.portal_endpoint.is_some()));
        total_clips = add(total_clips, own_clips, span)?;
        let portal = desired
            .portal_endpoint
            .as_deref()
            .is_some_and(super::portal::Endpoint::is_portal);
        has_portal |= portal;
        has_drag_preview |= visual.drag_preview;
        if portal || visual.overlay {
            overlays = overlays.checked_add(1).ok_or_else(|| overflow(span))?;
            program.check_limit(SandboxLimit::Overlays, overlays, span)?;
        }
        let layers = add(*layers, u64::from(isolation), span)?;
        let clips = add(*clips, own_clips, span)?;
        budget.demand.clip_paths = budget.demand.clip_paths.max(clips);
        if isolation {
            budget.count_layer(layers, span)?;
        }
        // A modal can contribute a scrim blur in addition to its own quad.
        let blurs = if visual.blur > 0.0 {
            1 + u64::from(visual.modal)
        } else {
            0
        };
        budget.demand.backdrop_blurs = add(budget.demand.backdrop_blurs, blurs, span)?;
        budget.demand.check(limits, span)?;
        max_blur = max_blur.max(visual.blur);
        if !desired.children.is_empty() {
            pending.push((desired.children.iter(), layers, clips, faded));
        }
    }
    if has_portal {
        // A panel is a separate presentation parent and can add its rounded clip.
        // Use a topology-independent ceiling while its placement is unsettled.
        budget.demand.clip_paths = total_clips;
        budget.demand.nesting_depth = budget.demand.isolated_layers;
    }
    if budget.demand.isolated_layers > 0 {
        // A scene-backed layer uses color, coverage, and underlay attachments.
        let copies = budget
            .demand
            .isolated_layers
            .checked_mul(3)
            .ok_or_else(|| overflow(span))?;
        budget.reserve(copies, span)?;
    }
    if budget.demand.backdrop_blurs > 0 {
        budget.reserve_blurs(max_blur, budget.demand.backdrop_blurs, span)?;
    }
    if has_drag_preview {
        // A preview can paint an authored subtree again on the same surface.
        budget.demand = budget.demand.combine(budget.demand, span)?;
    }
    budget.demand.combine(retained, span)?.check(limits, span)?;
    Ok((budget.demand, overlays))
}

#[derive(Default)]
struct VisualDemand {
    isolation: bool,
    faded: bool,
    blur: f32,
    polygon: bool,
    rounded: bool,
    modal: bool,
    quad: bool,
    overlay: bool,
    drag_preview: bool,
}

impl VisualDemand {
    fn consider(
        &mut self,
        Property(name, property, source): &Property,
        fallback: SourceSpan,
    ) -> Checked<()> {
        let value = match property {
            PropertyValue::Literal(value) => Some(value),
            PropertyValue::Bound(_) => None,
            PropertyValue::Declaration(_, effect) => {
                self.consider_effect(effect);
                return Ok(());
            }
        };
        self.consider_value(name, value, source.unwrap_or(fallback))
    }

    fn consider_effect(&mut self, effect: &Effect) {
        self.faded |= match effect {
            Effect::Transition(MotionProperty::Opacity, _) => true,
            Effect::Animation(_, Some(timeline)) | Effect::Exit(Some(timeline)) => {
                timeline.affects_opacity()
            }
            _ => false,
        };
    }

    fn consider_value(
        &mut self,
        name: &str,
        value: Option<&UiValue>,
        span: SourceSpan,
    ) -> Checked<()> {
        match name {
            "opacity" => self.faded |= value.is_none_or(|v| scalar(v).is_some_and(|v| v < 1.0)),
            "isolate-layer" => self.isolation |= value.is_none_or(|v| v.as_bool() == Some(true)),
            "blend-mode" => self.isolation |= might_enable(value, "src-over"),
            "filter" => self.isolation |= might_enable(value, "none"),
            "clip-path" => self.polygon |= might_enable(value, "none"),
            "background" | "border-color" | "shadow" | "box-shadow" | "gradient" | "ring-color"
            | "outline-color" | "material" => {
                self.quad |= might_enable(value, "none");
            }
            name if name.starts_with("shadow-") || name.starts_with("inset-shadow-") => {
                self.quad |= might_enable(value, "none");
            }
            "radius"
            | "radius-top-left"
            | "radius-top-right"
            | "radius-bottom-right"
            | "radius-bottom-left" => {
                // The runtime can add overflow/reveal clips to rounded nodes.
                self.rounded |= value.is_none_or(|v| scalar(v).is_some_and(|v| v > 0.0));
            }
            "layer" => {
                self.modal |= value.is_none_or(|v| v.as_str() == Some("modal"));
                self.overlay |= value.is_none_or(|v| {
                    matches!(
                        v.as_str(),
                        Some(
                            "persistent" | "popover" | "hover-card" | "menu" | "modal" | "tooltip"
                        )
                    )
                });
            }
            "drag-preview" => self.drag_preview |= might_enable(value, "none"),
            "backdrop-blur" if value != Some(&UiValue::Null) => {
                let radius = value
                    .and_then(scalar)
                    .ok_or_else(|| unproved(span, "finite maximum backdrop blur radius"))?;
                self.blur = self.blur.max(radius);
            }
            _ => {}
        }
        Ok(())
    }
}

/// Host overrides can clear or disable these contributions within an existing
/// reservation. Increasing demand requires a newly admitted candidate.
pub(super) fn override_fits(property: &str, value: &UiValue) -> bool {
    let mut visual = VisualDemand::default();
    visual
        .consider_value(property, Some(value), SourceSpan::default())
        .is_ok()
        && !(visual.faded
            || visual.isolation
            || visual.polygon
            || visual.rounded
            || visual.blur > 0.0
            || visual.quad
            || visual.overlay
            || visual.drag_preview)
}

pub(super) fn check_surface(
    program: &CompiledModule,
    demand: GpuAdmissionBudget,
    tree: &UiTree,
    store: &DataStore,
    surface: NodeId,
) -> Checked<()> {
    if demand.offscreen_samples == 0 {
        return Ok(());
    }
    let span = SourceSpan::default();
    let bounds = program
        .sandbox
        .as_ref()
        .and_then(|sandbox| sandbox.policy.gpu_surface)
        .ok_or_else(|| unproved(span, "physical attachment extent and rendering scale"))?;
    if let Some(metrics) = store.surface_environment(tree.id(), surface)
        && !fits(
            bounds,
            metrics.scale,
            metrics
                .viewport
                .size
                .map(|dimension| f64::from(dimension) * f64::from(metrics.scale)),
        )
    {
        return Err(unproved(
            span,
            "surface metrics within the admitted physical extent and rendering scale",
        ));
    }
    if let Some(mapping) = tree.surface_mapping(tree.interaction_root(surface)) {
        let (width, height) = mapping.render_surface().logical_size();
        let scale = mapping.scale();
        if !fits(
            bounds,
            scale,
            [width, height].map(|dimension| f64::from(dimension * scale)),
        ) {
            return Err(unproved(
                span,
                "surface mapping within the admitted physical extent and rendering scale",
            ));
        }
    }
    Ok(())
}

fn fits(bounds: GpuSurfaceBounds, scale: f32, physical: [f64; 2]) -> bool {
    scale.is_finite()
        && scale > 0.0
        && scale <= bounds.max_scale
        && physical
            .into_iter()
            .zip(bounds.attachment_extent)
            .all(|(dimension, limit)| {
                dimension.is_finite() && dimension >= 0.0 && dimension.ceil() <= f64::from(limit)
            })
}

struct Budget {
    demand: GpuAdmissionBudget,
    bounds: Option<GpuSurfaceBounds>,
    scene_copy: bool,
}

impl Budget {
    fn new(bounds: Option<GpuSurfaceBounds>) -> Self {
        Self {
            demand: GpuAdmissionBudget::default(),
            bounds,
            scene_copy: false,
        }
    }

    fn layer(&mut self, depth: u64, span: SourceSpan) -> Checked<()> {
        self.count_layer(depth, span)?;
        self.reserve(3, span)
    }

    fn count_layer(&mut self, depth: u64, span: SourceSpan) -> Checked<()> {
        self.demand.isolated_layers = add(self.demand.isolated_layers, 1, span)?;
        self.demand.nesting_depth = self.demand.nesting_depth.max(depth);
        Ok(())
    }

    fn blur(&mut self, radius: f32, span: SourceSpan) -> Checked<()> {
        if !radius.is_finite() {
            return Err(unproved(span, "finite maximum backdrop blur radius"));
        }
        if radius <= 0.0 {
            return Ok(());
        }
        self.demand.backdrop_blurs = add(self.demand.backdrop_blurs, 1, span)?;
        self.reserve_blurs(radius, 1, span)
    }

    fn reserve_blurs(&mut self, radius: f32, count: u64, span: SourceSpan) -> Checked<()> {
        let bounds = self.surface(span)?;
        let physical = f64::from(radius) * f64::from(bounds.max_scale);
        if physical.ceil() >= u64::MAX as f64 {
            return Err(overflow(span));
        }
        self.demand.blur_radius = self.demand.blur_radius.max(physical.ceil() as u64);
        // One capture, at most six reduction levels, and two ping-pong targets.
        self.reserve(count.checked_mul(9).ok_or_else(|| overflow(span))?, span)
    }

    fn reserve(&mut self, attachments: u64, span: SourceSpan) -> Checked<()> {
        let bounds = self.surface(span)?;
        let [width, height] = bounds.attachment_extent.map(u64::from);
        let pixels = width * height;
        let copies = add(attachments, u64::from(!self.scene_copy), span)?;
        let samples = pixels
            .checked_mul(u64::from(bounds.max_samples_per_pixel.get()))
            .and_then(|samples| samples.checked_mul(copies))
            .ok_or_else(|| overflow(span))?;
        self.demand.offscreen_samples = add(self.demand.offscreen_samples, samples, span)?;
        self.scene_copy = true;
        Ok(())
    }

    fn surface(&self, span: SourceSpan) -> Checked<GpuSurfaceBounds> {
        self.bounds
            .filter(|bounds| {
                !bounds.attachment_extent.contains(&0)
                    && bounds.max_scale.is_finite()
                    && bounds.max_scale > 0.0
            })
            .ok_or_else(|| {
                unproved(
                    span,
                    "physical attachment extent, sample count, and rendering scale",
                )
            })
    }
}

fn might_enable(value: Option<&UiValue>, off: &str) -> bool {
    value.is_none_or(|value| *value != UiValue::Null && value.as_str() != Some(off))
}

fn scalar(value: &UiValue) -> Option<f32> {
    use fret_core::layout::Length;
    match value.length()? {
        Length::Px(value) if value.is_finite() => Some(value),
        _ => None,
    }
}

fn add(a: u64, b: u64, span: SourceSpan) -> Checked<u64> {
    a.checked_add(b).ok_or_else(|| overflow(span))
}

fn overflow(span: SourceSpan) -> ValidationIssue {
    issue(
        ValidationKind::Arithmetic(EvalFault::IntegerOverflow),
        span,
        "GPU admission arithmetic overflow",
    )
}

fn unproved(span: SourceSpan, what: &str) -> ValidationIssue {
    issue(
        ValidationKind::GpuBoundsUnproved,
        span,
        format!("GPU admission requires {what}"),
    )
}
