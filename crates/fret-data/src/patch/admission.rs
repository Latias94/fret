use fret_core::behaviors::MotionProperty;
use fret_core::layout::Length;
use fret_core::{NodeId, NodeStyle, UiTree};
use fret_render::{ClipShape, DrawCmd, DrawList};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    CompiledModule, ContainerAxisProof, Desired, Entry, Property, PropertyValue, canonical_property,
};
use crate::blueprint::{BlueprintNode, PropExpr, UiBlueprint, invalid};
use crate::expr::{CompiledExpr, EvalFault, SelfMetric};
use crate::motion::Effect;
use crate::sandbox::{
    Checked, GpuAdmissionLimits, GpuAdmissionResource as Resource, GpuSurfaceBounds, SandboxLimit,
    ValidationIssue, ValidationKind, issue,
};
use crate::store::BindingExpr;
use crate::{DataStore, SourceSpan, UiValue};

const INLINE_METRIC: u8 = 1 << SelfMetric::Width as u8;
const BLOCK_METRIC: u8 = 1 << SelfMetric::Height as u8;
const BOTH_METRICS: u8 = INLINE_METRIC | BLOCK_METRIC;

impl ContainerAxisProof {
    fn mask(self) -> u8 {
        match self {
            Self::Inline => INLINE_METRIC,
            Self::Block => BLOCK_METRIC,
            Self::BothIndependent => BOTH_METRICS,
        }
    }

    fn from_mask(mask: u8) -> Option<Self> {
        match mask {
            INLINE_METRIC => Some(Self::Inline),
            BLOCK_METRIC => Some(Self::Block),
            BOTH_METRICS => Some(Self::BothIndependent),
            _ => None,
        }
    }
}

/// Proves authored sites and independently checks the layout reads in decoded IR.
pub(super) fn verify_container_axes(program: &CompiledModule, source: &UiBlueprint) -> Checked<()> {
    let mut pending = SmallVec::<[_; 16]>::new();
    let mut ancestors = SmallVec::<[&BlueprintNode; 16]>::new();
    for template in source.declarations("template") {
        pending.push(template.children.iter());
        while let Some(siblings) = pending.last_mut() {
            let Some(node) = siblings.next() else {
                pending.pop();
                ancestors.pop();
                continue;
            };
            if matches!(node.tag.as_str(), "on" | "style") {
                continue;
            }
            let requested = requested_axes(node)?;
            if requested != 0
                || program.portable_expressions
                    && node.entries.iter().any(|entry| {
                        program
                            .expression(entry)
                            .is_some_and(|expr| expr.self_metrics() != 0)
                    })
            {
                if !is_layout_element(program, node) {
                    return Err(invalid(
                        node.span,
                        "@container metrics require a concrete layout element",
                    )
                    .into());
                }
                let mut layout = ParentAllocation::SURFACE;
                for ancestor in ancestors
                    .iter()
                    .copied()
                    .filter(|node| is_layout_element(program, node))
                {
                    layout =
                        ContainerProperties::source(program, ancestor).child_allocation(layout);
                }
                ContainerProperties::source(program, node)
                    .check(program, &node.tag, node.span, layout, requested)?;
            }
            if !node.children.is_empty() {
                pending.push(node.children.iter());
                ancestors.push(node);
            }
        }
    }
    Ok(())
}

fn is_layout_element(program: &CompiledModule, node: &BlueprintNode) -> bool {
    crate::schema::builtin_tag(&node.tag).is_some() || program.custom_tag(&node.tag).is_some()
}

fn requested_axes(node: &BlueprintNode) -> Checked<u8> {
    let mut mask = 0;
    for entry in node
        .entries
        .iter()
        .filter(|entry| entry.field() == "@container-axis")
    {
        let axis = match entry.as_str() {
            Some("inline") => ContainerAxisProof::Inline,
            Some("block") => ContainerAxisProof::Block,
            _ => {
                return Err(
                    invalid(entry.span, "expected an inline or block @container axis").into(),
                );
            }
        }
        .mask();
        if mask & axis != 0 {
            return Err(invalid(entry.span, "duplicate @container axis").into());
        }
        mask |= axis;
    }
    Ok(mask)
}

