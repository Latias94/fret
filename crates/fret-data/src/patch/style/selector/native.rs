use fret_core::{NodeId, UiTree, layout::Length};
use fret_syntax::{SyntaxElement, SyntaxKind as Kind, SyntaxNode, TextRange, ast};
use smol_str::SmolStr;

use super::{AttributeValue, Compound, IndexKey, Selector, Tier, class_bit, pseudo, runtime_attr};
use crate::blueprint::{BlueprintError, SourceSpan};
use crate::patch::{CompiledModule, canonical_property};
use crate::schema::property_kind;
use crate::value::UiValue;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Native {
    pub(super) tier: Tier,
    pub(super) common_tag: SmolStr,
    pub(super) endpoint: Option<(SmolStr, SmolStr)>,
    pub(super) included: Vec<Vec<Compound>>,
    pub(super) alternatives: Vec<Selector>,
}

impl Selector {
    pub(in crate::patch::style) fn native_inline() -> Self {
        Self {
            positive: Compound::default(),
            excluded: Vec::new(),
            specificity: (0, 0, 0),
            native: Some(Box::new(Native {
                tier: Tier::Base,
                common_tag: SmolStr::default(),
                endpoint: None,
                included: Vec::new(),
                alternatives: Vec::new(),
            })),
        }
    }

    pub(in crate::patch::style) fn bind_instance_root(
        &mut self,
        is_callee: &impl Fn(&str) -> bool,
        span: SourceSpan,
    ) -> Result<(), BlueprintError> {
        if self.native_endpoint().is_none() {
            let tag = self.positive.tag.as_str();
            if if tag.is_empty() {
                !self.positive.parts.is_empty()
            } else {
                !is_callee(tag)
            } || self.uses_own_handle_on_arm()
            {
                return Err(BlueprintError::new(
                    span,
                    "instance style must target the callee root or a public endpoint",
                ));
            }
            self.positive.tag = SmolStr::default();
        }
        let Some(native) = &mut self.native else {
            return Ok(());
        };
        native.common_tag = self.positive.tag.clone();
        for arm in &mut native.alternatives {
            arm.bind_instance_root(is_callee, span)?;
        }
        Ok(())
    }

    fn uses_own_handle_on_arm(&self) -> bool {
        self.own_compounds()
            .any(|compound| compound.parts.iter().any(|(handle, _)| *handle))
    }

    /// Lowers one Native selector fragment into owned selector facts.
    pub fn from_native_text(text: &str) -> Result<Self, BlueprintError> {
        Self::from_native_fragment(text, SourceSpan::default())
    }

    /// Lowers a selector node from a CST whose parse diagnostics have been checked.
    pub fn from_native_cst(cst: &SyntaxNode, file_id: u32) -> Result<Self, BlueprintError> {
        let lower = Lower {
            origin: SourceSpan {
                file_id,
                ..SourceSpan::default()
            },
        };
        lower.selector(cst)
    }

    /// Returns the component and public part name that require endpoint binding.
    pub fn native_endpoint(&self) -> Option<(&str, &str)> {
        let (component, part) = self.native.as_ref()?.endpoint.as_ref()?;
        Some((component, part))
    }

    pub(in crate::patch::style) fn from_native_fragment(
        text: &str,
        origin: SourceSpan,
    ) -> Result<Self, BlueprintError> {
        let parse = fret_syntax::parse_selector(text);
        let lower = Lower { origin };
        if let Some(diagnostic) = parse.diagnostics().first() {
            return Err(lower.error(diagnostic.range, &diagnostic.message));
        }
        let root = parse.root();
        let cst = root
            .children()
            .find(|node| node.kind() == Kind::Selector)
            .ok_or_else(|| lower.error(root.range(), "expected a Native selector"))?;
        lower.selector(&cst)
    }

    pub(in crate::patch::style) fn and_native(&mut self, mut predicate: Self) {
        let Some(native) = &mut self.native else {
            return;
        };
        let Some(pred) = predicate.native.take() else {
            return;
        };
        native.tier = Tier::Refined;
        self.positive.class_bits |= predicate.positive.class_bits;
        self.positive.states |= predicate.positive.states;
        self.positive.rtl |= predicate.positive.rtl;
        self.positive
            .parts
            .extend(predicate.positive.parts.iter().cloned());
        self.positive
            .attrs
            .extend(predicate.positive.attrs.iter().cloned());
        self.excluded.extend(predicate.excluded.iter().cloned());
        native.included.extend(pred.included.iter().cloned());
        predicate.native = Some(pred);
        for alternative in &mut native.alternatives {
            alternative.and_native(predicate.clone());
        }
    }

