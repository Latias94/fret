//! Value pools used by the compiler's ABI v1 ROM sections.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;

use fret_syntax::{
    SyntaxKind,
    ast::{self, AstNode},
};

use super::{
    dag::{self, Expr, ExprKind as E},
    *,
};
use crate::typecheck::{
    expr::{LENGTH_PERCENT, length_parts, scalar, text},
    resources::Resources,
    tokens::{IMPORTED_SCHEMA_ID, TEXT_STYLE_TAG, TokenTables},
    types::base,
};

/// Local offline reference for the original ROM binding. The DAG id still
/// identifies the binding and its type even when ROM can use a static value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PoolReference {
    SizingClamp(u32),
    Calc(u32),
    /// The complete `InkSlotId`, including the token or static gradient tag.
    Ink(u32),
    BackgroundImage(u32),
    TextMetrics(u32),
}

pub(super) type PoolReferences = BTreeMap<u32, PoolReference>;

type CalcTerms = BTreeMap<u32, u32>;

/// Slot starts indexed by their actual encoded addresses. Mod schema 2 is the
/// imported-slot namespace. A TextStyle's other three lanes are payload words.
#[derive(Debug)]
struct LocalTokens(BTreeMap<(u8, u16), (u16, u8)>);

impl LocalTokens {
    fn new(tables: &TokenTables, role: BundleRole) -> Result<Self, LoadError> {
        let mut slots = BTreeMap::new();
        for schema in tables.definitions.values() {
            let Some(id) = schema.id else {
                continue;
            };
            let id = u8::try_from(id).map_err(|_| INVALID)?;
            for slot in schema.fields.values() {
                slots.insert((id, slot.id), (slot.ty, slot.abi.slot_type_tag));
            }
        }
        if role == BundleRole::Mod {
            let imported = u8::try_from(IMPORTED_SCHEMA_ID).map_err(|_| INVALID)?;
            for (index, slot) in tables.imports.iter().enumerate() {
                let index = u16::try_from(index).map_err(|_| CAPACITY)?;
                slots.insert((imported, index), (slot.ty, slot.abi.slot_type_tag));
            }
        }
        Ok(Self(slots))
    }

    fn address(&self, schema: u16, slot: u16, ty: u16) -> Result<(u8, u16, u8), LoadError> {
        let schema = u8::try_from(schema).map_err(|_| LoadError::TokenAbiMismatch)?;
        let &(actual, tag) = self
            .0
            .get(&(schema, slot))
            .ok_or(LoadError::TokenAbiMismatch)?;
        if actual != ty {
            return Err(LoadError::TokenAbiMismatch);
        }
        Ok((schema, slot, tag))
    }

    fn color(&self, schema: u8, slot: u16) -> Option<(u8, u16)> {
        (self.0.get(&(schema, slot)) == Some(&(TY_COLOR_ID, 0))).then_some((schema, slot))
    }
}

struct BindingContext<'a> {
    checked: &'a Checked,
    tokens: LocalTokens,
    role: BundleRole,
    profile: &'a MountProfile,
}

enum StaticInk {
    Rgba([u32; 4]),
    Token(InkSlotId),
}

