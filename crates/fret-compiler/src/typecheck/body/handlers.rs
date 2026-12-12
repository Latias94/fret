//! Action dispatch and typed event binders.

use super::*;

impl Checker<'_> {
    pub(super) fn emit_action(&mut self, site: Site, env: &Env, emit: &ast::EmitOp) -> Option<()> {
        if let Some(target) = emit.channel_target() {
            let mut places = target.places();
            let first = places.next()?;
            let value = self.place(site, env, &first)?;
            let ty = value.ty;
            self.emit_value(site, first.syntax(), "place", value, None);
            for place in places {
                let actual = self.place(site, env, &place)?;
                if !self.exact_channel_type(site, place.syntax(), actual.ty, ty) {
                    return None;
                }
                self.emit_value(site, place.syntax(), "place", actual, None);
            }
            if let Some(value) = emit
                .write_value()
                .and_then(|e| self.expr(site, env, e, Some(ty)))
            {
                self.emit_value(site, emit.syntax(), "write_intent", value, None);
            }
            return Some(());
        }
        let n = emit.action().map(|n| name(&n))?;
        let action = self
            .program
            .resolve(site.module, &n)
            .and_then(|symbol| ast::Action::cast(symbol.node.clone()).map(|a| (symbol.module, a)));
        let fields = if let Some((module, decl)) = action {
            let host = decl
                .host_name()
                .and_then(string)
                .unwrap_or_else(|| decl_name(decl.syntax()));
            self.checked
                .emit_targets
                .insert((site.owner, emit.syntax().range().start), host);
            self.payload_arguments(Site { module, ..site }, &Env::default(), decl.payload())?
        } else {
            let event = n.strip_prefix("self::").unwrap_or(&n);
            let Some(fields) = self.events.get(&(site.owner, event.to_owned())) else {
                self.error(
                    site,
                    emit.syntax(),
                    "E202",
                    format!("unknown action or event `{n}`"),
                );
                return None;
            };
            fields.clone()
        };
        if fields.first().is_some_and(|(name, _)| name.is_some()) {
            self.checked
                .named_emits
                .insert((site.owner, emit.syntax().range().start));
        }
        let mut written = BTreeSet::new();
        for (i, arg) in emit.arguments().enumerate() {
            let Some((index, ty)) = port_argument(&fields, arg.key(), i) else {
                self.error(
                    site,
                    arg.syntax(),
                    "E205",
                    "unknown action or event payload argument",
                );
                return None;
            };
            if !written.insert(index) {
                self.error(
                    site,
                    arg.syntax(),
                    "E207",
                    "duplicate action or event payload argument",
                );
                return None;
            }
            let value = self.expr(site, env, arg.value()?, Some(ty))?;
            self.emit_value(site, arg.syntax(), &n, value, u16::try_from(index).ok());
        }
        if written.len() != fields.len() {
            self.error(
                site,
                emit.syntax(),
                "E205",
                "missing action or event payload argument",
            );
        }
        Some(())
    }

    pub(super) fn on(&mut self, site: Site, env: &Env, on: &ast::On) {
        let Some(event) = on.event().and_then(|event| event.identifier()) else {
            return;
        };
        let native = env.attached_component.is_none();
        let parameters = if let Some((component, _)) = env.attached_component {
            let Some(parameters) = self
                .events
                .get(&(component, event.text().to_owned()))
                .cloned()
            else {
                self.error(site, on.syntax(), "E408", "unknown component event");
                return;
            };
            Some(parameters)
        } else if let Some(id) = env.catalog_control {
            let Ok(parameters) = self.catalog_event(site, on.syntax(), id, event.text()) else {
                return;
            };
            parameters
        } else {
            let Ok(parameters) =
                self.native_event_arguments(site, on, env.native_events, event.text())
            else {
                return;
            };
            parameters
        };
        let mut env = env.clone();
        let mut seen = BTreeSet::new();
        for (index, binding) in on
            .binding_fields()
            .take_while(|bind| !bind.is_rest())
            .enumerate()
        {
            let (field, ty, native_name) = if let Some(parameters) = &parameters {
                let Some((field, ty)) = port_argument(parameters, binding.key(), index) else {
                    self.error(
                        site,
                        binding.syntax(),
                        "E205",
                        "unknown event payload field",
                    );
                    continue;
                };
                if !seen.insert(field) {
                    self.error(
                        site,
                        binding.syntax(),
                        "E207",
                        "duplicate event payload field",
                    );
                    continue;
                }
                let native_name = if native {
                    parameters[field].0.clone()
                } else {
                    None
                };
                (field, ty, native_name)
            } else {
                // Host extensions and low-level input events keep their existing bindings.
                (index, TY_INT_ID, None)
            };
            if let Some(slot) =
                self.bind_port_argument(site, &mut env, binding.syntax(), binding.binder(), ty)
                && let Ok(field) = u16::try_from(field)
            {
                self.checked.event_bindings.insert(
                    (site.owner, binding.syntax().range().start),
                    EventBinding {
                        field,
                        slot,
                        native_name,
                    },
                );
            }
        }
        self.body(site, &mut env, on.syntax());
    }
}
