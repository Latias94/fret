use super::{
    ExprType, K, Parsed, SyntaxNode, UiValue, ValueKind, canonical_name, error, ident,
    pattern_matches, scalar, tokens,
};
use fret_syntax::ast::{AstNode, Case};
use smol_str::SmolStr;

const MAX_MATCH_ALTERNATIVES: usize = 1024;

/// A linked enum case and its optional single payload type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumCase {
    pub name: SmolStr,
    pub payload: Option<ExprType>,
}

/// Finite coverage information projected from the linked type graph.
#[derive(Debug, Clone, PartialEq)]
pub enum MatchDomain {
    Enum {
        name: SmolStr,
        cases: Vec<EnumCase>,
        nullable: bool,
    },
    Literals {
        values: Vec<UiValue>,
        nullable: bool,
    },
}

impl MatchDomain {
    pub(super) fn from_type(ty: ExprType) -> Option<Self> {
        let values = match ty.kind {
            ValueKind::Bool => vec![UiValue::Bool(true), UiValue::Bool(false)],
            ValueKind::Null => vec![UiValue::Null],
            _ => return None,
        };
        Some(Self::Literals {
            values,
            nullable: ty.nullable,
        })
    }

    fn nullable(&self) -> bool {
        match self {
            Self::Enum { nullable, .. } | Self::Literals { nullable, .. } => *nullable,
        }
    }
}

/// Normalized alternative, usable as a structural branch identity.
#[derive(Debug, Clone, PartialEq)]
pub enum PatternCase {
    Wildcard,
    Scalar(UiValue),
    Variant { name: SmolStr, payload: bool },
}

/// A checked OR pattern with a common optional lexical payload binding.
#[derive(Debug, Clone, PartialEq)]
pub struct TypedPattern {
    alternatives: Vec<PatternCase>,
    binding: Option<(SmolStr, ExprType)>,
}

/// The alternative and borrowed payload selected from a single scrutinee.
#[derive(Debug, Clone, Copy)]
pub struct PatternSelection<'p, 'v> {
    pub alternative: &'p PatternCase,
    pub payload: Option<&'v UiValue>,
}

impl TypedPattern {
    /// Read an R1 Pattern CST against the linked finite domain, when available.
    pub fn parse(node: &SyntaxNode, domain: Option<&MatchDomain>) -> Parsed<Self> {
        Self::parse_with_integer_policy(node, domain, false)
    }

    pub(super) fn parse_with_integer_policy(
        node: &SyntaxNode,
        domain: Option<&MatchDomain>,
        allow_unsuffixed_unsigned: bool,
    ) -> Parsed<Self> {
        let mut alternatives = Vec::new();
        let mut binding = None;
        for case in node.children().filter(|case| case.kind() == K::Case) {
            if alternatives.len() == MAX_MATCH_ALTERNATIVES {
                return Err(error(&case, "Match alternative limit exceeded"));
            }
            let (alternative, binder) = Self::parse_case(&case, domain, allow_unsuffixed_unsigned)?;
            if !alternatives.is_empty() && binding != binder {
                return Err(error(
                    &case,
                    "OR patterns must bind identical names and types",
                ));
            }
            binding = binder;
            alternatives.push(alternative);
        }
        if alternatives.is_empty() {
            return Err(error(node, "expected match pattern"));
        }
        Ok(Self {
            alternatives,
            binding,
        })
    }