    pub(in crate::patch::style) fn add_alternative(&mut self, alternative: Self) {
        if let Some(native) = &mut self.native {
            if &native.common_tag != alternative.tag() {
                native.common_tag = SmolStr::default();
            }
            native.alternatives.push(alternative);
        }
    }

    pub(in crate::patch::style) fn admit_native_shared(
        &self,
        span: SourceSpan,
    ) -> Result<(), BlueprintError> {
        if self.index_keys().any(|key| key == IndexKey::Universal) {
            return Err(BlueprintError::new(
                span,
                "shared Native selector requires a positive tag, class, handle, or endpoint",
            ));
        }
        Ok(())
    }

    pub(in crate::patch::style) fn bind_facts(
        &mut self,
        program: &CompiledModule,
        span: SourceSpan,
        owner_tag: &str,
    ) -> Result<(), BlueprintError> {
        let tag = if self.positive.tag.is_empty() {
            owner_tag.into()
        } else {
            self.positive.tag.clone()
        };
        let bind = |compound: &mut Compound| -> Result<(), BlueprintError> {
            let tag = if compound.tag.is_empty() {
                tag.as_str()
            } else {
                &compound.tag
            };
            let attrs = std::mem::take(&mut compound.attrs);
            for (name, expected) in attrs {
                if let Some((id, ty)) = program.native_types.fact(span.file_id, &name) {
                    let valid = match &expected {
                        Some(AttributeValue::Native(value)) => {
                            program.native_types.check_fact_selector(ty, value, false)
                        }
                        Some(AttributeValue::Label(label)) => program
                            .native_types
                            .check_fact_selector(ty, &UiValue::from(label.as_str()), true),
                        _ => true,
                    };
                    if !valid {
                        return Err(BlueprintError::new(
                            span,
                            format!("selector value does not match style fact `{name}`"),
                        ));
                    }
                    compound.facts.push((id, expected));
                } else if runtime_attr(&name)
                    || property_kind(tag, &name, &program.custom_tags).is_some()
                {
                    compound.attrs.push((name, expected));
                } else {
                    return Err(BlueprintError::new(
                        span,
                        format!("unknown selector attribute `{name}`"),
                    ));
                }
            }
            Ok(())
        };
        if let Some(native) = &mut self.native {
            bind(&mut self.positive)?;
            for compound in self
                .excluded
                .iter_mut()
                .chain(native.included.iter_mut().flatten())
            {
                bind(compound)?;
            }
            for alternative in &mut native.alternatives {
                alternative.bind_facts(program, span, owner_tag)?;
            }
        }
        Ok(())
    }

    pub(in crate::patch::style) fn bind_endpoints(
        &mut self,
        resolve: &impl Fn(&str, &str) -> Option<SmolStr>,
        span: SourceSpan,
    ) -> Result<(), BlueprintError> {
        if let Some(native) = &mut self.native {
            if let Some((component, part)) = &mut native.endpoint {
                *component = resolve(component, part).ok_or_else(|| {
                    BlueprintError::new(
                        span,
                        "Native part selector requires a bound public endpoint",
                    )
                })?;
            }
            for alternative in &mut native.alternatives {
                alternative.bind_endpoints(resolve, span)?;
            }
        }
        Ok(())
    }

    pub(in crate::patch::style) fn select_arms(
        selector: &std::sync::Arc<Self>,
        visible: impl Fn(&Self) -> bool,
    ) -> Option<std::sync::Arc<Self>> {
        if selector.arms().all(&visible) {
            return Some(selector.clone());
        }
        let mut arms = selector.arms().filter(|arm| visible(arm)).cloned();
        let mut first = arms.next()?;
        first.native.as_mut()?.alternatives.clear();
        for arm in arms {
            first.add_alternative(arm);
        }
        Some(std::sync::Arc::new(first))
    }
}

struct Lower {
    origin: SourceSpan,
}

impl Lower {
    fn error(&self, range: TextRange, message: &str) -> BlueprintError {
        BlueprintError::new(
            SourceSpan {
                file_id: self.origin.file_id,
                start: self.origin.start + range.start as usize,
                len: range.len() as usize,
            },
            message,
        )
    }