pub(super) fn container_sites(program: &CompiledModule) -> rustc_hash::FxHashMap<SourceSpan, u8> {
    let mut sites = rustc_hash::FxHashMap::default();
    let mut pending = SmallVec::<[_; 16]>::new();
    for template in program.source.declarations("template") {
        pending.push(template.children.iter());
        while let Some(siblings) = pending.last_mut() {
            let Some(node) = siblings.next() else {
                pending.pop();
                continue;
            };
            if let Ok(axis) = requested_axes(node)
                && axis != 0
            {
                sites.insert(node.span, axis);
            }
            if !node.children.is_empty() && !matches!(node.tag.as_str(), "on" | "style") {
                pending.push(node.children.iter());
            }
        }
    }
    sites
}

/// Rechecks the actual layout parents, forwarded properties and instance/part cascade.
pub(super) fn verify_expanded_container_axes(
    program: &CompiledModule,
    sites: &rustc_hash::FxHashMap<SourceSpan, u8>,
    roots: &[Desired],
    themes: &[SmolStr],
) -> Checked<()> {
    if sites.is_empty() {
        return Ok(());
    }
    let mut pending = SmallVec::<[_; 16]>::new();
    pending.push((roots.iter(), ParentAllocation::SURFACE));
    while let Some((nodes, parent)) = pending.last_mut() {
        let Some(desired) = nodes.next() else {
            pending.pop();
            continue;
        };
        let parent = *parent;
        let node = &desired.node;
        let axis = sites.get(&node.span);
        if axis.is_none() && desired.children.is_empty() {
            continue;
        }
        let props = ContainerProperties::expanded(program, node, themes);
        if let Some(&axis) = axis {
            props.check(program, &node.tag, node.span, parent, axis)?;
        }
        if !desired.children.is_empty() {
            pending.push((desired.children.iter(), props.child_allocation(parent)));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum PrivateTextGeometry {
    Inline,
    Contained,
    Unproved,
}

/// Proves that an inline box clips masked text and exports only a content-independent extent.
pub(super) fn private_text_geometry(
    program: &CompiledModule,
    item: &Desired,
    ancestors: &[&Desired],
    themes: &[SmolStr],
    local_text: bool,
) -> PrivateTextGeometry {
    let props = ContainerProperties::expanded(program, &item.node, themes);
    if !props.keeps_geometry_inline(program, item)
        || local_text
            && !props.fixed("secret", |value| {
                value.constant == Some(&UiValue::Bool(true))
            })
    {
        return PrivateTextGeometry::Unproved;
    }
    if !props.clips_both_axes()
        || ["reveal-width", "reveal-height"]
            .into_iter()
            .any(|name| !props.all(name, |value| value.constant == Some(&UiValue::Null)))
    {
        return PrivateTextGeometry::Inline;
    }

    let mut parent = ParentAllocation::SURFACE;
    for ancestor in ancestors {
        let props = ContainerProperties::expanded(program, &ancestor.node, themes);
        if !props.keeps_geometry_inline(program, ancestor) {
            return PrivateTextGeometry::Unproved;
        }
        parent = props.child_allocation(parent);
    }
    if parent.gutters | props.auto_gutters() == 0 && props.allocated_axes(parent) == BOTH_METRICS {
        PrivateTextGeometry::Contained
    } else {
        PrivateTextGeometry::Inline
    }
}

#[derive(Clone, Copy)]
struct ParentAllocation {
    sizes: u8,
    flex_main: u8,
    gutters: u8,
}

impl ParentAllocation {
    // The mount's presenting root supplies the initial percentage basis.
    const SURFACE: Self = Self {
        sizes: BOTH_METRICS,
        flex_main: 0,
        gutters: 0,
    };
}

#[derive(Clone, Copy)]
struct ContainerValue<'a> {
    constant: Option<&'a UiValue>,
    reads: u8,
    copies_metric: bool,
    unresolved_reads: bool,
    span: SourceSpan,
}

impl<'a> ContainerValue<'a> {
    fn entry(program: &'a CompiledModule, entry: &'a Entry) -> Self {
        let expr = program.expression(entry);
        let constant = match &entry.value {
            PropExpr::Literal(value) => Some(value),
            _ => expr.and_then(crate::expr::CompiledExpr::constant),
        };
        Self {
            unresolved_reads: constant.is_none()
                && expr.is_none_or(|expr| expr.dependencies().next().is_some()),
            ..Self::new(constant, expr, entry.span, false)
        }
    }

    fn property(value: &'a PropertyValue, span: SourceSpan) -> Self {
        match value {
            PropertyValue::Literal(value) => Self::new(Some(value), None, span, false),
            PropertyValue::Bound(crate::store::BindingExpr::Expr(expr)) => {
                Self::new(expr.constant(), Some(expr), span, true)
            }
            _ => Self::new(None, None, span, false),
        }
    }

    fn new(
        constant: Option<&'a UiValue>,
        expr: Option<&crate::expr::CompiledExpr>,
        span: SourceSpan,
        expanded: bool,
    ) -> Self {
        let reads = expr.map_or(0, crate::expr::CompiledExpr::self_metrics);
        let copies_metric = matches!(reads, INLINE_METRIC | BLOCK_METRIC)
            && expr.is_some_and(|expr| {
                match expr.op_count(&mut |_| 1) {
                    1 => true,
                    // Expansion adds the schema's total pixel-to-Length coercion to size bindings.
                    2 if expanded => expr
                        .infer_type(&mut |_| None, true)
                        .is_some_and(|ty| ty.kind == crate::ValueKind::Length),
                    _ => false,
                }
            });
        Self {
            constant,
            reads,
            copies_metric,
            unresolved_reads: false,
            span,
        }
    }

    fn text(self) -> Option<&'a str> {
        self.constant.and_then(UiValue::as_str)
    }
}

struct ContainerProperties<'a> {
    // Retain the guaranteed declarations and every possible override.
    baseline: SmallVec<[(&'a str, ContainerValue<'a>); 12]>,
    alternatives: SmallVec<[(&'a str, ContainerValue<'a>); 8]>,
    default_auto_gutters: u8,
}

