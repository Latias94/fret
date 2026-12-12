//! Field and index projection, including live controller outputs.

use super::*;

impl Checker<'_> {
    pub(super) fn field_expr(
        &mut self,
        site: Site,
        env: &Env,
        field: &ast::PostfixField,
    ) -> Option<Expr> {
        let ast = field.receiver()?;
        let member = field.member()?;
        if let ast::Expr::Handle(handle) = &ast {
            return self.output_read(site, env, field, handle.name()?.text(), member.text());
        }
        if matches!(&ast, ast::Expr::Name(n) if n.name().is_some_and(|n| name(&n) == "container")) {
            if !site.host_allowed() {
                self.error(
                    site,
                    field.syntax(),
                    self.static_error(site),
                    "container queries require a live node",
                );
                return None;
            }
            return match member.text() {
                "w" => Some(load(TY_LENGTH_ID, OP_LOAD_CONTAINER, 0, 0)),
                "h" => Some(load(TY_LENGTH_ID, OP_LOAD_CONTAINER, 1, 0)),
                _ => {
                    self.error(site, field.syntax(), "E202", "unknown container field");
                    None
                }
            };
        }
        let inherited_optional = continues_optional_chain(&ast);
        let mut value = self.expr(site, env, ast, None)?;
        let mut is_optional =
            field.is_optional() || (inherited_optional && self.is_any_nullable(value.ty));
        for member in member.text().split('.') {
            value = self.project(site, field.syntax(), value, member, is_optional)?;
            is_optional &= self.is_any_nullable(value.ty);
        }
        Some(value)
    }

    fn output_read(
        &mut self,
        site: Site,
        env: &Env,
        field: &ast::PostfixField,
        handle: &str,
        member: &str,
    ) -> Option<Expr> {
        let owner = self.checked.owners.get(usize::from(site.owner))?;
        let origin = field.syntax().range().start;
        let mut scopes = std::iter::successors(field.syntax().parent(), |node| node.parent());
        let candidates = owner
            .node
            .descendants()
            .filter_map(ast::Node::cast)
            .filter(|node| {
                node.reference()
                    .and_then(|r| r.name())
                    .is_some_and(|n| n.text() == handle)
            })
            .collect::<Vec<_>>();
        let Some(node) = scopes.find_map(|scope| {
            let range = scope.range();
            candidates
                .iter()
                .find(|node| {
                    let mut parents =
                        std::iter::successors(node.syntax().parent(), |node| node.parent());
                    let visible = parents.all(|parent| {
                        let area = parent.range();
                        !matches!(parent.kind(), K::ForNode | K::FillSlot)
                            || (area.start <= origin && origin < area.end)
                    });
                    let node_range = node.syntax().range();
                    visible && range.start <= node_range.start && node_range.end <= range.end
                })
                .cloned()
        }) else {
            self.error(
                site,
                field.syntax(),
                "E202",
                format!("unknown output handle `&{handle}`"),
            );
            return None;
        };
        let path = node.name()?;
        let tag = name(&path);
        let target = self
            .program
            .resolve(site.module, &tag)
            .and_then(|symbol| Some((symbol.module, ast::Component::cast(symbol.node.clone())?)));
        let start = node.syntax().range().start;
        let ty = if let Some((module, callee)) = target {
            let Some(out) = callee
                .items()
                .filter_map(|item| ast::Out::cast(item.syntax().clone()))
                .find(|out| out.name().is_some_and(|n| name(&n) == member))
            else {
                self.error(
                    site,
                    field.syntax(),
                    "E202",
                    format!("unknown output `{member}` on `&{handle}`"),
                );
                return None;
            };
            let generics = callee
                .type_params()
                .map(|params| {
                    params
                        .names()
                        .map(|id| id.text().to_owned())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let subst = self
                .checked
                .component_calls
                .get(&(site.owner, start))
                .and_then(|id| {
                    let (_, _, args, _, _) =
                        self.components.iter().find(|(_, owner)| *owner == id)?.0;
                    Some(generics.iter().cloned().zip(args.iter().copied()).collect())
                })
                .map_or_else(
                    || self.explicit_type_arguments(site, env, &path, &generics),
                    Some,
                )?;
            self.ty(
                Site { module, ..site },
                &out.type_expr()?,
                &Env {
                    subst,
                    ..Env::default()
                },
            )?
        } else {
            let wrapped = env
                .wrapped_root
                .filter(|(root, _)| *root == start)
                .map(|(_, controller)| controller);
            let properties = nodes::NodeProperties::for_node(
                &tag,
                wrapped,
                self.catalog_control(site.module, &tag),
            );
            let ty = if let Some(id) = properties.custom {
                self.catalog_output(site, field.syntax(), id, member)
            } else {
                properties
                    .controller
                    .and_then(|controller| controller.output_type(member))
            };
            match ty {
                Some(ty) => ty,
                None => {
                    self.error(
                        site,
                        field.syntax(),
                        "E202",
                        format!("unknown output `{member}` on `&{handle}`"),
                    );
                    return None;
                }
            }
        };
        if !optional(ty)
            && std::iter::successors(node.syntax().parent(), |node| node.parent())
                .filter(|node| matches!(node.kind(), K::Body | K::NodeArm | K::ElseNode))
                .any(|node| {
                    let range = node.range();
                    origin < range.start || origin >= range.end
                })
        {
            self.error(
                site,
                field.syntax(),
                "E205",
                "conditionally absent output must be nullable",
            );
            return None;
        }
        let key = (site.owner, start);
        let previous = self
            .checked
            .output_reads
            .get(&key)
            .and_then(|ports| ports.get(member))
            .copied();
        let slot = if let Some(slot) = previous {
            slot.slot
        } else {
            let slot = self.alloc_slot(site, field.syntax(), OP_LOAD_PARAM)?;
            self.checked
                .output_reads
                .entry(key)
                .or_default()
                .insert(member.to_owned(), OutputRead { slot, ty });
            slot
        };
        Some(load(ty, OP_LOAD_PARAM, slot, 0))
    }

    pub(in crate::typecheck) fn project(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        receiver: Expr,
        member: &str,
        safe: bool,
    ) -> Option<Expr> {
        let secret = self.checked.types.secret_inner(receiver.ty);
        let inner = secret.unwrap_or(receiver.ty);
        let receiver_nullable = optional(receiver.ty) || optional(inner);
        if receiver_nullable && !safe {
            self.error(
                site,
                node,
                "E205",
                "nullable receiver requires optional projection",
            );
            return None;
        }
        if !receiver_nullable && safe {
            self.lint(
                site,
                node,
                "redundant_coalesce_or_opt_chain",
                "receiver cannot be null",
            );
        }
        let Some((index, child)) = self.checked.types.field(inner, member) else {
            self.error(site, node, "E202", format!("unknown field `{member}`"));
            return None;
        };
        let child = if optional(inner) {
            nullable(child)
        } else {
            child
        };
        let ty = if secret.is_some() {
            let result = self.checked.types.lift(child);
            self.type_result(result, site, node)?
        } else {
            child
        };
        let ty = if optional(receiver.ty) {
            nullable(ty)
        } else {
            ty
        };
        Some(Expr {
            ty,
            kind: ExprKind::Field {
                receiver: Box::new(receiver),
                index,
                optional: safe && receiver_nullable,
            },
        })
    }

    pub(super) fn index_expr(
        &mut self,
        site: Site,
        env: &Env,
        index: &ast::PostfixIndex,
    ) -> Option<Expr> {
        let receiver = index.receiver()?;
        let chained = continues_optional_chain(&receiver);
        let list = self.expr(site, env, receiver, None)?;
        let index_value = self.expr(site, env, index.index()?, None)?;
        if !self.public(site, index.syntax(), &list, "a list index operation", false)
            || !self.public(site, index.syntax(), &index_value, "a list index", true)
        {
            return None;
        }
        let Some(elem) = self.checked.types.list_elem(list.ty) else {
            self.error(site, index.syntax(), "E205", "indexing requires a list");
            return None;
        };
        if optional(list.ty) && !index.is_optional() && !chained {
            self.error(
                site,
                index.syntax(),
                "E205",
                "nullable list requires optional indexing",
            );
            return None;
        }
        if !matches!(index_value.ty, TY_INT_ID | TY_U64_ID) {
            self.error(
                site,
                index.syntax(),
                "E205",
                "list index must be Int or u64",
            );
            return None;
        }
        let optional = optional(list.ty);
        if index.is_optional() && !optional {
            self.lint(
                site,
                index.syntax(),
                "redundant_coalesce_or_opt_chain",
                "list cannot be null",
            );
        }
        let ty = if optional { nullable(elem) } else { elem };
        Some(Expr {
            ty,
            kind: ExprKind::Index {
                receiver: Box::new(list),
                index: Box::new(index_value),
                optional,
            },
        })
    }
}