    fn selector(&self, cst: &SyntaxNode) -> Result<Selector, BlueprintError> {
        if cst.kind() != Kind::Selector
            || cst.descendants().any(|node| {
                node.kind() == Kind::ErrorNode
                    || node
                        .children_with_tokens()
                        .any(|element| element.kind() == Kind::Missing)
            })
        {
            return Err(self.error(cst.range(), "expected a complete Native selector"));
        }
        let mut positive = self.compound(cst, "")?;
        let mut endpoint = None;
        let mut included = Vec::new();
        let mut excluded = Vec::new();
        let mut atoms = 0;
        let mut any_name = false;
        for child in cst.children() {
            match child.kind() {
                Kind::SelectorName => {
                    atoms += usize::from(!any_name);
                    any_name = true;
                }
                Kind::PartTail => {
                    let name = self.key(&child)?;
                    if endpoint.is_some() || atoms > 1 {
                        return Err(self.error(
                            child.range(),
                            "a public part must directly follow its component name",
                        ));
                    }
                    let mut component = std::mem::take(&mut positive.tag);
                    if let Some((_, handle)) = positive.parts.iter().find(|(handle, _)| *handle) {
                        component = format!("&{handle}").into();
                        positive.parts.retain(|(handle, _)| !handle);
                    }
                    endpoint = Some((component, name));
                }
                Kind::PredFn => {
                    let function = ast::token(&child, Kind::Ident);
                    let mut arms = Vec::new();
                    for arm in ast::children::<ast::FlatSelector>(&child) {
                        arms.push(self.compound(ast::AstNode::syntax(&arm), &positive.tag)?);
                    }
                    if arms.is_empty() {
                        return Err(self.error(child.range(), "expected a flat predicate argument"));
                    }
                    match function.as_ref().map(|token| token.text()) {
                        Some("not") => excluded.extend(arms),
                        Some("is") => included.push(arms),
                        _ => {
                            return Err(
                                self.error(child.range(), "unknown Native predicate function")
                            );
                        }
                    }
                    atoms += 1;
                }
                Kind::Ref | Kind::ClassSelector | Kind::StateSelector | Kind::Attribute => {
                    atoms += 1
                }
                _ => return Err(self.error(child.range(), "unexpected Native selector atom")),
            }
        }
        if atoms == 0 && endpoint.is_none() {
            return Err(self.error(cst.range(), "expected a Native selector atom"));
        }
        let tier = if atoms <= 1 && (endpoint.is_some() || positive.index_key().is_some()) {
            Tier::Base
        } else {
            Tier::Refined
        };
        let common_tag = positive.tag.clone();
        Ok(Selector {
            positive,
            excluded,
            specificity: (0, 0, 0),
            native: Some(Box::new(Native {
                tier,
                common_tag,
                endpoint,
                included,
                alternatives: Vec::new(),
            })),
        })
    }

    fn compound(&self, cst: &SyntaxNode, inherited_tag: &str) -> Result<Compound, BlueprintError> {
        let mut compound = Compound {
            native_facts: true,
            ..Compound::default()
        };
        let mut name_path = String::new();
        for child in cst
            .children()
            .filter(|node| node.kind() == Kind::SelectorName)
        {
            let name = ast::token(&child, Kind::Ident)
                .ok_or_else(|| self.error(child.range(), "expected a selector name"))?;
            if !name_path.is_empty() {
                name_path.push_str("::");
            }
            name_path.push_str(name.text());
        }
        compound.tag = name_path.into();
        let tag = if compound.tag.is_empty() {
            inherited_tag
        } else {
            &compound.tag
        };
        for child in cst.children() {
            match child.kind() {
                Kind::ClassSelector => {
                    let name = self.key(&child)?;
                    compound.class_bits |= class_bit(&name);
                    compound.parts.push((false, name));
                }
                Kind::StateSelector => {
                    let name = self.key(&child)?;
                    if name == "rtl" {
                        compound.rtl = true;
                    } else {
                        compound.states |= pseudo(&name).ok_or_else(|| {
                            self.error(child.range(), "unknown Native selector state")
                        })?;
                    }
                }
                Kind::Ref => {
                    let name = ast::token(&child, Kind::Ident)
                        .ok_or_else(|| self.error(child.range(), "expected a selector handle"))?;
                    compound.parts.push((true, name.text().into()));
                }
                Kind::Attribute => {
                    let name = self.key(&child)?;
                    let value = self.attribute_value(&child)?;
                    compound
                        .attrs
                        .push((canonical_property(tag, &name).into(), value));
                }
                Kind::SelectorName => {}
                Kind::PartTail | Kind::PredFn if cst.kind() == Kind::Selector => {}
                _ => return Err(self.error(child.range(), "expected a flat Native selector atom")),
            }
        }
        Ok(compound)
    }