impl<'a> ContainerProperties<'a> {
    fn new(program: &CompiledModule, tag: &str) -> Self {
        use fret_core::layout::Overflow::Auto;
        let default_auto_gutters = program
            .custom_tag(tag)
            .and_then(|tag| tag.default_overflow)
            .map_or(0, |[x, y]| {
                (u8::from(y == Auto) * INLINE_METRIC) | (u8::from(x == Auto) * BLOCK_METRIC)
            });
        Self {
            baseline: SmallVec::new(),
            alternatives: SmallVec::new(),
            default_auto_gutters,
        }
    }

    fn source(program: &'a CompiledModule, node: &'a BlueprintNode) -> Self {
        let inline = super::expand::element_declarations(node, (), &[], &[], false);
        let fixed_class = |name: &str| {
            inline
                .iter()
                .any(|(field, _, entry, ())| declares_class(field, entry.literal().as_ref(), name))
        };
        let stable = |text: &str| {
            always_matches(
                text,
                &node.tag,
                super::expand::selector_key(node, &inline),
                fixed_class,
            )
        };
        let mut props = Self::new(program, &node.tag);
        let shared = program
            .base
            .sheet
            .rules
            .iter()
            .map(|rule| (false, rule))
            .chain(
                program
                    .themes
                    .values()
                    .flat_map(|theme| theme.sheet.rules.iter().map(|rule| (true, rule))),
            );
        for (theme, rule) in shared {
            if rule.visible_in(program, node.span.file_id, theme)
                && rule.selector.could_match(node, &inline)
            {
                props.add_rule(
                    program,
                    &node.tag,
                    rule,
                    !theme && stable(&rule.selector_text),
                );
            }
        }
        for rule in node
            .children
            .iter()
            .filter_map(|child| program.attached_styles.get(child.span))
        {
            if rule.selector.could_match(node, &inline) {
                props.add_rule(program, &node.tag, rule, stable(&rule.selector_text));
            }
        }
        for (name, _, entry, ()) in inline {
            props.add_inline(name, ContainerValue::entry(program, entry));
        }
        props
    }

    fn expanded(
        program: &'a CompiledModule,
        node: &'a super::MountedNode,
        themes: &'a [SmolStr],
    ) -> Self {
        let mut props = Self::new(program, &node.tag);
        let stable = |text: &str| {
            always_matches(
                text,
                &node.tag,
                node.style.selector_id.as_deref(),
                |class| {
                    node.props.iter().any(|Property(name, property, span)| {
                        declares_class(
                            name,
                            ContainerValue::property(property, span.unwrap_or(node.span)).constant,
                            class,
                        )
                    })
                },
            )
        };
        for (index, Property(name, property, span)) in node.rules.props.iter().enumerate() {
            if matches!(property, PropertyValue::Declaration(..)) {
                continue;
            }
            let (selector, _, _) = node.rules.provenance(index);
            let guaranteed = node.rules.applies(index) && selector.is_some_and(|text| stable(text));
            props.add_style(
                name,
                ContainerValue::property(property, span.unwrap_or(node.span)),
                guaranteed,
            );
        }
        for rule in program.admission_style_rules(node, themes) {
            for (decl, effect) in &rule.properties {
                if effect.is_none()
                    && let Some(entry) = decl.arg(0)
                    && !node
                        .rules
                        .props
                        .iter()
                        .any(|property| property.2 == Some(decl.span))
                {
                    props.add_style(
                        canonical_property(&node.tag, &decl.tag),
                        ContainerValue::entry(program, entry),
                        false,
                    );
                }
            }
        }
        for Property(name, property, span) in &node.props {
            if !matches!(property, PropertyValue::Declaration(..)) {
                props.add_inline(
                    name,
                    ContainerValue::property(property, span.unwrap_or(node.span)),
                );
            }
        }
        props
    }