    fn parse_case(
        node: &SyntaxNode,
        domain: Option<&MatchDomain>,
        allow_unsuffixed_unsigned: bool,
    ) -> Parsed<(PatternCase, Option<(SmolStr, ExprType)>)> {
        let invalid = || error(node, "invalid enum pattern");
        if ident(node).is_ok_and(|token| token.text() == "_")
            && !node.children().any(|child| child.kind() == K::Name)
        {
            return Ok((PatternCase::Wildcard, None));
        }
        if node.children().any(|child| child.kind() == K::Name) {
            let Some(MatchDomain::Enum { name, cases, .. }) = domain else {
                return Err(invalid());
            };
            let full = canonical_name(node)?;
            let label = match full.rsplit_once("::") {
                Some((qualifier, label)) if qualifier == name.as_str() => label,
                Some(_) => return Err(invalid()),
                None => &full,
            };
            let variant = cases
                .iter()
                .find(|case| case.name == label)
                .ok_or_else(invalid)?;
            let parenthesized = tokens(node).any(|token| token.kind() == K::LParen);
            if parenthesized != variant.payload.is_some() {
                return Err(invalid());
            }
            let binder = if let Some(ty) = variant.payload {
                let binder = Case::cast(node.clone())
                    .and_then(|case| case.payload_binder())
                    .ok_or_else(invalid)?;
                (binder.text() != "_").then(|| (binder.text().into(), ty))
            } else {
                None
            };
            return Ok((
                PatternCase::Variant {
                    name: variant.name.clone(),
                    payload: parenthesized,
                },
                binder,
            ));
        }
        let value = scalar(node, allow_unsuffixed_unsigned)?;
        if let Some(domain) = domain {
            let allowed = match domain {
                MatchDomain::Enum { .. } => value == UiValue::Null && domain.nullable(),
                MatchDomain::Literals { values, .. } => {
                    values
                        .iter()
                        .any(|candidate| pattern_matches(candidate, &value))
                        || value == UiValue::Null && domain.nullable()
                }
            };
            if !allowed {
                return Err(error(node, "pattern is outside the match domain"));
            }
        }
        Ok((PatternCase::Scalar(value), None))
    }

    pub fn alternatives(&self) -> &[PatternCase] {
        &self.alternatives
    }

    pub fn binding(&self) -> Option<(&str, ExprType)> {
        self.binding.as_ref().map(|(name, ty)| (name.as_str(), *ty))
    }

    pub fn select<'p, 'v>(&'p self, value: &'v UiValue) -> Option<PatternSelection<'p, 'v>> {
        self.alternatives.iter().find_map(|alternative| {
            let payload = match alternative {
                PatternCase::Wildcard => None,
                PatternCase::Scalar(pattern) if pattern_matches(pattern, value) => None,
                PatternCase::Variant {
                    name,
                    payload: false,
                } if value.as_str() == Some(name.as_str()) => None,
                PatternCase::Variant {
                    name,
                    payload: true,
                } => {
                    let fields = value.as_object()?;
                    if fields.len() != 1 {
                        return None;
                    }
                    Some(fields.get(name.as_str())?)
                }
                _ => return None,
            };
            Some(PatternSelection {
                alternative,
                payload,
            })
        })
    }

    /// Check ordered arms together, rejecting overlap and incomplete coverage.
    pub fn validate_match(
        patterns: &[Self],
        domain: Option<&MatchDomain>,
    ) -> Result<(), &'static str> {
        if patterns
            .iter()
            .map(|pattern| pattern.alternatives.len())
            .sum::<usize>()
            > MAX_MATCH_ALTERNATIVES
        {
            return Err("Match alternative limit exceeded");
        }
        let mut seen: Vec<&PatternCase> = Vec::new();
        let mut wildcard = false;
        for pattern in patterns {
            for alternative in &pattern.alternatives {
                if wildcard {
                    return Err("wildcard must be the final match pattern");
                }
                if matches!(alternative, PatternCase::Wildcard) {
                    if pattern.alternatives.len() != 1 {
                        return Err("wildcard must be a standalone match pattern");
                    }
                    wildcard = true;
                }
                if seen.iter().any(|other| match (*other, alternative) {
                    (PatternCase::Scalar(left), PatternCase::Scalar(right)) => {
                        pattern_matches(left, right)
                    }
                    (left, right) => left == right,
                }) {
                    return Err("overlapping match patterns");
                }
                seen.push(alternative);
            }
        }
        if wildcard {
            return Ok(());
        }
        let contains = |value: &UiValue| {
            seen.iter().any(|case| matches!(case, PatternCase::Scalar(pattern) if pattern_matches(pattern, value)))
        };
        let complete = domain.is_some_and(|domain| {
            let covered = match domain {
                MatchDomain::Enum { cases, .. } => cases.iter().all(|case| seen.iter().any(|pattern| matches!(pattern, PatternCase::Variant { name, .. } if name == &case.name))),
                MatchDomain::Literals { values, .. } => values.iter().all(contains),
            };
            covered && (!domain.nullable() || contains(&UiValue::Null))
        });
        if complete {
            Ok(())
        } else {
            Err("Match requires an exhaustive set of patterns")
        }
    }
}
