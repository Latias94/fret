use std::collections::BTreeMap;

use fret_core::layout::Length;
use fret_data::{
    BlueprintEntry, BlueprintNode, PathId, PropExpr, SourceSpan, SymbolKind, UiBlueprint, UiValue,
    VisibleBinding,
    expr::{CompiledExpr, EvalFault, EvalOutcome, EvalScratch, PathAccess, PathAccessError},
    schema::{Members, Type, TypeGraph},
};
use fret_syntax::{
    SyntaxKind as K, SyntaxNode, TextRange,
    ast::{AstNode, Expr},
    decode_string_literal,
};

use super::{SkinLint, descendants};
use crate::{
    DocumentIndex, TextEdit,
    machine_fix::{bindings::bare_value, lint_edits::set_edits},
    semantic::index::{child, direct_tokens, name},
};

impl SkinLint<'_> {
    pub(super) fn expressions(&mut self, types: Option<&TypeGraph>) {
        let mut scope = ExpressionScope {
            blueprint: self.blueprint,
            visible: BTreeMap::new(),
            documents: BTreeMap::new(),
        };
        for node in descendants(&self.blueprint.declarations) {
            for entry in node.entries.iter() {
                let relation = entry.name.as_deref().filter(|name| {
                    matches!(*name, "labelled-by" | "described-by" | "aria-errormessage")
                });
                if let (Some(relation), PropExpr::Literal(UiValue::Str(value))) =
                    (relation, &entry.value)
                    && legacy_targets(value)
                {
                    self.legacy_relation(entry.span, relation);
                }
                let Some((root, prefix)) = parse_entry_expr(entry) else {
                    continue;
                };
                if let Some(relation) = relation {
                    for range in legacy_relation_values(root.clone()) {
                        self.legacy_relation(source_span(entry.span, prefix, range), relation);
                    }
                }
                for expr in root.descendants() {
                    match (
                        expr.kind(),
                        direct_tokens(&expr).next().map(|token| token.kind()),
                    ) {
                        (K::BinaryExpr, Some(operator @ (K::EqEq | K::NotEq | K::Coalesce)))
                            if let Some(types) = types =>
                        {
                            let mut operands = operands(&expr);
                            let (Some(left), Some(right)) = (operands.next(), operands.next())
                            else {
                                continue;
                            };
                            self.enum_comparison(
                                entry.span,
                                prefix,
                                [&left, &right],
                                types,
                                &mut scope,
                            );
                            if operator != K::Coalesce {
                                self.enum_comparison(
                                    entry.span,
                                    prefix,
                                    [&right, &left],
                                    types,
                                    &mut scope,
                                );
                            }
                        }
                        (K::BinaryExpr, Some(operator @ (K::Slash | K::Percent))) => {
                            if let Some(divisor) = operands(&expr).nth(1)
                                && literal_zero(&divisor)
                            {
                                let operation = if operator == K::Slash {
                                    "division"
                                } else {
                                    "remainder"
                                };
                                self.warn(
                                    source_span(entry.span, prefix, divisor.range()),
                                    "W148_STATIC_ARITHMETIC_FAULT",
                                    format!("{operation} by a literal zero faults when evaluated"),
                                    "use a nonzero divisor",
                                );
                            }
                        }
                        (K::CallExpr, _)
                            if name(&expr).as_deref() == Some("clamp")
                                && scope.inverted_clamp(&expr, entry.span, prefix, types) =>
                        {
                            self.warn(
                                source_span(entry.span, prefix, expr.range()),
                                "W148_STATIC_ARITHMETIC_FAULT",
                                "`clamp` lower bound exceeds its upper bound",
                                "order the bounds from lowest to highest",
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn enum_comparison(
        &mut self,
        entry: SourceSpan,
        prefix: u32,
        [typed, candidate]: [&SyntaxNode; 2],
        types: &TypeGraph,
        scope: &mut ExpressionScope<'_>,
    ) {
        let Some(inner) = ungroup(candidate) else {
            return;
        };
        let Some(token) = bare_value(&inner) else {
            return;
        };
        if token.parent().children().next().is_some()
            || types.is_enum_constructor(entry, inner.range())
            || types.expr_type_at(entry, inner.range()).is_some()
        {
            return;
        }
        let Some(mut ty) = types.expr_type_at(entry, typed.range()) else {
            return;
        };
        while let Some(Type::Nullable(inner)) = types.get_type(ty) {
            ty = *inner;
        }
        let Some((enum_name, Members::Enum(variants))) = types.nominal_type(ty) else {
            return;
        };
        let authored = token.text();
        let case = variants
            .iter()
            .find(|(case, _)| case == authored)
            .or_else(|| {
                let mut folded = variants
                    .iter()
                    .filter(|(case, _)| case.eq_ignore_ascii_case(authored));
                let first = folded.next()?;
                folded.next().is_none().then_some(first)
            });
        let Some((case, payload)) = case else { return };
        let span = source_span(entry, prefix, token.range());
        if scope.has_local(span, authored) {
            return;
        }
        let spelling = scope
            .bindings(span.file_id)
            .iter()
            .filter(|binding| {
                binding.kind == SymbolKind::Type
                    && types.declaration_type(binding.declaration) == Some(ty)
            })
            .min_by_key(|binding| {
                (
                    binding.spelling != enum_name,
                    binding.spelling.len(),
                    binding.spelling,
                )
            })
            .map(|binding| binding.spelling);
        let qualified = format!("{}::{case}", spelling.unwrap_or(enum_name));
        let mut issue = self.warning(
            span,
            "W138_UNQUALIFIED_ENUM_CASE_IN_EXPR",
            format!("`{authored}` is read as an untyped DataStore path instead of enum case `{qualified}`"),
            "use `match` to check the enum case",
        );
        if spelling.is_some()
            && payload.is_none()
            && scope
                .source(span.file_id)
                .and_then(|source| source.get(span.start..span.start + span.len))
                == Some(authored)
        {
            issue.fix = Some(format!("Qualify as `{qualified}`"));
            set_edits(
                &mut issue,
                vec![TextEdit {
                    start: span.start,
                    end: span.start + span.len,
                    replacement: qualified,
                }],
            );
        }
        self.diagnostics.push(issue);
    }

    fn legacy_relation(&mut self, span: SourceSpan, relation: &str) {
        self.warn(
            span,
            "W149_LEGACY_STRING_SEMANTIC_RELATION",
            format!("`{relation}` uses a legacy string node reference"),
            "use a lexical NodeRef such as `&label`",
        );
    }
}

struct ExpressionScope<'a> {
    blueprint: &'a UiBlueprint,
    visible: BTreeMap<u32, Vec<VisibleBinding<'a>>>,
    documents: BTreeMap<u32, DocumentIndex>,
}

impl<'a> ExpressionScope<'a> {
    fn source(&self, file_id: u32) -> Option<&'a str> {
        std::str::from_utf8(self.blueprint.source_snapshot(file_id)?.bytes()).ok()
    }

    fn bindings(&mut self, file_id: u32) -> &[VisibleBinding<'a>] {
        self.visible
            .entry(file_id)
            .or_insert_with(|| self.blueprint.visible_bindings(file_id))
    }

    fn has_local(&mut self, span: SourceSpan, name: &str) -> bool {
        use crate::semantic::SymbolKind::Constant;

        let Some(source) = self.source(span.file_id) else {
            return false;
        };
        let index = self
            .documents
            .entry(span.file_id)
            .or_insert_with(|| DocumentIndex::new("<source>", source));
        index.symbols().iter().any(|symbol| {
            symbol.kind.is_value()
                && symbol.kind != Constant
                && symbol.name == name
                && symbol.scope.start <= span.start
                && span.start < symbol.scope.end
        })
    }

    fn pure_declaration(&mut self, file_id: u32, name: &str) -> Option<&'a BlueprintNode> {
        let visible = self
            .bindings(file_id)
            .iter()
            .find(|binding| binding.kind == SymbolKind::Value && binding.spelling == name)?
            .declaration;
        self.blueprint
            .declarations
            .iter()
            .find(|node| node.span == visible)
    }

    fn inverted_clamp(
        &mut self,
        expr: &SyntaxNode,
        entry: SourceSpan,
        prefix: u32,
        types: Option<&TypeGraph>,
    ) -> bool {
        if self
            .pure_declaration(entry.file_id, "clamp")
            .is_some_and(|node| node.tag == "@fn")
            || child(expr, K::RecordField).is_some()
        {
            return false;
        }
        let mut args = operands(expr);
        let (Some(first), Some(second), Some(upper), None) =
            (args.next(), args.next(), args.next(), args.next())
        else {
            return false;
        };
        let Some(upper) =
            self.constant_expr(&upper, source_span(entry, prefix, upper.range()), types)
        else {
            return false;
        };
        // Lengths use CSS clamp(lower, value, upper). Numbers use clamp(value, lower, upper).
        let lower = if matches!(upper, UiValue::Length(_)) {
            first
        } else {
            second
        };
        let Some(lower) =
            self.constant_expr(&lower, source_span(entry, prefix, lower.range()), types)
        else {
            return false;
        };
        CompiledExpr::compile_expr("clamp(lo, lo, hi)", |name| {
            PathId(if name == "lo" { 1 } else { 2 })
        })
        .is_ok_and(|clamp| {
            matches!(
                clamp.evaluate_outcome(
                    &[UiValue::Null, lower, upper],
                    None,
                    &mut EvalScratch::default()
                ),
                Ok(EvalOutcome::Fault(EvalFault::InvertedClamp))
            )
        })
    }

    fn constant_expr(
        &mut self,
        expr: &SyntaxNode,
        span: SourceSpan,
        types: Option<&TypeGraph>,
    ) -> Option<UiValue> {
        for part in expr.descendants() {
            match part.kind() {
                K::NameExpr if types.is_some() => {
                    if let Some(token) = bare_value(&part) {
                        let start =
                            span.start + (token.range().start - expr.range().start) as usize;
                        if self.has_local(SourceSpan { start, ..span }, token.text()) {
                            return None;
                        }
                    }
                }
                K::CallExpr => {
                    let name = name(&part)?;
                    if !matches!(
                        name.as_str(),
                        "abs"
                            | "ceil"
                            | "clamp"
                            | "floor"
                            | "lerp"
                            | "max"
                            | "min"
                            | "pct"
                            | "px"
                            | "round"
                    ) || self
                        .pure_declaration(span.file_id, &name)
                        .is_some_and(|node| node.tag == "@fn")
                    {
                        return None;
                    }
                }
                K::LiteralExpr
                | K::ParenExpr
                | K::PrefixExpr
                | K::BinaryExpr
                | K::TernaryExpr
                | K::Name => {}
                _ => return None,
            }
        }
        let mut values = vec![UiValue::Null];
        let expression =
            CompiledExpr::compile_expr_with_access(&format!("({})", expr.text()), |name| {
                let value = types
                    .and_then(|types| types.constant(span.file_id, name))
                    .ok_or(PathAccessError::InvalidPath)?;
                let id = PathId(values.len() as u32);
                values.push(value.clone());
                Ok(PathAccess::whole(id))
            })
            .ok()?;
        expression
            .try_evaluate(&values, None, &mut EvalScratch::default())
            .ok()
    }
}

pub(super) fn operands(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children()
        .filter(|child| Expr::cast(child.clone()).is_some())
}

pub(super) fn ungroup(node: &SyntaxNode) -> Option<SyntaxNode> {
    let mut inner = node.clone();
    while inner.kind() == K::ParenExpr {
        let operand = operands(&inner).next()?;
        inner = operand;
    }
    Some(inner)
}

pub(super) fn parse_entry_expr(entry: &BlueprintEntry) -> Option<(SyntaxNode, u32)> {
    let PropExpr::Expression(source) = &entry.value else {
        return None;
    };
    if entry.annotation.as_deref() == Some("@pure-block") {
        const PREFIX: &str = "@fret(1)\ncomputed fragment: Value ";
        let parsed = fret_syntax::parse(&format!("{PREFIX}{source}\n"));
        if !parsed.is_ok() {
            return None;
        }
        let body = child(&child(&parsed.root(), K::Computed)?, K::PureBlock)?;
        Some((body, PREFIX.len() as u32))
    } else {
        let multiline = source.contains('\n');
        let parsed = if multiline {
            fret_syntax::parse_expr(&format!("({source})"))
        } else {
            fret_syntax::parse_expr(source)
        };
        if !parsed.is_ok() {
            return None;
        }
        let outer = operands(&parsed.root()).next()?;
        let expression = if multiline {
            operands(&outer).next()?
        } else {
            outer
        };
        Some((expression, u32::from(multiline)))
    }
}

fn source_span(entry: SourceSpan, prefix: u32, range: TextRange) -> SourceSpan {
    SourceSpan {
        start: entry.start + range.start.saturating_sub(prefix) as usize,
        len: range.len() as usize,
        ..entry
    }
}

fn literal_zero(expr: &SyntaxNode) -> bool {
    let Some(mut literal) = ungroup(expr) else {
        return false;
    };
    while literal.kind() == K::PrefixExpr
        && direct_tokens(&literal).any(|token| token.kind() == K::Minus)
    {
        let Some(inner) = operands(&literal)
            .next()
            .and_then(|operand| ungroup(&operand))
        else {
            return false;
        };
        literal = inner;
    }
    if literal.kind() != K::LiteralExpr
        || !direct_tokens(&literal).any(|token| token.kind() == K::NumCandidate)
    {
        return false;
    }
    let Ok(compiled) = CompiledExpr::compile_expr(&format!("({})", expr.text()), |_| PathId(0))
    else {
        return false;
    };
    match compiled.evaluate(&[], None, &mut EvalScratch::default(), None) {
        UiValue::I64(0) | UiValue::U64(0) => true,
        UiValue::F64(value) => value == 0.0,
        UiValue::Length(
            Length::Px(value)
            | Length::Percent(value)
            | Length::Rem(value)
            | Length::Vw(value)
            | Length::Vh(value)
            | Length::Vmin(value)
            | Length::Vmax(value),
        ) => value == 0.0,
        _ => false,
    }
}

fn legacy_targets(value: &str) -> bool {
    let mut targets = value.split_ascii_whitespace().peekable();
    targets.peek().is_some()
        && targets.all(|target| {
            target
                .strip_prefix('#')
                .is_some_and(|name| !name.is_empty())
        })
}

fn legacy_relation_values(expr: SyntaxNode) -> Vec<TextRange> {
    let mut pending = vec![expr];
    let mut ranges = Vec::new();
    while let Some(node) = pending.pop() {
        match node.kind() {
            K::LiteralExpr => {
                if let Some(token) =
                    direct_tokens(&node).find(|token| matches!(token.kind(), K::String | K::Raw))
                    && decode_string_literal(token.text())
                        .is_some_and(|value| legacy_targets(&value))
                {
                    ranges.push(token.range());
                }
            }
            K::TernaryExpr => pending.extend(operands(&node).skip(1)),
            K::MatchExpr => pending.extend(node.children().filter(|arm| arm.kind() == K::ValueArm)),
            K::ParenExpr | K::ValueArm => pending.extend(operands(&node)),
            K::BinaryExpr
                if direct_tokens(&node)
                    .any(|token| token.kind() == K::Coalesce || token.text() == "recover") =>
            {
                pending.extend(operands(&node));
            }
            _ => {}
        }
    }
    ranges.sort_unstable_by_key(|range| range.start);
    ranges
}
