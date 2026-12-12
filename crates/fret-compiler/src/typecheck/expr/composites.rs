//! List, record, tuple, and enum construction.

use super::*;

impl Checker<'_> {
    pub(in crate::typecheck) fn composite(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        kind: NominalTypeKind,
        values: Vec<Expr>,
    ) -> Option<Expr> {
        let result = self.checked.types.anonymous(
            kind,
            values
                .iter()
                .enumerate()
                .map(|(i, value)| (i.to_string(), value.ty))
                .collect(),
        );
        let ty = self.type_result(result, site, node)?;
        self.slotted(site, node, ty, values)
    }

    pub(in crate::typecheck) fn slotted(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        ty: Ty,
        values: Vec<Expr>,
    ) -> Option<Expr> {
        let slots = values
            .into_iter()
            .enumerate()
            .map(|(i, value)| Some((u16::try_from(i).ok()?, value)))
            .collect::<Option<Vec<_>>>();
        let Some(slots) = slots else {
            self.error(site, node, "W603", "too many composite slots");
            return None;
        };
        Some(Expr {
            ty,
            kind: ExprKind::Composite { slots },
        })
    }

    pub(super) fn list(
        &mut self,
        site: Site,
        env: &Env,
        list: &ast::ListExpr,
        want: Option<Ty>,
    ) -> Option<Expr> {
        let mut elem = want.and_then(|ty| self.checked.types.list_elem(ty));
        let mut values = Vec::new();
        let single = list.items().count() == 1;
        for item in list.items() {
            match item {
                ast::ListItem::Spread(spread) => {
                    let value = self.expr(site, env, spread.value()?, None)?;
                    if !self.public(site, spread.syntax(), &value, "a list spread", false) {
                        return None;
                    }
                    let Some(spread_elem) = self
                        .checked
                        .types
                        .list_elem(value.ty)
                        .filter(|_| !optional(value.ty))
                    else {
                        self.error(
                            site,
                            spread.syntax(),
                            "E205",
                            "a list spread requires a non-null list",
                        );
                        return None;
                    };
                    if single {
                        return Some(value);
                    }
                    if let ExprKind::Composite { slots } = value.kind {
                        elem = elem.or(Some(spread_elem));
                        if elem != Some(spread_elem) {
                            self.error(
                                site,
                                spread.syntax(),
                                "E205",
                                "a list spread must have the same element type as its destination",
                            );
                            return None;
                        }
                        values.extend(slots.into_iter().map(|(_, expr)| expr));
                    } else {
                        self.error(
                            site,
                            spread.syntax(),
                            "E205",
                            "dynamic list spread cannot be materialized into a value slot",
                        );
                        return None;
                    }
                }
                ast::ListItem::Value(expr) => {
                    let value = self.expr(site, env, expr, elem)?;
                    elem = elem.or(Some(value.ty));
                    values.push(value);
                }
            }
        }
        let Some(elem) = elem else {
            self.error(
                site,
                list.syntax(),
                "E205",
                "empty list requires an expected element type",
            );
            return None;
        };
        if elem == TY_NULL_LITERAL {
            self.error(
                site,
                list.syntax(),
                "E205",
                "list of null requires an expected element type",
            );
            return None;
        }
        let result = self.checked.types.list(elem);
        let ty = self.type_result(result, site, list.syntax())?;
        let analysis = self.static_values();
        if elem == TY_TRACK_SIZE_ID
            && !(1..=MAX_GRID_TRACKS).contains(
                &values
                    .iter()
                    .map(|value| analysis.track_repeat_count(value))
                    .sum::<usize>(),
            )
        {
            self.error(
                site,
                list.syntax(),
                "E309",
                "grid track list must expand to 1..=64 tracks",
            );
            return None;
        }
        self.slotted(site, list.syntax(), ty, values)
    }

    pub(in crate::typecheck) fn record(
        &mut self,
        site: Site,
        env: &Env,
        record: &ast::RecordExpr,
        want: Option<Ty>,
        public_fields: bool,
    ) -> Option<Expr> {
        let members = want
            .and_then(|ty| self.checked.types.get(ty))
            .filter(|n| n.kind == NominalTypeKind::Struct)
            .map(|n| n.members.clone());
        let fields = self.record_fields(site, env, record, public_fields, |field| {
            members
                .as_ref()?
                .iter()
                .find(|(name, _)| name == field)
                .map(|(_, ty)| *ty)
        })?;
        self.finish_record(site, record.syntax(), want, members, fields)
    }

    pub(super) fn record_fields(
        &mut self,
        site: Site,
        env: &Env,
        record: &ast::RecordExpr,
        public_fields: bool,
        hint: impl Fn(&str) -> Option<Ty>,
    ) -> Option<BTreeMap<String, Expr>> {
        let mut fields = BTreeMap::new();
        let mut segment_seen = std::collections::BTreeSet::new();
        for entry in record.items() {
            match entry {
                ast::RecordEntry::Field(field) => {
                    let name = key(&field.key()?);
                    let hint = hint(&name);
                    let ast = field.value()?;
                    let value = if public_fields {
                        self.property_expr(site, env, &name, ast, hint, true)?
                    } else {
                        self.expr(site, env, ast, hint)?
                    };
                    if !segment_seen.insert(name.clone()) {
                        self.error(site, field.syntax(), "E205", "duplicate record field");
                    }
                    fields.insert(name, value);
                }
                ast::RecordEntry::Spread(spread) => {
                    segment_seen.clear();
                    let value = self.expr(site, env, spread.value()?, None)?;
                    if !self.public(site, spread.syntax(), &value, "a record spread", false) {
                        return None;
                    }
                    let nominal = self
                        .checked
                        .types
                        .get(base(value.ty))
                        .filter(|ty| ty.kind == NominalTypeKind::Struct);
                    let Some(nominal) = nominal.filter(|_| !optional(value.ty)) else {
                        self.error(
                            site,
                            spread.syntax(),
                            "E205",
                            "record spread requires a non-null struct",
                        );
                        return None;
                    };
                    for i in 0..nominal.members.len() {
                        let (n, ty) = nominal.members.get(i)?.clone();
                        fields.insert(
                            n,
                            Expr {
                                ty,
                                kind: ExprKind::Field {
                                    receiver: Box::new(value.clone()),
                                    index: u16::try_from(i).ok()?,
                                    optional: false,
                                },
                            },
                        );
                    }
                }
            }
        }
        Some(fields)
    }

    pub(super) fn finish_record(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        want: Option<Ty>,
        members: Option<Vec<(String, Ty)>>,
        mut fields: BTreeMap<String, Expr>,
    ) -> Option<Expr> {
        if let (Some(ty), Some(members)) = (want, members) {
            let mut slots = Vec::new();
            let text_style = self.checked.types.text_style().ok() == Some(ty);
            for (i, (name, field_ty)) in members.into_iter().enumerate() {
                if let Some(value) = fields.remove(&name) {
                    let value = self.assign(site, node, value, field_ty)?;
                    let declared = self
                        .struct_field(ty, &name)
                        .and_then(|(module, field)| Some((module, field.type_expr()?)));
                    let value = if let Some((module, declared)) = declared {
                        self.constrain_value(site, node, module, Some(declared), value)?
                    } else {
                        value
                    };
                    slots.push((u16::try_from(i).ok()?, value));
                } else if !text_style {
                    // A defaulted struct field is evaluated at its declaration site.
                    if let Some(default) = self.field_default(site, ty, &name, field_ty) {
                        slots.push((u16::try_from(i).ok()?, default));
                    } else {
                        self.error(site, node, "E205", format!("missing field `{name}`"));
                        return None;
                    }
                }
            }
            if let Some((name, _)) = fields.first_key_value() {
                self.error(site, node, "E205", format!("unknown field `{name}`"));
                return None;
            }
            return Some(Expr {
                ty,
                kind: ExprKind::Composite { slots },
            });
        }
        let result = self.checked.types.anonymous(
            NominalTypeKind::Struct,
            fields.iter().map(|(n, v)| (n.clone(), v.ty)).collect(),
        );
        let ty = self.type_result(result, site, node)?;
        self.slotted(site, node, ty, fields.into_values().collect())
    }

    fn struct_field(&self, ty: Ty, field: &str) -> Option<(usize, ast::Field)> {
        let nominal = self.checked.types.get(ty)?;
        let (module, _) = nominal.origin?;
        let n = nominal.name.rsplit("::").next()?;
        let decl = self.program.resolve(module, n)?.node.clone();
        let field = ast::Struct::cast(decl)?
            .fields()
            .find(|f| f.key().is_some_and(|k| key(&k) == field))?;
        Some((module, field))
    }

    fn field_default(&mut self, site: Site, ty: Ty, field: &str, expected: Ty) -> Option<Expr> {
        let (module, field) = self.struct_field(ty, field)?;
        let default = field.default_value()?;
        let value = self.expr(
            Site {
                module,
                scope: Scope::Const,
                ..site
            },
            &Env::default(),
            default,
            Some(expected),
        )?;
        self.constrain_value(site, field.syntax(), module, field.type_expr(), value)
    }

    pub(super) fn enum_value(
        &mut self,
        site: Site,
        env: &Env,
        node: &SyntaxNode,
        ty: Ty,
        member: &str,
        args: Vec<ast::Arg>,
    ) -> Option<Expr> {
        let Some((variant, payload)) = self.checked.types.variant(ty, member) else {
            self.error(
                site,
                node,
                "E205",
                format!("unknown enum variant `{member}`"),
            );
            return None;
        };
        let payload = match (payload, args.as_slice()) {
            (None, []) => None,
            (Some(t), [arg]) if arg.key().is_none() => {
                Some(Box::new(self.expr(site, env, arg.value()?, Some(t))?))
            }
            (Some(t), _) => {
                let nominal = self.checked.types.get(t).map(|n| n.members.clone());
                let mut values = BTreeMap::new();
                for arg in args {
                    let n = key(&arg.key()?);
                    let expected = nominal
                        .as_ref()
                        .and_then(|fields| fields.iter().find(|f| f.0 == n).map(|f| f.1));
                    let v = self.expr(site, env, arg.value()?, expected)?;
                    values.insert(n, v);
                }
                Some(Box::new(self.finish_record(
                    site,
                    node,
                    Some(t),
                    nominal,
                    values,
                )?))
            }
            _ => {
                self.error(
                    site,
                    node,
                    "E205",
                    "enum payload does not match its variant declaration",
                );
                return None;
            }
        };
        Some(Expr {
            ty,
            kind: ExprKind::Enum { variant, payload },
        })
    }
}
