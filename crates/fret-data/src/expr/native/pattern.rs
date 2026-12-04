use super::{
    K, NativeValueType, Parsed, SyntaxNode, UiValue, ValueKind, canonical_name, error, ident,
    pattern_matches, scalar, tokens,
};
use smol_str::SmolStr;

const MAX_MATCH_ALTERNATIVES: usize = 1024;

/// A linked enum case and its optional single payload type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeEnumCase {
    pub name: SmolStr,
    pub payload: Option<NativeValueType>,
}

/// Finite coverage information projected from the linked type graph.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeMatchDomain {
    Enum {
        name: SmolStr,
        cases: Vec<NativeEnumCase>,
        nullable: bool,
    },
    Literals {
        values: Vec<UiValue>,
        nullable: bool,
    },
}

impl NativeMatchDomain {
    pub(super) fn from_type(ty: NativeValueType) -> Option<Self> {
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
pub enum NativePatternCase {
    Wildcard,
    Scalar(UiValue),
    Variant { name: SmolStr, payload: bool },
}

/// A checked OR pattern with a common optional lexical payload binding.
#[derive(Debug, Clone, PartialEq)]
pub struct NativePattern {
    alternatives: Vec<NativePatternCase>,
    binding: Option<(SmolStr, NativeValueType)>,
}

/// The alternative and borrowed payload selected from a single scrutinee.
#[derive(Debug, Clone, Copy)]
pub struct NativePatternSelection<'p, 'v> {
    pub alternative: &'p NativePatternCase,
    pub payload: Option<&'v UiValue>,
}

impl NativePattern {
    /// Read an R1 Pattern CST against the linked finite domain, when available.
    pub fn parse(node: &SyntaxNode, domain: Option<&NativeMatchDomain>) -> Parsed<Self> {
        Self::parse_with_integer_policy(node, domain, false)
    }

    pub(super) fn parse_with_integer_policy(
        node: &SyntaxNode,
        domain: Option<&NativeMatchDomain>,
        allow_unsuffixed_unsigned: bool,
    ) -> Parsed<Self> {
        let mut alternatives = Vec::new();
        let mut binding = None;
        for case in node.children().filter(|case| case.kind() == K::Case) {
            if alternatives.len() == MAX_MATCH_ALTERNATIVES {
                return Err(error(&case, "Native match alternative limit exceeded"));
            }
            let (alternative, binder) = Self::parse_case(&case, domain, allow_unsuffixed_unsigned)?;
            if !alternatives.is_empty() && binding != binder {
                return Err(error(
                    &case,
                    "Native OR patterns must bind identical names and types",
                ));
            }
            binding = binder;
            alternatives.push(alternative);
        }
        if alternatives.is_empty() {
            return Err(error(node, "expected Native match pattern"));
        }
        Ok(Self {
            alternatives,
            binding,
        })
    }

    fn parse_case(
        node: &SyntaxNode,
        domain: Option<&NativeMatchDomain>,
        allow_unsuffixed_unsigned: bool,
    ) -> Parsed<(NativePatternCase, Option<(SmolStr, NativeValueType)>)> {
        let invalid = || error(node, "invalid Native enum pattern");
        if ident(node).is_ok_and(|token| token.text() == "_")
            && !node.children().any(|child| child.kind() == K::Name)
        {
            return Ok((NativePatternCase::Wildcard, None));
        }
        if node.children().any(|child| child.kind() == K::Name) {
            let Some(NativeMatchDomain::Enum { name, cases, .. }) = domain else {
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
                let binder = ident(node)?;
                (binder.text() != "_").then(|| (binder.text().into(), ty))
            } else {
                None
            };
            return Ok((
                NativePatternCase::Variant {
                    name: variant.name.clone(),
                    payload: parenthesized,
                },
                binder,
            ));
        }
        let value = scalar(node, allow_unsuffixed_unsigned)?;
        if let Some(domain) = domain {
            let allowed = match domain {
                NativeMatchDomain::Enum { .. } => value == UiValue::Null && domain.nullable(),
                NativeMatchDomain::Literals { values, .. } => {
                    values
                        .iter()
                        .any(|candidate| pattern_matches(candidate, &value))
                        || value == UiValue::Null && domain.nullable()
                }
            };
            if !allowed {
                return Err(error(node, "pattern is outside the Native match domain"));
            }
        }
        Ok((NativePatternCase::Scalar(value), None))
    }

    pub fn alternatives(&self) -> &[NativePatternCase] {
        &self.alternatives
    }

    pub fn binding(&self) -> Option<(&str, NativeValueType)> {
        self.binding.as_ref().map(|(name, ty)| (name.as_str(), *ty))
    }

    pub fn select<'p, 'v>(&'p self, value: &'v UiValue) -> Option<NativePatternSelection<'p, 'v>> {
        self.alternatives.iter().find_map(|alternative| {
            let payload = match alternative {
                NativePatternCase::Wildcard => None,
                NativePatternCase::Scalar(pattern) if pattern_matches(pattern, value) => None,
                NativePatternCase::Variant {
                    name,
                    payload: false,
                } if value.as_str() == Some(name.as_str()) => None,
                NativePatternCase::Variant {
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
            Some(NativePatternSelection {
                alternative,
                payload,
            })
        })
    }

    /// Check ordered arms together, rejecting overlap and incomplete coverage.
    pub fn validate_match(
        patterns: &[Self],
        domain: Option<&NativeMatchDomain>,
    ) -> Result<(), &'static str> {
        if patterns
            .iter()
            .map(|pattern| pattern.alternatives.len())
            .sum::<usize>()
            > MAX_MATCH_ALTERNATIVES
        {
            return Err("Native match alternative limit exceeded");
        }
        let mut seen: Vec<&NativePatternCase> = Vec::new();
        let mut wildcard = false;
        for pattern in patterns {
            for alternative in &pattern.alternatives {
                if wildcard {
                    return Err("wildcard must be the final Native match pattern");
                }
                if matches!(alternative, NativePatternCase::Wildcard) {
                    if pattern.alternatives.len() != 1 {
                        return Err("wildcard must be a standalone Native match pattern");
                    }
                    wildcard = true;
                }
                if seen.iter().any(|other| match (*other, alternative) {
                    (NativePatternCase::Scalar(left), NativePatternCase::Scalar(right)) => {
                        pattern_matches(left, right)
                    }
                    (left, right) => left == right,
                }) {
                    return Err("overlapping Native match patterns");
                }
                seen.push(alternative);
            }
        }
        if wildcard {
            return Ok(());
        }
        let contains = |value: &UiValue| {
            seen.iter().any(|case| matches!(case, NativePatternCase::Scalar(pattern) if pattern_matches(pattern, value)))
        };
        let complete = domain.is_some_and(|domain| {
            let covered = match domain {
                NativeMatchDomain::Enum { cases, .. } => cases.iter().all(|case| seen.iter().any(|pattern| matches!(pattern, NativePatternCase::Variant { name, .. } if name == &case.name))),
                NativeMatchDomain::Literals { values, .. } => values.iter().all(contains),
            };
            covered && (!domain.nullable() || contains(&UiValue::Null))
        });
        if complete {
            Ok(())
        } else {
            Err("Native match requires an exhaustive set of patterns")
        }
    }
}