    fn add_rule(
        &mut self,
        program: &'a CompiledModule,
        tag: &str,
        rule: &'a super::style::Rule,
        guaranteed: bool,
    ) {
        for (decl, effect) in &rule.properties {
            if effect.is_none()
                && let Some(entry) = decl.arg(0)
            {
                self.add_style(
                    canonical_property(tag, &decl.tag),
                    ContainerValue::entry(program, entry),
                    guaranteed,
                );
            }
        }
    }

    fn add_style(&mut self, name: &'a str, value: ContainerValue<'a>, guaranteed: bool) {
        if guaranteed && self.baseline(name).is_none() {
            self.baseline.push((name, value));
        } else {
            self.alternatives.push((name, value));
        }
    }

    fn add_inline(&mut self, name: &'a str, value: ContainerValue<'a>) {
        if name != "class" {
            self.baseline.retain(|(property, _)| *property != name);
            self.alternatives.retain(|(property, _)| *property != name);
        }
        self.baseline.push((name, value));
    }

    fn baseline(&self, property: &str) -> Option<ContainerValue<'a>> {
        self.baseline
            .iter()
            .find_map(|&(name, value)| (name == property).then_some(value))
    }

    fn entries(&self) -> impl Iterator<Item = (&'a str, ContainerValue<'a>)> + '_ {
        self.baseline.iter().chain(&self.alternatives).copied()
    }

    fn all(&self, property: &str, check: impl Fn(ContainerValue<'a>) -> bool) -> bool {
        self.entries()
            .filter(|(name, _)| *name == property)
            .all(|(_, value)| check(value))
    }

    fn fixed(&self, property: &str, check: impl Fn(ContainerValue<'a>) -> bool) -> bool {
        self.baseline(property).is_some() && self.all(property, check)
    }

    fn clips_both_axes(&self) -> bool {
        if self.fixed("clip-children", |value| {
            value.constant == Some(&UiValue::Bool(true))
        }) {
            return true;
        }
        self.fixed("scroll-axis", |value| value.text() == Some("both"))
    }

    fn keeps_geometry_inline(&self, program: &CompiledModule, item: &Desired) -> bool {
        const CONTENT_METRICS: u8 =
            (1 << SelfMetric::ContentWidth as u8) | (1 << SelfMetric::ContentHeight as u8);
        program.custom_tag(&item.node.tag).is_none()
            && !item.node.host_container
            && item.virtual_viewport.is_none()
            && item.virtual_row.is_none()
            && !item
                .attachment_endpoint
                .as_deref()
                .is_some_and(|endpoint| endpoint.attachment.is_some())
            && !item
                .portal_endpoint
                .as_deref()
                .is_some_and(super::portal::Endpoint::is_portal)
            && self.all("position", |value| {
                value.constant == Some(&UiValue::Null) || value.text() == Some("relative")
            })
            && ["layer", "anchor", "drag-preview"]
                .into_iter()
                .all(|name| self.all(name, |value| value.constant == Some(&UiValue::Null)))
            && self.entries().all(|(name, value)| {
                // A rule reached through a future class or selector may have unbound
                // source reads. Admission has to know their privacy before containment.
                value.reads & CONTENT_METRICS == 0
                    && !(value.unresolved_reads
                        && super::validation::private_geometry_property(
                            program,
                            &item.node.tag,
                            name,
                        ))
            })
    }

    fn auto_gutters(&self) -> u8 {
        if self.fixed("scroll-mode", |value| {
            matches!(value.text(), Some("reserve" | "always" | "never"))
        }) {
            return 0;
        }
        let stable_scroll_axis = self.fixed("scroll-axis", |value| {
            value.constant == Some(&UiValue::Null)
                || matches!(value.text(), Some("horizontal" | "vertical" | "both"))
        });
        let defaults = if stable_scroll_axis {
            0
        } else {
            self.default_auto_gutters
        };
        let mask = self.entries().fold(defaults, |mask, (name, value)| {
            if value.constant.is_some() && value.text() != Some("auto") {
                return mask;
            }
            mask | match name {
                "overflow-y" => INLINE_METRIC,
                "overflow-x" => BLOCK_METRIC,
                "overflow" => BOTH_METRICS,
                _ => 0,
            }
        });
        // An auto gutter can also reconfigure an explicitly scrolling orthogonal axis.
        if mask != 0
            && (self.default_auto_gutters != defaults
                || self.entries().any(|(name, value)| {
                    matches!(
                        name,
                        "overflow" | "overflow-x" | "overflow-y" | "scroll-axis"
                    ) && (name == "scroll-axis" || value.text() == Some("scroll"))
                }))
        {
            BOTH_METRICS
        } else {
            mask
        }
    }

    fn flex_item_can_shrink(&self, parent: ParentAllocation, axis: u8) -> bool {
        parent.flex_main & axis != 0
            && !self.fixed("flex-shrink", |value| value.constant.is_some_and(is_zero))
            && !self.fixed("position", |value| value.text() == Some("absolute"))
    }

    fn allocated_axes(&self, parent: ParentAllocation) -> u8 {
        if !self.all("aspect-ratio", |value| {
            value.constant == Some(&UiValue::Null)
        }) || !self.all("flex-basis", auto_size)
            || !self.all("display", |value| {
                matches!(value.text(), Some("flex" | "grid" | "none"))
            })
        {
            return 0;
        }
        AXIS_SIZES
            .iter()
            .fold(0, |allocated, &(axis, size, min, max, _)| {
                let definite = |value: ContainerValue<'_>| {
                    value
                        .constant
                        .is_some_and(|value| definite_size(size, value, parent.sizes & axis != 0))
                };
                let independent_min = if self.flex_item_can_shrink(parent, axis) {
                    self.fixed(min, definite) && parent.sizes & axis != 0
                } else {
                    self.all(min, |value| auto_size(value) || definite(value))
                };
                if self.fixed(size, definite)
                    && independent_min
                    && self.all(max, |value| auto_size(value) || definite(value))
                {
                    allocated | axis
                } else {
                    allocated
                }
            })
    }

    fn child_allocation(&self, parent: ParentAllocation) -> ParentAllocation {
        if self.fixed("display", |value| value.text() == Some("contents")) {
            return parent;
        }
        let mut sizes = self.allocated_axes(parent);
        if !self.all("display", |value| {
            matches!(value.text(), Some("flex" | "none"))
        }) {
            for &(axis, _, _, _, tracks) in &AXIS_SIZES {
                // Grid percentages resolve against the grid area. Intrinsic tracks can
                // depend on the very contents the query changes.
                if !tracks
                    .iter()
                    .all(|name| self.fixed(name, |value| fixed_tracks(name, value.constant)))
                {
                    sizes &= !axis;
                }
            }
        }
        let flex_main = match self.baseline("flex-direction") {
            Some(_)
                if self.all("flex-direction", |value| {
                    matches!(value.text(), Some("column" | "column-reverse"))
                }) =>
            {
                BLOCK_METRIC
            }
            _ if self.all("flex-direction", |value| {
                matches!(value.text(), Some("row" | "row-reverse"))
            }) =>
            {
                INLINE_METRIC
            }
            _ => BOTH_METRICS,
        };
        ParentAllocation {
            sizes,
            flex_main,
            gutters: parent.gutters | self.auto_gutters(),
        }
    }

    fn check(
        &self,
        program: &CompiledModule,
        tag: &str,
        span: SourceSpan,
        parent: ParentAllocation,
        requested: u8,
    ) -> Checked<()> {
        let gutters = parent.gutters | self.auto_gutters();
        let allocated = self.allocated_axes(parent) & !gutters;
        let independent =
            ContainerAxisProof::from_mask(allocated).map_or(0, ContainerAxisProof::mask);
        if requested & !independent != 0 {
            return Err(invalid(span, "@container requires an externally allocated independent axis with stable min/max constraints and scrollbar gutters").into());
        }
        let allowed = if requested == 0 {
            independent
        } else {
            requested
        };
        // A copied extent can subsequently drive text measurement if text cannot feed back
        // into either extent. Content metrics include overflow and never establish a proof.
        let measured = AXIS_SIZES
            .iter()
            .fold(independent, |mask, &(axis, size, min, max, _)| {
                if gutters & axis == 0
                    && !self.flex_item_can_shrink(parent, axis)
                    && self.fixed(size, |value| {
                        value.copies_metric && value.reads & !(allowed & !axis) == 0
                    })
                    && self.all(min, auto_size)
                    && self.all(max, auto_size)
                {
                    mask | axis
                } else {
                    mask
                }
            });
        for (property, value) in self.entries() {
            let reads = value.reads;
            if reads == 0 || !layout_response(program, tag, property) {
                continue;
            }
            let text = property == "value" && crate::schema::is_text_tag(tag);
            let available = if text && measured == BOTH_METRICS {
                measured
            } else {
                allowed
            };
            if reads & !available != 0 || !text && input_axes_affected(property) & reads != 0 {
                return Err(invalid(
                    value.span,
                    "@container layout response reads or changes an unproved independent axis",
                )
                .into());
            }
        }
        Ok(())
    }
}

