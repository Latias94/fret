use super::{
    ArgNames, CompiledExpr, EvalError, ExprCode, ExprError, LocalizeArgs, Ops, Parsed, PathAccess,
    PathAccessError, PathId, Program, ScanCost, SelfMetric, UiValue, ValueKind,
    ops::{BINARY, ExprOp, ExprOp::*, LengthUnit, index_key_error},
};
use UiValue::{Bool, F64, I64, Null, Str, U64};
use fret_core::layout::Length;
use fret_render::Color;
use fret_syntax::{
    Diagnostic, Parse, ParseLimits, SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken,
    ast::{AstNode, Expr},
};
use rustc_hash::FxHashMap;
use smallvec::smallvec;
use smol_str::{SmolStr, format_smolstr};
use std::{fmt::Write, sync::Arc};

mod intrinsic;
mod pattern;
pub(crate) use intrinsic::{
    encode_grid_tracks, valid_calc_length, valid_track_bound, valid_track_text,
};
pub(super) use pattern::PortablePattern;
pub use pattern::{
    CasePayload, EnumCase, MatchDomain, PatternBinding, PatternCase, PatternSelection, PatternType,
    ProductSelection, TypedPattern,
};

use super::ExpressionScope;
use crate::{SourceSpan, lowering::types::TypeGraph};
pub(super) use intrinsic::{ColorSpace, Intrinsic};

pub(crate) fn requires_concrete_intrinsic_args(name: &str, arity: usize) -> bool {
    matches!(name, "safe_div" | "input_prompt" | "t")
        || Intrinsic::named(name, arity, ExprOptions::default()).is_ok()
}

const MAX_DEPTH: usize = 128;
const MAX_MATCH_ARMS: usize = 1024;
pub(super) const MAX_COLLECTION_ITEMS: usize = 1024;
const MALFORMED: &str = "expected a complete expression";

type Access = Result<PathAccess<PathId>, PathAccessError>;

/// The value kind and nullability of a declared expression input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExprType {
    pub kind: ValueKind,
    pub nullable: bool,
    length_domain: LengthDomain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LengthDomain {
    Length,
    Auto,
    Size,
}

impl ExprType {
    pub const fn new(kind: ValueKind, nullable: bool) -> Self {
        Self {
            kind,
            nullable,
            length_domain: LengthDomain::Length,
        }
    }

    pub(crate) const fn auto(nullable: bool) -> Self {
        Self {
            length_domain: LengthDomain::Auto,
            ..Self::new(ValueKind::Length, nullable)
        }
    }

    pub(crate) const fn size(nullable: bool) -> Self {
        Self {
            length_domain: LengthDomain::Size,
            ..Self::new(ValueKind::Length, nullable)
        }
    }

    pub(super) fn from_value(value: &UiValue) -> Self {
        if matches!(value, UiValue::Length(Length::Auto)) {
            Self::auto(false)
        } else {
            Self::from_kind(value.into())
        }
    }

    pub(super) fn allows_auto(self) -> bool {
        self.length_domain != LengthDomain::Length
    }

    pub(super) fn is_auto(self) -> bool {
        self.length_domain == LengthDomain::Auto
    }

    pub(super) const fn from_kind(kind: ValueKind) -> Self {
        Self::new(kind, false)
    }

    pub(super) fn unify(self, other: Self) -> Option<Self> {
        let nullable = self.nullable || other.nullable;
        match (self.kind, other.kind) {
            (ValueKind::Null, ValueKind::Null) => Some(Self::from_kind(ValueKind::Null)),
            (ValueKind::Null, _) => Some(Self {
                nullable: true,
                ..other
            }),
            (_, ValueKind::Null) => Some(Self {
                nullable: true,
                ..self
            }),
            (ValueKind::Length, ValueKind::Length) if self.length_domain != other.length_domain => {
                Some(Self::size(nullable))
            }
            (left, right) if left == right => Some(Self { nullable, ..self }),
            _ => None,
        }
    }

    fn accepts(self, actual: Self) -> bool {
        self.nullable && actual.kind == ValueKind::Null
            || self.kind == actual.kind
                && (self.nullable || !actual.nullable)
                && (self.length_domain == actual.length_domain
                    || self.length_domain == LengthDomain::Size)
    }
}

/// The pinned base-catalog contract for one message value or attribute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogSignature {
    pub domain: Option<SmolStr>,
    pub key: SmolStr,
    pub attr: Option<SmolStr>,
    pub has_base_message: bool,
    /// Named message arguments. A non-null Object argument declares an inline prompt slot.
    pub arguments: Arc<[(SmolStr, ExprType)]>,
}

/// Host-injected localization settings for one source projection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalizationProfile {
    pub default_domain: Option<SmolStr>,
    /// Signatures from pinned catalogs, with `None` denoting an unverified catalog set.
    pub catalogs: Option<Arc<[CatalogSignature]>>,
    pub strict: bool,
}

/// Context and runtime scan budgets used when compiling expressions.
#[derive(Clone, Copy, Debug)]
pub struct ExprOptions<'a> {
    pub localization: Option<&'a LocalizationProfile>,
    pub max_filter_items: usize,
    pub max_filter_bytes: usize,
}

impl Default for ExprOptions<'_> {
    fn default() -> Self {
        Self {
            localization: None,
            max_filter_items: usize::MAX,
            max_filter_bytes: usize::MAX,
        }
    }
}

impl CompiledExpr {
    /// Compiles a expression and resolves its static reads with `resolve`.
    ///
    /// The resolver receives canonical lexical paths and `$`-prefixed query paths.
    /// Capability reads use `@provided:name`, `@connected:name`, `@local_route:name`,
    /// `@slot:name`, and `@slot_has_output:name`. References use `&name`.
    pub fn compile_expr_with_access(
        source: &str,
        resolve: impl FnMut(&str) -> Access,
    ) -> Parsed<Self> {
        Self::compile_expr_with_options(source, resolve, |_| None, ExprOptions::default())
    }

    /// Compiles a complete hard-newline expression using the supplied lexical types and profile.
    pub fn compile_expr_with_options(
        source: &str,
        resolve: impl FnMut(&str) -> Access,
        declared_type: impl FnMut(&str) -> Option<ExprType>,
        options: ExprOptions<'_>,
    ) -> Parsed<Self> {
        let root = checked_root(&fret_syntax::parse_expr(source))?;
        Self::compile_cst(&root, resolve, declared_type, options, 0)
    }

    /// Compiles a `f"..."` expression, literal string, or one interpolation
    /// fragment such as `{amount:.2}` using the path resolver.
    pub fn compile_template_with_access(
        source: &str,
        resolve: impl FnMut(&str) -> Access,
    ) -> Parsed<Self> {
        if let Ok(root) = checked_root(&fret_syntax::parse_expr(source))
            && let Some(node) = root.children().next()
            && (node.kind() == K::FmtString
                || node.kind() == K::LiteralExpr
                    && tokens(&node).any(|token| matches!(token.kind(), K::String | K::Raw)))
        {
            return Self::compile_cst(&node, resolve, |_| None, ExprOptions::default(), 0);
        }
        Self::compile_interpolation_with_access(source, resolve)
    }

    /// Compiles one interpolation fragment, with or without its enclosing braces.
    pub fn compile_interpolation_with_access(
        source: &str,
        resolve: impl FnMut(&str) -> Access,
    ) -> Parsed<Self> {
        let root = checked_root(&fret_syntax::parse_interpolation(source))?;
        Self::compile_cst(&root, resolve, |_| None, ExprOptions::default(), 0)
    }

    /// Compiles a linked document expression with finite match domains supplied
    /// for each scrutinee CST. Bare integer literals use signed bounds in this entry point.
    pub fn compile_expr_with_match_domains(
        source: &str,
        resolve: impl FnMut(&str) -> Access,
        declared_type: impl FnMut(&str) -> Option<ExprType>,
        options: ExprOptions<'_>,
        domain: impl FnMut(&SyntaxNode) -> Option<MatchDomain>,
    ) -> Parsed<Self> {
        if source.contains('\n') {
            let grouped = format!("({source})");
            return checked_root(&fret_syntax::parse_expr(&grouped))
                .and_then(|root| {
                    Self::compile_cst_with_domains(
                        &root,
                        resolve,
                        declared_type,
                        options,
                        1,
                        Some(domain),
                    )
                })
                .map_err(|mut error| {
                    error.offset = error.offset.saturating_sub(1);
                    error
                });
        }
        let root = checked_root(&fret_syntax::parse_expr(source))?;
        Self::compile_cst_with_domains(&root, resolve, declared_type, options, 0, Some(domain))
    }