    fn key(&self, node: &SyntaxNode) -> Result<SmolStr, BlueprintError> {
        node.children()
            .find(|node| node.kind() == Kind::SurfaceKey)
            .map(|key| key.text().trim().into())
            .ok_or_else(|| self.error(node.range(), "expected a Native surface key"))
    }

    fn attribute_value(&self, node: &SyntaxNode) -> Result<Option<AttributeValue>, BlueprintError> {
        let mut tokens = node.children_with_tokens().filter_map(|item| match item {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        });
        if !tokens.any(|token| token.kind() == Kind::Eq) {
            return Ok(None);
        }
        let first = tokens
            .next()
            .ok_or_else(|| self.error(node.range(), "expected an attribute literal"))?;
        let (sign, value) = if first.kind() == Kind::Minus {
            (
                "-",
                tokens.next().ok_or_else(|| {
                    self.error(node.range(), "expected a numeric attribute literal")
                })?,
            )
        } else {
            ("", first)
        };
        let text = value.text();
        let literal = match value.kind() {
            Kind::Raw | Kind::String => crate::expr::decode_native_string(&value)
                .ok()
                .map(UiValue::from),
            Kind::Color => fret_render::Color::from_hex(text).map(UiValue::Color),
            Kind::NumCandidate => number(&format!("{sign}{text}")),
            Kind::Ident => match text {
                "true" => Some(UiValue::Bool(true)),
                "false" => Some(UiValue::Bool(false)),
                "null" => Some(UiValue::Null),
                _ => return Ok(Some(AttributeValue::Label(text.into()))),
            },
            _ => None,
        };
        literal
            .map(|value| Some(AttributeValue::Native(value)))
            .ok_or_else(|| self.error(value.range(), "invalid Native selector attribute literal"))
    }
}

fn number(text: &str) -> Option<UiValue> {
    if let Some(integer) = text.strip_suffix("u64") {
        return integer.parse().ok().map(UiValue::U64);
    }
    if text
        .trim_start_matches('-')
        .bytes()
        .all(|byte| byte.is_ascii_digit())
    {
        return text.parse().ok().map(UiValue::I64);
    }
    for (unit, make) in [
        ("px", Length::Px as fn(f32) -> Length),
        ("rem", Length::Rem),
        ("vw", Length::Vw),
        ("vh", Length::Vh),
        ("vmin", Length::Vmin),
        ("vmax", Length::Vmax),
        ("%", Length::Percent),
    ] {
        if let Some(value) = text.strip_suffix(unit) {
            let value = value.parse::<f32>().ok()?;
            return value.is_finite().then(|| UiValue::Length(make(value)));
        }
    }
    for (unit, scale) in [
        ("ms", 1.0),
        ("s", 1_000.0),
        ("deg", std::f64::consts::PI / 180.0),
        ("rad", 1.0),
        ("turn", std::f64::consts::TAU),
        ("x", 1.0),
    ] {
        if let Some(value) = text.strip_suffix(unit) {
            let value = value.parse::<f64>().ok()? * scale;
            return value.is_finite().then_some(UiValue::F64(value));
        }
    }
    let value = text.parse::<f64>().ok()?;
    value.is_finite().then_some(UiValue::F64(value))
}

pub(super) fn scalar_eq(left: &UiValue, right: &UiValue) -> bool {
    match (left, right) {
        (UiValue::I64(signed), UiValue::U64(unsigned))
        | (UiValue::U64(unsigned), UiValue::I64(signed)) => u64::try_from(*signed) == Ok(*unsigned),
        _ => left == right,
    }
}

pub(super) fn runtime_matches(tree: &UiTree, id: NodeId, name: &str, value: &UiValue) -> bool {
    let visual_bit = matches!(
        name,
        "data-visual-hover"
            | "data-visual-focus-within"
            | "data-visual-focus-visible-within"
            | "data-visual-selected"
            | "data-visual-open"
            | "data-visual-invalid"
            | "data-visual-disabled"
            | "data-visual-active"
    );
    let expected = match value {
        UiValue::Bool(flag) if visual_bit => {
            if *flag {
                "true"
            } else {
                "false"
            }
        }
        UiValue::Str(text) if !visual_bit => text,
        _ => return false,
    };
    tree.state_attr_matches(id, name, Some(expected))
}