fn declares_class(field: &str, value: Option<&UiValue>, class: &str) -> bool {
    match field {
        "class" | "@caller-class" => value
            .and_then(UiValue::as_str)
            .is_some_and(|classes| classes.split_ascii_whitespace().any(|name| name == class)),
        _ => field.strip_prefix("class:") == Some(class) && value == Some(&UiValue::Bool(true)),
    }
}

// Only unconditional single-node selectors can supply a guaranteed declaration. A rule that
// can come and go still participates as a possible override.
fn always_matches(
    text: &str,
    tag: &str,
    id: Option<&str>,
    fixed_class: impl Fn(&str) -> bool,
) -> bool {
    if !text
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '#' | '*' | '-' | '_'))
    {
        return false;
    }
    let head = text.split(['.', '#']).next().unwrap_or_default();
    if !matches!(head, "" | "*") && head != tag {
        return false;
    }
    let mut suffix = &text[head.len()..];
    while let Some(kind) = suffix.as_bytes().first() {
        let name = suffix[1..].split(['.', '#']).next().unwrap_or_default();
        if !match kind {
            b'.' => fixed_class(name),
            b'#' => id == Some(name),
            _ => false,
        } {
            return false;
        }
        suffix = &suffix[1 + name.len()..];
    }
    true
}