    fn compile_cst(
        node: &SyntaxNode,
        resolve: impl FnMut(&str) -> Access,
        declared_type: impl FnMut(&str) -> Option<ExprType>,
        options: ExprOptions<'_>,
        prefix_bytes: u32,
    ) -> Parsed<Self> {
        Self::compile_cst_with_domains(
            node,
            resolve,
            declared_type,
            options,
            prefix_bytes,
            None::<fn(&SyntaxNode) -> Option<MatchDomain>>,
        )
    }

    fn compile_cst_with_domains(
        node: &SyntaxNode,
        resolve: impl FnMut(&str) -> Access,
        declared_type: impl FnMut(&str) -> Option<ExprType>,
        options: ExprOptions<'_>,
        prefix_bytes: u32,
        domains: Option<impl FnMut(&SyntaxNode) -> Option<MatchDomain>>,
    ) -> Parsed<Self> {
        let node = if node.kind() == K::Fragment {
            node.children()
                .next()
                .ok_or_else(|| error(node, MALFORMED))?
        } else {
            node.clone()
        };
        Lowerer {
            resolve,
            declared_type,
            options,
            prefix_bytes,
            types: FxHashMap::default(),
            domains,
            binders: Vec::new(),
            linked: None,
        }
        .lower(&node, 0)
    }

    pub(crate) fn compile_linked(
        body: &SyntaxNode,
        prefix_bytes: u32,
        linked: LinkContext<'_>,
        resolve: impl FnMut(&str) -> Access,
        declared_type: impl FnMut(&str) -> Option<ExprType>,
        options: ExprOptions<'_>,
        binders: Vec<(SmolStr, Option<ExprType>)>,
    ) -> Parsed<Self> {
        Lowerer {
            resolve,
            declared_type,
            options,
            prefix_bytes,
            types: FxHashMap::default(),
            domains: Some(|_: &SyntaxNode| None),
            binders,
            linked: Some(linked),
        }
        .lower(body, 0)
        .map_err(|mut err| {
            err.offset = err.offset.saturating_sub(prefix_bytes as usize);
            err
        })
    }

    pub(crate) fn pure_function(
        body: Self,
        params: Vec<bool>,
        result: Option<ExprType>,
    ) -> Arc<ExpressionScope> {
        Arc::new(ExpressionScope::new(
            params.into(),
            Vec::new(),
            body,
            result,
            true,
        ))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LinkContext<'a> {
    pub graph: &'a TypeGraph,
    pub span: SourceSpan,
    pub pure: bool,
    pub locals: &'a [&'a str],
}

pub(crate) fn parse_body(source: &str, block: bool) -> Parsed<(SyntaxNode, u32)> {
    if block {
        const PREFIX: &str = "@fret(1)\ncomputed fragment: Value ";
        let root = checked_root(&fret_syntax::parse(&format!("{PREFIX}{source}\n"))).map_err(
            |mut err| {
                err.offset = err.offset.saturating_sub(PREFIX.len());
                err
            },
        )?;
        Ok((
            child(&child(&root, K::Computed)?, K::PureBlock)?,
            PREFIX.len() as u32,
        ))
    } else if source.contains('\n') {
        let root =
            checked_root(&fret_syntax::parse_expr(&format!("({source})"))).map_err(|mut err| {
                err.offset = err.offset.saturating_sub(1);
                err
            })?;
        Ok((expression(&expression(&root)?)?, 1))
    } else {
        Ok((
            expression(&checked_root(&fret_syntax::parse_expr(source))?)?,
            0,
        ))
    }
}

pub(crate) fn validate_expression_fragment(source: &str, limits: ParseLimits) -> Parsed<()> {
    if limits == ParseLimits::default() {
        return checked_root(&fret_syntax::parse_expr(source)).map(|_| ());
    }
    if let Some(diagnostic) = fret_syntax::lexer::lex(source, limits).diagnostics.first() {
        return Err(parse_error(diagnostic));
    }
    if limits.max_depth == 0 {
        return Err(ExprError {
            offset: 0,
            message: "expression nesting is too deep",
        });
    }
    if limits.max_depth >= ParseLimits::default().max_depth {
        return checked_root(&fret_syntax::parse_expr(source)).map(|_| ());
    }
    const PREFIX: &str = "@fret(1)\ncomputed fragment: String = ";
    let wrapped = format!("{PREFIX}{source}");
    let limits = ParseLimits {
        max_bytes: limits.max_bytes.saturating_add(PREFIX.len() as u32),
        max_depth: limits.max_depth.saturating_add(1),
        ..limits
    };
    let root =
        checked_root(&fret_syntax::parse_with_limits(&wrapped, limits)).map_err(|mut error| {
            error.offset = error.offset.saturating_sub(PREFIX.len());
            error
        })?;
    let mut declarations = root.children().filter(|node| node.kind() != K::FretHeader);
    if let Some(node) = declarations.next()
        && node.kind() == K::Computed
        && declarations.next().is_none()
        && !tokens(&node).any(|token| token.kind() == K::Semicolon)
    {
        return Ok(());
    }
    Err(ExprError {
        offset: 0,
        message: MALFORMED,
    })
}

fn checked_root(parse: &Parse) -> Parsed<SyntaxNode> {
    if let Some(diagnostic) = parse.diagnostics().first() {
        return Err(parse_error(diagnostic));
    }
    Ok(parse.root())
}

fn parse_error(diagnostic: &Diagnostic) -> ExprError {
    use fret_syntax::DiagnosticCode as D;
    ExprError {
        offset: diagnostic.range.start as usize,
        message: match diagnostic.code {
            D::InvalidNumberSuffix => "invalid numeric spelling",
            D::InvalidPrecision => "expected format precision between 0 and 18",
            D::ByteLimitExceeded | D::TokenLimitExceeded => "expression source limit exceeded",
            D::DepthLimitExceeded => "expression nesting is too deep",
            D::InvalidEscape => "invalid string escape",
            D::InvalidColor => "invalid color",
            D::ChainedComparison => "chained comparison",
            _ => MALFORMED,
        },
    }
}

fn error(node: &SyntaxNode, message: &'static str) -> ExprError {
    let start = node
        .children_with_tokens()
        .find(|element| !element.kind().is_trivia())
        .map_or(node.range().start, |element| element.range().start);
    ExprError {
        offset: start as usize,
        message,
    }
}

fn token_error(token: &SyntaxToken, message: &'static str) -> ExprError {
    ExprError {
        offset: token.range().start as usize,
        message,
    }
}

fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token) if !token.kind().is_trivia() => Some(token),
            _ => None,
        })
}

fn child(node: &SyntaxNode, kind: K) -> Parsed<SyntaxNode> {
    node.children()
        .find(|child| child.kind() == kind)
        .ok_or_else(|| error(node, MALFORMED))
}

fn expression(node: &SyntaxNode) -> Parsed<SyntaxNode> {
    node.children()
        .find(|child| Expr::cast(child.clone()).is_some())
        .ok_or_else(|| error(node, MALFORMED))
}

fn ident(node: &SyntaxNode) -> Parsed<SyntaxToken> {
    tokens(node)
        .find(|token| token.kind() == K::Ident)
        .ok_or_else(|| error(node, MALFORMED))
}

pub(crate) fn decode_string(token: &SyntaxToken) -> Parsed<String> {
    fret_syntax::decode_string_literal(token.text())
        .ok_or_else(|| token_error(token, "invalid string literal"))
}

pub(crate) fn leaf_literal(node: &SyntaxNode) -> Parsed<Option<UiValue>> {
    lower_literal(node, false)
}

