//! Context declarations and read/write channel bindings.

use super::*;

impl Checker<'_> {
    pub(super) fn provide(&mut self, site: Site, env: &Env, provide: &ast::Provide) -> Option<()> {
        let n = provide.context().map(|n| name(&n))?;
        let (context, ty, ..) = self.context_type(site, &n, provide.syntax())?;
        let value = match provide.binding_mode() {
            Some(ast::BindingMode::Forward) => {
                self.forward(site, env, provide.expression()?, Some(ty))?
            }
            Some(ast::BindingMode::Write) => {
                let place = self.place(site, env, &provide.writable()?)?;
                if !self.exact_channel_type(site, provide.syntax(), place.ty, ty) {
                    return None;
                }
                place
            }
            _ => self.expr(site, env, provide.expression()?, Some(ty))?,
        };
        self.checked.context_records.insert(
            (site.owner, provide.syntax().range().start),
            (context, None),
        );
        self.emit_value(site, provide.syntax(), &n, value, None);
        Some(())
    }

    fn context_type(
        &mut self,
        site: Site,
        n: &str,
        node: &SyntaxNode,
    ) -> Option<(u16, Ty, Site, ast::ContextDecl)> {
        let Some((module, decl)) = self
            .program
            .resolve(site.module, n)
            .and_then(|symbol| Some((symbol.module, ast::ContextDecl::cast(symbol.node.clone())?)))
        else {
            self.error(site, node, "E202", format!("unknown context `{n}`"));
            return None;
        };
        let origin = (module, decl.syntax().range().start);
        let declaration = Site { module, ..site };
        let ty = self.ty(declaration, &decl.type_expr()?, &Env::default())?;
        let id = match self.contexts.get(&origin) {
            Some(&id) => id,
            None => {
                let id = self.alloc_slot(site, node, OP_LOAD_CONTEXT)?;
                self.contexts.insert(origin, id);
                id
            }
        };
        Some((id, ty, declaration, decl))
    }

    pub(super) fn consume(
        &mut self,
        site: Site,
        env: &mut Env,
        consume: &ast::Consume,
    ) -> Option<()> {
        let n = consume.context().map(|n| name(&n))?;
        let (context, ty, declaration, decl) = self.context_type(site, &n, consume.syntax())?;
        if let Some(annotation) = consume.type_expr() {
            let annotated = self.ty(site, &annotation, env)?;
            if !self.exact_channel_type(site, annotation.syntax(), annotated, ty) {
                return None;
            }
        }
        let default = if let Some(value) = consume.default_value() {
            self.expr(site, env, value, Some(ty))
        } else {
            decl.default_value().and_then(|value| {
                self.expr(
                    declaration.in_scope(Scope::Const),
                    &Env::default(),
                    value,
                    Some(ty),
                )
            })
        };
        let id = self.alloc_slot(site, consume.syntax(), OP_LOAD_PARAM)?;
        if let Some(value) = &default {
            self.emit_value(site, consume.syntax(), &n, value.clone(), Some(id));
        }
        let local_name = consume.local_name().map(|n| name(&n))?;
        self.checked.context_records.insert(
            (site.owner, consume.syntax().range().start),
            (context, Some(id)),
        );
        env.locals.insert(
            local_name,
            Local {
                value: load(ty, OP_LOAD_CONTEXT, id, 0),
                channel: Some(id),
                unbacked: default.is_none(),
                writable: consume.is_inout(),
            },
        );
        Some(())
    }
}