const AXIS_SIZES: [(u8, &str, &str, &str, [&str; 2]); 2] = [
    (
        INLINE_METRIC,
        "width",
        "min-width",
        "max-width",
        ["grid-template-columns", "grid-auto-columns"],
    ),
    (
        BLOCK_METRIC,
        "height",
        "min-height",
        "max-height",
        ["grid-template-rows", "grid-auto-rows"],
    ),
];

fn auto_size(value: ContainerValue<'_>) -> bool {
    value.text() == Some("auto")
        || value
            .constant
            .is_some_and(|value| *value == UiValue::Null || value.length() == Some(Length::Auto))
}

fn is_zero(value: &UiValue) -> bool {
    value.as_i64() == Some(0) || value.as_f64() == Some(0.0)
}

fn definite_size(property: &str, value: &UiValue, parent_allocated: bool) -> bool {
    let length = value.length().or_else(|| {
        let mut style = NodeStyle::default();
        style
            .apply_property(property, value)
            .then_some(match property {
                "min-width" => style.min_width,
                "max-width" => style.max_width,
                "min-height" => style.min_height,
                "max-height" => style.max_height,
                "width" => style.width,
                _ => style.height,
            })
    });
    length.is_some_and(|length| definite_length(length, parent_allocated))
}

fn definite_length(length: Length, parent_allocated: bool) -> bool {
    match length {
        Length::Percent(value) => parent_allocated && value.is_finite() && value >= 0.0,
        Length::Px(value)
        | Length::Vw(value)
        | Length::Vh(value)
        | Length::Vmin(value)
        | Length::Vmax(value)
        | Length::Rem(value)
        | Length::SafeInset(_, value) => value.is_finite() && value >= 0.0,
        _ => false,
    }
}