fn lower_literal(node: &SyntaxNode, allow_unsuffixed_unsigned: bool) -> Parsed<Option<UiValue>> {
    match node.kind() {
        K::LiteralExpr => scalar(node, allow_unsuffixed_unsigned).map(Some),
        K::PrefixExpr
            if tokens(node)
                .next()
                .is_some_and(|token| token.kind() == K::Minus) =>
        {
            let inner = expression(node)?;
            if inner.kind() == K::LiteralExpr
                && let Some(token) = tokens(&inner).find(|token| token.kind() == K::NumCandidate)
            {
                return numeric(&token, true, allow_unsuffixed_unsigned).map(Some);
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn scalar(node: &SyntaxNode, allow_unsuffixed_unsigned: bool) -> Parsed<UiValue> {
    let mut parts = tokens(node);
    let mut token = parts.next().ok_or_else(|| error(node, MALFORMED))?;
    let negative = token.kind() == K::Minus;
    if negative {
        token = parts.next().ok_or_else(|| error(node, MALFORMED))?;
    }
    match token.kind() {
        K::String | K::Raw => decode_string(&token).map(|text| Str(text.into())),
        K::Color => Color::from_hex(token.text())
            .map(UiValue::Color)
            .ok_or_else(|| token_error(&token, "invalid color")),
        K::NumCandidate => numeric(&token, negative, allow_unsuffixed_unsigned),
        K::Ident if token.text() == "true" => Ok(Bool(true)),
        K::Ident if token.text() == "false" => Ok(Bool(false)),
        K::Ident if token.text() == "null" => Ok(Null),
        K::Ident if token.text() == "auto" => Ok(UiValue::Length(Length::Auto)),
        _ => Err(token_error(&token, MALFORMED)),
    }
}

fn numeric(
    token: &SyntaxToken,
    negative: bool,
    allow_unsuffixed_unsigned: bool,
) -> Parsed<UiValue> {
    let invalid = || token_error(token, "invalid or out-of-range number");
    let normalized = crate::value::normalize_numeric(token.text()).ok_or_else(invalid)?;
    let text = normalized.as_ref();
    if let Some(digits) = text.strip_suffix("u64") {
        return digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse().ok())
            .flatten()
            .filter(|_| !negative)
            .map(U64)
            .ok_or_else(invalid);
    }
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        let magnitude: u64 = text.parse().map_err(|_| invalid())?;
        return if negative {
            i64::try_from(-i128::from(magnitude))
                .map(I64)
                .map_err(|_| invalid())
        } else if allow_unsuffixed_unsigned {
            Ok(i64::try_from(magnitude).map_or(U64(magnitude), I64))
        } else {
            i64::try_from(magnitude).map(I64).map_err(|_| invalid())
        };
    }
    let units: &[(&str, LengthUnit)] = &[
        ("vmin", Length::Vmin),
        ("vmax", Length::Vmax),
        ("rem", Length::Rem),
        ("px", Length::Px),
        ("vw", Length::Vw),
        ("vh", Length::Vh),
        ("%", Length::Percent),
    ];
    let sign = if negative { -1.0 } else { 1.0 };
    let parse = |text: &str| {
        text.parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(|value| sign * value)
    };
    for &(suffix, constructor) in units {
        if let Some(number) = text.strip_suffix(suffix) {
            return parse(number)
                .map(|value| value as f32)
                .filter(|value| value.is_finite())
                .map(|value| UiValue::Length(constructor(value)))
                .ok_or_else(invalid);
        }
    }
    if let Some(number) = text.strip_suffix("fr") {
        return parse(number)
            .filter(|value| *value >= 0.0)
            .map(|value| Str(format!("{value}fr").into()))
            .ok_or_else(invalid);
    }
    let (number, factor) = [
        ("turn", std::f64::consts::TAU),
        ("deg", std::f64::consts::PI / 180.0),
        ("rad", 1.0),
        ("ms", 1.0),
        ("s", 1000.0),
        ("x", 1.0),
    ]
    .into_iter()
    .find_map(|(suffix, scale)| text.strip_suffix(suffix).map(|number| (number, scale)))
    .unwrap_or((text, 1.0));
    parse(number)
        .map(|value| value * factor)
        .filter(|value| value.is_finite())
        .map(F64)
        .ok_or_else(invalid)
}

fn canonical_name(node: &SyntaxNode) -> Parsed<String> {
    let name = child(node, K::Name)?;
    Ok(tokens(&name).map(|token| token.text().to_owned()).collect())
}

pub(crate) fn query_path(node: &SyntaxNode) -> Parsed<Option<SmolStr>> {
    if node.kind() != K::Query {
        return Ok(None);
    }
    let mut namespaces = tokens(node)
        .filter(|token| token.kind() == K::Ident)
        .peekable();
    let unqualified = namespaces.peek().is_none();
    let path = child(node, K::TokenPath)?;
    let mut segments: Vec<String> = Vec::new();
    for part in path.children_with_tokens() {
        match part {
            SyntaxElement::Node(key) if key.kind() == K::SurfaceKey => {
                segments.push(tokens(&key).map(|token| token.text().to_owned()).collect());
            }
            SyntaxElement::Token(token) if matches!(token.kind(), K::String | K::Raw) => {
                segments.push(decode_string(&token)?);
            }
            _ => {}
        }
    }
    let [first, tail @ ..] = segments.as_slice() else {
        return Err(error(node, MALFORMED));
    };
    let mut name = String::from("$");
    for namespace in namespaces {
        name.push_str(namespace.text());
        name.push_str("::");
    }
    name.push_str(first);
    for segment in tail {
        if !segment.is_empty()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            name.push('.');
            name.push_str(segment);
        } else {
            name.push_str("[\"");
            for ch in segment.chars() {
                match ch {
                    '\\' => name.push_str("\\\\"),
                    '"' => name.push_str("\\\""),
                    '\n' => name.push_str("\\n"),
                    '\r' => name.push_str("\\r"),
                    '\t' => name.push_str("\\t"),
                    _ => name.push(ch),
                }
            }
            name.push_str("\"]");
        }
    }
    if unqualified && !tail.is_empty() {
        let supported = match first.as_str() {
            "self" => SelfMetric::parse(&name).is_some(),
            "env" => {
                name == crate::value::REDUCED_MOTION_PATH
                    || crate::environment::NAMES.contains(&name.as_str())
            }
            "input" => {
                let profile =
                    |property: &str| matches!(property, "device" | "glyph-family" | "engaged");
                matches!(tail, [property] if profile(property))
                    || matches!(tail, [role, property] if !role.is_empty() && !role.contains('.') && profile(property) && !name.contains('['))
            }
            _ => true,
        };
        if !supported {
            return Err(error(node, "unsupported projected query"));
        }
    }
    Ok(Some(name.into()))
}

struct Lowerer<'a, R, T, D> {
    resolve: R,
    declared_type: T,
    options: ExprOptions<'a>,
    prefix_bytes: u32,
    types: FxHashMap<PathId, ExprType>,
    domains: Option<D>,
    binders: Vec<(SmolStr, Option<ExprType>)>,
    linked: Option<LinkContext<'a>>,
}

