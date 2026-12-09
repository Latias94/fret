//! Usefulness of typed patterns, shared by match exhaustiveness and reachability.

use super::{
    Checker, Site, Ty,
    types::{base, optional},
};
use crate::emit::dag::Constant;
use fret_loader::{NominalTypeKind, TY_BOOL_ID, TY_NULL_LITERAL};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Constructor {
    Null,
    Present,
    Literal(Constant),
    Variant(u16),
    Product,
}

#[derive(Debug, Clone)]
pub(super) enum Pattern {
    Any,
    Case(Constructor, Vec<Self>),
    Or(Vec<Self>),
}

impl Pattern {
    fn alternatives(&self) -> &[Self] {
        match self {
            Self::Or(cases) => cases,
            case => std::slice::from_ref(case),
        }
    }
}

type Row<'a> = Vec<&'a Pattern>;

pub(super) struct Coverage<'a, 'p> {
    pub(super) checker: &'a Checker<'p>,
    pub(super) site: Site,
}

impl Coverage<'_, '_> {
    fn constructors(&self, ty: Ty) -> Option<Vec<Constructor>> {
        if ty == TY_NULL_LITERAL {
            return Some(vec![Constructor::Null]);
        }
        if optional(ty) {
            return Some(vec![Constructor::Null, Constructor::Present]);
        }
        if ty == TY_BOOL_ID {
            return Some(vec![
                Constructor::Literal(Constant::Bits(0)),
                Constructor::Literal(Constant::Bits(1)),
            ]);
        }
        let nominal = self.checker.checked.types.get(ty)?;
        match nominal.kind {
            NominalTypeKind::Tuple | NominalTypeKind::Struct => Some(vec![Constructor::Product]),
            NominalTypeKind::Enum => {
                let (module, _) = nominal.origin?;
                let symbol = self
                    .checker
                    .program
                    .resolve(module, nominal.name.rsplit("::").next()?)?;
                (!self
                    .checker
                    .program
                    .is_external_enum(self.site.module, symbol))
                .then(|| {
                    (0..nominal.members.len())
                        .filter_map(|index| u16::try_from(index).ok().map(Constructor::Variant))
                        .collect()
                })
            }
            _ => None,
        }
    }

    fn fields(&self, ctor: &Constructor, ty: Ty) -> Vec<Ty> {
        let nominal = self.checker.checked.types.get(ty);
        match ctor {
            Constructor::Present => vec![base(ty)],
            Constructor::Product => nominal
                .into_iter()
                .flat_map(|n| n.members.iter().map(|&(_, ty)| ty))
                .collect(),
            Constructor::Variant(index) => nominal
                .filter(|n| !n.units.contains(index))
                .and_then(|n| n.members.get(usize::from(*index)))
                .map(|&(_, ty)| ty)
                .into_iter()
                .collect(),
            Constructor::Null | Constructor::Literal(_) => Vec::new(),
        }
    }