fn fixed_tracks(name: &str, value: Option<&UiValue>) -> bool {
    use fret_core::layout::{GridMax, GridMin, GridTrack, RepetitionCount};
    let mut style = NodeStyle::default();
    if !value.is_some_and(|value| style.apply_property(name, value)) {
        return false;
    }
    let independent = |track: fret_core::layout::TrackSize| {
        matches!(track.min, GridMin::Length(length) if definite_length(length, true))
            && match track.max {
                GridMax::Fraction(value) => value.is_finite() && value > 0.0,
                GridMax::Length(length) => definite_length(length, true),
                _ => false,
            }
    };
    let tracks = match name {
        "grid-template-columns" => style.grid_template_columns,
        "grid-template-rows" => style.grid_template_rows,
        _ => {
            let tracks = if name == "grid-auto-columns" {
                style.grid_auto_columns
            } else {
                style.grid_auto_rows
            };
            return !tracks.is_empty() && tracks.into_iter().all(independent);
        }
    };
    !tracks.is_empty()
        && tracks.into_iter().all(|track| match track {
            GridTrack::Single(track) => independent(track),
            GridTrack::Repeat {
                count: RepetitionCount::Count(_),
                tracks,
                ..
            } => tracks.into_iter().all(independent),
            _ => false,
        })
}

fn layout_response(program: &CompiledModule, tag: &str, prop: &str) -> bool {
    use crate::schema::PropertyEffect::{Layout, Match};
    prop.starts_with("class:")
        || prop.starts_with("@fact:")
        || prop == "clip-children"
        || crate::schema::resolve_property_effects(tag, prop, program.custom_tags())
            .is_some_and(|effects| effects.contains(&Layout) || effects.contains(&Match))
}

fn input_axes_affected(prop: &str) -> u8 {
    match prop {
        "width" | "min-width" | "max-width" | "reveal-width" => INLINE_METRIC,
        "height" | "min-height" | "max-height" | "reveal-height" => BLOCK_METRIC,
        "grid-template-columns"
        | "grid-template-rows"
        | "grid-auto-columns"
        | "grid-auto-rows"
        | "grid-auto-flow"
        | "gap"
        | "row-gap"
        | "column-gap"
        | "align-items"
        | "align-content"
        | "justify-content"
        | "flex-direction"
        | "flex-wrap" => 0,
        _ => BOTH_METRICS,
    }
}

#[cfg(test)]
mod container_tests {
    use super::*;
    use crate::{parse_blueprint, patch::MountOptions};
    use fret_core::layout::{LayoutPass, ViewportMetrics};

