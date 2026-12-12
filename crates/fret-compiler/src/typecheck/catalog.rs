//! Source checking for host controls declared by a package catalog.

use crate::catalog::{Control, Conversion, Mode, Payload, Placement, Property, source_key};

use super::{
    nodes::{Controller, RootController},
    types::{base, nullable, optional},
    *,
};

pub(super) enum PropertyInput<'a> {
    Fixed(ast::Expr),
    Actual(&'a ast::Actual, Option<ast::Expr>),
}

impl Checker<'_> {
    pub(super) fn catalog_control(&self, module: usize, tag: &str) -> Option<ControlId> {
        self.catalogs
            .resolve(self.program.modules.get(module)?.package, tag)
    }

    pub(super) fn root_controller(
        &self,
        module: usize,
        component: &ast::Component,
    ) -> Option<RootController> {
        let declared = RootController::declared(component)?;
        if declared != RootController::Host {
            return Some(declared);
        }
        let tag = name(&component.wraps()?.controller()?);
        Some(
            self.catalog_control(module, &tag)
                .map_or(declared, RootController::Catalog),
        )
    }

    pub(super) fn catalog_property(
        &mut self,
        site: Site,
        env: &Env,
        (control, property): (&Control, &Property),
        input: PropertyInput<'_>,
    ) -> Option<Expr> {
        let (actual, ast) = match input {
            PropertyInput::Fixed(value) => (None, Some(value)),
            PropertyInput::Actual(actual, value) => (Some(actual), value),
        };
        let node = actual
            .map(|actual| actual.syntax().clone())
            .or_else(|| Some(ast.as_ref()?.syntax().clone()))?;
        let writable = actual
            .and_then(ast::Actual::binding)
            .and_then(|binding| binding.mode())
            .is_some_and(|mode| mode != ast::BindingMode::Read);
        let readable = property.modes.contains(&Mode::Read);
        let fixed = property.modes.contains(&Mode::Fixed);
        if writable && !property.modes.contains(&Mode::Write) || !writable && !readable && !fixed {
            self.error(
                site,
                &node,
                "E407",
                format!("`{}` does not accept this binding mode", property.key),
            );
            return None;
        }
        let scalar_coercion = control.property_coercions.iter().find(|coercion| {
            coercion.property == property.key && coercion.runtime == coercion.property
        });
        let kind = property.ty.kind.as_str();
        let expected = match kind {
            "Any" | "Value" | "Scalar" | "RowKey" | "Asset" => None,
            _ if scalar_coercion.is_some() => None,
            _ => Some(self.catalog_type(site, &node, control, kind, property.ty.nullable)?),
        };
        let variant = control.variants.iter().find(|variant| variant.id == kind);
        let value = if writable {
            self.actual_value(site, env, actual?, ast, expected)?
        } else if let Some(variant) = variant
            && let Some(ast::Expr::DotEnum(choice)) = ast.clone().and_then(structure::ungroup)
            && choice.arguments().next().is_none()
        {
            let case = choice.member()?;
            let authored = case.text();
            let Some(matched) = variant
                .cases
                .iter()
                .find(|item| source_key(&item.name) == source_key(authored))
            else {
                self.error(
                    site,
                    &node,
                    "E205",
                    format!("unknown `{kind}` case `{authored}`"),
                );
                return None;
            };
            string_expr(matched.name.clone())
        } else if kind == "Scalar" {
            self.ratio_scalar_expr(site, env, ast?, property.ty.nullable)?
        } else {
            self.expr(site, env, ast?, expected)?
        };
        let analysis = self.static_values();
        if !writable
            && !readable
            && value.preorder().any(|value| {
                matches!(value.kind, ExprKind::Load { .. })
                    && analysis.origins(value).any(|origin| {
                        origin.is_none_or(|origin| !matches!(origin.kind, ExprKind::Constant(_)))
                    })
            })
        {
            self.error(
                site,
                &node,
                "E407",
                format!("`{}` requires a fixed value", property.key),
            );
            return None;
        }
        let valid = if value.ty == TY_NULL_LITERAL {
            property.ty.nullable || kind == "Any"
        } else {
            (property.ty.nullable || !optional(value.ty))
                && match scalar_coercion.map(|coercion| coercion.conversion) {
                    Some(Conversion::LengthPxToF64) => matches!(
                        base(value.ty),
                        TY_LENGTH_ID | TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID
                    ),
                    Some(Conversion::DurationToMs) => matches!(
                        base(value.ty),
                        TY_DURATION_ID | TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID
                    ),
                    None => match kind {
                        "RowKey" => matches!(base(value.ty), TY_STRING_ID | TY_INT_ID | TY_U64_ID),
                        "Scalar" => {
                            matches!(base(value.ty), TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID)
                        }
                        "Asset" => matches!(
                            base(value.ty),
                            TY_ASSET_ICON_ID
                                | TY_ASSET_IMAGE_ID
                                | TY_ASSET_CUE_ID
                                | TY_ASSET_FONT_ID
                                | TY_ASSET_CURSOR_ID
                                | TY_STRING_ID
                        ),
                        _ => true,
                    },
                }
        };
        let invalid_case = variant.is_some_and(|variant| {
            analysis.origins(&value).flatten().any(|origin| {
                expr::text(origin).is_some_and(|case| {
                    !variant
                        .cases
                        .iter()
                        .any(|item| source_key(&item.name) == source_key(case))
                })
            })
        });
        let invalid_unit = control
            .property_coercions
            .iter()
            .find(|coercion| coercion.property == property.key)
            .is_some_and(|coercion| {
                analysis.origins(&value).flatten().any(|origin| {
                    let Some(bits) = analysis.scalar_origin(origin) else {
                        return false;
                    };
                    match (coercion.conversion, base(origin.ty)) {
                        (Conversion::LengthPxToF64, TY_LENGTH_ID) => {
                            let (unit, magnitude) = expr::length_parts(bits);
                            !matches!(unit, LEN_TAG_PX | LEN_TAG_DP)
                                || f32::from_bits(magnitude) < 0.0
                        }
                        (Conversion::DurationToMs, TY_DURATION_ID) => f64::from_bits(bits) < 0.0,
                        _ => false,
                    }
                })
            });
        if !valid || invalid_case || invalid_unit {
            self.error(
                site,
                &node,
                "E205",
                format!("`{}` expects {kind}", property.key),
            );
            return None;
        }
        Some(value)
    }

    pub(super) fn catalog_event(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        id: ControlId,
        name: &str,
    ) -> Result<Option<PortArguments>, ()> {
        let Some(control) = self.catalogs.get(id) else {
            return Ok(None);
        };
        let Some(event) = control
            .events
            .iter()
            .find(|event| source_key(&event.key) == name)
        else {
            // Low-level input events are independent of the controller contract.
            return Ok(None);
        };
        let mut ty = |kind: &str, nullable| {
            self.catalog_type(site, node, control, kind, nullable)
                .ok_or(())
        };
        let fields = match &event.payload {
            Payload::None {} => Vec::new(),
            Payload::Value(value) => vec![(None, ty(&value.kind, value.nullable)?)],
            Payload::Fields { fields } => fields
                .iter()
                .map(|field| {
                    Ok((
                        Some(field.name.clone()),
                        ty(&field.ty.kind, field.ty.nullable)?,
                    ))
                })
                .collect::<Result<_, ()>>()?,
        };
        Ok(Some(fields))
    }

    pub(super) fn catalog_output(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        id: ControlId,
        name: &str,
    ) -> Option<Ty> {
        let control = self.catalogs.get(id)?;
        let output = control.outputs.iter().find(|output| {
            source_key(&output.key) == name
                && output.visibility == "public"
                && output.usage == "value"
        })?;
        self.catalog_type(site, node, control, &output.kind, false)
    }

    fn catalog_type(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        control: &Control,
        kind: &str,
        admits_null: bool,
    ) -> Option<Ty> {
        let parsed = fret_syntax::parse_type(kind);
        let result = ast::child::<ast::TypeExpr>(&parsed.root())
            .filter(|_| parsed.is_ok())
            .ok_or(TypeError::Unknown)
            .and_then(|ty| catalog_type(&mut self.checked.types, control, &ty, 0));
        match result {
            Ok(ty) => Some(if admits_null { nullable(ty) } else { ty }),
            Err(_) => {
                self.error(
                    site,
                    node,
                    "E205",
                    format!("unsupported type `{kind}` in `{}` catalog", control.key),
                );
                None
            }
        }
    }

    pub(super) fn check_catalog_required_properties(
        &mut self,
        site: Site,
        node: &ast::Node,
        control: &Control,
        supplied: &BTreeMap<String, Expr>,
    ) {
        if node.actuals().is_some_and(|actuals| {
            actuals
                .items()
                .any(|item| matches!(item, ast::PropertyArgument::Spread(_)))
        }) {
            return;
        }
        for property in control
            .properties
            .iter()
            .filter(|property| property.required)
        {
            let name = source_key(&property.key);
            let in_body = node.body().is_some_and(|body| {
                body.syntax()
                    .children()
                    .filter_map(ast::Property::cast)
                    .any(|prop| {
                        prop.key().is_some_and(|label| {
                            control
                                .property(&key(&label))
                                .is_some_and(|value| value.key == property.key)
                        })
                    })
            });
            if !supplied.contains_key(&name) && !in_body {
                self.error(
                    site,
                    node.syntax(),
                    "E205",
                    format!("`{}` requires property `{name}`", control.key),
                );
            }
        }
    }

    pub(super) fn check_catalog_parts(&mut self, site: Site, root: &ast::Node, control: &Control) {
        if control.parts.is_empty() {
            return;
        }
        let mut parts = BTreeMap::<String, Vec<ast::Node>>::new();
        let mut deferred = false;
        let mut pending: Vec<_> = root
            .body()
            .into_iter()
            .flat_map(|body| body.syntax().children().collect::<Vec<_>>())
            .collect();
        while let Some(node) = pending.pop() {
            if matches!(
                node.kind(),
                K::IfNode | K::MatchNode | K::ForNode | K::Slot | K::FillSlot
            ) {
                deferred = true;
                continue;
            }
            let Some(child) = ast::Node::cast(node) else {
                continue;
            };
            for part in child.parts().filter_map(|part| part.name()) {
                parts.entry(key(&part)).or_default().push(child.clone());
            }
            let tag = child.name().map(|tag| name(&tag)).unwrap_or_default();
            if self
                .checked
                .component_calls
                .contains_key(&(site.owner, child.syntax().range().start))
            {
                deferred = true;
            } else if Controller::for_tag(&tag).is_none()
                && self.catalog_control(site.module, &tag).is_none()
                && let Some(body) = child.body()
            {
                pending.extend(body.syntax().children());
            }
        }
        let count = |id: &str| parts.get(&source_key(id)).map_or(0, Vec::len);
        for part in &control.parts {
            if part.placement == Placement::Root {
                continue;
            }
            let tag = &control.key;
            let id = &part.id;
            let actual = count(id);
            let required = part
                .required_when
                .as_deref()
                .is_none_or(|required| required == "root" || count(required) > 0);
            if !deferred && required && actual < part.min {
                self.error(
                    site,
                    root.syntax(),
                    "E205",
                    format!("`{tag}` requires part `{id}`"),
                );
            } else if part.max.is_some_and(|max| actual > max) {
                self.error(
                    site,
                    root.syntax(),
                    "E205",
                    format!("`{tag}` has too many `{id}` parts"),
                );
            }
            if !deferred
                && let Some(pair) = &part.pair
                && actual != count(pair)
            {
                self.error(
                    site,
                    root.syntax(),
                    "E205",
                    format!("`{tag}` part `{id}` requires matching `{pair}` parts"),
                );
            }
            for node in parts.get(&source_key(id)).into_iter().flatten() {
                let mut ancestors =
                    std::iter::successors(node.syntax().parent(), |node| node.parent())
                        .cloned()
                        .filter_map(ast::Node::cast);
                let named_parent = |parent: &ast::Node| {
                    part.parent.as_deref().is_some_and(|name| {
                        parent
                            .parts()
                            .filter_map(|part| part.name())
                            .any(|part| key(&part) == source_key(name))
                    })
                };
                let placed = match part.placement {
                    Placement::Root => false,
                    Placement::Descendant => true,
                    Placement::Child => ancestors
                        .next()
                        .is_some_and(|parent| parent.syntax().range() == root.syntax().range()),
                    Placement::DescendantOf => {
                        part.parent.as_deref() == Some("root")
                            || ancestors
                                .take_while(|node| node.syntax().range() != root.syntax().range())
                                .any(|node| named_parent(&node))
                    }
                    Placement::ChildOrChildOf => ancestors.next().is_some_and(|parent| {
                        parent.syntax().range() == root.syntax().range()
                            || named_parent(&parent)
                                && ancestors.next().is_some_and(|parent| {
                                    parent.syntax().range() == root.syntax().range()
                                })
                    }),
                };
                if !placed {
                    self.error(
                        site,
                        node.syntax(),
                        "E205",
                        format!("invalid placement for `{tag}` part `{id}`"),
                    );
                }
            }
        }
    }
}