impl StaticInk {
    fn from_expr(expr: &Expr, tokens: &LocalTokens) -> Result<Option<Self>, LoadError> {
        match &expr.kind {
            E::Constant(Constant::Color(bits)) => Ok(Some(Self::Rgba(*bits))),
            E::Load {
                opcode: OP_LOAD_TOKEN,
                a,
                b,
            } if expr.ty == TY_COLOR_ID && *a >= 2 => {
                let (schema, slot, tag) = tokens.address(*a, *b, expr.ty)?;
                if tag != 0 {
                    return Err(LoadError::TokenAbiMismatch);
                }
                Ok(Some(Self::Token(InkSlotId::from_token(schema, slot))))
            }
            _ => Ok(None),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Pools {
    inks: Vec<[u32; 4]>,
    ink_ids: BTreeMap<[u32; 4], u32>,
    gradients: Vec<[u8; GRADIENT_TEMPLATE_LEN]>,
    images: Vec<[u8; BG_IMAGE_TEMPLATE_LEN]>,
    clamps: Vec<[u64; 3]>,
    calcs: Vec<CalcTerms>,
    metrics: Vec<Metrics>,
    metrics_ids: BTreeMap<Metrics, u32>,
}

impl Pools {
    fn ink(
        &mut self,
        ink: StaticInk,
        context: &BindingContext<'_>,
    ) -> Result<InkSlotId, LoadError> {
        let bits = match ink {
            StaticInk::Rgba(bits) => bits,
            StaticInk::Token(token) => return Ok(token),
        };
        verify_static_rgba_slot(
            bits.map(f32::from_bits),
            context.role,
            context.profile.allow_mod_hdr_headroom,
        )?;
        let id = if let Some(&id) = self.ink_ids.get(&bits) {
            id
        } else {
            let id = count(self.inks.len())?;
            if id >= 1 << 30 {
                return Err(CAPACITY);
            }
            self.inks.push(bits);
            self.ink_ids.insert(bits, id);
            id
        };
        Ok(InkSlotId::from_static_rgba(id))
    }

    pub(super) fn gather_bindings(
        &mut self,
        program: &LinkedProgram,
        checked: &Checked,
        role: BundleRole,
        profile: &MountProfile,
        admission: &mut StaticAdmissionSummary,
    ) -> Result<PoolReferences, LoadError> {
        let context = BindingContext {
            checked,
            tokens: LocalTokens::new(&checked.tokens, role)?,
            role,
            profile,
        };
        let mut references = PoolReferences::new();
        let styles = style_binding_sites(program, checked)?;
        for binding in &checked.bindings {
            let dag = checked
                .dags
                .get(usize::try_from(binding.dag).map_err(|_| INVALID)?)
                .ok_or(INVALID)?;
            let owner = checked
                .owners
                .get(usize::from(binding.owner))
                .ok_or(INVALID)?;
            if dag.owner_id != binding.owner || dag.owner != owner.kind {
                return Err(INVALID);
            }
            let package = program.modules.get(owner.module).ok_or(INVALID)?.package;
            let property = styles
                .contains(&(binding.owner, binding.span))
                .then_some(binding.name.as_str());
            if let Some(reference) = self.binding(&dag.root, property, package, &context)? {
                references.insert(binding.dag, reference);
            } else {
                count_dynamic_slots(&dag.root, admission);
            }
        }
        Ok(references)
    }

    fn binding(
        &mut self,
        expr: &Expr,
        property: Option<&str>,
        package: usize,
        context: &BindingContext<'_>,
    ) -> Result<Option<PoolReference>, LoadError> {
        if property == Some("bg_image") {
            return self
                .image(expr, context)
                .map(|id| id.map(PoolReference::BackgroundImage));
        }
        if let Some(name) =
            property.filter(|name| *name == "text_style" || Metric::named(name).is_some())
        {
            return self
                .bind_metrics(expr, name, package, context)
                .map(|id| id.map(PoolReference::TextMetrics));
        }
        if let Some(ink) = StaticInk::from_expr(expr, &context.tokens)? {
            return Ok(Some(PoolReference::Ink(self.ink(ink, context)?.0)));
        }
        if let E::Apply {
            opcode: OP_BUILD_GRADIENT,
            mode,
            args,
        } = &expr.kind
        {
            let index = self.gradient(*mode, args, context)?;
            return Ok(index.map(|id| PoolReference::Ink(InkSlotId::from_gradient(id, false).0)));
        }
        if let Some(args) = clamp_arguments(expr) {
            return self
                .clamp(args, context)
                .map(|id| id.map(PoolReference::SizingClamp));
        }
        let length = size_length(expr);
        if matches!(
            length.kind,
            E::Binary {
                opcode: OP_PURE_ARITH,
                ..
            }
        ) && let Some(terms) = calc_terms(length)
        {
            return Ok(Some(PoolReference::Calc(self.calc(terms, context.role)?)));
        }
        Ok(None)
    }

    fn gradient(
        &mut self,
        mode: u16,
        args: &[Expr],
        context: &BindingContext<'_>,
    ) -> Result<Option<u32>, LoadError> {
        let (stops, angle, center) = match (mode, args) {
            (dag::GRADIENT_LINEAR, [angle, stops]) => (stops, Some(angle), None),
            (dag::GRADIENT_RADIAL | dag::GRADIENT_CONIC, [stops]) => (stops, None, None),
            (dag::GRADIENT_RADIAL, [stops, center]) => (stops, None, Some(center)),
            (dag::GRADIENT_CONIC, [stops, angle]) => (stops, Some(angle), None),
            (dag::GRADIENT_CONIC, [stops, angle, center]) => (stops, Some(angle), Some(center)),
            _ => return Ok(None),
        };
        let E::Composite { slots } = &stops.kind else {
            return Ok(None);
        };
        if !(2..=8).contains(&slots.len()) {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        let angle = if let Some(angle) = angle {
            let Some(bits) = scalar(angle) else {
                return Ok(None);
            };
            f64::from_bits(bits) as f32
        } else {
            0.0
        };
        let center = if let Some(center) = center {
            let E::Composite { slots } = &center.kind else {
                return Ok(None);
            };
            let [(_, x), (_, y)] = slots.as_slice() else {
                return Ok(None);
            };
            let (Some(x), Some(y)) = (scalar(x), scalar(y)) else {
                return Ok(None);
            };
            [f64::from_bits(x) as f32, f64::from_bits(y) as f32]
        } else {
            [0.5, 0.5]
        };
        let mut stops = Vec::with_capacity(slots.len());
        for (_, stop) in slots {
            let E::Composite { slots } = &stop.kind else {
                return Ok(None);
            };
            let [(_, color), (_, ratio)] = slots.as_slice() else {
                return Ok(None);
            };
            let (Some(color), Some(ratio)) =
                (StaticInk::from_expr(color, &context.tokens)?, scalar(ratio))
            else {
                return Ok(None);
            };
            stops.push((color, f64::from_bits(ratio) as f32));
        }
        let mut inks = [0u32; 8];
        let mut positions = [0f32; 8];
        for ((ink, position), (color, ratio)) in inks.iter_mut().zip(&mut positions).zip(stops) {
            *ink = self.ink(color, context)?.0;
            *position = ratio;
        }
        let mut bytes = Vec::with_capacity(GRADIENT_TEMPLATE_LEN);
        bytes.extend_from_slice(&[
            u8::try_from(mode).map_err(|_| INVALID)?,
            u8::try_from(slots.len()).map_err(|_| INVALID)?,
            0,
            0,
        ]);
        for value in [angle].into_iter().chain(center) {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        for ink in inks {
            bytes.extend_from_slice(&ink.to_le_bytes());
        }
        for position in positions {
            bytes.extend_from_slice(&position.to_le_bytes());
        }
        let bytes: [u8; GRADIENT_TEMPLATE_LEN] = bytes.try_into().map_err(|_| INVALID)?;
        GradientTemplateDesc::decode_verify_and_relocate(
            &bytes,
            count(self.inks.len())?,
            &PoolRelocationBase::default(),
            |schema, slot| context.tokens.color(schema, slot),
        )?;
        Ok(Some(intern(&mut self.gradients, bytes, (1 << 29) - 1)?))
    }

    fn image(
        &mut self,
        expr: &Expr,
        context: &BindingContext<'_>,
    ) -> Result<Option<u32>, LoadError> {
        let checked = context.checked;
        let field =
            |name| record_field(checked, expr, name).filter(|value| value.ty != TY_NULL_LITERAL);
        let Some(src) = field("src")
            .filter(|v| v.ty == TY_ASSET_IMAGE_ID)
            .and_then(scalar)
        else {
            return Ok(None);
        };
        let asset_id = u32::try_from(src).map_err(|_| INVALID)?;
        if !checked
            .resources
            .assets
            .get(usize::try_from(asset_id).map_err(|_| INVALID)?)
            .is_some_and(|asset| asset.kind == 2)
        {
            return Err(INVALID);
        }
        let option = |key, names: &[&str]| -> Option<u8> {
            let Some(value) = field(key) else {
                return Some(0);
            };
            variant_index(value, names, checked)
        };
        let (Some(fit), Some(repeat), Some(sampling)) = (
            option("fit", &["fill", "contain", "cover", "scale_down"]),
            option("repeat", &["none", "x", "y", "both"]),
            option("sampling", &["linear", "nearest"]),
        ) else {
            return Ok(None);
        };
        let slices = if let Some(slice) = field("slice") {
            let Some(slices) = nine_slice(checked, slice)? else {
                return Ok(None);
            };
            slices
        } else {
            [0.0; 4]
        };
        let tint = if let Some(tint) = field("tint") {
            let Some(ink) = StaticInk::from_expr(tint, &context.tokens)? else {
                return Ok(None);
            };
            ink
        } else {
            StaticInk::Rgba([1f32.to_bits(); 4])
        };
        let tint = self.ink(tint, context)?;
        let mut bytes = Vec::with_capacity(BG_IMAGE_TEMPLATE_LEN);
        bytes.extend_from_slice(&asset_id.to_le_bytes());
        bytes.extend_from_slice(&tint.0.to_le_bytes());
        bytes.extend_from_slice(&[fit, repeat, sampling, 0]);
        bytes.extend_from_slice(&[0; 4]);
        for slice in slices {
            bytes.extend_from_slice(&slice.to_le_bytes());
        }
        let bytes: [u8; BG_IMAGE_TEMPLATE_LEN] = bytes.try_into().map_err(|_| INVALID)?;
        BgImageTemplateDesc::decode_verify_and_relocate(
            &bytes,
            count(checked.resources.assets.len())?,
            count(self.inks.len())?,
            &PoolRelocationBase::default(),
            |schema, slot| context.tokens.color(schema, slot),
        )?;
        Ok(Some(intern(&mut self.images, bytes, u32::MAX)?))
    }

    fn clamp(
        &mut self,
        args: &[Expr; 3],
        context: &BindingContext<'_>,
    ) -> Result<Option<u32>, LoadError> {
        let [min, preferred, max] = args;
        let (Some(min), Some(preferred), Some(max)) = (
            clamp_operand(min, &context.tokens)?,
            clamp_operand(preferred, &context.tokens)?,
            clamp_operand(max, &context.tokens)?,
        ) else {
            return Ok(None);
        };
        let mut record = [0u64; 3];
        for (slot, operand) in record.iter_mut().zip([min, preferred, max]) {
            *slot = match operand {
                ClampOperand::Raw(raw) => raw,
                ClampOperand::Calc(terms) => {
                    length_word(LEN_TAG_STATIC_CALC, self.calc(terms, context.role)?)
                }
            };
        }
        Ok(Some(intern(
            &mut self.clamps,
            record,
            CALC_POOL_INDEX_MASK,
        )?))
    }

    fn calc(&mut self, terms: CalcTerms, role: BundleRole) -> Result<u32, LoadError> {
        if role == BundleRole::Mod && calc_flags(&terms).1 {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        intern(&mut self.calcs, terms, CALC_POOL_INDEX_MASK)
    }

    pub(super) fn finish(self) -> Result<Vec<Section>, LoadError> {
        let mut sizing = Vec::new();
        sizing.extend_from_slice(&count(self.clamps.len())?.to_le_bytes());
        sizing.extend_from_slice(&count(self.calcs.len())?.to_le_bytes());
        sizing.extend_from_slice(&[0; 8]);
        let size_count = count(self.clamps.len() + self.calcs.len())?;
        for clamp in self.clamps {
            for length in clamp {
                sizing.extend_from_slice(&length.to_le_bytes());
            }
        }
        for calc in self.calcs {
            let (percent, viewport) = calc_flags(&calc);
            sizing.extend_from_slice(&[
                u8::try_from(calc.len()).map_err(|_| INVALID)?,
                u8::from(percent),
                u8::from(viewport),
                0,
            ]);
            for (tag, bits) in calc {
                sizing.extend_from_slice(&tag.to_le_bytes());
                sizing.extend_from_slice(&bits.to_le_bytes());
            }
        }
        let mut ink = Vec::new();
        for count in [
            count(self.inks.len())?,
            count(self.gradients.len())?,
            count(self.images.len())?,
            0,
        ] {
            ink.extend_from_slice(&count.to_le_bytes());
        }
        let ink_count = count(self.inks.len() + self.gradients.len() + self.images.len())?;
        for rgba in self.inks {
            for value in rgba {
                ink.extend_from_slice(&value.to_le_bytes());
            }
        }
        for gradient in self.gradients {
            ink.extend(gradient);
        }
        for image in self.images {
            ink.extend(image);
        }
        let mut metrics = Vec::new();
        let metrics_count = count(self.metrics.len())?;
        metrics.extend_from_slice(&metrics_count.to_le_bytes());
        metrics.extend_from_slice(&[0; 12]);
        for record in self.metrics {
            record.write(&mut metrics);
        }
        Ok(vec![
            Section {
                kind: SectionKind::SizingAndCalcPool,
                count: size_count,
                bytes: sizing,
            },
            Section {
                kind: SectionKind::InkAndGradient,
                count: ink_count,
                bytes: ink,
            },
            Section {
                kind: SectionKind::TextMetricsPool,
                count: metrics_count,
                bytes: metrics,
            },
        ])
    }
}

fn style_binding_sites(
    program: &LinkedProgram,
    checked: &Checked,
) -> Result<BTreeSet<(u16, u32)>, LoadError> {
    let mut sites = BTreeSet::new();
    for (id, owner) in checked.owners.iter().enumerate() {
        let id = u16::try_from(id).map_err(|_| CAPACITY)?;
        for node in owner.node.descendants() {
            if node.kind() == SyntaxKind::Property {
                sites.insert((id, node.range().start));
            } else if let Some(node) = ast::Node::cast(node)
                && let Some(actuals) = node.actuals()
            {
                let params = node
                    .name()
                    .and_then(|name| program.resolve(owner.module, &crate::typecheck::name(&name)))
                    .and_then(|symbol| ast::Component::cast(symbol.node.clone()))
                    .and_then(|comp| comp.parameters());
                for actual in actuals.arguments() {
                    let Some(key) = actual.key() else {
                        continue;
                    };
                    let key = key.syntax().text().trim();
                    let is_param = params.as_ref().is_some_and(|params| {
                        params.parameters().any(|param| {
                            param.mode() != ast::ParamMode::RootProps
                                && param
                                    .name()
                                    .is_some_and(|name| name.syntax().text().trim() == key)
                        })
                    });
                    if !is_param {
                        sites.insert((id, actual.syntax().range().start));
                    }
                }
            }
        }
    }
    Ok(sites)
}

fn intern<T: PartialEq>(entries: &mut Vec<T>, value: T, max: u32) -> Result<u32, LoadError> {
    if let Some(index) = entries.iter().position(|entry| *entry == value) {
        return count(index);
    }
    let index = count(entries.len())?;
    if index > max {
        return Err(CAPACITY);
    }
    entries.push(value);
    Ok(index)
}

fn record_field<'a>(checked: &Checked, expr: &'a Expr, name: &str) -> Option<&'a Expr> {
    let E::Composite { slots } = &expr.kind else {
        return None;
    };
    let (id, _) = checked.types.field(expr.ty, name)?;
    slots
        .iter()
        .find(|(slot, _)| *slot == id)
        .map(|(_, value)| value)
}

fn variant_index(value: &Expr, variants: &[&str], checked: &Checked) -> Option<u8> {
    let index = if let E::Enum {
        variant,
        payload: None,
    } = &value.kind
    {
        let (member, _) = checked
            .types
            .get(value.ty)?
            .members
            .get(usize::from(*variant))?;
        variants.iter().position(|n| n == member)?
    } else {
        let hash = scalar(value).filter(|_| value.ty == TY_U64_ID)?;
        variants
            .iter()
            .position(|n| blake3_64(n.as_bytes()) == hash)?
    };
    u8::try_from(index).ok()
}

fn nine_slice(checked: &Checked, record: &Expr) -> Result<Option<[f32; 4]>, LoadError> {
    if !matches!(record.kind, E::Composite { .. }) {
        return Ok(None);
    }
    let mut slices = [0.0; 4];
    for (slice, edge) in slices.iter_mut().zip(["top", "bottom", "start", "end"]) {
        let Some(value) = record_field(checked, record, edge) else {
            continue;
        };
        let Some(absolute) = slice_pixels(value)? else {
            return Ok(None);
        };
        *slice = absolute;
    }
    Ok(Some(slices))
}

fn slice_pixels(expr: &Expr) -> Result<Option<f32>, LoadError> {
    if expr.ty == TY_INT_ID && scalar(expr) == Some(0) {
        return Ok(Some(0.0));
    }
    let Some(terms) = calc_terms(expr) else {
        return Ok(None);
    };
    let mut terms = terms.iter();
    let Some((&unit, &bits)) = terms.next() else {
        return Ok(Some(0.0));
    };
    if terms.next().is_some() {
        return Ok(None);
    }
    let pixels = f32::from_bits(bits);
    if pixels < 0.0 {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    // The ABI stores pixels with no unit tag. dp/rem/% and viewport lengths
    // require runtime inputs, so the binding keeps its expression path.
    Ok((unit == LEN_TAG_PX).then_some(pixels))
}

fn size_length(expr: &Expr) -> &Expr {
    if let E::Unary {
        opcode: OP_PURE_ARITH,
        mode: dag::ARITH_LENGTH_TO_SIZE,
        value,
    } = &expr.kind
    {
        value
    } else {
        expr
    }
}

fn clamp_arguments(expr: &Expr) -> Option<&[Expr; 3]> {
    if expr.ty == TY_SIZE_SPEC_ID
        && let E::Apply {
            opcode: OP_CONSTRUCT_SIZE | OP_PURE_CLAMP,
            args,
            ..
        } = &expr.kind
    {
        return args.as_slice().try_into().ok();
    }
    None
}

enum ClampOperand {
    Raw(u64),
    Calc(CalcTerms),
}

fn clamp_operand(expr: &Expr, tokens: &LocalTokens) -> Result<Option<ClampOperand>, LoadError> {
    let expr = size_length(expr);
    if let Some(raw) = scalar(expr).filter(|_| matches!(expr.ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID)) {
        return Ok(Some(ClampOperand::Raw(raw)));
    }
    if expr.ty == TY_LENGTH_ID
        && let E::Load {
            opcode: OP_LOAD_TOKEN,
            a,
            b,
        } = &expr.kind
        && *a >= 2
    {
        let (schema, slot, tag) = tokens.address(*a, *b, expr.ty)?;
        if tag != 1 {
            return Err(LoadError::TokenAbiMismatch);
        }
        return Ok(Some(ClampOperand::Raw(length_word(
            9,
            token_word(schema, slot),
        ))));
    }
    Ok(calc_terms(expr).map(ClampOperand::Calc))
}

fn token_word(schema: u8, slot: u16) -> u32 {
    u32::from(schema) << 16 | u32::from(slot)
}

fn length_word(tag: u32, bits: u32) -> u64 {
    u64::from(tag) << 32 | u64::from(bits)
}

fn calc_flags(terms: &CalcTerms) -> (bool, bool) {
    (
        terms.contains_key(&LENGTH_PERCENT),
        terms
            .keys()
            .any(|&tag| (LEN_TAG_VW..=LEN_TAG_VMAX).contains(&tag)),
    )
}

fn calc_terms(expr: &Expr) -> Option<CalcTerms> {
    fn factor(expr: &Expr) -> Option<f32> {
        let bits = scalar(expr)?;
        let value = match expr.ty {
            TY_INT_ID => bits as i64 as f32,
            TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID => f64::from_bits(bits) as f32,
            _ => return None,
        };
        value.is_finite().then_some(value)
    }

    fn accumulate(expr: &Expr, weight: f32, values: &mut BTreeMap<u32, f32>) -> Option<()> {
        if expr.ty != TY_LENGTH_ID {
            return None;
        }
        if let Some(bits) = scalar(expr) {
            let (tag, bits) = length_parts(bits);
            if !matches!(
                tag,
                LEN_TAG_PX | LEN_TAG_DP | LEN_TAG_REM | LENGTH_PERCENT | LEN_TAG_VW..=LEN_TAG_VMAX
            ) {
                return None;
            }
            *values.entry(tag).or_default() += f32::from_bits(bits) * weight;
            return Some(());
        }
        match &expr.kind {
            E::Binary {
                opcode: OP_PURE_ARITH,
                mode: mode @ (dag::ARITH_ADD | dag::ARITH_SUB),
                left,
                right,
            } => {
                accumulate(left, weight, values)?;
                accumulate(
                    right,
                    if *mode == dag::ARITH_SUB {
                        -weight
                    } else {
                        weight
                    },
                    values,
                )
            }
            E::Binary {
                opcode: OP_PURE_ARITH,
                mode: dag::ARITH_MUL,
                left,
                right,
            } => {
                if left.ty == TY_LENGTH_ID {
                    accumulate(left, weight * factor(right)?, values)
                } else {
                    accumulate(right, weight * factor(left)?, values)
                }
            }
            E::Binary {
                opcode: OP_PURE_ARITH,
                mode: dag::ARITH_DIV,
                left,
                right,
            } => accumulate(
                left,
                weight / factor(right).filter(|&factor| factor != 0.0)?,
                values,
            ),
            E::Unary {
                opcode: OP_PURE_ARITH,
                mode: dag::ARITH_NEG,
                value,
            } => accumulate(value, -weight, values),
            _ => None,
        }
    }
    let mut values = BTreeMap::new();
    accumulate(expr, 1.0, &mut values)?;
    if values.len() > 8 || values.values().any(|val| !val.is_finite()) {
        return None;
    }
    Some(
        values
            .into_iter()
            .filter(|(_, val)| *val != 0.0)
            .map(|(tag, val)| (tag, val.to_bits()))
            .collect(),
    )
}

fn count_dynamic_slots(expr: &Expr, admission: &mut StaticAdmissionSummary) {
    let mut work = vec![expr];
    while let Some(expr) = work.pop() {
        match &expr.kind {
            E::Unary { value, .. }
            | E::Field {
                receiver: value, ..
            }
            | E::VariantPayload { value, .. }
            | E::Wrap(value)
            | E::RichList(value) => work.push(value),
            E::Binary {
                opcode,
                left,
                right,
                ..
            } => {
                if *opcode == OP_PURE_ARITH && expr.ty == TY_LENGTH_ID {
                    admission.dynamic_clamp_calc_slots =
                        admission.dynamic_clamp_calc_slots.saturating_add(1);
                }
                work.extend([left.as_ref(), right.as_ref()]);
            }
            E::Coalesce { left, right }
            | E::Index {
                receiver: left,
                index: right,
                ..
            } => work.extend([left.as_ref(), right.as_ref()]),
            E::Branch { condition, yes, no } => {
                work.extend([condition.as_ref(), yes.as_ref(), no.as_ref()])
            }
            E::Composite { slots } => work.extend(slots.iter().map(|(_, expr)| expr)),
            E::Enum { payload, .. } => work.extend(payload.as_deref()),
            E::Format(parts) => work.extend(parts.iter().map(|(expr, _)| expr)),
            E::Apply { opcode, args, .. } => {
                let slots = match *opcode {
                    OP_BUILD_GRADIENT => Some(&mut admission.dynamic_gradient_slots),
                    OP_CONSTRUCT_SIZE | OP_PURE_CLAMP
                        if matches!(expr.ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID) && args.len() == 3 =>
                    {
                        Some(&mut admission.dynamic_clamp_calc_slots)
                    }
                    OP_PURE_COLOR_OP => Some(&mut admission.dynamic_ink_slots),
                    _ => None,
                };
                if let Some(slots) = slots {
                    *slots = slots.saturating_add(1);
                }
                work.extend(args);
            }
            E::Rich(values) => work.extend(values),
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    FontFamily,
    FontSize,
    FontWeight,
    LineHeight,
    TextAlign,
    FontStyle,
    FontNumeric,
    LetterSpacing,
    Lang,
    OverflowWrap,
}

impl Metric {
    const ALL: [Self; 10] = [
        Self::FontFamily,
        Self::FontSize,
        Self::FontWeight,
        Self::LineHeight,
        Self::TextAlign,
        Self::FontStyle,
        Self::FontNumeric,
        Self::LetterSpacing,
        Self::Lang,
        Self::OverflowWrap,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::FontFamily => "font_family",
            Self::FontSize => "font_size",
            Self::FontWeight => "font_weight",
            Self::LineHeight => "line_height",
            Self::TextAlign => "text_align",
            Self::FontStyle => "font_style",
            Self::FontNumeric => "font_numeric",
            Self::LetterSpacing => "letter_spacing",
            Self::Lang => "lang",
            Self::OverflowWrap => "overflow_wrap",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    fn style_index(self) -> Option<u8> {
        let index = Self::ALL
            .into_iter()
            .filter(|&field| field != Self::TextAlign)
            .position(|field| field == self)?;
        u8::try_from(index).ok()
    }

    fn variants(self) -> &'static [&'static str] {
        match self {
            Self::TextAlign => &["start", "end", "left", "right", "center", "justify"],
            Self::FontStyle => &["normal", "italic"],
            Self::FontNumeric => &["proportional", "tabular"],
            Self::OverflowWrap => &["normal", "anywhere"],
            _ => &[],
        }
    }

    fn accepts_token(self, checked: &Checked, ty: u16, tag: u8) -> bool {
        match self {
            Self::FontFamily | Self::Lang => ty == TY_STRING_ID,
            Self::FontSize | Self::LetterSpacing => ty == TY_LENGTH_ID,
            Self::FontWeight => ty == TY_INT_ID,
            Self::LineHeight => ty == TY_RATIO_SCALE_ID,
            _ => {
                tag == SLOT_TYPE_TAG_DISCRETE_ENUM
                    && checked.types.get(ty).is_some_and(|ty| {
                        ty.members
                            .iter()
                            .all(|(name, _)| self.variants().contains(&name.as_str()))
                    })
            }
        }
    }
}

// Each column is eight bytes: provenance, literal length unit or TextStyle
// member number, two zero bytes, then literal bits or a packed token address.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum MetricValue {
    #[default]
    Inherit,
    Literal {
        unit: u8,
        bits: u32,
    },
    Token(u32),
    TextStyleField {
        member: u8,
        address: u32,
    },
}

impl MetricValue {
    fn literal(self) -> Option<(u8, u32)> {
        if let Self::Literal { unit, bits } = self {
            Some((unit, bits))
        } else {
            None
        }
    }

    fn write(self, bytes: &mut Vec<u8>) {
        let (provenance, detail, bits) = match self {
            Self::Inherit => (0, 0, 0),
            Self::Literal { unit, bits } => (1, unit, bits),
            Self::Token(address) => (2, 0, address),
            Self::TextStyleField { member, address } => (3, member, address),
        };
        bytes.extend_from_slice(&[provenance, detail, 0, 0]);
        bytes.extend_from_slice(&bits.to_le_bytes());
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Metrics([MetricValue; 10]);

impl Metrics {
    fn write(self, bytes: &mut Vec<u8>) {
        for field in self.0 {
            field.write(bytes);
        }
    }

    /// Project literal columns onto the loader's bounds verifier. Alignment
    /// and the provenance columns belong solely to TextMetrics.
    fn style_slots(self) -> [[u32; 4]; 4] {
        let fields = self.0.map(MetricValue::literal);
        let [
            family,
            size,
            weight,
            height,
            _,
            style,
            numeric,
            spacing,
            lang,
            wrap,
        ] = fields;
        let pm = [
            family, size, weight, height, style, numeric, spacing, lang, wrap,
        ]
        .into_iter()
        .enumerate()
        .fold(0u32, |mask, (i, v)| mask | (u32::from(v.is_some()) << i));
        let bits = |value: Option<(u8, u32)>| value.map_or(0, |(_, bits)| bits);
        let unit = |value: Option<(u8, u32)>| value.map_or(0, |(unit, _)| u32::from(unit));
        [
            [
                pm,
                bits(family),
                bits(weight) | (bits(lang) << 16),
                bits(style) | (bits(numeric) << 8) | (bits(wrap) << 16),
            ],
            [unit(size), bits(size), bits(height), 0],
            [unit(spacing), bits(spacing), 0, 0],
            [0; 4],
        ]
    }
}

impl Pools {
    fn bind_metrics(
        &mut self,
        expr: &Expr,
        name: &str,
        package: usize,
        context: &BindingContext<'_>,
    ) -> Result<Option<u32>, LoadError> {
        let mut metrics = Metrics::default();
        if let Some(field) = Metric::named(name) {
            let Some(slot) = Metric::ALL
                .into_iter()
                .zip(&mut metrics.0)
                .find_map(|(candidate, slot)| (candidate == field).then_some(slot))
            else {
                return Err(INVALID);
            };
            let Some(value) = self.metric_value(field, expr, package, context)? else {
                return Ok(None);
            };
            *slot = value;
        } else if let E::Load {
            opcode: OP_LOAD_TOKEN,
            a,
            b,
        } = &expr.kind
            && *a >= 2
        {
            let (schema, slot, tag) = context.tokens.address(*a, *b, expr.ty)?;
            if tag != TEXT_STYLE_TAG {
                return Ok(None);
            }
            for (field, value) in Metric::ALL.into_iter().zip(&mut metrics.0) {
                if let Some(member) = field.style_index() {
                    *value = MetricValue::TextStyleField {
                        member,
                        address: token_word(schema, slot),
                    };
                }
            }
        } else {
            let prev_calcs = self.calcs.len();
            let Some(record) = self.style_record(
                context.checked,
                package,
                expr,
                context.role,
                Some(&context.tokens),
            )?
            else {
                self.calcs.truncate(prev_calcs);
                return Ok(None);
            };
            metrics = record;
        }
        self.verify_text_style(context.checked, context.role, metrics.style_slots())?;
        if let Some(&id) = self.metrics_ids.get(&metrics) {
            return Ok(Some(id));
        }
        let id = count(self.metrics.len())?;
        self.metrics.push(metrics);
        self.metrics_ids.insert(metrics, id);
        Ok(Some(id))
    }

    fn style_record(
        &mut self,
        checked: &Checked,
        package: usize,
        expr: &Expr,
        role: BundleRole,
        tokens: Option<&LocalTokens>,
    ) -> Result<Option<Metrics>, LoadError> {
        let E::Composite { slots } = &expr.kind else {
            return Ok(None);
        };
        let nominal = checked.types.get(expr.ty).ok_or(INVALID)?;
        let mut metrics = Metrics::default();
        for (index, expr) in slots {
            let (name, _) = nominal.members.get(usize::from(*index)).ok_or(INVALID)?;
            let Some((field, slot)) = Metric::ALL
                .into_iter()
                .zip(&mut metrics.0)
                .find(|(field, _)| field.name() == name && *field != Metric::TextAlign)
            else {
                return Ok(None);
            };
            let Some(value) = self.metric_field(field, expr, checked, package, role, tokens)?
            else {
                return Ok(None);
            };
            *slot = value;
        }
        Ok(Some(metrics))
    }

    fn metric_value(
        &mut self,
        field: Metric,
        value: &Expr,
        package: usize,
        context: &BindingContext<'_>,
    ) -> Result<Option<MetricValue>, LoadError> {
        self.metric_field(
            field,
            value,
            context.checked,
            package,
            context.role,
            Some(&context.tokens),
        )
    }

    fn metric_field(
        &mut self,
        field: Metric,
        value: &Expr,
        checked: &Checked,
        package: usize,
        role: BundleRole,
        tokens: Option<&LocalTokens>,
    ) -> Result<Option<MetricValue>, LoadError> {
        if let E::Load {
            opcode: OP_LOAD_TOKEN,
            a,
            b,
        } = &value.kind
            && *a >= 2
            && let Some(tokens) = tokens
        {
            let (schema, slot, tag) = tokens.address(*a, *b, value.ty)?;
            return Ok(field
                .accepts_token(checked, value.ty, tag)
                .then_some(MetricValue::Token(token_word(schema, slot))));
        }
        let bits = match field {
            Metric::FontSize | Metric::LetterSpacing => {
                let Some((unit, bits)) = self.metric_length(value, role)? else {
                    return Ok(None);
                };
                return Ok(Some(MetricValue::Literal { unit, bits }));
            }
            Metric::FontFamily => {
                let Some(name) = text(value).filter(|_| value.ty == TY_STRING_ID) else {
                    return Ok(None);
                };
                checked.resources.font_id(package, name).ok_or(INVALID)?
            }
            Metric::FontWeight => {
                let Some(weight) = scalar(value).filter(|_| value.ty == TY_INT_ID) else {
                    return Ok(None);
                };
                u32::from(u16::try_from(weight).map_err(|_| LoadError::ModPolicyOrBoundsViolation)?)
            }
            Metric::LineHeight => {
                let Some(height) = scalar(value).filter(|_| value.ty == TY_RATIO_SCALE_ID) else {
                    return Ok(None);
                };
                (f64::from_bits(height) as f32).to_bits()
            }
            Metric::Lang if value.ty == TY_NULL_LITERAL => 0,
            Metric::Lang => {
                let Some(name) = text(value).filter(|_| base(value.ty) == TY_STRING_ID) else {
                    return Ok(None);
                };
                let locale = checked
                    .resources
                    .locales
                    .iter()
                    .position(|locale| locale == name)
                    .ok_or(INVALID)?;
                u32::from(u16::try_from(locale).map_err(|_| CAPACITY)?)
            }
            _ => {
                let Some(index) = variant_index(value, field.variants(), checked) else {
                    return Ok(None);
                };
                u32::from(index)
            }
        };
        Ok(Some(MetricValue::Literal { unit: 0, bits }))
    }

    fn metric_length(
        &mut self,
        value: &Expr,
        role: BundleRole,
    ) -> Result<Option<(u8, u32)>, LoadError> {
        if value.ty != TY_LENGTH_ID {
            return Ok(None);
        }
        let (tag, bits) = if let Some(bits) = scalar(value) {
            length_parts(bits)
        } else if let Some(terms) = calc_terms(value) {
            let mut iter = terms.iter();
            match (iter.next(), iter.next()) {
                (None, _) => (LEN_TAG_PX, 0),
                (Some((&tag, &bits)), None) => (tag, bits),
                _ => (LEN_TAG_STATIC_CALC, self.calc(terms, role)?),
            }
        } else {
            return Ok(None);
        };
        Ok(Some((u8::try_from(tag).map_err(|_| INVALID)?, bits)))
    }

    fn verify_text_style(
        &self,
        checked: &Checked,
        role: BundleRole,
        slots: [[u32; 4]; 4],
    ) -> Result<(), LoadError> {
        TextStyleTokenSlots::decode_verify_and_relocate(
            slots,
            count(checked.resources.fonts.len())?,
            count(self.calcs.len())?,
            &PoolRelocationBase::default(),
            role,
            |id| (usize::from(id) < checked.resources.locales.len()).then_some(id),
            |id| self.calcs.get(id as usize).map(calc_flags),
        )?;
        Ok(())
    }
}

pub(super) fn resources(
    resources: &Resources,
    strings: &mut Strings,
) -> Result<Section, LoadError> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&count(resources.assets.len())?.to_le_bytes());
    bytes.extend_from_slice(&count(resources.fonts.len())?.to_le_bytes());
    bytes.extend_from_slice(&[0; 8]);
    for asset in &resources.assets {
        bytes.extend_from_slice(&asset.digest);
        bytes.extend_from_slice(&strings.id(&asset.path)?.to_le_bytes());
        bytes.extend_from_slice(&count(asset.bytes.len())?.to_le_bytes());
        bytes.extend_from_slice(&asset.decoded_bytes.to_le_bytes());
        bytes.extend_from_slice(&[asset.kind, 0, 0, 0]);
    }
    for font in &resources.fonts {
        for lane in font.metrics {
            bytes.extend_from_slice(&lane.to_le_bytes());
        }
    }
    for font in &resources.fonts {
        bytes.extend_from_slice(&strings.id(&font.family)?.to_le_bytes());
        bytes.extend_from_slice(&count(font.assets.len())?.to_le_bytes());
        bytes.extend_from_slice(&count(font.fallbacks.len())?.to_le_bytes());
        for id in &font.assets {
            bytes.extend_from_slice(&id.to_le_bytes());
        }
        for name in &font.fallbacks {
            bytes.extend_from_slice(&strings.id(name)?.to_le_bytes());
        }
    }
    Ok(Section {
        kind: SectionKind::AssetAndFontTable,
        count: count(resources.assets.len())?,
        bytes,
    })
}

pub(super) fn tokens(
    program: &LinkedProgram,
    checked: &Checked,
    strings: &mut Strings,
    pools: &mut Pools,
    role: BundleRole,
    profile: &MountProfile,
) -> Result<Section, LoadError> {
    let mut bytes = Vec::new();
    let mut schemas = checked
        .tokens
        .definitions
        .values()
        .filter_map(|s| Some((s.id?, s)))
        .collect::<Vec<_>>();
    schemas.sort_unstable_by_key(|(id, _)| *id);
    bytes.extend_from_slice(&count(schemas.len())?.to_le_bytes());
    bytes.extend_from_slice(&count(checked.tokens.themes.len())?.to_le_bytes());
    bytes.extend_from_slice(&[0; 8]);
    let mut slots = 0usize;
    for (id, schema) in schemas {
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&[0; 2]);
        bytes.extend_from_slice(&count(schema.fields.len())?.to_le_bytes());
        let package = program.modules.get(schema.module).ok_or(INVALID)?.package;
        for slot in schema.fields.values() {
            slots += write_value(
                &mut bytes,
                strings,
                pools,
                checked,
                role,
                profile,
                package,
                slot.id,
                slot.abi.slot_type_tag,
                slot.value.as_ref().ok_or(INVALID)?,
            )?;
        }
    }
    for theme in &checked.tokens.themes {
        let schema = checked
            .tokens
            .definitions
            .get(&theme.schema)
            .ok_or(INVALID)?;
        bytes.extend_from_slice(&strings.id(&theme.name)?.to_le_bytes());
        bytes.extend_from_slice(&schema.id.unwrap_or(IMPORTED_SCHEMA_ID).to_le_bytes());
        bytes.extend_from_slice(&[theme.diff_mask, u8::from(theme.exported)]);
        bytes.extend_from_slice(&count(theme.values.len())?.to_le_bytes());
        let package = program.modules.get(schema.module).ok_or(INVALID)?.package;
        for (key, value) in &theme.values {
            let slot = schema.fields.get(key).ok_or(INVALID)?;
            let index = if schema.id.is_some() {
                slot.id
            } else {
                checked
                    .tokens
                    .import_id(theme.schema, key)
                    .ok_or(LoadError::TokenAbiMismatch)?
            };
            slots += write_value(
                &mut bytes,
                strings,
                pools,
                checked,
                role,
                profile,
                package,
                index,
                slot.abi.slot_type_tag,
                value,
            )?;
        }
    }
    Ok(Section {
        kind: SectionKind::RawTokenTables,
        count: count(slots)?,
        bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn write_value(
    bytes: &mut Vec<u8>,
    strings: &mut Strings,
    pools: &mut Pools,
    checked: &Checked,
    role: BundleRole,
    profile: &MountProfile,
    package: usize,
    index: u16,
    kind: u8,
    value: &Expr,
) -> Result<usize, LoadError> {
    bytes.extend_from_slice(&index.to_le_bytes());
    bytes.extend_from_slice(&[kind, 0]);
    if kind == TEXT_STYLE_TAG {
        let slots = pools
            .style_record(checked, package, value, role, None)?
            .ok_or(INVALID)?
            .style_slots();
        pools.verify_text_style(checked, role, slots)?;
        write_slots(bytes, &slots);
        return Ok(4);
    }
    let raw = match &value.kind {
        E::Constant(Constant::Color(bits)) => {
            verify_static_rgba_slot(
                bits.map(f32::from_bits),
                role,
                profile.allow_mod_hdr_headroom,
            )?;
            write_slots(bytes, &[*bits]);
            return Ok(1);
        }
        E::Constant(Constant::String(string)) => u64::from(strings.id(string)?),
        E::Constant(Constant::Bits(bits)) => *bits,
        E::Enum {
            variant,
            payload: None,
        } => u64::from(*variant),
        _ => return Err(LoadError::TokenAbiMismatch),
    };
    bytes.extend_from_slice(&raw.to_le_bytes());
    bytes.extend_from_slice(&[0; 8]);
    Ok(1)
}

fn write_slots(bytes: &mut Vec<u8>, slots: &[[u32; 4]]) {
    for slot in slots {
        for field in slot {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
    }
}