    #[test]
    fn verifies_independent_container_axes_and_rejects_feedback() {
        let compile = |body: &str| {
            parse_blueprint(&format!("@fret(1)\ntemplate Main {{ {body} }}"))
                .unwrap()
                .compile(&[])
        };
        let grid = r#"grid-template-columns: $(self.width) > 100 ? "1fr 1fr" : "1fr";"#;
        let inline = |props: &str| format!("box @container(axis: inline) {{ {props} {grid} }}");
        assert!(compile(&inline("width: 180px;")).is_ok());
        assert!(
            compile(r#"box @container(axis: block) { height: 180px; width: $(self.height); }"#)
                .is_ok()
        );
        for props in [
            "",
            "width: \"min-content\";",
            "width: 180px; min-width: \"max-content\";",
            "width: 180px; aspect-ratio: \"2 / 1\";",
            "width: $(self.width) + 1;",
        ] {
            let err = compile(&inline(props)).unwrap_err();
            assert!(err.to_string().contains("@container"), "{err}");
        }
        let panel = inline("width: 100%; min-width: 0px;");
        assert!(compile(&format!("box {{ width: 210px; {panel} }}")).is_ok());
        assert!(compile(&format!("box {{ width: \"max-content\"; {panel} }}")).is_err());
        assert!(
            compile(&format!(
                "grid {{ width: 210px; grid-template-columns: \"1fr\"; {panel} }}"
            ))
            .is_err()
        );
        assert!(compile(&format!("grid {{ width: 210px; grid-template-columns: \"minmax(0px, 1fr)\"; grid-auto-columns: \"100px\"; {panel} }}")).is_ok());
        let shrinking = inline("width: 180px;");
        assert!(compile(&format!("row {{ width: 100px; {shrinking} }}")).is_err());
        let fixed = inline("width: 180px; flex-shrink: 0;");
        assert!(compile(&format!("row {{ width: 100px; {fixed} }}")).is_ok());
        assert!(
            compile(&inline(
                "width: 180px; height: 80px; min-height: $(self.content-height); "
            ))
            .is_err()
        );
    }

    #[test]
    fn expanded_allocation_rechecks_forwarding_and_the_callers_parent() {
        let source = |parent, width| {
            format!(
                r#"@fret(1)
            template Panel {{
                forward root: Props<Layout>
                box @container(axis: inline) ...root {{
                    key: "panel"; width: 100%; min-width: 0px;
                    grid-template-columns: $(self.width) >= 80px ? "1fr 1fr" : "1fr";
                }}
            }}
            template Main {{
                col {{ width: {parent};
                    Panel() {{ root {{ width: {width}; }} }}
                }}
            }}"#
            )
        };
        let compile = |parent, width| {
            parse_blueprint(&source(parent, width))
                .unwrap()
                .compile(&[])
                .unwrap()
        };
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (parent, width) in [("180px", "\"min-content\""), ("\"max-content\"", "100%")] {
            let rejected = compile(parent, width)
                .mount(&mut tree, &mut store, "Main", MountOptions::default())
                .unwrap_err();
            assert!(rejected.message.contains("@container"), "{rejected}");
            assert!(tree.is_empty());
        }
        let mount = compile("180px", "100%")
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        assert!(tree.find_by_key(mount.root(), "panel").is_some());
    }

    #[test]
    fn reserve_stabilizes_a_registered_scrollers_auto_gutter() {
        use fret_core::layout::Overflow::{Auto, Visible};
        let tags =
            [super::super::CustomTagSpec::new("scroller", &[])
                .with_default_overflow(Visible, Auto)];
        let compile = |mode: &str| {
            parse_blueprint(&format!(
                r#"@fret(1)
            template Main {{
                scroller {{ width: 210px; scroll-mode: "{mode}";
                    box @container(axis: inline) {{
                        width: 100%; min-width: 0px;
                        grid-template-columns: $(self.width) > 100 ? "1fr 1fr" : "1fr";
                    }}
                }}
            }}"#
            ))
            .unwrap()
            .compile(&tags)
        };
        assert!(
            compile("auto")
                .unwrap_err()
                .to_string()
                .contains("@container")
        );
        assert!(compile("reserve").is_ok());
    }

    #[test]
    fn measured_text_consumes_a_second_axis_without_rearming_the_first() {
        let module = parse_blueprint(
            r#"@fret(1)
            template Main {
                text @container(axis: inline) {
                    key: "label"; width: 180px; height: $(self.width); value: f"{$(self.height)}";
                }
            }"#,
        )
        .unwrap()
        .compile(&[])
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let label = tree.find_by_key(mount.root(), "label").unwrap();
        let pass = || LayoutPass::new(ViewportMetrics::new([240.0, 240.0]));
        for _ in 0..3 {
            tree.layout(pass());
            mount.flush(&mut tree, &mut store).unwrap();
        }
        assert_eq!(tree.layout_metrics(label)[..2], [180.0, 180.0]);
        assert_eq!(
            tree.kind(label),
            Some(&fret_core::NodeKind::Text("180".into()))
        );
        assert!(!tree.needs_layout(&pass()));
    }
}

/// Conservative simultaneous demand. Carry reservations forward for paint that can
/// overlap the next candidate, including exiting samples and host attachments.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct GpuAdmissionBudget {
    /// Worst-case count of isolated render layers.
    pub isolated_layers: u64,
    /// Maximum depth of nested GPU effects.
    pub nesting_depth: u64,
    /// Worst-case count of backdrop blur passes admitted by the blueprint.
    pub backdrop_blurs: u64,
    /// Maximum admitted blur radius.
    pub blur_radius: u64,
    /// Worst-case count of clip-path allocations.
    pub clip_paths: u64,
    /// Estimated offscreen pixel samples for the admitted surface bounds.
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

    /// Checks each counted resource against the corresponding admission limit.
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
                        program.expression(entry),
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
        let (value, expression) = match property {
            PropertyValue::Literal(value) => (Some(value), None),
            PropertyValue::Bound(BindingExpr::Direct(_)) => (None, None),
            PropertyValue::Bound(BindingExpr::Expr(expression)) => {
                (None, Some(expression.as_ref()))
            }
            PropertyValue::Declaration(_, effect) => {
                self.consider_effect(effect);
                return Ok(());
            }
        };
        self.consider_value(name, value, expression, source.unwrap_or(fallback))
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
        expression: Option<&CompiledExpr>,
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
            | "radius-start"
            | "radius-end"
            | "radius-top-start"
            | "radius-top-end"
            | "radius-bottom-end"
            | "radius-bottom-start"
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
            "backdrop-blur" => {
                let measure = |value: &UiValue| match value {
                    UiValue::Null => Some(0.0),
                    _ => scalar(value),
                };
                let radius = match value {
                    Some(value) => measure(value),
                    None => expression.and_then(|expr| expr.max_literal_result(&measure)),
                }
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
        .consider_value(property, Some(value), None, SourceSpan::default())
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