fn catalog_type(
    types: &mut Types,
    control: &Control,
    ty: &ast::TypeExpr,
    depth: usize,
) -> Result<Ty, TypeError> {
    if depth >= 128 {
        return Err(TypeError::Cycle);
    }
    let kind = name(&ty.name().ok_or(TypeError::Unknown)?);
    let value = match kind.as_str() {
        "I64" => TY_INT_ID,
        "U64" | "RowKey" | "NodeRef" => TY_U64_ID,
        "F64" | "Scalar" => TY_NUMBER_ID,
        "Asset" | "Filter" | "PartName" => TY_STRING_ID,
        "List" => {
            let args = ty.arguments().ok_or(TypeError::Unknown)?;
            let element = catalog_type(
                types,
                control,
                &args.types().next().ok_or(TypeError::Unknown)?,
                depth + 1,
            )?;
            types.list(element)?
        }
        kind => {
            if let Some(ty) = types::builtin(kind) {
                ty
            } else if control.variants.iter().any(|variant| variant.id == kind) {
                TY_STRING_ID
            } else if let Some(record) = control.types.iter().find(|record| record.id == kind) {
                let fields = record
                    .fields
                    .iter()
                    .map(|field| {
                        let parsed = fret_syntax::parse_type(&field.ty.kind);
                        let ast = ast::child::<ast::TypeExpr>(&parsed.root())
                            .filter(|_| parsed.is_ok())
                            .ok_or(TypeError::Unknown)?;
                        let ty = catalog_type(types, control, &ast, depth + 1)?;
                        Ok((
                            source_key(&field.key),
                            if field.ty.nullable { nullable(ty) } else { ty },
                        ))
                    })
                    .collect::<Result<_, _>>()?;
                types.anonymous(NominalTypeKind::Struct, fields)?
            } else {
                return Err(TypeError::Unknown);
            }
        }
    };
    Ok(if ty.is_nullable() {
        nullable(value)
    } else {
        value
    })
}