    // Specialize the preceding arms for one constructor. In the default case
    // the constructor is absent from the matrix, so only wildcards can match.
    fn specialize<'a>(rows: &[Row<'a>], ctor: Option<&Constructor>, arity: usize) -> Vec<Row<'a>> {
        rows.iter()
            .filter_map(|row| row.split_first())
            .flat_map(|(head, tail)| {
                head.alternatives().iter().filter_map(move |pattern| {
                    let mut fields = match pattern {
                        Pattern::Any => vec![&Pattern::Any; arity],
                        Pattern::Case(case, fields) if Some(case) == ctor => {
                            fields.iter().collect()
                        }
                        _ => return None,
                    };
                    fields.extend(tail.iter().copied());
                    Some(fields)
                })
            })
            .collect()
    }

    fn specialize_query(
        &self,
        rows: &[Row<'_>],
        ctor: &Constructor,
        fields: Option<&[Pattern]>,
        tail: &[&Pattern],
        remaining_types: &[Ty],
    ) -> Option<Vec<Pattern>> {
        let (&ty, remaining_types) = remaining_types.split_first()?;
        let mut types = self.fields(ctor, ty);
        let arity = types.len();
        let mut query: Row<'_> = fields.map_or_else(
            || vec![&Pattern::Any; arity],
            |fields| fields.iter().collect(),
        );
        types.extend_from_slice(remaining_types);
        query.extend_from_slice(tail);
        let mut witness =
            self.useful(&Self::specialize(rows, Some(ctor), arity), &query, &types)?;
        let fields = witness.drain(..arity).collect();
        witness.insert(0, Pattern::Case(ctor.clone(), fields));
        Some(witness)
    }

    // Return a witness matched by the query and by none of the preceding arms.
    // This splits only the constructors required by the matrix, avoiding a
    // Cartesian enumeration of the possible payload values.
    pub(super) fn useful(
        &self,
        rows: &[Row<'_>],
        query: &[&Pattern],
        types: &[Ty],
    ) -> Option<Vec<Pattern>> {
        if rows
            .iter()
            .any(|row| row.iter().all(|p| matches!(p, Pattern::Any)))
        {
            return None;
        }
        let Some((&head, tail)) = query.split_first() else {
            return Some(Vec::new());
        };
        let (&ty, remaining_types) = types.split_first()?;
        head.alternatives().iter().find_map(|case| match case {
            Pattern::Case(ctor, fields) => {
                self.specialize_query(rows, ctor, Some(fields), tail, types)
            }
            Pattern::Any => {
                let constructors = self.constructors(ty);
                let missing = constructors.as_ref().and_then(|ctors| {
                    ctors.iter().find(|ctor| {
                        !rows
                            .iter()
                            .filter_map(|row| row.first())
                            .flat_map(|p| p.alternatives())
                            .any(|pat| matches!(pat, Pattern::Case(case, _) if case == *ctor))
                    })
                });
                if let Some(ctors) = &constructors
                    && missing.is_none()
                {
                    return ctors
                        .iter()
                        .find_map(|ctor| self.specialize_query(rows, ctor, None, tail, types));
                }
                let mut witness =
                    self.useful(&Self::specialize(rows, None, 0), tail, remaining_types)?;
                let head = missing.map_or(Pattern::Any, |ctor| {
                    Pattern::Case(
                        ctor.clone(),
                        vec![Pattern::Any; self.fields(ctor, ty).len()],
                    )
                });
                witness.insert(0, head);
                Some(witness)
            }
            Pattern::Or(_) => None,
        })
    }

    pub(super) fn describe(&self, pattern: &Pattern, ty: Ty) -> String {
        let Pattern::Case(ctor, fields) = pattern else {
            return "_".to_owned();
        };
        let types = &self.checker.checked.types;
        match ctor {
            Constructor::Null => "null".to_owned(),
            Constructor::Present => fields
                .first()
                .map_or_else(|| "_".to_owned(), |field| self.describe(field, base(ty))),
            Constructor::Literal(Constant::Bits(bits)) if ty == TY_BOOL_ID => {
                (*bits != 0).to_string()
            }
            Constructor::Variant(index) => {
                let Some((name, _)) = types
                    .get(ty)
                    .and_then(|n| n.members.get(usize::from(*index)))
                else {
                    return "_".to_owned();
                };
                if let Some((field, field_ty)) = fields.first().zip(self.fields(ctor, ty).first()) {
                    format!(".{name}({})", self.describe(field, *field_ty))
                } else {
                    format!(".{name}")
                }
            }
            Constructor::Product => {
                let values = fields
                    .iter()
                    .zip(self.fields(ctor, ty))
                    .map(|(field, ty)| self.describe(field, ty))
                    .collect::<Vec<_>>();
                format!("({})", values.join(", "))
            }
            Constructor::Literal(_) => "_".to_owned(),
        }
    }
}