impl<R, T, D> Lowerer<'_, R, T, D>
where
    R: FnMut(&str) -> Access,
    T: FnMut(&str) -> Option<ExprType>,
    D: FnMut(&SyntaxNode) -> Option<MatchDomain>,
{
    fn lower(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<CompiledExpr> {
        if depth >= MAX_DEPTH {
            return Err(error(node, "expression nesting is too deep"));
        }
        let depth = depth + 1;
        if let Some(value) = lower_literal(node, self.domains.is_none())? {
            return Ok(CompiledExpr::literal(value));
        }
        if let Some(linked) = self.linked
            && let Some((case, named)) = linked.graph.constructor(linked.span, node).cloned()
        {
            if node.kind() == K::NameExpr {
                return Ok(CompiledExpr::literal(UiValue::from(case.as_str())));
            }
            let payload = if named {
                let (fields, mut ops) = self.record_fields(node, depth)?;
                ops.push(IntrinsicCall(Intrinsic::Record(
                    fields.into_iter().flatten().collect(),
                )));
                CompiledExpr::record(vec![("fields".into(), CompiledExpr::stack(ops))])
            } else {
                self.lower(&expression(node)?, depth)?
            };
            return Ok(CompiledExpr::record(vec![(case, payload)]));
        }
        let ops = match node.kind() {
            K::ParenExpr => return self.lower(&expression(node)?, depth),
            K::NameExpr => {
                let name = canonical_name(node)?;
                return self.read_name(node, &name);
            }
            K::Ref => {
                self.require_ambient(node)?;
                return self.read(node, &format_smolstr!("&{}", ident(node)?.text()));
            }
            K::Query => {
                self.require_ambient(node)?;
                let path = query_path(node)?.ok_or_else(|| error(node, MALFORMED))?;
                return if let Some(metric) = SelfMetric::parse(&path) {
                    Ok(CompiledExpr::stack(smallvec![Metric(metric)]))
                } else {
                    self.read(node, &path)
                };
            }
            K::PostfixField | K::PostfixIndex => return self.postfix(node, depth),
            K::PrefixExpr => {
                let token = tokens(node).next().ok_or_else(|| error(node, MALFORMED))?;
                let expr = self.lower(&expression(node)?, depth)?;
                match token.kind() {
                    K::Bang => smallvec![require_bool(node, expr)?.into_operand(), Not],
                    K::Minus => {
                        if self.result_type(&expr).is_some_and(ExprType::allows_auto) {
                            return Err(error(node, "invalid arithmetic operand types"));
                        }
                        smallvec![
                            expr.into_operand(),
                            IntrinsicCall(Intrinsic::Checked(&ExprOp::Neg))
                        ]
                    }
                    _ => return Err(error(node, MALFORMED)),
                }
            }
            K::BinaryExpr => return self.binary(node, depth),
            K::TernaryExpr => {
                let mut children = node.children();
                let [condition, yes, no] = self.operands(node, &mut children, depth)?;
                return Ok(CompiledExpr::select(
                    require_bool(node, condition)?,
                    yes,
                    no,
                ));
            }
            K::FmtString | K::Interpolation => return self.format(node, depth),
            K::CallExpr => return self.call(node, depth),
            K::ListExpr => {
                let mut spreads = Vec::new();
                let mut operands = Ops::new();
                for item in node.children() {
                    if operands.len() == MAX_COLLECTION_ITEMS {
                        return Err(error(&item, "expression collection limit exceeded"));
                    }
                    let spread = item.kind() == K::ListSpread;
                    let operand = if spread {
                        expression(&item)?
                    } else {
                        item.clone()
                    };
                    let expr = self.lower(&operand, depth)?;
                    if spread
                        && self
                            .result_type(&expr)
                            .is_some_and(|ty| ty.kind != ValueKind::List || ty.nullable)
                    {
                        return Err(error(&item, "list spread requires a non-null list"));
                    }
                    spreads.push(spread);
                    operands.push(expr.into_operand());
                }
                if operands.is_empty() {
                    return Ok(CompiledExpr::literal(UiValue::List(Arc::from([]))));
                }
                operands.push(if spreads.contains(&true) {
                    ListSpread(spreads.into())
                } else {
                    IntrinsicCall(Intrinsic::List(operands.len()))
                });
                operands
            }
            K::RecordExpr => {
                let (names, mut operands) = self.record_fields(node, depth)?;
                if operands.is_empty() {
                    return Ok(CompiledExpr::literal(UiValue::Object(Arc::default())));
                }
                operands.push(if names.iter().all(Option::is_some) {
                    IntrinsicCall(Intrinsic::Record(names.into_iter().flatten().collect()))
                } else {
                    RecordSpread(names.into())
                });
                operands
            }
            K::PureBlock => return self.pure_block(node, depth),
            K::MatchExpr => return self.match_expr(node, depth),
            _ => return Err(error(node, MALFORMED)),
        };
        Ok(CompiledExpr::stack(ops))
    }

    fn require_ambient(&self, node: &SyntaxNode) -> Parsed<()> {
        if self.linked.is_some_and(|linked| linked.pure) {
            return Err(error(
                node,
                "pure expression cannot read ambient state or capabilities",
            ));
        }
        Ok(())
    }

    fn read_name(&mut self, node: &SyntaxNode, name: &str) -> Parsed<CompiledExpr> {
        if let Some((index, (_, ty))) = self
            .binders
            .iter()
            .rev()
            .enumerate()
            .find(|(_, (binder, _))| binder == name)
        {
            return Ok(CompiledExpr::stack(smallvec![MatchPayload(index, *ty)]));
        }
        if let Some(linked) = self.linked
            && !linked.locals.contains(&name)
            && (self.declared_type)(name).is_none()
        {
            if let Some(value) = linked.graph.constant(linked.span.file_id, name) {
                return Ok(CompiledExpr::literal(value.clone()));
            }
            if let Some(action) = linked.graph.action_value(linked.span, node) {
                return Ok(CompiledExpr::literal(UiValue::from(action)));
            }
        }
        if name == "transparent"
            && self.linked.is_none_or(|link| !link.locals.contains(&name))
            && (self.declared_type)(name).is_none()
        {
            return Ok(CompiledExpr::literal(UiValue::Color(Color::TRANSPARENT)));
        }
        self.require_ambient(node)?;
        self.read(node, name)
    }

    fn pure_block(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<CompiledExpr> {
        let start = self.binders.len();
        let mut seen = rustc_hash::FxHashSet::default();
        let mut bindings = Vec::new();
        for binding in node.children().filter(|child| child.kind() == K::Let) {
            let name = tokens(&binding)
                .filter(|token| token.kind() == K::Ident)
                .nth(1)
                .ok_or_else(|| error(&binding, "missing let binding"))?;
            let initializer = expression(&binding)?;
            let value = self.lower(&initializer, depth)?;
            let keep = name.text() != "_";
            if keep {
                if !seen.insert(SmolStr::new(name.text())) {
                    return Err(error(&binding, "duplicate lexical let binding"));
                }
                let ty = self
                    .linked
                    .and_then(|link| link.graph.expression_type(link.span, &binding))
                    .or_else(|| self.result_type(&value));
                self.binders.push((name.text().into(), ty));
            }
            bindings.push((keep, value));
        }
        let tail = self.lower(&expression(node)?, depth)?;
        self.binders.truncate(start);
        let scope = ExpressionScope::new(Arc::from([]), bindings, tail, None, false);
        Ok(CompiledExpr::stack(smallvec![Scope(
            Arc::new(scope),
            ScanCost::UNLIMITED
        )]))
    }

    fn operands<const N: usize>(
        &mut self,
        node: &SyntaxNode,
        children: &mut impl Iterator<Item = SyntaxNode>,
        depth: usize,
    ) -> Parsed<[CompiledExpr; N]> {
        let mut values = [const { None }; N];
        for value in &mut values {
            let child = children.next().ok_or_else(|| error(node, MALFORMED))?;
            *value = Some(self.lower(&child, depth)?);
        }
        Ok(values.map(|value| value.expect("each operand was lowered")))
    }

    fn read(&mut self, node: &SyntaxNode, path: &str) -> Parsed<CompiledExpr> {
        let value = self
            .resolve_read(path)
            .map_err(|issue| error(node, issue.message()))?;
        if let Some(base) = value.direct_path()
            && let Some(ty) = self
                .linked
                .and_then(|link| link.graph.expression_type(link.span, node))
        {
            self.types.insert(base, ty);
        }
        Ok(value)
    }

    fn resolve_read(&mut self, path: &str) -> Result<CompiledExpr, PathAccessError> {
        let access = (self.resolve)(path)?;
        let type_path = if access.channel.is_some() {
            path.rsplit_once('[').map(|(base, _)| base)
        } else {
            Some(path)
        };
        if let Some(ty) = type_path.and_then(&mut self.declared_type) {
            self.types.insert(access.base, ty);
        }
        Ok(CompiledExpr::from_path_access(access))
    }

    fn result_type(&self, expr: &CompiledExpr) -> Option<ExprType> {
        expr.infer_type(&mut |id| self.types.get(&id).copied(), true)
    }

    fn postfix(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<CompiledExpr> {
        let base = expression(node)?;
        let indexed = node.kind() == K::PostfixIndex;
        let path = static_path(node);
        if !self.linked.is_some_and(|linked| linked.pure)
            && let Some(path) = path.as_ref()
            && !self.binders.iter().any(|(binder, _)| {
                path == binder.as_str()
                    || path
                        .strip_prefix(binder.as_str())
                        .is_some_and(|tail| tail.starts_with(['.', '[']))
            })
            && !self.linked.is_some_and(|linked| {
                let head = path.split(['.', '[']).next().unwrap_or(path);
                !linked.locals.contains(&head)
                    && (self.declared_type)(head).is_none()
                    && linked.graph.constant(linked.span.file_id, head).is_some()
            })
        {
            match self.resolve_read(path) {
                Ok(expr)
                    if !indexed
                        || expr
                            .path_access()
                            .is_some_and(|access| access.channel.is_some()) =>
                {
                    return Ok(expr);
                }
                // A bracket read can miss even when the resolver recognizes a vector path.
                Err(PathAccessError::ChannelOutOfRange) if indexed => {}
                Ok(_) | Err(PathAccessError::InvalidPath | PathAccessError::NotVector) => {}
                Err(issue) => return Err(error(node, issue.message())),
            }
        }
        let base = self.lower(&base, depth)?;
        if !indexed {
            return Ok(CompiledExpr::stack(smallvec![
                base.into_operand(),
                Field(ident(node)?.text().into())
            ]));
        }
        let index = node
            .children()
            .nth(1)
            .ok_or_else(|| error(node, MALFORMED))?;
        let key = self.lower(&index, depth)?;
        if let Some(base) = self.result_type(&base)
            && let Some(key) = self.result_type(&key)
            // The storage kind of an unrefined dynamic input can also be Null.
            && key.kind != ValueKind::Null
            && let Some(message) = index_key_error(base.kind, key.kind)
        {
            return Err(error(&index, message));
        }
        Ok(CompiledExpr::stack(smallvec![
            base.into_operand(),
            key.into_operand(),
            Index
        ]))
    }

    fn binary(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<CompiledExpr> {
        let operator = tokens(node).next().ok_or_else(|| error(node, MALFORMED))?;
        let [left, right] = self.operands(node, &mut node.children(), depth)?;
        let expr = match operator.kind() {
            K::Coalesce => CompiledExpr::coalesce(left, right),
            K::Ident if operator.text() == "recover" => self.recover(node, left, right)?,
            K::And | K::Or => {
                let left = require_bool(node, left)?;
                let right = require_bool(node, right)?;
                if operator.kind() == K::And {
                    CompiledExpr::select(left, right, CompiledExpr::literal(Bool(false)))
                } else {
                    CompiledExpr::select(left, CompiledExpr::literal(Bool(true)), right)
                }
            }
            _ => {
                let (_, op, _) = BINARY
                    .iter()
                    .find(|(spelling, _, _)| *spelling == operator.text())
                    .ok_or_else(|| token_error(&operator, MALFORMED))?;
                self.checked_binary(node, op, left, right)?
            }
        };
        Ok(expr)
    }

    fn checked_binary(
        &self,
        node: &SyntaxNode,
        op: &'static ExprOp,
        left: CompiledExpr,
        right: CompiledExpr,
    ) -> Parsed<CompiledExpr> {
        if matches!(op, Add | Sub | Mul | Div | Rem) {
            let left = self.result_type(&left);
            let right = self.result_type(&right);
            if [left, right]
                .into_iter()
                .flatten()
                .any(ExprType::allows_auto)
                || matches!((left, right), (Some(left), Some(right)) if left.nullable
                    || right.nullable
                    || matches!(op, Add | Sub | Rem)
                        && (left.kind == ValueKind::Length) != (right.kind == ValueKind::Length)
                    || op.result_kind(&[Some(left.kind), Some(right.kind)]).is_none())
            {
                return Err(error(node, "invalid arithmetic operand types"));
            }
        }
        Ok(CompiledExpr::stack(smallvec![
            left.into_operand(),
            right.into_operand(),
            IntrinsicCall(Intrinsic::Checked(op))
        ]))
    }

    fn recover(
        &self,
        node: &SyntaxNode,
        mut left: CompiledExpr,
        mut right: CompiledExpr,
    ) -> Parsed<CompiledExpr> {
        if let (Some(left_type), Some(right_type)) =
            (self.result_type(&left), self.result_type(&right))
        {
            // The numeric fallback in `division recover 0` is contextual Number.
            match (left_type.kind, right_type.kind) {
                (ValueKind::F64, ValueKind::I64) => right = exact_number(node, &right)?,
                (ValueKind::I64, ValueKind::F64) => left = exact_number(node, &left)?,
                _ if left_type.unify(right_type).is_none() => {
                    return Err(error(node, "recovery operand types do not unify"));
                }
                _ => {}
            }
        }
        Ok(CompiledExpr::stack(smallvec![
            Try(3),
            Nested(Arc::new(left)),
            Jump(4),
            right.into_operand()
        ]))
    }

    fn format(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<CompiledExpr> {
        let mut ops = Ops::new();
        let mut text = String::new();
        if node.kind() == K::Interpolation {
            self.format_segment(node, depth, &mut ops)?;
        } else {
            for segment in node.children_with_tokens() {
                match segment {
                    SyntaxElement::Node(segment) if segment.kind() == K::Interpolation => {
                        if !text.is_empty() {
                            ops.push(Literal(Str(std::mem::take(&mut text).into())));
                        }
                        self.format_segment(&segment, depth, &mut ops)?;
                    }
                    SyntaxElement::Token(token) => match token.kind() {
                        K::FmtText => text.push_str(token.text()),
                        K::FmtEscape => match token.text() {
                            "{{" => text.push('{'),
                            "}}" => text.push('}'),
                            escape => text.push_str(
                                &fret_syntax::decode_cooked_string_body(escape)
                                    .ok_or_else(|| token_error(&token, "invalid format escape"))?,
                            ),
                        },
                        K::FmtOpen | K::FmtClose => {}
                        kind if kind.is_trivia() => {}
                        _ => return Err(token_error(&token, MALFORMED)),
                    },
                    _ => return Err(error(node, MALFORMED)),
                }
            }
        }
        if ops.is_empty() {
            return Ok(CompiledExpr::literal(Str(text.into())));
        }
        if !text.is_empty() {
            ops.push(Literal(Str(text.into())));
        }
        Ok(CompiledExpr::Format(ExprCode(Program::pack(
            ops,
            (),
            false,
        ))))
    }

    fn format_segment(&mut self, node: &SyntaxNode, depth: usize, ops: &mut Ops) -> Parsed<()> {
        let value = self.lower(&expression(node)?, depth)?;
        let spec = tokens(node).find(|token| token.kind() == K::FmtPrecision);
        if self
            .result_type(&value)
            .is_some_and(|ty| !super::format_operand(ty, spec.is_some()))
        {
            return Err(error(
                node,
                "format requires a non-null string or finite number (precision requires a number)",
            ));
        }
        if let Some(spec) = spec {
            let precision = spec
                .text()
                .strip_prefix('.')
                .and_then(|text| text.parse::<u8>().ok())
                .filter(|precision| *precision <= 18)
                .ok_or_else(|| token_error(&spec, "invalid format precision"))?;
            ops.push(FormatPrecision(precision));
        }
        ops.push(value.into_operand());
        Ok(())
    }

    fn list(&mut self, nodes: impl Iterator<Item = SyntaxNode>, depth: usize) -> Parsed<Ops> {
        let mut operands = Ops::new();
        for child in nodes {
            if operands.len() == MAX_COLLECTION_ITEMS {
                return Err(error(&child, "expression collection limit exceeded"));
            }
            operands.push(self.lower(&child, depth)?.into_operand());
        }
        Ok(operands)
    }

    fn record(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<(ArgNames, Ops)> {
        let (names, values) = self.record_fields(node, depth)?;
        let names = names
            .into_iter()
            .collect::<Option<ArgNames>>()
            .ok_or_else(|| {
                error(
                    node,
                    "localization spread requires a statically known record",
                )
            })?;
        Ok((names, values))
    }

    fn record_fields(
        &mut self,
        node: &SyntaxNode,
        depth: usize,
    ) -> Parsed<(Vec<Option<SmolStr>>, Ops)> {
        let mut names = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        let mut operands = Ops::new();
        if let Some(linked) = self.linked {
            for (field, value) in linked.graph.record_defaults(linked.span, node) {
                operands.push(Literal(value.clone()));
                names.push(Some(field.clone()));
            }
        }
        for field in node
            .children()
            .filter(|child| child.kind() == K::RecordField)
        {
            if operands.len() == MAX_COLLECTION_ITEMS {
                return Err(error(&field, "expression collection limit exceeded"));
            }
            if tokens(&field).any(|token| token.kind() == K::Ellipsis) {
                let value = self.lower(&expression(&field)?, depth)?;
                if self
                    .result_type(&value)
                    .is_some_and(|ty| ty.kind != ValueKind::Object || ty.nullable)
                {
                    return Err(error(&field, "record spread requires a non-null record"));
                }
                operands.push(value.into_operand());
                names.push(None);
                continue;
            }
            let key: SmolStr = ident(&field)?.text().into();
            if !seen.insert(key.clone()) {
                return Err(error(&field, "duplicate record field"));
            }
            let value = if let Ok(value) = expression(&field) {
                self.lower(&value, depth)?
            } else {
                self.read_name(&field, &key)?
            };
            names.push(Some(key));
            operands.push(value.into_operand());
        }
        Ok((names, operands))
    }

    fn call(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<CompiledExpr> {
        let name = canonical_name(node)?;
        let args: Vec<_> = node
            .children()
            .filter(|child| child.kind() != K::Name)
            .collect();
        if let Some(linked) = self.linked
            && let Some(function) = linked.graph.function(linked.span, node, &name)
        {
            if args.len() != function.keep.len()
                || args.iter().any(|arg| arg.kind() == K::RecordField)
            {
                return Err(error(
                    node,
                    "pure function expects its declared positional arguments",
                ));
            }
            let mut ops = self.list(args.into_iter(), depth)?;
            ops.push(Scope(
                Arc::clone(function),
                ScanCost {
                    items: self.options.max_filter_items,
                    bytes: self.options.max_filter_bytes,
                },
            ));
            return Ok(CompiledExpr::stack(ops));
        }
        if name == "t" {
            self.require_ambient(node)?;
            return self.localize(node, &args, depth);
        }
        if name == "input_prompt" {
            self.require_ambient(node)?;
            return self.input_prompt(node, &args, depth);
        }
        if name == "span" {
            return self.span(node, &args, depth);
        }
        if matches!(
            name.as_str(),
            "provided" | "connected" | "local_route" | "has_slot" | "slot_has_output"
        ) {
            self.require_ambient(node)?;
            return self.capability(node, &name, &args);
        }
        if name == "rich_spans" {
            let [spans] = args.as_slice() else {
                return Err(error(
                    node,
                    "rich_spans expects one list of spans and inline objects",
                ));
            };
            let value = self.lower(spans, depth)?;
            if self
                .result_type(&value)
                .is_some_and(|ty| ty.kind != ValueKind::List || ty.nullable)
            {
                return Err(error(
                    node,
                    "rich_spans expects one list of spans and inline objects",
                ));
            }
            return Ok(CompiledExpr::stack(smallvec![
                value.into_operand(),
                RichSpans
            ]));
        }
        // The unlinked evaluator also serves host-built expression programs.
        if name == "variant" && self.linked.is_none() {
            let [label, payload] = args.as_slice() else {
                return Err(error(node, "variant requires a case name and payload"));
            };
            let label = nonempty_string(label)?;
            let payload = self.lower(payload, depth)?;
            return Ok(CompiledExpr::stack(smallvec![
                payload.into_operand(),
                IntrinsicCall(Intrinsic::Record(Arc::from([label])))
            ]));
        }
        if name == "safe_div" {
            let [left, right, fallback] = args.as_slice() else {
                return Err(error(node, "safe_div requires three arguments"));
            };
            let left = self.lower(left, depth)?;
            let right = self.lower(right, depth)?;
            let division = self.checked_binary(node, &Div, left, right)?;
            let fallback = self.lower(fallback, depth)?;
            return self.recover(node, division, fallback);
        }
        if args.iter().any(|arg| arg.kind() == K::RecordField) {
            return Err(error(node, "intrinsic expects positional arguments"));
        }
        if args.is_empty() && name == "transparent" {
            return Ok(CompiledExpr::literal(UiValue::Color(Color::TRANSPARENT)));
        }
        let mut call = Intrinsic::named(&name, args.len(), self.options)
            .map_err(|message| error(node, message))?;
        if let Intrinsic::Color(intrinsic::ColorSpace::Lch { radians }, _) = &mut call {
            let hue = &args[2];
            *radians = hue.text().trim_end().ends_with("deg")
                || hue.text().trim_end().ends_with("rad")
                || hue.text().trim_end().ends_with("turn");
        }
        let mut ops = Ops::new();
        let mut types = smallvec::SmallVec::<[_; 4]>::new();
        for arg in args {
            let expr = self.lower(&arg, depth)?;
            types.push(
                self.linked
                    .and_then(|link| link.graph.expression_type(link.span, &arg))
                    .or_else(|| self.result_type(&expr)),
            );
            ops.push(expr.into_operand());
        }
        if matches!(
            call,
            Intrinsic::Checked(Min | Max | Clamp | Abs | Floor | Ceil | Round | Lerp)
        ) && types.iter().flatten().copied().any(ExprType::allows_auto)
        {
            return Err(error(node, "invalid arithmetic operand types"));
        }
        if matches!(call, Intrinsic::Checked(Min | Max | Clamp))
            && types
                .iter()
                .flatten()
                .any(|ty| ty.kind == ValueKind::Length)
            && types
                .iter()
                .flatten()
                .any(|ty| ty.kind != ValueKind::Length || ty.nullable)
        {
            return Err(error(node, "invalid length operands"));
        }
        if matches!(call, Intrinsic::Color(..))
            && types
                .iter()
                .flatten()
                .any(|ty| !matches!(ty.kind, ValueKind::I64 | ValueKind::F64) || ty.nullable)
        {
            return Err(error(node, "color channels require finite numbers"));
        }
        ops.push(IntrinsicCall(call));
        Ok(CompiledExpr::stack(ops))
    }

    fn capability(
        &mut self,
        node: &SyntaxNode,
        name: &str,
        args: &[SyntaxNode],
    ) -> Parsed<CompiledExpr> {
        let [arg] = args else {
            return Err(error(node, "capability probe requires one argument"));
        };
        let path = if matches!(name, "has_slot" | "slot_has_output") {
            let slot = literal_string(arg)?;
            if slot.is_empty() {
                return Err(error(arg, "expected a nonempty slot name"));
            }
            let prefix = if name == "has_slot" { "slot" } else { name };
            format_smolstr!("@{prefix}:{slot}")
        } else {
            if arg.kind() != K::NameExpr {
                return Err(error(arg, "capability probe requires a lexical name"));
            }
            format_smolstr!("@{name}:{}", canonical_name(arg)?)
        };
        let value = self.read(node, &path)?;
        require_bool(node, value)
    }

    fn localize(
        &mut self,
        node: &SyntaxNode,
        args: &[SyntaxNode],
        depth: usize,
    ) -> Parsed<CompiledExpr> {
        let mut key = None;
        let mut attr = None;
        let mut domain = None;
        let mut values = None;
        let mut inline = None;
        let mut fallback = None;
        for arg in args {
            if arg.kind() != K::RecordField {
                if key.replace(nonempty_string(arg)?).is_some() {
                    return Err(error(arg, "duplicate localization key"));
                }
                continue;
            }
            let field = ident(arg)?;
            let value = expression(arg)?;
            match field.text() {
                "attr" if attr.is_none() => attr = Some(nonempty_string(&value)?),
                "domain" if domain.is_none() => domain = Some(nonempty_string(&value)?),
                "args" if values.is_none() => {
                    if value.kind() != K::RecordExpr {
                        return Err(error(&value, "localization args must be a record"));
                    }
                    values = Some(value);
                }
                "inline" if inline.is_none() => {
                    if value.kind() != K::RecordExpr {
                        return Err(error(&value, "localization inline values must be a record"));
                    }
                    inline = Some(value);
                }
                "fallback" if fallback.is_none() => fallback = Some(literal_string(&value)?),
                "attr" | "domain" | "args" | "inline" | "fallback" => {
                    return Err(error(arg, "duplicate localization field"));
                }
                _ => return Err(error(arg, "unknown localization field")),
            }
        }
        let key = key.ok_or_else(|| error(node, "missing localization key"))?;
        let record_args = values.iter().chain(inline.iter()).any(|record| {
            record
                .children()
                .any(|field| tokens(&field).any(|token| token.kind() == K::Ellipsis))
        });
        let mut names = ArgNames::new();
        let mut operands = Ops::new();
        let mut types = Vec::new();
        let inline_count;
        if record_args {
            let mut fields = Vec::new();
            let mut seen = rustc_hash::FxHashSet::default();
            for (source, inline) in values
                .iter()
                .map(|node| (node, false))
                .chain(inline.iter().map(|node| (node, true)))
            {
                let shape = self
                    .linked
                    .and_then(|linked| linked.graph.localization_record(linked.span, source))
                    .ok_or_else(|| {
                        error(
                            source,
                            "localization spread requires a statically known record",
                        )
                    })?;
                for (name, prompt, ty) in shape {
                    if inline && !prompt {
                        return Err(error(
                            source,
                            "inline localization values must be input prompts",
                        ));
                    }
                    if !seen.insert(name.clone()) {
                        return Err(error(
                            source,
                            "duplicate scalar and inline localization argument",
                        ));
                    }
                    fields.push((name.clone(), prompt, ty));
                }
                operands.push(self.lower(source, depth)?.into_operand());
            }
            fields.sort_by_key(|(_, prompt, _)| *prompt);
            inline_count = fields.iter().filter(|(_, prompt, _)| *prompt).count();
            for (name, prompt, ty) in fields {
                names.push(name);
                types.push((prompt, ty));
            }
            if operands.len() > 1 {
                operands.push(RecordSpread(vec![None; operands.len()].into()));
                operands = smallvec![CompiledExpr::stack(operands).into_operand()];
            }
        } else {
            let (scalar_names, scalar_operands) = values
                .as_ref()
                .map(|record| self.record(record, depth))
                .transpose()?
                .unwrap_or_default();
            let (mut inline_names, mut inline_operands) = inline
                .as_ref()
                .map(|record| self.record(record, depth))
                .transpose()?
                .unwrap_or_default();
            if inline_operands
                .iter()
                .any(|operand| !is_input_prompt(operand))
            {
                return Err(error(
                    node,
                    "inline localization values must be input prompts",
                ));
            }
            for (name, operand) in scalar_names.into_iter().zip(scalar_operands) {
                if inline_names.contains(&name) {
                    return Err(error(
                        node,
                        "duplicate scalar and inline localization argument",
                    ));
                }
                if is_input_prompt(&operand) {
                    inline_names.push(name);
                    inline_operands.push(operand);
                } else {
                    names.push(name);
                    operands.push(operand);
                }
            }
            inline_count = inline_names.len();
            names.extend(inline_names);
            operands.extend(inline_operands);
            if self.options.localization.is_some() {
                for operand in &operands {
                    let actual = self.result_type(&CompiledExpr::stack(smallvec![operand.clone()]));
                    types.push((is_input_prompt(operand), actual));
                }
            }
        }
        if let Some(localization) = self.options.localization {
            domain = domain.or_else(|| localization.default_domain.clone());
            self.verify_catalog(
                node,
                (&key, attr.as_ref(), domain.as_ref()),
                &names,
                &types,
                localization,
            )?;
        }
        operands.extend(fallback.map(|text| Literal(Str(text.as_str().into()))));
        let range = node.range();
        Ok(CompiledExpr::Localize {
            key,
            attr,
            fallback: None,
            args: Box::new(LocalizeArgs {
                program: Program::pack(operands, names, true),
                domain,
                inline_count,
                record_args,
                range: Some((
                    (error(node, MALFORMED).offset as u32).saturating_sub(self.prefix_bytes),
                    range.end.saturating_sub(self.prefix_bytes),
                )),
                ..LocalizeArgs::default()
            }),
        })
    }

    fn input_prompt(
        &mut self,
        node: &SyntaxNode,
        args: &[SyntaxNode],
        depth: usize,
    ) -> Parsed<CompiledExpr> {
        let mut action = None;
        let mut role = None;
        let mut alt = None;
        for arg in args {
            if arg.kind() != K::RecordField && action.is_none() {
                if arg.kind() != K::NameExpr {
                    return Err(error(arg, "input prompt requires an action reference"));
                }
                let name = canonical_name(arg)?;
                action = Some(self.read(arg, &format!("@prompt-action:{name}"))?);
            } else if arg.kind() == K::RecordField {
                let value = expression(arg)?;
                match ident(arg)?.text() {
                    "seat" if role.is_none() && value.kind() == K::NameExpr => {
                        role = Some(canonical_name(&value)?)
                    }
                    "alt" if alt.is_none() => alt = Some(self.lower(&value, depth)?),
                    _ => return Err(error(arg, "invalid input prompt argument")),
                }
            } else {
                return Err(error(arg, "duplicate input prompt action"));
            }
        }
        let action = action.ok_or_else(|| error(node, "missing input prompt action"))?;
        let prefix = role.map_or_else(|| "$input".into(), |role| format!("$input.{role}"));
        let family = self.read(node, &format!("{prefix}.glyph-family"))?;
        let engaged = self.read(node, &format!("{prefix}.engaged"))?;
        let fields = Arc::from([
            "@prompt".into(),
            "family".into(),
            "engaged".into(),
            "alt".into(),
        ]);
        Ok(CompiledExpr::stack(smallvec![
            action.into_operand(),
            family.into_operand(),
            engaged.into_operand(),
            alt.map_or(Literal(Null), CompiledExpr::into_operand),
            IntrinsicCall(Intrinsic::Record(fields))
        ]))
    }

    fn verify_catalog(
        &self,
        node: &SyntaxNode,
        (key, attr, domain): (&str, Option<&SmolStr>, Option<&SmolStr>),
        names: &[SmolStr],
        types: &[(bool, Option<ExprType>)],
        localization: &LocalizationProfile,
    ) -> Parsed<()> {
        let unverified = || {
            if localization.strict {
                Err(error(node, "unverified localization catalog"))
            } else {
                Ok(())
            }
        };
        let Some(catalogs) = &localization.catalogs else {
            return unverified();
        };
        let mut messages = catalogs
            .iter()
            .filter(|message| message.domain.as_ref() == domain)
            .peekable();
        if messages.peek().is_none() {
            return unverified();
        }
        let message = messages
            .find(|message| message.key == key && message.attr.as_ref() == attr)
            .ok_or_else(|| error(node, "unknown localization key or attribute"))?;
        if !message.has_base_message {
            return Err(error(
                node,
                "missing required base message in localization catalog",
            ));
        }
        if message.arguments.len() != names.len() {
            return Err(error(
                node,
                "localization argument names do not match the pinned catalog",
            ));
        }
        for (name, &(prompt, actual)) in names.iter().zip(types) {
            let (_, expected) = message
                .arguments
                .iter()
                .find(|(arg, _)| arg == name)
                .ok_or_else(|| {
                    error(
                        node,
                        "localization argument names do not match the pinned catalog",
                    )
                })?;
            let expected_prompt = *expected == ExprType::new(ValueKind::Object, false);
            if prompt != expected_prompt || !actual.is_some_and(|actual| expected.accepts(actual)) {
                return Err(error(
                    node,
                    "localization argument type does not match the pinned catalog",
                ));
            }
        }
        Ok(())
    }

    fn match_expr(&mut self, node: &SyntaxNode, depth: usize) -> Parsed<CompiledExpr> {
        let allow_unsuffixed_unsigned = self.domains.is_none();
        let mut scrutinees = Ops::new();
        let mut domains = Vec::new();
        for source in node
            .children()
            .filter(|child| Expr::cast(child.clone()).is_some())
        {
            let scrutinee = self.lower(&source, depth)?;
            let kind = self.result_type(&scrutinee);
            let domain = self
                .domains
                .as_mut()
                .and_then(|resolve| resolve(&source))
                .or_else(|| kind.and_then(MatchDomain::from_type))
                .unwrap_or(MatchDomain::Open {
                    kind,
                    nullable: kind.is_none_or(|ty| ty.nullable),
                });
            scrutinees.push(scrutinee.into_operand());
            domains.push(domain);
        }
        let arity = scrutinees.len();
        let legacy = self.linked.is_none() && arity == 1;
        let mut patterns = Vec::new();
        let mut branches = Ops::new();
        let mut known_type: Option<ExprType> = None;
        let mut linked_patterns = true;
        for arm in node.children().filter(|child| child.kind() == K::ValueArm) {
            if patterns.len() == MAX_MATCH_ARMS {
                return Err(error(&arm, "Match arm limit exceeded"));
            }
            let pattern = if let Some(pattern) = self
                .linked
                .and_then(|link| link.graph.value_pattern(link.span, &arm))
            {
                pattern.clone()
            } else if legacy {
                linked_patterns = false;
                TypedPattern::parse_with_integer_policy(
                    &child(&arm, K::Pattern)?,
                    domains.first(),
                    allow_unsuffixed_unsigned,
                )?
            } else {
                linked_patterns = false;
                TypedPattern::parse_product(&arm, &domains, allow_unsuffixed_unsigned)?
            };
            let saved = self.binders.len();
            self.binders
                .extend(pattern.bindings().iter().map(|binding| {
                    let ty = match (self.linked, binding.id) {
                        (Some(link), Some(id)) => link.graph.expr_type(id),
                        _ => Some(binding.ty),
                    };
                    (binding.name.clone(), ty)
                }));
            let body = self.lower(&expression(&arm)?, depth)?;
            self.binders.truncate(saved);
            if self.linked.is_none()
                && let Some(ty) = self.result_type(&body)
            {
                known_type = Some(match known_type {
                    Some(previous) => previous
                        .unify(ty)
                        .ok_or_else(|| error(&arm, "Match arm types do not unify"))?,
                    None => ty,
                });
            }
            patterns.push(pattern);
            branches.push(Nested(Arc::new(body)));
        }
        if linked_patterns {
            Ok(())
        } else if legacy {
            TypedPattern::validate_match(&patterns, domains.first())
        } else {
            TypedPattern::validate_product(&patterns, &domains)
        }
        .map_err(|message| error(node, message))?;
        let program = Program::pack(branches, patterns.into_boxed_slice(), false);
        let result = self
            .linked
            .map(|link| link.graph.expression_type(link.span, node));
        scrutinees.push(Match(Arc::new(MatchTable {
            program,
            arity,
            result,
        })));
        Ok(CompiledExpr::stack(scrutinees))
    }
}

fn is_input_prompt(operand: &ExprOp) -> bool {
    let Nested(expr) = operand else { return false };
    let CompiledExpr::StackOps(code) = expr.as_ref() else {
        return false;
    };
    matches!(code.0.ops.last(), Some(IntrinsicCall(Intrinsic::Record(fields))) if fields.first().is_some_and(|name| name == "@prompt"))
}

fn exact_number(node: &SyntaxNode, expr: &CompiledExpr) -> Parsed<CompiledExpr> {
    if let Some(I64(value)) = expr.constant()
        && (*value as f64) as i128 == i128::from(*value)
    {
        return Ok(CompiledExpr::literal(F64(*value as f64)));
    }
    Err(error(node, "recovery operand types do not unify"))
}

fn static_path(node: &SyntaxNode) -> Option<String> {
    match node.kind() {
        K::NameExpr => canonical_name(node).ok(),
        K::Ref => Some(format!("&{}", ident(node).ok()?.text())),
        K::PostfixField => {
            let mut path = static_path(&expression(node).ok()?)?;
            if path.contains('[') {
                return None;
            }
            path.push('.');
            path.push_str(ident(node).ok()?.text());
            Some(path)
        }
        K::PostfixIndex => {
            let mut path = static_path(&expression(node).ok()?)?;
            if path.contains('[') {
                return None;
            }
            let index = node.children().nth(1)?;
            let index = match leaf_literal(&index).ok()?? {
                I64(value) => u64::try_from(value).ok()?,
                U64(value) => value,
                _ => return None,
            };
            write!(path, "[{index}]").ok()?;
            Some(path)
        }
        _ => None,
    }
}

fn literal_string(node: &SyntaxNode) -> Parsed<SmolStr> {
    if node.kind() == K::LiteralExpr
        && let Some(token) = tokens(node)
            .next()
            .filter(|token| matches!(token.kind(), K::String | K::Raw))
    {
        return decode_string(&token).map(Into::into);
    }
    Err(error(node, "expected a string literal"))
}

fn nonempty_string(node: &SyntaxNode) -> Parsed<SmolStr> {
    let text = literal_string(node)?;
    if text.trim().is_empty() {
        return Err(error(node, "expected a nonempty string literal"));
    }
    Ok(text)
}

fn require_bool(node: &SyntaxNode, expr: CompiledExpr) -> Parsed<CompiledExpr> {
    match expr.static_kind(|_| None) {
        Some(ValueKind::Bool) => Ok(expr),
        Some(_) => Err(error(node, "condition requires Bool")),
        None => Ok(CompiledExpr::stack(smallvec![
            expr.into_operand(),
            RequireBool
        ])),
    }
}

fn pattern_matches(pattern: &UiValue, scrutinee: &UiValue) -> bool {
    matches!(
        Eq.evaluate(&[pattern.clone(), scrutinee.clone()]),
        Bool(true)
    )
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct MatchTable {
    pub(super) program: Program<Box<[TypedPattern]>>,
    pub(super) arity: usize,
    // An inner None is a linked type without a single storage kind.
    pub(super) result: Option<Option<ExprType>>,
}

impl MatchTable {
    pub(super) fn comparison_count(&self) -> usize {
        self.program
            .names
            .iter()
            .map(TypedPattern::comparison_count)
            .sum()
    }

    pub(super) fn branches(&self) -> impl Iterator<Item = &CompiledExpr> {
        self.program.ops.iter().filter_map(|op| match op {
            Nested(expr) => Some(expr.as_ref()),
            _ => None,
        })
    }

    pub(super) fn select<'a, 'v>(
        &'a self,
        scrutinees: &'v [UiValue],
    ) -> Result<(&'a CompiledExpr, ProductSelection<'a, 'v>), EvalError> {
        self.program
            .names
            .iter()
            .zip(self.branches())
            .find_map(|(pattern, branch)| Some((branch, pattern.select_product(scrutinees)?)))
            .ok_or(EvalError::InvalidOperand)
    }

    pub(super) fn substitute(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> Self {
        let branches = self
            .branches()
            .map(|branch| Nested(Arc::new(branch.substitute(map))))
            .collect();
        Self {
            program: Program::pack(branches, self.program.names.clone(), false),
            arity: self.arity,
            result: self.result,
        }
    }

    pub(super) fn result_type(
        &self,
        declared_type: &mut impl FnMut(PathId) -> Option<ExprType>,
        strict: bool,
        inputs: &[Option<ExprType>],
        outer: &[Option<ExprType>],
    ) -> Option<ExprType> {
        if let Some(result) = self.result {
            return result;
        }
        let mut branches =
            self.program
                .names
                .iter()
                .zip(self.branches())
                .map(|(pattern, branch)| {
                    let mut locals = smallvec::SmallVec::<[_; 8]>::from_slice(outer);
                    for slot in 0..pattern.bindings().len() {
                        let mut columns = pattern.direct_captures(slot);
                        let ty = columns
                            .next()
                            .and_then(|column| inputs.get(column).copied().flatten());
                        let ty = ty.filter(|ty| {
                            columns.all(|column| inputs.get(column) == Some(&Some(*ty)))
                        });
                        locals.push(ty);
                    }
                    branch.infer_type_in(declared_type, strict, &locals)
                });
        let first = branches.next()??;
        branches.try_fold(first, |result, branch| result.unify(branch?))
    }
}
