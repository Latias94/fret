#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{
    expr::{narrowed, property_type, scalar},
    nodes::{NativeEvents, NativeInputs, NativeProperty, NodeProperties, RootController},
    types::{base, optional},
    *,
};
use crate::Blake3Hasher;

impl Checker<'_> {
    pub(super) fn check_output_cycles(&mut self) {
        let mut errors = Vec::new();
        for (owner, template) in self.checked.owners.iter().enumerate() {
            let Ok(owner) = u16::try_from(owner) else {
                break;
            };
            let reads = self
                .checked
                .output_reads
                .range((owner, 0)..=(owner, u32::MAX));
            if reads.clone().next().is_none() {
                continue;
            }
            let bindings = self
                .checked
                .bindings
                .iter()
                .filter(|binding| binding.owner == owner)
                .collect::<Vec<_>>();
            let mut state = BTreeMap::new();
            let nodes: BTreeMap<_, _> = template
                .node
                .descendants()
                .filter_map(|node| {
                    if matches!(node.kind(), K::Let | K::State | K::Computed | K::Out) {
                        for binding in bindings
                            .iter()
                            .filter(|binding| binding.span == node.range().start)
                        {
                            if let Some(slot) = binding.slot {
                                state.insert(slot, binding.dag);
                            }
                        }
                    }
                    (node.kind() == K::Node).then_some((node.range().start, node))
                })
                .collect();
            let slots = reads
                .clone()
                .flat_map(|(_, ports)| ports.values().map(|port| port.slot))
                .collect::<BTreeSet<_>>();
            let mut dependencies = BTreeMap::new();
            for (&(_, start), ports) in reads {
                let Some(node) = nodes.get(&start) else {
                    continue;
                };
                let mut pending = Vec::new();
                if let Some(actuals) = ast::child::<ast::Actuals>(node) {
                    let span = actuals.syntax().range();
                    pending.extend(
                        bindings
                            .iter()
                            .filter(|binding| (span.start..span.end).contains(&binding.span))
                            .map(|binding| binding.dag),
                    );
                }
                for parent in std::iter::successors(node.parent(), |node| node.parent()) {
                    let test = match parent.kind() {
                        K::IfNode => ast::child::<ast::IfCond>(parent)
                            .map(|cond| cond.syntax().range().start),
                        K::MatchNode | K::ForSource => Some(parent.range().start),
                        K::ForNode => ast::child::<ast::ForSource>(parent)
                            .map(|source| source.syntax().range().start),
                        _ => None,
                    };
                    if let Some(start) = test {
                        pending.extend(
                            bindings
                                .iter()
                                .filter(|binding| binding.span == start)
                                .map(|binding| binding.dag),
                        );
                    }
                }
                let mut seen = BTreeSet::new();
                let mut inputs = BTreeSet::new();
                while let Some(id) = pending.pop() {
                    if !seen.insert(id) {
                        continue;
                    }
                    let Some(dag) = self.checked.dags.get(id as usize) else {
                        continue;
                    };
                    for expr in dag.root.preorder() {
                        if let ExprKind::Load { opcode, a, .. } = expr.kind {
                            if opcode == OP_LOAD_PARAM && slots.contains(&a) {
                                inputs.insert(a);
                            } else if opcode == OP_LOAD_STATE
                                && let Some(&next) = state.get(&a)
                            {
                                pending.push(next);
                            }
                        }
                    }
                }
                for port in ports.values() {
                    dependencies.insert(port.slot, inputs.clone());
                }
            }
            let mut reverse = BTreeMap::<u16, Vec<u16>>::new();
            let mut ready = Vec::new();
            let mut indegree = BTreeMap::new();
            for (slot, reads) in &dependencies {
                if reads.is_empty() {
                    ready.push(*slot);
                }
                indegree.insert(*slot, reads.len());
                for read in reads {
                    reverse.entry(*read).or_default().push(*slot);
                }
            }
            let mut visited = 0;
            while let Some(slot) = ready.pop() {
                visited += 1;
                for next in reverse.get(&slot).into_iter().flatten() {
                    if let Some(degree) = indegree.get_mut(next) {
                        *degree -= 1;
                        if *degree == 0 {
                            ready.push(*next);
                        }
                    }
                }
            }
            if visited != dependencies.len() {
                errors.push((template.module, template.node.clone()));
            }
        }
        for (module, node) in errors {
            self.error(
                Site {
                    module,
                    owner: 0,
                    scope: Scope::Component,
                    pseudo: false,
                },
                &node,
                "E216",
                "cyclic component output dependency",
            );
        }
    }

    pub(super) fn check_all(&mut self) {
        self.collect_externs();
        let mut deferred = BTreeMap::new();
        for module in self.active_modules.clone() {
            let Some(m) = self.program.modules.get(module) else {
                continue;
            };
            let site = Site {
                module,
                owner: 0,
                scope: Scope::Component,
                pseudo: false,
            };
            for item in m.ast.items() {
                let node = item.syntax();
                if let Some(params) = ast::child::<ast::TypeParams>(node) {
                    let mut seen = BTreeSet::new();
                    for parameter in params.names() {
                        if !seen.insert(parameter.text().to_owned()) {
                            self.error(site, params.syntax(), "E207", "duplicate type parameter");
                        }
                    }
                }
                match node.kind() {
                    K::Struct | K::Enum | K::TypeAlias
                        if ast::child::<ast::TypeParams>(node).is_none() =>
                    {
                        let result =
                            self.checked
                                .types
                                .declaration(self.program, module, node, &[]);
                        if let Some(ty) = self.type_result(result, site, node)
                            && self.role == PackageRole::Mod
                            && self.checked.types.taint(ty) != Taint::Public
                        {
                            self.error(site, node, "E507", "a Mod type cannot carry secrets");
                        }
                        for field in ast::children::<ast::Field>(node) {
                            if let Some(t) = field.type_expr() {
                                self.ty(site, &t, &Env::default());
                            }
                        }
                    }
                    K::ConstDecl | K::PureAlias | K::State | K::Computed | K::ContextDecl => {
                        let _ = self.global(site, module, node);
                    }
                    K::Action => self.action(site, node),
                    K::Component => {
                        if let Some(comp) = ast::Component::cast(node.clone())
                            && comp.type_params().is_none()
                            && !self
                                .checked
                                .structure
                                .delegated_only
                                .contains(&(module, node.range().start))
                        {
                            if comp.visibility().is_none() && has_root_props(&comp) {
                                deferred.insert((module, node.range().start), (site, comp));
                            } else {
                                self.component(
                                    site,
                                    &comp,
                                    Substitution::new(),
                                    None,
                                    NativeInputs::default(),
                                );
                            }
                        }
                    }
                    K::FnDecl => {
                        if let Some(f) = ast::FnDecl::cast(node.clone())
                            && f.type_params().is_none()
                        {
                            self.check_function(site, &f);
                        }
                    }
                    K::Skin => {
                        if let Some(skin) = ast::Skin::cast(node.clone()) {
                            self.skin(site, &skin);
                        }
                    }
                    K::Keyframes | K::ModOverride => {
                        let scope = if node.kind() == K::Keyframes {
                            Scope::Keyframes
                        } else {
                            Scope::Override
                        };
                        if let Some(owner) =
                            self.add_owner(site.in_scope(scope), node, decl_name(node))
                        {
                            self.body(owner, &mut Env::default(), node);
                        }
                    }
                    K::Keymap => {
                        if let Some(owner) =
                            self.add_owner(site.in_scope(Scope::Const), node, decl_name(node))
                        {
                            self.body(owner, &mut Env::default(), node);
                        }
                    }
                    _ => {}
                }
            }
        }
        for origin in self
            .checked
            .structure
            .component_order
            .clone()
            .into_iter()
            .rev()
        {
            if let Some((site, component)) = deferred.remove(&origin)
                && !self
                    .components
                    .keys()
                    .any(|(module, start, ..)| (*module, *start) == origin)
            {
                self.component(
                    site,
                    &component,
                    Substitution::new(),
                    None,
                    NativeInputs::default(),
                );
            }
        }
    }

    fn collect_externs(&mut self) {
        let mut nodes = BTreeMap::new();
        for &module in &self.active_modules {
            if let Some(m) = self.program.modules.get(module) {
                for item in m
                    .ast
                    .items()
                    .filter_map(|i| ast::Extern::cast(i.syntax().clone()))
                {
                    let name = item
                        .host_name()
                        .and_then(string)
                        .unwrap_or_else(|| decl_name(item.syntax()));
                    if let Some((other, _)) = nodes.insert(name.clone(), (module, item.clone())) {
                        self.diagnostics.push(CompilerDiagnostic::error(
                            "E207",
                            self.path(module),
                            span(item.syntax()),
                            format!("host key `{name}` is already bound in {}", self.path(other)),
                        ));
                    }
                }
            }
        }
        for (id, (key, (module, item))) in nodes.into_iter().enumerate() {
            let site = Site {
                module,
                owner: 0,
                scope: Scope::Component,
                pseudo: false,
            };
            let Some(ty) = item
                .type_expr()
                .and_then(|t| self.ty(site, &t, &Env::default()))
            else {
                continue;
            };
            let ty = if item.is_secret() {
                let result = self.checked.types.secret(ty);
                let Some(ty) = self.type_result(result, site, item.syntax()) else {
                    continue;
                };
                ty
            } else {
                ty
            };
            let Ok(id) = u16::try_from(id) else {
                self.error(site, item.syntax(), "W603", "too many extern slots");
                break;
            };
            let mut flags = if item.is_readonly() {
                EXTERN_FLAG_READONLY
            } else {
                0
            };
            flags |= match self.checked.types.taint(ty) {
                Taint::OuterSecret => EXTERN_FLAG_IS_OUTER_SECRET,
                Taint::ContainsSecret => EXTERN_FLAG_CONTAINS_SECRET,
                Taint::Public => 0,
            };
            let (byte_size, byte_align) = wire_layout(&self.checked.types, ty, 0).unwrap_or((0, 1));
            self.checked.bus.externs.insert(
                key.clone(),
                ExternSlotDesc {
                    key_hash: 0,
                    type_layout_hash: self.checked.types.abi_hash(ty),
                    slot_id: u32::from(id),
                    byte_size,
                    byte_align,
                    flags,
                    secret_mask_table_offset: 0,
                },
            );
            let id_key = (module, item.syntax().range().start);
            let source = load(ty, OP_LOAD_EXTERN, id, 0);
            self.globals.insert(id_key, source.clone());
            // Keep the exact local type available even for an unused host slot.
            if let Some(owner) = self.add_owner(site, item.syntax(), key) {
                let name = if self
                    .checked
                    .types
                    .get(ty)
                    .is_some_and(|nominal| nominal.adapter)
                {
                    "virtual_adapter"
                } else {
                    "extern"
                };
                self.emit_value(owner, item.syntax(), name, source, Some(id));
            }
        }
    }

    pub(super) fn global(&mut self, site: Site, module: usize, node: &SyntaxNode) -> Option<Expr> {
        let k = (module, node.range().start);
        if let Some(value) = self.globals.get(&k) {
            return Some(value.clone());
        }
        if self.active_values.len() >= 128 || !self.active_values.insert(k) {
            self.error(site, node, "E216", "cyclic global value definition");
            return None;
        }
        let scope = if matches!(node.kind(), K::ConstDecl | K::PureAlias) {
            Scope::Const
        } else {
            Scope::Component
        };
        let name = decl_name(node);
        let owner_site = self.add_owner(
            Site {
                module,
                owner: 0,
                scope,
                pseudo: false,
            },
            node,
            name.clone(),
        );
        let result = owner_site.and_then(|owner_site| {
            let value = self.global_value(owner_site, node);
            if let Some(value) = &value
                && self.role == PackageRole::Library
                && scope == Scope::Const
            {
                self.emit_value(owner_site, node, &name, value.clone(), None);
            }
            value
        });
        self.active_values.remove(&k);
        if let Some(value) = &result {
            self.globals.insert(k, value.clone());
        }
        result
    }

    fn global_value(&mut self, site: Site, node: &SyntaxNode) -> Option<Expr> {
        let env = Env::default();
        let expected = ast::child::<ast::TypeExpr>(node).and_then(|ast| self.ty(site, &ast, &env));
        let is_constant = matches!(node.kind(), K::ConstDecl | K::PureAlias);
        let init_site = site.in_scope(if is_constant || node.kind() == K::ContextDecl {
            Scope::Const
        } else {
            Scope::Component
        });
        let init = if let Some(block) = ast::child::<ast::PureBlock>(node) {
            self.pure_block(init_site, &env, &block, expected)
        } else {
            ast::child::<ast::Expr>(node).and_then(|a| self.expr(init_site, &env, a, expected))
        };
        if is_constant {
            if let Some(value) = &init
                && self.role == PackageRole::Mod
                && self.checked.types.taint(value.ty) != Taint::Public
            {
                self.error(site, node, "E507", "a Mod constant cannot carry secrets");
            }
            return init;
        }
        let ty = expected.or_else(|| init.as_ref().map(|v| v.ty))?;
        let opcode = if node.kind() == K::ContextDecl {
            OP_LOAD_CONTEXT
        } else {
            OP_LOAD_STATE
        };
        let slot = self.alloc_slot(site, node, opcode)?;
        if let Some(init) = init {
            self.emit_value(site, node, &decl_name(node), init, Some(slot));
        }
        if node.kind() == K::State {
            self.checked
                .state_types
                .insert((site.owner, node.range().start), ty);
            self.survivor(site, &decl_name(node), ty, slot);
        }
        Some(load(ty, opcode, slot, 0))
    }

    fn action(&mut self, site: Site, node: &SyntaxNode) {
        let Some(decl) = ast::Action::cast(node.clone()) else {
            return;
        };
        let env = Env::default();
        let ty = decl
            .payload()
            .and_then(|payload| self.payload(site, &payload, &env));
        let key = decl
            .host_name()
            .and_then(string)
            .unwrap_or_else(|| decl_name(node));
        let flags = if ty.is_some_and(|ty| self.checked.types.taint(ty) != Taint::Public) {
            ACTION_FLAG_HAS_SECRET_FIELD
        } else {
            0
        };
        let byte_size = ty
            .and_then(|ty| wire_layout(&self.checked.types, ty, 0))
            .map_or(0, |p| p.0);
        let record = ActionDesc {
            key_hash: 0,
            payload_layout_hash: ty.map_or(0, |ty| self.checked.types.abi_hash(ty)),
            action_id: 0,
            payload_byte_size: byte_size,
            flags,
        };
        if let Some(ty) = ty.filter(|_| flags == 0) {
            self.checked.bus.action_types.insert(key.clone(), ty);
        }
        if self
            .checked
            .bus
            .actions
            .insert(key.clone(), record)
            .is_some()
        {
            self.error(
                site,
                node,
                "E207",
                format!("duplicate host action key `{key}`"),
            );
        }
    }

    fn payload(&mut self, site: Site, payload: &ast::PayloadDecl, env: &Env) -> Option<Ty> {
        let result = self
            .checked
            .types
            .payload(self.program, site.module, payload, &env.subst);
        self.type_result(result, site, payload.syntax()).flatten()
    }

    fn payload_arguments(
        &mut self,
        site: Site,
        env: &Env,
        payload: Option<ast::PayloadDecl>,
    ) -> Option<PortArguments> {
        let Some(payload) = payload else {
            return Some(Vec::new());
        };
        if let Some(ty) = payload.positional() {
            return Some(vec![(None, self.ty(site, &ty, env)?)]);
        }
        payload
            .fields()
            .map(|field| {
                let ty = self.ty(site, &field.type_expr()?, env)?;
                Some((Some(key(&field.key()?)), ty))
            })
            .collect()
    }

    fn check_function(&mut self, site: Site, f: &ast::FnDecl) {
        let mut env = Env::default();
        let site = site.in_scope(Scope::Function);
        if let Some(params) = f.parameters() {
            for p in params.parameters() {
                if let (Some(n), Some(ty)) = (
                    p.binder().and_then(|b| b.identifier()),
                    p.type_expr().and_then(|t| self.ty(site, &t, &env)),
                ) {
                    let Some(id) = self.alloc_slot(site, p.syntax(), OP_LOAD_PARAM) else {
                        return;
                    };
                    env.bind(n.text().to_owned(), load(ty, OP_LOAD_PARAM, id, 0));
                }
            }
        }
        let expected = f.return_type().and_then(|t| self.ty(site, &t, &env));
        let value = if let Some(block) = f.pure_block() {
            self.pure_block(site, &env, &block, expected)
        } else {
            f.expression()
                .and_then(|e| self.expr(site, &env, e, expected))
        };
        if self.role == PackageRole::Library
            && let Some(value) = value
        {
            let syntax = f.syntax();
            let name = decl_name(syntax);
            if let Some(owner) = self.add_owner(site, syntax, name.clone()) {
                self.emit_value(owner, syntax, &name, value, None);
            }
        }
    }

    fn skin(&mut self, site: Site, skin: &ast::Skin) {
        let Some(site) = self.add_owner(
            site.in_scope(Scope::Skin),
            skin.syntax(),
            decl_name(skin.syntax()),
        ) else {
            return;
        };
        let mut env = Env::default();
        let mut parameters = Vec::new();
        let first_binding = self.checked.bindings.len();
        for param in skin.parameters() {
            let Some(ty) = param.type_expr().and_then(|t| self.ty(site, &t, &env)) else {
                continue;
            };
            let Some(cases) = skin::discrete_cases(&self.checked.types, ty) else {
                self.error(
                    site,
                    param.syntax(),
                    "E416",
                    "skin parameter requires a discrete type",
                );
                continue;
            };
            let name = decl_name(param.syntax());
            let Some(id) = self.alloc_slot(site, param.syntax(), OP_LOAD_PARAM) else {
                return;
            };
            parameters.push(skin::Parameter {
                slot: id,
                ty,
                cases,
            });
            if let Some(default) = param
                .default_value()
                .and_then(|a| self.expr(site, &env, a, Some(ty)))
            {
                self.emit_value(site, param.syntax(), &name, default, Some(id));
            }
            env.bind(name, load(ty, OP_LOAD_PARAM, id, 0));
        }
        if let Some(body) = skin.body() {
            self.body(site, &mut env, body.syntax());
        }
        if self
            .diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error)
        {
            self.compile_skin_lut(site, skin, parameters, first_binding);
        }
    }

    fn component(
        &mut self,
        site: Site,
        component: &ast::Component,
        subst: Substitution,
        delegated: Option<RootController>,
        native_inputs: NativeInputs,
    ) -> Option<u16> {
        let declaration = (site.module, component.syntax().range().start);
        let delegated = delegated.filter(|_| component.wraps().is_none());
        if self.active_components.contains(&declaration) || self.active_components.len() >= 128 {
            self.error(
                site,
                component.syntax(),
                "E216",
                "component specialization is recursive",
            );
            return None;
        }
        if delegated.is_some()
            && component.type_params().is_none()
            && !self.checked.structure.delegated_only.contains(&declaration)
        {
            // A directly mountable template keeps the first owner ID for its name.
            self.component(
                site,
                component,
                subst.clone(),
                None,
                NativeInputs::default(),
            )?;
        }
        let specialization = (
            declaration.0,
            declaration.1,
            subst.values().copied().collect::<Vec<_>>(),
            delegated,
            native_inputs.clone(),
        );
        if let Some(&owner) = self.components.get(&specialization) {
            return Some(owner);
        }
        let site = self.add_owner(
            site.in_scope(Scope::Component),
            component.syntax(),
            decl_name(component.syntax()),
        )?;
        self.components.insert(specialization, site.owner);
        self.active_components.insert(declaration);
        self.component_body(site, component, subst, delegated, native_inputs);
        self.active_components.remove(&declaration);
        Some(site.owner)
    }

    fn component_body(
        &mut self,
        site: Site,
        component: &ast::Component,
        subst: Substitution,
        delegated: Option<RootController>,
        native_inputs: NativeInputs,
    ) {
        let base_instance = native_inputs.is_empty() && delegated.is_none();
        let declaration = (site.module, component.syntax().range().start);
        if base_instance && component.type_params().is_none() {
            let target = &mut self.checked.owners[usize::from(site.owner)].entry_names;
            if let Some(names) = self.checked.structure.entries.get(&declaration) {
                target.clone_from(names);
            }
            if let Some(names) = self
                .checked
                .structure
                .row_template_entries
                .get(&declaration)
            {
                for name in names {
                    if !target.contains(name) {
                        target.push(name.clone());
                    }
                }
            }
        }
        let mut env = Env {
            subst,
            root_native_inputs: native_inputs,
            ..Env::default()
        };
        let root_names = self
            .program
            .packages
            .get(self.program.root)
            .filter(|p| {
                p.manifest.role == PackageRole::App
                    && component.type_params().is_none()
                    && base_instance
            })
            .and_then(|p| p.entry)
            .into_iter()
            .flat_map(|entry| self.program.module_exports(entry))
            .filter(|(_, symbol)| {
                symbol.module == site.module && symbol.node.range() == component.syntax().range()
            })
            .map(|(name, _)| name.to_owned())
            .collect::<Vec<_>>();
        let mut accepts_secret = false;
        if let Some(params) = component.parameters() {
            for p in params
                .parameters()
                .filter(|p| p.mode() != ast::ParamMode::RootProps)
            {
                let Some(ty) = p.type_expr().and_then(|t| self.ty(site, &t, &env)) else {
                    continue;
                };
                accepts_secret |= self.checked.types.taint(ty) != Taint::Public;
                let Some(id) = self.alloc_slot(site, p.syntax(), OP_LOAD_PARAM) else {
                    return;
                };
                self.checked
                    .component_parameters
                    .insert((site.owner, p.syntax().range().start), id);
                let pname = decl_name(p.syntax());
                if let Some(default) = p
                    .default_value()
                    .and_then(|value| self.expr(site, &env, value, Some(ty)))
                {
                    self.emit_value(site, p.syntax(), &pname, default, Some(id));
                }
                let inout = p.mode() != ast::ParamMode::Input;
                env.locals.insert(
                    pname.clone(),
                    Local {
                        value: load(ty, OP_LOAD_PARAM, id, 0),
                        channel: inout.then_some(id),
                        unbacked: p.mode() == ast::ParamMode::Inout && p.default_value().is_none(),
                        writable: inout,
                    },
                );
                for root_name in &root_names {
                    let required = p.mode() == ast::ParamMode::RequiredInout
                        || (!inout && p.default_value().is_none());
                    let flags = (u8::from(required) * ENTRY_PORT_FLAG_REQUIRED)
                        | (u8::from(inout) * ENTRY_PORT_FLAG_INOUT);
                    self.port(root_name, &pname, Some(ty), EntryPortKind::CompParam, flags);
                }
            }
        }
        let verified_root = self
            .checked
            .structure
            .verified_roots
            .get(&declaration)
            .map(|node| node.syntax().range().start);
        env.wrapped_root = verified_root.zip(RootController::declared(component).or(delegated));
        if let Some(controller) = component
            .wraps()
            .and_then(|w| w.controller())
            .map(|n| super::name(&n))
        {
            let text_port = env.locals.values().any(|local| {
                self.checked
                    .types
                    .secret_inner(local.value.ty)
                    .is_some_and(|inner| {
                        matches!(
                            base(inner),
                            TY_STRING_ID | TY_RICH_SPAN_ID | TY_RICH_TEXT_ID
                        )
                    })
            });
            if text_port {
                let single_line_input = controller.rsplit("::").next() == Some("TextInput");
                env.secret_host_root = verified_root.map(|root| (root, single_line_input));
            }
            // Protocol identity is based on declared port names/modes/types, not
            // on parameter initializers or component presentation syntax.
            let mut contract = Blake3Hasher::new();
            for (name, value) in &env.locals {
                contract.update(&(name.len() as u32).to_le_bytes());
                contract.update(name.as_bytes());
                contract.update(&self.checked.types.abi_hash(value.value.ty).to_le_bytes());
                contract.update(&[u8::from(value.writable)]);
            }
            let [a, b, c, d, e, f, g, h, ..] = contract.finalize();
            self.checked.bus.control_wraps.insert(
                controller,
                ControlWrapDesc {
                    controller_tag_hash: 0,
                    protocol_hash: u64::from_le_bytes([a, b, c, d, e, f, g, h]),
                    tag_id: 0,
                    flags: if accepts_secret {
                        CONTROL_WRAP_FLAG_ACCEPTS_SECRET
                    } else {
                        0
                    },
                },
            );
        }
        if let Some(body) = component.body() {
            for decl in body.items() {
                let node = decl.syntax();
                if let Some(event) = ast::Event::cast(node.clone()) {
                    let name = decl_name(node);
                    if let Some(args) = self.payload_arguments(site, &env, event.payload()) {
                        self.checked
                            .event_signatures
                            .insert((site.owner, node.range().start), args.clone());
                        if self
                            .events
                            .insert((site.owner, name.clone()), args)
                            .is_some()
                        {
                            self.error(site, node, "E207", format!("duplicate event `{name}`"));
                        }
                    }
                    if !root_names.is_empty() {
                        let ty = event.payload().and_then(|p| self.payload(site, &p, &env));
                        for root_name in &root_names {
                            self.port(root_name, &name, ty, EntryPortKind::Event, 0);
                        }
                    }
                } else if !root_names.is_empty()
                    && let Some(out) = ast::Out::cast(node.clone())
                {
                    let ty = out.type_expr().and_then(|t| self.ty(site, &t, &env));
                    for root_name in &root_names {
                        self.port(root_name, &decl_name(node), ty, EntryPortKind::Out, 0);
                    }
                }
            }
            self.body(site, &mut env, body.syntax());
        }
    }

    fn port(
        &mut self,
        component: &str,
        port: &str,
        ty: Option<Ty>,
        kind: EntryPortKind,
        flags: u8,
    ) {
        self.checked.bus.entry_ports.insert(
            (component.to_owned(), port.to_owned()),
            EntryPortDesc {
                comp_name_hash: 0,
                port_name_hash: 0,
                type_layout_hash: ty.map_or(0, |ty| self.checked.types.abi_hash(ty)),
                port_kind: kind,
                flags,
                port_id: 0,
            },
        );
    }

    fn survivor(&mut self, site: Site, key: &str, ty: Ty, slot: u16) {
        let owner = self
            .checked
            .owners
            .get(usize::from(site.owner))
            .map_or("", |owner| owner.name.as_str());
        let stable_hash = blake3_64(format!("{owner}::{key}").as_bytes());
        self.checked.survivors.push(Survivor {
            owner: site.owner,
            stable_hash,
            type_hash: self.checked.types.abi_hash(ty),
            slot,
        });
    }

    pub(super) fn pure_block(
        &mut self,
        site: Site,
        env: &Env,
        block: &ast::PureBlock,
        expected: Option<Ty>,
    ) -> Option<Expr> {
        let mut env = env.clone();
        for value in block.bindings() {
            self.local_let(site, &mut env, &value, false);
        }
        self.expr(site, &env, block.tail()?, expected)
    }

    fn local_let(
        &mut self,
        site: Site,
        env: &mut Env,
        decl: &ast::Let,
        retain: bool,
    ) -> Option<()> {
        let expected = decl.type_expr().and_then(|t| self.ty(site, &t, env));
        let expr = decl.expression()?;
        if expected.is_none() && matches!(expr, ast::Expr::Record(_)) {
            self.error(
                site,
                expr.syntax(),
                "E205",
                "record binding requires an expected type",
            );
        }
        let value = self.expr(site, env, expr, expected)?;
        if value.ty == TY_NULL_LITERAL && expected.is_none() {
            self.error(
                site,
                decl.syntax(),
                "E205",
                "null binding requires an expected type",
            );
        }
        let pat = decl.pattern()?;
        let value = if retain && site.host_allowed() {
            let id = self.alloc_slot(site, decl.syntax(), OP_LOAD_STATE)?;
            let ty = expected.unwrap_or(value.ty);
            self.emit_value(site, decl.syntax(), "let", value, Some(id));
            load(ty, OP_LOAD_STATE, id, 0)
        } else {
            value
        };
        self.bind_pattern(site, env, &pat, value);
        Some(())
    }

    fn bind_pattern(&mut self, site: Site, env: &mut Env, pat: &ast::LetPattern, value: Expr) {
        if let Some(name) = pat.binder().and_then(|b| b.identifier()) {
            env.bind(name.text().to_owned(), value);
        } else {
            for (i, part) in pat.elements().enumerate() {
                if let Some(v) =
                    self.project(site, pat.syntax(), value.clone(), &i.to_string(), false)
                {
                    self.bind_pattern(site, env, &part, v);
                }
            }
        }
    }

    fn body(&mut self, site: Site, env: &mut Env, body: &SyntaxNode) {
        self.body_with_handlers(site, env, body, None);
    }

    fn body_with_handlers(
        &mut self,
        site: Site,
        env: &mut Env,
        body: &SyntaxNode,
        mut handlers: Option<&mut Vec<(ast::On, Env)>>,
    ) {
        for item in body.children() {
            match item.kind() {
                K::Let => {
                    if let Some(decl) = ast::Let::cast(item) {
                        self.local_let(site, env, &decl, true);
                    }
                }
                K::State | K::Computed | K::Out => self.local_state(site, env, &item),
                K::Node => {
                    if let Some(node) = ast::Node::cast(item) {
                        self.node(site, env, &node);
                    }
                }
                K::IfNode | K::IfHandler => self.if_body(site, env, &item),
                K::MatchNode | K::MatchHandler => self.match_body(site, env, &item),
                K::ForNode => {
                    if let Some(for_node) = ast::ForNode::cast(item) {
                        self.for_node(site, env, &for_node);
                    }
                }
                K::WhenBlock => {
                    if let Some(when) = ast::WhenBlock::cast(item) {
                        if let Some(value) = when
                            .condition()
                            .and_then(|e| self.condition(site.with_pseudo(), env, e))
                        {
                            if site.scope == Scope::Override
                                && self.role == PackageRole::Mod
                                && value.preorder().any(|expr| {
                                    matches!(expr.kind, ExprKind::Load { opcode, .. } if opcode != OP_LOAD_PSEUDO_STATE)
                                })
                            {
                                self.error(site, when.syntax(), "E412", "Mod override conditions allow only public pseudo-states and constants");
                            }
                            self.emit_value(site, when.syntax(), "when", value, None);
                        }
                        self.body(site, &mut env.clone(), when.syntax());
                    }
                }
                K::Property => {
                    if let Some(prop) = ast::Property::cast(item)
                        && let (Some(n), Some(value)) = (prop.key(), prop.value())
                    {
                        let n = key(&n);
                        let properties = env.node_properties.unwrap_or(NodeProperties::STYLES);
                        if !self.validate_property(site, prop.syntax(), properties, &n) {
                            continue;
                        }
                        let native = properties
                            .controller
                            .and_then(|control| control.property(&n));
                        let secret_sink_ty = env.secret_sink_node.and_then(|node_name| {
                            match (node_name, n.as_str()) {
                                ("text", "text" | "value" | "content") => Some(TY_STRING_ID),
                                ("rich_text", "rich_text" | "text" | "value" | "content") => {
                                    Some(TY_RICH_TEXT_ID)
                                }
                                ("text_input" | "text_area", "value" | "text") => {
                                    Some(TY_STRING_ID)
                                }
                                _ => None,
                            }
                        });
                        let value = if let Some(sink_ty) = secret_sink_ty {
                            let expected =
                                matches!(&value, ast::Expr::Literal(_)).then_some(sink_ty);
                            self.property(site, env, &n, value, expected, false)
                                .filter(|value| {
                                    let inner = self
                                        .checked
                                        .types
                                        .secret_inner(value.ty)
                                        .unwrap_or(value.ty);
                                    if self.is_any_nullable(value.ty)
                                        || inner != sink_ty
                                            && !(sink_ty == TY_RICH_TEXT_ID
                                                && inner == TY_STRING_ID)
                                    {
                                        self.error(
                                            site,
                                            prop.syntax(),
                                            "E205",
                                            "text content has an incompatible or nullable type",
                                        );
                                        false
                                    } else {
                                        true
                                    }
                                })
                        } else if properties.accepts(&n) {
                            if let Some(native) =
                                native.filter(|p| !matches!(p, NativeProperty::Style))
                            {
                                self.expr(site, env, value, native.hint()).filter(|value| {
                                    self.validate_native_property(
                                        site,
                                        prop.syntax(),
                                        &n,
                                        native,
                                        value,
                                    ) && self.public(site, prop.syntax(), value, &n, true)
                                })
                            } else {
                                let expected = if matches!(n.as_str(), "cols" | "rows") {
                                    self.track_list_ty(site, prop.syntax())
                                } else {
                                    None
                                };
                                self.property(site, env, &n, value, expected, true)
                            }
                        } else {
                            self.expr(site, env, value, None)
                                .filter(|value| self.public(site, prop.syntax(), value, &n, true))
                        };
                        if let Some(value) = value {
                            self.emit_style_value(site, prop.syntax(), &n, value);
                        }
                    }
                }
                K::Directive | K::DirectiveAttachment => {
                    if let Some(directive) = ast::DirectiveAttachment::cast(item.clone())
                        .or_else(|| ast::Directive::cast(item).and_then(|d| d.attachment()))
                    {
                        self.directive(site, env, &directive);
                    }
                }
                K::ContextEntry => {
                    if let Some(entry) = ast::ContextEntry::cast(item)
                        && let Some(name) = entry.key()
                        && let Some(value) = entry
                            .value()
                            .and_then(|expr| self.expr(site, env, expr, None))
                        && self.public(site, entry.syntax(), &value, "command context", false)
                    {
                        self.emit_value(
                            site,
                            entry.syntax(),
                            &format!("@command_context:{}", key(&name)),
                            value,
                            None,
                        );
                    }
                }
                K::ContextMask => {
                    if let Some(entry) = ast::ContextMask::cast(item)
                        && let Some(name) = entry.key()
                    {
                        self.emit_value(
                            site,
                            entry.syntax(),
                            &format!("@command_mask:{}", key(&name)),
                            constant(TY_BOOL_ID, 1),
                            None,
                        );
                    }
                }
                K::Consume => {
                    if let Some(consume) = ast::Consume::cast(item) {
                        self.consume(site, env, &consume);
                    }
                }
                K::Provide => {
                    if let Some(provide) = ast::Provide::cast(item) {
                        self.provide(site, env, &provide);
                    }
                }
                K::EmitOp => {
                    if let Some(emit) = ast::EmitOp::cast(item) {
                        self.emit_action(site, env, &emit);
                    }
                }
                K::SetOp => {
                    if let Some(set) = ast::SetOp::cast(item)
                        && let Some(target) = set.target()
                        && let Some(place) = self.place(site, env, &target)
                        && let Some(value) = set
                            .value()
                            .and_then(|e| self.expr(site, env, e, Some(place.ty)))
                    {
                        self.emit_value(site, target.syntax(), "place", place, None);
                        self.emit_value(site, set.syntax(), "set", value, None);
                    }
                }
                K::Choreo => {
                    self.choreography(site, env, item);
                }
                K::MotionCue => {
                    if let Some(cue) = ast::MotionCue::cast(item) {
                        for (i, argument) in cue.arguments().enumerate() {
                            if let Some(value) = argument.value().and_then(|e| {
                                self.property(
                                    site,
                                    env,
                                    "cue",
                                    e,
                                    (i == 0).then_some(TY_ASSET_CUE_ID),
                                    true,
                                )
                            }) {
                                self.emit_value(site, argument.syntax(), "cue", value, None);
                            }
                        }
                        if let Some(value) = cue.offset().and_then(|e| {
                            self.property(site, env, "delay", e, Some(TY_DURATION_ID), true)
                        }) {
                            self.emit_value(site, cue.syntax(), "delay", value, None);
                        }
                    }
                }
                K::TrackOffset => {
                    if let Some(value) = ast::TrackOffset::cast(item.clone()).and_then(|offset| {
                        self.property(
                            site,
                            env,
                            "delay",
                            offset.value()?,
                            Some(TY_DURATION_ID),
                            true,
                        )
                    }) {
                        self.emit_value(site, &item, "delay", value, None);
                    }
                }
                K::Handoff => {
                    if let Some(handoff) = ast::Handoff::cast(item.clone()).and_then(|h| h.value())
                        && let Some(member) = handoff.member()
                    {
                        match member.text() {
                            "immediate" | "wait_exit" if handoff.arguments().next().is_none() => (),
                            "overlap" if handoff.arguments().count() == 1 => {
                                if let Some(value) = handoff.arguments().next().and_then(|arg| {
                                    self.property(
                                        site,
                                        env,
                                        "delay",
                                        arg.value()?,
                                        Some(TY_DURATION_ID),
                                        true,
                                    )
                                }) {
                                    self.emit_value(site, &item, "overlap", value, None);
                                }
                            }
                            _ => self.error(site, &item, "E205", "invalid choreography handoff"),
                        }
                    }
                }
                K::TrackField => {
                    if let Some(field) = ast::TrackField::cast(item)
                        && let (Some(k), Some(v)) = (field.key(), field.value())
                        && let Some(value) = self.property(site, env, k.text(), v, None, true)
                    {
                        self.emit_value(site, field.syntax(), k.text(), value, None);
                    }
                }
                K::On => {
                    if let Some(on) = ast::On::cast(item) {
                        if let Some(handlers) = handlers.as_deref_mut() {
                            handlers.push((on, env.clone()));
                        } else {
                            self.on(site, env, &on);
                        }
                    }
                }
                K::FillSlot | K::Slot => self.slot_body(site, env, &item),
                K::SkinSpread => {
                    if let Some(spread) = ast::SkinSpread::cast(item) {
                        self.skin_spread(site, env, &spread);
                    }
                }
                K::OverridePart => {
                    let mut env = env.clone();
                    env.node_properties = None;
                    self.body(site, &mut env, &item);
                }
                K::NodeBody
                | K::Body
                | K::Handler
                | K::HandlerArm
                | K::SkinLeafBody
                | K::PartSkin
                | K::Frame
                | K::ModBody
                | K::ModPart
                | K::ModPartBody
                | K::Edge
                | K::MotionTarget
                | K::Track
                | K::CommandContext => self.body(site, &mut env.clone(), &item),
                _ => {}
            }
        }
    }

    fn choreography(&mut self, site: Site, env: &Env, node: SyntaxNode) {
        let Some(choreo) = ast::Choreo::cast(node) else {
            return;
        };
        let syntax = choreo.syntax();
        let Some(value) = choreo
            .condition()
            .and_then(|e| self.expr(site, env, e, None))
        else {
            return;
        };
        if !self.public(site, syntax, &value, "a choreography scrutinee", false) {
            return;
        }
        let ty = value.ty;
        let nominal = self.checked.types.get(ty);
        let count = if ty == TY_BOOL_ID {
            2
        } else if let Some(nominal) = nominal.filter(|nominal| {
            !optional(ty)
                && nominal.kind == NominalTypeKind::Enum
                && nominal.units.len() == nominal.members.len()
        }) {
            nominal.members.len()
        } else {
            self.error(
                site,
                syntax,
                "E205",
                "choreography requires Bool or a non-null unit enum",
            );
            return;
        };
        let origin = nominal.and_then(|nominal| nominal.origin);
        let mut edges = Vec::new();
        for edge in choreo.edges() {
            let mut sides = Vec::new();
            for side in [edge.from(), edge.to()].into_iter().flatten() {
                let slots = if side.is_wildcard() {
                    None
                } else {
                    let mut slots = Vec::new();
                    for state in side.states() {
                        let spelling = state
                            .name()
                            .as_ref()
                            .map(name)
                            .or_else(|| state.value_token().map(|t| t.text().to_owned()));
                        let ordinal = spelling.as_deref().and_then(|spelling| {
                            if ty == TY_BOOL_ID {
                                return match spelling {
                                    "false" => Some(0),
                                    "true" => Some(1),
                                    _ => None,
                                };
                            }
                            let member =
                                if let Some((qualifier, member)) = spelling.rsplit_once("::") {
                                    let symbol = self.program.resolve(site.module, qualifier)?;
                                    if Some((symbol.module, symbol.node.range().start)) != origin {
                                        return None;
                                    }
                                    member
                                } else {
                                    spelling
                                };
                            self.checked
                                .types
                                .variant(ty, member)
                                .map(|(variant, _)| u32::from(variant))
                        });
                        let Some(ordinal) = ordinal else {
                            self.error(site, state.syntax(), "E205", "unknown choreography state");
                            return;
                        };
                        slots.push(ordinal);
                    }
                    slots.sort_unstable();
                    self.checked
                        .choreography_states
                        .insert((site.owner, side.syntax().range().start), slots.clone());
                    Some(slots)
                };
                sides.push(slots);
            }
            if let [from, to] = sides.as_mut_slice() {
                edges.push((from.take(), to.take()));
            }
        }
        if fret_loader::resolve_choreography(
            count,
            edges.iter().map(|(a, b)| (a.as_deref(), b.as_deref())),
        )
        .is_none()
        {
            self.error(
                site,
                syntax,
                "E205",
                "duplicate, empty or ambiguous choreography edge coverage",
            );
            return;
        }
        self.emit_value(site, syntax, "choreography", value, None);
        self.body(site, &mut env.clone(), syntax);
    }

    fn local_state(&mut self, site: Site, env: &mut Env, node: &SyntaxNode) {
        let n = decl_name(node);
        let expected = ast::child::<ast::TypeExpr>(node).and_then(|ty| self.ty(site, &ty, env));
        let v = if let Some(block) = ast::child::<ast::PureBlock>(node) {
            self.pure_block(site, env, &block, expected)
        } else {
            ast::child::<ast::Expr>(node).and_then(|e| self.expr(site, env, e, expected))
        };
        if let Some(v) = v
            && let Some(id) = self.alloc_slot(site, node, OP_LOAD_STATE)
        {
            let ty = expected.unwrap_or(v.ty);
            self.emit_value(site, node, &n, v, Some(id));
            env.bind(n.clone(), load(ty, OP_LOAD_STATE, id, 0));
            if node.kind() == K::State {
                self.checked
                    .state_types
                    .insert((site.owner, node.range().start), ty);
                if let Some(local) = env.locals.get_mut(&n) {
                    local.writable = true;
                }
                self.survivor(site, &n, ty, id);
            }
        }
    }

    fn if_body(&mut self, site: Site, env: &Env, node: &SyntaxNode) {
        let Some(cond) = ast::child::<ast::IfCond>(node) else {
            return;
        };
        let (mut yes, mut no) = (env.clone(), env.clone());
        let value = if let Some(test) = cond.let_condition() {
            self.if_let(site, &mut yes, &test)
        } else if let Some(e) = cond.expression() {
            yes = narrowed(env, &e, true);
            no = narrowed(env, &e, false);
            self.condition(site, env, e)
        } else {
            None
        };
        if let Some(value) = value {
            self.emit_value(site, cond.syntax(), "if", value, None);
        }
        for child in node.children() {
            match child.kind() {
                K::Body | K::Handler => self.body(site, &mut yes, &child),
                K::ElseNode | K::ElseHandler => self.body(site, &mut no, &child),
                _ => {}
            }
        }
    }

    fn if_let(&mut self, site: Site, env: &mut Env, test: &ast::IfLet) -> Option<Expr> {
        let scrutinee = self.expr(site, env, test.expression()?, None)?;
        if !self.public(
            site,
            test.syntax(),
            &scrutinee,
            "an if let scrutinee",
            false,
        ) {
            return None;
        }
        let pat = test.pattern()?;
        let cases: Vec<_> = pat.cases().collect();
        if let [case] = cases.as_slice()
            && let Some(bind) = case.binder()
        {
            let n = bind.identifier()?.text().to_owned();
            if n == "_" || !optional(scrutinee.ty) || scrutinee.ty == TY_NULL_LITERAL {
                self.error(
                    site,
                    test.syntax(),
                    "E206",
                    "if let binding requires a nullable value and a named binder",
                );
                return None;
            }
            env.bind(
                n,
                unary(base(scrutinee.ty), OP_UNWRAP_OPT, 0, scrutinee.clone()),
            );
            return Some(unary(
                TY_BOOL_ID,
                OP_PURE_ARITH,
                crate::emit::dag::ARITH_NOT,
                unary(TY_BOOL_ID, OP_IS_NULL, 0, scrutinee),
            ));
        }
        self.pattern(site, env, &pat, &scrutinee)
            .map(|(test, _)| test)
    }

    fn match_body(&mut self, site: Site, env: &Env, node: &SyntaxNode) {
        let Some(e) = ast::child::<ast::Expr>(node) else {
            return;
        };
        let Some(value) = self.expr(site, env, e, None) else {
            return;
        };
        if !self.public(site, node, &value, "a match scrutinee", false) {
            return;
        }
        let arms = node
            .children()
            .filter(|n| matches!(n.kind(), K::NodeArm | K::HandlerArm))
            .collect::<Vec<_>>();
        let value = if node.kind() == K::MatchHandler {
            let Some(slot) = self.alloc_slot(site, node, OP_LOAD_STATE) else {
                return;
            };
            let ty = value.ty;
            self.emit_value(site, node, "match", value, Some(slot));
            load(ty, OP_LOAD_STATE, slot, 0)
        } else {
            self.emit_value(site, node, "match", value.clone(), None);
            value
        };
        let mut patterns = Vec::new();
        let count = arms.len();
        for arm in arms {
            let mut env = env.clone();
            if let Some(pat) = ast::child::<ast::Pattern>(&arm)
                && let Some((cond, typed)) = self.pattern(site, &mut env, &pat, &value)
            {
                self.emit_value(site, &arm, "arm", cond, None);
                patterns.push((pat, typed));
            }
            self.body(site, &mut env, &arm);
        }
        if patterns.len() == count {
            self.check_match(site, node, value.ty, &patterns);
        }
    }

    fn for_node(&mut self, site: Site, env: &Env, for_node: &ast::ForNode) -> Option<()> {
        let source = for_node.source()?;
        let virtualization = source.virtualization();
        let mut bounds = for_node.directives().filter(|directive| {
            directive.builtin() == Some(fret_syntax::BuiltinDirective::Bounded)
        });
        if let Some(bound) = bounds.next() {
            let limit = bound.payload().and_then(|payload| {
                let mut arguments = payload.arguments();
                let arg = arguments.next()?;
                (arguments.next().is_none() && arg.key().is_some_and(|name| key(&name) == "max"))
                    .then_some(arg)
            });
            let limit = limit.and_then(|arg| {
                let value = tokens::fold(self.expr(site, env, arg.value()?, Some(TY_INT_ID))?);
                (value.ty == TY_INT_ID && scalar(&value).is_some_and(|bits| (bits as i64) > 0))
                    .then_some((arg, value))
            });
            if let Some((arg, value)) = limit
                && bounds.next().is_none()
                && source.virtualization().is_none()
            {
                self.emit_value(site, arg.syntax(), "@bounded:max", value, None);
            } else {
                self.error(
                    site,
                    bound.syntax(),
                    "E205",
                    "@bounded requires one static positive Int maximum on an eager loop",
                );
            }
        }
        let grid = if let Some(virtualization) = &virtualization {
            self.virtual_grid(site, for_node, virtualization)?
        } else {
            false
        };
        let value = if let Some(virtualization) = &virtualization {
            self.directive(site, env, virtualization);
            self.expr(
                site,
                env,
                virtualization.payload()?.virtual_adapter()?,
                None,
            )?
        } else {
            self.expr(site, env, source.iterable()?, None)?
        };
        if !self.public(site, source.syntax(), &value, "iteration", false) {
            return None;
        }
        let Some(ty) = self.checked.types.list_elem(value.ty).filter(|_| {
            !optional(value.ty)
                && self
                    .checked
                    .types
                    .get(value.ty)
                    .is_some_and(|nominal| nominal.adapter == virtualization.is_some())
        }) else {
            self.error(
                site,
                source.syntax(),
                "E205",
                "iteration requires a list or a virtual adapter",
            );
            return None;
        };
        let (ty, index_ty) = if grid {
            let cell = self.checked.types.virtual_cell(ty);
            let cell = self.type_result(cell, site, source.syntax())?;
            let index = self.checked.types.tuple([TY_INT_ID, TY_INT_ID]);
            (cell, self.type_result(index, site, source.syntax())?)
        } else {
            (ty, TY_INT_ID)
        };
        self.emit_value(site, source.syntax(), "for", value, None);
        let mut env = env.clone();
        let mut slots = [None; 2];
        for ((slot, ty), pat) in slots
            .iter_mut()
            .zip([ty, index_ty])
            .zip(for_node.patterns())
        {
            let id = self.alloc_slot(site, pat.syntax(), OP_LOAD_PARAM)?;
            self.bind_pattern(site, &mut env, &pat, load(ty, OP_LOAD_PARAM, id, 0));
            if !pat
                .binder()
                .is_some_and(|binder| binder.identifier().is_none())
            {
                *slot = Some(id);
            }
        }
        self.checked
            .loop_slots
            .insert((site.owner, for_node.syntax().range().start), slots);
        if let Some(e) = source.key_expression()
            && let Some(key) = self.expr(site, &env, e, None)
            && self.public(site, source.syntax(), &key, "a retained list key", true)
        {
            let discrete = self.checked.types.get(key.ty).is_some_and(|n| {
                n.kind == NominalTypeKind::Enum && n.members.len() == n.units.len()
            });
            if optional(key.ty)
                || !discrete && !matches!(key.ty, TY_U64_ID | TY_INT_ID | TY_STRING_ID)
            {
                self.error(
                    site,
                    source.syntax(),
                    "E205",
                    "iteration key must be a non-null discrete key",
                );
            }
            self.emit_value(site, source.syntax(), "key", key, None);
        }
        if let Some(body) = for_node.body() {
            self.body(site, &mut env, body.syntax());
        }
        Some(())
    }

    fn virtual_grid(
        &mut self,
        site: Site,
        for_node: &ast::ForNode,
        directive: &ast::DirectiveAttachment,
    ) -> Option<bool> {
        let options: BTreeSet<_> = directive
            .payload()?
            .virtual_options()
            .filter_map(|option| option.key().map(|name| key(&name)))
            .collect();
        let has = |name: &str| options.contains(name);
        let grid_options = [
            "row_extent",
            "col_extent",
            "cols",
            "frozen_rows",
            "frozen_cols",
        ]
        .into_iter()
        .any(has);
        let viewport = for_node
            .syntax()
            .parent()
            .and_then(SyntaxNode::parent)
            .and_then(|node| ast::Node::cast(node.clone()));
        let grid = if let Some(viewport) =
            viewport.filter(|node| node.name().is_some_and(|tag| name(&tag) == "scroll_view"))
        {
            let axis = viewport
                .actuals()
                .into_iter()
                .flat_map(|actuals| actuals.arguments().collect::<Vec<_>>())
                .find(|arg| arg.key().is_some_and(|name| key(&name) == "axis"));
            match axis.and_then(|arg| arg.expression().or_else(|| arg.binding()?.expression())) {
                Some(ast::Expr::DotEnum(axis)) => {
                    axis.member().is_some_and(|name| name.text() == "both")
                }
                None => false,
                Some(_) => {
                    self.error(
                        site,
                        directive.syntax(),
                        "E307",
                        "a virtual scroll viewport requires a static axis",
                    );
                    return None;
                }
            }
        } else {
            grid_options
        };
        if (grid && (!has("row_extent") || !has("col_extent") || has("extent")))
            || (!grid && grid_options)
        {
            self.error(
                site,
                directive.syntax(),
                "E307",
                "virtual extent and frozen bands must match the viewport axes",
            );
            return None;
        }
        Some(grid)
    }

    fn node(&mut self, site: Site, env: &Env, node: &ast::Node) {
        let Some(path) = node.name() else {
            return;
        };
        let n = name(&path);
        let callee = self.program.resolve(site.module, &n).and_then(|symbol| {
            ast::Component::cast(symbol.node.clone()).map(|comp| (symbol.module, comp))
        });
        let start = node.syntax().range().start;
        let delegated = env
            .wrapped_root
            .filter(|&(root, _)| root == start)
            .map(|(_, controller)| controller);
        let node_properties = if let Some((module, callee)) = &callee {
            self.forwarded_properties(*module, callee, delegated)
        } else {
            let host_part = env
                .wrapped_root
                .is_some_and(|(_, control)| control == RootController::Host)
                && node.parts().next().is_some();
            NodeProperties::for_node(&n, delegated.or(host_part.then_some(RootController::Host)))
        };
        let controller = node_properties.controller;
        let mut generics = if let Some((_, comp)) = &callee {
            comp.type_params()
                .map(|p| p.names().map(|t| t.text().to_owned()).collect::<Vec<_>>())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut callee_env = Env::default();
        if callee.is_some() {
            let Some(subst) = self.explicit_type_arguments(site, env, &path, &generics) else {
                return;
            };
            callee_env.subst = subst;
        }
        let params: BTreeMap<_, _> = callee
            .as_ref()
            .and_then(|(_, comp)| comp.parameters())
            .into_iter()
            .flat_map(|params| {
                params
                    .parameters()
                    .filter(|p| p.mode() != ast::ParamMode::RootProps)
                    .map(|p| (decl_name(p.syntax()), p))
                    .collect::<Vec<_>>()
            })
            .collect();
        let has_root = callee
            .as_ref()
            .is_some_and(|(_, component)| has_root_props(component));
        let mut seen: BTreeMap<String, Expr> = BTreeMap::new();
        if let Some(actuals) = node.actuals() {
            for actual in actuals.arguments() {
                let k = actual.key().map(|k| key(&k)).unwrap_or_else(|| {
                    match n.as_str() {
                        "text" => "text",
                        "rich_text" => "rich_text",
                        "icon" => "icon",
                        "image" => "src",
                        "spacer" => "len",
                        _ => "",
                    }
                    .to_owned()
                });
                if (callee.is_some() && !has_root && !params.contains_key(&k))
                    || (n == "button" && (k == "arg" || k.starts_with("on_")))
                {
                    self.error(
                        site,
                        actual.syntax(),
                        "E408",
                        format!("unknown argument `{k}`"),
                    );
                    continue;
                }
                if seen.contains_key(&k) {
                    let code = if params.contains_key(&k) {
                        "E207"
                    } else {
                        "E_DUPLICATE_PROP"
                    };
                    self.error(
                        site,
                        actual.syntax(),
                        code,
                        format!("duplicate argument `{k}`"),
                    );
                    continue;
                }
                if matches!(
                    n.as_str(),
                    "row" | "col" | "flow" | "grid" | "stack" | "frame"
                ) && k == "src"
                {
                    self.error(
                        site,
                        actual.syntax(),
                        "E205",
                        "use `bg_image` to paint an image on a layout container",
                    );
                    continue;
                }
                let bound_value_port = k == "value" && actual.binding().is_some();
                if actual.key().is_some()
                    && !params.contains_key(&k)
                    && !bound_value_port
                    && !self.validate_property(site, actual.syntax(), node_properties, &k)
                {
                    continue;
                }
                let native = controller
                    .and_then(|control| control.property(&k))
                    .filter(|_| !params.contains_key(&k));
                let expected_asset = (k == "icon").then_some(TY_ASSET_ICON_ID);
                let secret_sink = match (n.as_str(), k.as_str()) {
                    ("text", "text" | "value" | "content") => Some(TY_STRING_ID),
                    ("rich_text", "rich_text" | "text" | "value" | "content") => {
                        Some(TY_RICH_TEXT_ID)
                    }
                    ("TextInput" | "text_input" | "TextArea" | "text_area", "value" | "text") => {
                        Some(TY_STRING_ID)
                    }
                    _ => None,
                };
                let ast_value = actual
                    .expression()
                    .or_else(|| actual.binding().and_then(|b| b.expression()));
                if n == "render_slot" && k == "id" {
                    if actual
                        .binding()
                        .is_some_and(|binding| binding.mode() != Some(ast::BindingMode::Read))
                    {
                        self.error(
                            site,
                            actual.syntax(),
                            "E407",
                            "render_slot id is a read-only property",
                        );
                        continue;
                    }
                    if let Some(value) =
                        ast_value.and_then(|value| self.expr(site, env, value, Some(TY_INT_ID)))
                    {
                        if scalar(&value).is_some_and(|bits| u32::try_from(bits as i64).is_err()) {
                            self.error(
                                site,
                                actual.syntax(),
                                "E205",
                                "render_slot id must fit in u32",
                            );
                        }
                        self.emit_value(site, actual.syntax(), &k, value.clone(), None);
                        seen.insert(k, value);
                    }
                    continue;
                }
                let value = if let Some(param) = params.get(&k)
                    && let Some(decl_ty) = param.type_expr()
                    && let Some((module, _)) = &callee
                {
                    let inner = Site {
                        module: *module,
                        ..site
                    };
                    if let Some(pattern) = InferencePattern::new(
                        self.program,
                        *module,
                        &decl_ty,
                        &generics,
                        &callee_env.subst,
                    ) {
                        self.actual_value(site, env, &actual, ast_value, None)
                            .and_then(|value| {
                                pattern.infer(&self.checked.types, value.ty, &mut callee_env.subst);
                                let expected = self.ty(inner, &decl_ty, &callee_env)?;
                                self.assign_actual(site, &actual, value, expected)
                            })
                    } else {
                        self.ty(inner, &decl_ty, &callee_env).and_then(|expected| {
                            self.actual_value(site, env, &actual, ast_value, Some(expected))
                        })
                    }
                } else if actual
                    .binding()
                    .and_then(|binding| binding.mode())
                    .is_some_and(|mode| mode != ast::BindingMode::Read)
                {
                    self.actual_value(site, env, &actual, ast_value, None)
                } else if let Some(e) = ast_value.clone()
                    && let Some(native) = native.filter(|p| !matches!(p, NativeProperty::Style))
                    && secret_sink.is_none()
                {
                    self.expr(site, env, e, native.hint())
                } else if let Some(e) = ast_value {
                    let expected = if (matches!(
                        n.as_str(),
                        "grid" | "scroll" | "scroll_view" | "scroll-view"
                    ) || callee.is_some())
                        && matches!(k.as_str(), "cols" | "rows")
                    {
                        self.track_list_ty(site, actual.syntax())
                    } else if matches!(&e, ast::Expr::Literal(_)) {
                        secret_sink.or(expected_asset)
                    } else {
                        expected_asset
                    };
                    if actual.key().is_none() || bound_value_port || node_properties.accepts(&k) {
                        self.property(site, env, &k, e, expected, secret_sink.is_none())
                    } else {
                        self.expr(site, env, e, None)
                    }
                } else {
                    self.actual_value(site, env, &actual, None, None)
                };
                let Some(value) = value else {
                    continue;
                };
                if let Some(native) = native
                    && secret_sink.is_none()
                    && !self.validate_native_property(site, actual.syntax(), &k, native, &value)
                {
                    continue;
                }
                if let Some(ty) = secret_sink {
                    let inner = self
                        .checked
                        .types
                        .secret_inner(value.ty)
                        .unwrap_or(value.ty);
                    if self.is_any_nullable(value.ty)
                        || inner != ty && !(ty == TY_RICH_TEXT_ID && inner == TY_STRING_ID)
                    {
                        self.error(
                            site,
                            actual.syntax(),
                            "E205",
                            "text content has an incompatible or nullable type",
                        );
                    }
                } else if !params.contains_key(&k) {
                    self.public(site, actual.syntax(), &value, &k, true);
                }
                if params.contains_key(&k) {
                    self.emit_value(site, actual.syntax(), &k, value.clone(), None);
                } else {
                    self.emit_style_value(site, actual.syntax(), &k, value.clone());
                }
                seen.insert(k, value);
            }
        }
        if n == "host_slot"
            && (seen
                .get("key")
                .and_then(super::expr::text)
                .is_none_or(str::is_empty)
                || seen.contains_key("id"))
        {
            self.error(
                site,
                node.syntax(),
                "E205",
                "host_slot requires a non-empty literal key",
            );
        }
        for (name, param) in &params {
            if param.mode() == ast::ParamMode::Input
                && param.default_value().is_none()
                && !seen.contains_key(name)
            {
                self.error(
                    site,
                    node.syntax(),
                    "E408",
                    format!("missing required parameter `{name}`"),
                );
            }
        }
        let mut inputs = NativeInputs::default();
        for item in node.actuals().iter().flat_map(ast::Actuals::items) {
            match item {
                ast::PropertyArgument::Spread(_) => inputs.spread(&env.root_native_inputs),
                ast::PropertyArgument::Argument(actual) => {
                    if let Some(name) = actual.key().map(|name| key(&name))
                        && !params.contains_key(&name)
                        && let Some(value) = seen.get(&name)
                    {
                        inputs.apply(self, &name, Some(value));
                    }
                }
            }
        }
        let mut attached_component = None;
        if let Some((module, callee)) = callee {
            if let Some(body) = node.body() {
                self.body_native_inputs(&mut inputs, body.syntax(), &[]);
            }
            generics.retain(|t| !callee_env.subst.contains_key(t));
            if generics.is_empty() {
                if let Some(owner) = self.component(
                    Site { module, ..site },
                    &callee,
                    callee_env.subst,
                    delegated,
                    if has_root {
                        inputs.clone()
                    } else {
                        NativeInputs::default()
                    },
                ) {
                    attached_component = Some(owner);
                    if let Some(&(width, height)) = self.secret_layout_requirements.get(&owner) {
                        let (parent_w, parent_h) = env.parent_axes;
                        self.require_secret_axes(
                            site,
                            node.syntax(),
                            (
                                if width { parent_w } else { Axis::Extrinsic },
                                if height { parent_h } else { Axis::Extrinsic },
                            ),
                        );
                    }
                    self.checked
                        .component_calls
                        .insert((site.owner, start), owner);
                }
            } else {
                self.error(
                    site,
                    node.syntax(),
                    "E201",
                    format!(
                        "cannot infer component type arguments {}",
                        generics.join(", ")
                    ),
                );
            }
        }
        let single_line_input = matches!(n.as_str(), "TextInput" | "text_input");
        let input = single_line_input || matches!(n.as_str(), "TextArea" | "text_area");
        let secret_sink_node = match n.as_str() {
            "text" => Some("text"),
            "rich_text" => Some("rich_text"),
            "TextInput" | "text_input" => Some("text_input"),
            "TextArea" | "text_area" => Some("text_area"),
            _ => None,
        };
        let text_secret = (input || matches!(n.as_str(), "text" | "rich_text"))
            && seen.iter().any(|(n, v)| {
                matches!(n.as_str(), "text" | "rich_text" | "value" | "content")
                    && self.checked.types.taint(v.ty) == Taint::OuterSecret
            });
        let (parent_w, parent_h) = env.parent_axes;
        let axis = |key, parent| {
            seen.get(key)
                .or_else(|| seen.get("size"))
                .map_or(Axis::Intrinsic, |value| extrinsic(value, parent))
        };
        let (width, height) = (axis("w", parent_w), axis("h", parent_h));
        let wrapped = env.secret_host_root.filter(|(root, _)| *root == start);
        let one_line = match seen.get("max_lines") {
            Some(max_lines) if max_lines.ty != TY_NULL_LITERAL => scalar(max_lines) == Some(1),
            _ => {
                single_line_input
                    || wrapped.is_some_and(|(_, single_line)| single_line)
                    || seen.get("truncate").and_then(scalar) == Some(1)
            }
        };
        if text_secret || wrapped.is_some() {
            let height = if one_line { Axis::Extrinsic } else { height };
            if self.require_secret_axes(site, node.syntax(), (width, height)) {
                self.checked.secret_hosts.insert((site.owner, start));
            }
        }
        let directives = super::structure::node_directives(node);
        if let Some(anchor) = directives
            .iter()
            .find(|directive| directive.builtin() == Some(fret_syntax::BuiltinDirective::AnchorTo))
            && !directives
                .iter()
                .any(|directive| directive.builtin() == Some(fret_syntax::BuiltinDirective::Portal))
        {
            self.error(
                site,
                anchor.syntax(),
                "E310",
                "@anchor_to requires @portal on the same node",
            );
        }
        for directive in node.directives() {
            self.directive(site, env, &directive);
        }
        if let Some(body) = node.body() {
            let mut events = BTreeSet::new();
            for handler in body.syntax().children().filter_map(ast::On::cast) {
                if let Some(event) = handler.event().and_then(|event| event.identifier())
                    && !events.insert(event.text().to_owned())
                {
                    self.error(
                        site,
                        handler.syntax(),
                        "E207",
                        format!("duplicate event handler `{}`", event.text()),
                    );
                }
            }
            let mut env = env.clone();
            env.node_properties = Some(node_properties);
            env.secret_sink_node = secret_sink_node;
            env.native_events = NativeEvents::default();
            env.attached_component = attached_component.map(|owner| (owner, env.parent_axes));
            env.parent_axes = if let Some((owner, parent)) = env.attached_component {
                self.slot_parent_axes(owner, String::new(), parent)
            } else if seen.get("display").and_then(scalar) == Some(blake3_64(b"contents")) {
                env.parent_axes
            } else {
                child_axes(&n, &seen, (width, height))
            };
            let native = controller.filter(|_| attached_component.is_none() && !events.is_empty());
            let mut handlers = Vec::new();
            let first = self.checked.bindings.len();
            self.body_with_handlers(site, &mut env, body.syntax(), native.map(|_| &mut handlers));
            if !text_secret
                && wrapped.is_none()
                && secret_sink_node.is_some()
                && self.checked.bindings[first..].iter().any(|binding| {
                    binding.owner == site.owner
                        && matches!(
                            binding.name.as_str(),
                            "text" | "rich_text" | "value" | "content"
                        )
                        && self
                            .checked
                            .dags
                            .get(binding.dag as usize)
                            .is_some_and(|dag| {
                                self.checked.types.taint(dag.root.ty) == Taint::OuterSecret
                            })
                })
            {
                let height = if one_line { Axis::Extrinsic } else { height };
                if self.require_secret_axes(site, node.syntax(), (width, height)) {
                    self.checked.secret_hosts.insert((site.owner, start));
                }
            }
            self.body_native_inputs(&mut inputs, body.syntax(), &self.checked.bindings[first..]);
            if let Some(controller) = native {
                let events = self.native_events(site.owner, controller, &inputs, body.syntax());
                for (handler, mut env) in handlers {
                    env.native_events = events;
                    self.on(site, &env, &handler);
                }
            }
        }
        if !inputs.is_empty() {
            self.native_node_inputs.insert((site.owner, start), inputs);
        }
    }

    fn body_native_inputs(
        &self,
        inputs: &mut NativeInputs,
        body: &SyntaxNode,
        bindings: &[ValueBinding],
    ) {
        for property in body.children().filter_map(ast::Property::cast) {
            if let Some(name) = property.key() {
                let start = property.syntax().range().start;
                let value = bindings
                    .iter()
                    .find(|binding| binding.span == start)
                    .and_then(|binding| self.checked.dags.get(binding.dag as usize))
                    .map(|dag| &dag.root);
                inputs.apply(self, &key(&name), value);
            }
        }
        for block in body.children().filter_map(ast::WhenBlock::cast) {
            self.body_native_inputs(inputs, block.syntax(), &[]);
        }
    }

    fn forwarded_properties(
        &self,
        mut module: usize,
        component: &ast::Component,
        mut controller: Option<RootController>,
    ) -> NodeProperties {
        let mut component = component.clone();
        while let Some(root) = self
            .checked
            .structure
            .verified_roots
            .get(&(module, component.syntax().range().start))
        {
            controller = RootController::declared(&component).or(controller);
            let Some(tag) = root.name().map(|n| name(&n)) else {
                break;
            };
            let Some((origin, callee)) = self.program.resolve(module, &tag).and_then(|symbol| {
                Some((symbol.module, ast::Component::cast(symbol.node.clone())?))
            }) else {
                return NodeProperties::for_node(&tag, controller);
            };
            (module, component) = (origin, callee);
        }
        NodeProperties::STYLES
    }

    fn validate_property(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        properties: NodeProperties,
        name: &str,
    ) -> bool {
        if properties.closed && !properties.accepts(name) {
            self.error(
                site,
                node,
                "E205",
                format!("unknown built-in property `{name}`"),
            );
            return false;
        }
        true
    }

    fn require_secret_axes(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        (width, height): Axes,
    ) -> bool {
        if width == Axis::Intrinsic || height == Axis::Intrinsic {
            self.error(site, node, "E501", "secret text requires an extrinsic width and an extrinsic height or single-line truncation");
            return false;
        }
        if width == Axis::Parent || height == Axis::Parent {
            let required = self
                .secret_layout_requirements
                .entry(site.owner)
                .or_default();
            required.0 |= width == Axis::Parent;
            required.1 |= height == Axis::Parent;
        }
        true
    }

    fn actual_value(
        &mut self,
        site: Site,
        env: &Env,
        actual: &ast::Actual,
        ast_value: Option<ast::Expr>,
        expected: Option<Ty>,
    ) -> Option<Expr> {
        if let Some(binding) = actual.binding() {
            if binding.mode() == Some(ast::BindingMode::Forward) {
                let root = self.forward(site, env, ast_value?, expected)?;
                return match expected {
                    Some(ty) => self.assign_actual(site, actual, root, ty),
                    None => Some(root),
                };
            }
            if let Some(place) = binding.writable() {
                let value = self.place(site, env, &place)?;
                return match expected {
                    Some(ty) => self.assign_actual(site, actual, value, ty),
                    None => Some(value),
                };
            }
        }
        self.expr(site, env, ast_value?, expected)
    }

    fn assign_actual(
        &mut self,
        site: Site,
        actual: &ast::Actual,
        value: Expr,
        ty: Ty,
    ) -> Option<Expr> {
        if actual
            .binding()
            .is_some_and(|binding| binding.mode() == Some(ast::BindingMode::Write))
            && !self.exact_channel_type(site, actual.syntax(), value.ty, ty)
        {
            return None;
        }
        self.assign(site, actual.syntax(), value, ty)
    }

    fn exact_channel_type(
        &mut self,
        site: Site,
        node: &SyntaxNode,
        actual: Ty,
        expected: Ty,
    ) -> bool {
        if actual == expected {
            return true;
        }
        let code = if self.checked.types.taint(actual) != self.checked.types.taint(expected) {
            "E501"
        } else {
            "E407"
        };
        self.error(
            site,
            node,
            code,
            "a writable channel must match the exact declared type",
        );
        false
    }

    fn track_list_ty(&mut self, site: Site, node: &SyntaxNode) -> Option<Ty> {
        let result = self.checked.types.list(TY_TRACK_SIZE_ID);
        self.type_result(result, site, node)
    }

    fn property(
        &mut self,
        site: Site,
        env: &Env,
        key: &str,
        e: ast::Expr,
        expected: Option<Ty>,
        restrict: bool,
    ) -> Option<Expr> {
        if key != "skin" {
            return self.property_expr(site, env, key, e, expected, restrict);
        }
        let mut e = e;
        while let ast::Expr::Group(group) = &e {
            e = group.expression()?;
        }
        let syntax = e.syntax().clone();
        if let ast::Expr::List(list) = e {
            let mut values = Vec::new();
            let mut variants = 1u64;
            for item in list.items() {
                let ast::ListItem::Value(e) = item else {
                    self.error(
                        site,
                        &syntax,
                        "E416",
                        "skin lists cannot spread dynamic values",
                    );
                    return None;
                };
                let (value, cases) = self.skin_choice(site, env, e)?;
                variants = variants.saturating_mul(u64::from(cases));
                values.push(value);
            }
            self.skin_variant_budget(site, &syntax, variants)?;
            let ty = self.checked.types.tuple(values.iter().map(|choice| {
                if choice.ty == TY_NULL_LITERAL {
                    types::nullable(TY_U64_ID)
                } else {
                    choice.ty
                }
            }));
            let ty = self.type_result(ty, site, &syntax)?;
            return self.slotted(site, &syntax, ty, values);
        }
        self.skin_choice(site, env, e).map(|(value, _)| value)
    }

    fn place(&mut self, site: Site, env: &Env, place: &ast::Writable) -> Option<Expr> {
        let n = place.root().map(|n| name(&n))?;
        let mut value = if let Some(local) = env.locals.get(&n) {
            if !local.writable {
                self.error(site, place.syntax(), "E407", format!("`{n}` is read-only"));
                return None;
            }
            local.value.clone()
        } else if let Some(symbol) = self.program.resolve(site.module, &n) {
            let (module, node) = (symbol.module, symbol.node.clone());
            if node.kind() != K::State
                && !ast::Extern::cast(node.clone()).is_some_and(|e| !e.is_readonly())
            {
                self.error(site, place.syntax(), "E407", format!("`{n}` is read-only"));
                return None;
            }
            self.global(site, module, &node)?
        } else {
            self.error(
                site,
                place.syntax(),
                "E407",
                format!("unknown writable place `{n}`"),
            );
            return None;
        };
        for projection in place.projections() {
            match projection {
                ast::PlaceProjection::Field(field) => {
                    for member in field.member()?.text().split('.') {
                        value = self.project(site, field.syntax(), value, member, false)?;
                    }
                }
                ast::PlaceProjection::Index(index) => {
                    let i = self.expr(site, env, index.index()?, None)?;
                    if !self.public(site, index.syntax(), &value, "a list place", false)
                        || !self.public(site, index.syntax(), &i, "a writable list index", true)
                    {
                        return None;
                    }
                    let Some(ty) = self
                        .checked
                        .types
                        .list_elem(value.ty)
                        .filter(|_| !optional(value.ty))
                    else {
                        self.error(
                            site,
                            index.syntax(),
                            "E205",
                            "indexing a writable place requires a non-null list",
                        );
                        return None;
                    };
                    if !matches!(i.ty, TY_INT_ID | TY_U64_ID) {
                        self.error(
                            site,
                            index.syntax(),
                            "E205",
                            "a writable list index must be Int or u64",
                        );
                        return None;
                    }
                    value = Expr {
                        ty,
                        kind: ExprKind::Index {
                            receiver: Box::new(value),
                            index: Box::new(i),
                            optional: false,
                        },
                    };
                }
            }
        }
        Some(value)
    }

    fn forward(
        &mut self,
        site: Site,
        env: &Env,
        ast: ast::Expr,
        expected: Option<Ty>,
    ) -> Option<Expr> {
        if let ast::Expr::Group(group) = ast {
            return self.forward(site, env, group.expression()?, expected);
        }
        if let ast::Expr::Binary(b) = &ast
            && b.operator().is_some_and(|op| op.kind() == K::Coalesce)
        {
            let mut parts = b.operands();
            let lhs = parts.next()?;
            if let Some(root) = structure::place_name(lhs.clone())
                && let Some(channel) = env
                    .locals
                    .get(&root)
                    .filter(|local| local.writable)
                    .and_then(|local| local.channel)
            {
                let yes = self.forward_place(site, env, lhs, root, expected)?;
                let no = self.forward(site, env, parts.next()?, Some(yes.ty))?;
                return self.merge(
                    site,
                    ast.syntax(),
                    load(TY_BOOL_ID, OP_IS_PROVIDED, channel, 0),
                    yes,
                    no,
                );
            }
        }
        if let Some(root) = structure::place_name(ast.clone()) {
            let writable = env.locals.get(&root).map_or_else(
                || {
                    self.program
                        .resolve(site.module, &root)
                        .is_some_and(|symbol| {
                            symbol.node.kind() == K::State
                                || ast::Extern::cast(symbol.node.clone())
                                    .is_some_and(|external| !external.is_readonly())
                        })
                },
                |local| local.writable,
            );
            if writable {
                return self.forward_place(site, env, ast, root, expected);
            }
        }
        self.expr(site, env, ast, expected)
    }

    fn forward_place(
        &mut self,
        site: Site,
        env: &Env,
        ast: ast::Expr,
        root: String,
        expected: Option<Ty>,
    ) -> Option<Expr> {
        let mut env = env.clone();
        env.provided.insert(root);
        let node = ast.syntax().clone();
        let value = self.expr(site, &env, ast, None)?;
        if let Some(ty) = expected
            && !self.exact_channel_type(site, &node, value.ty, ty)
        {
            return None;
        }
        Some(value)
    }

    fn provide(&mut self, site: Site, env: &Env, provide: &ast::Provide) -> Option<()> {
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

    fn consume(&mut self, site: Site, env: &mut Env, consume: &ast::Consume) -> Option<()> {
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

    fn emit_action(&mut self, site: Site, env: &Env, emit: &ast::EmitOp) -> Option<()> {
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

    fn on(&mut self, site: Site, env: &Env, on: &ast::On) {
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

    fn slot_body(&mut self, site: Site, env: &Env, node: &SyntaxNode) {
        let mut env = env.clone();
        if let Some(slot) = ast::Slot::cast(node.clone()) {
            let slot_name = slot.key().map(|k| key(&k)).unwrap_or_default();
            let mut parameters = Vec::new();
            for arg in slot.arguments().iter().flat_map(ast::SlotArgs::arguments) {
                let label = arg
                    .key()
                    .map(|k| key(&k))
                    .or_else(|| arg.parameter().map(|n| name(&n)));
                if label
                    .as_deref()
                    .is_none_or(|key| matches!(key, "anchor" | "handle" | "part"))
                {
                    continue;
                }
                if let Some(e) = arg.expression()
                    && let Some(value) = self.expr(site, &env, e, None)
                {
                    let field = u16::try_from(parameters.len()).ok();
                    parameters.push((label, value.ty));
                    self.emit_value(site, arg.syntax(), "slot", value, field);
                }
            }
            let key = (site.owner, slot_name);
            let (w, h) = env.parent_axes;
            if let Some(previous) = self.slots.get_mut(&key) {
                previous.axes = (previous.axes.0.min(w), previous.axes.1.min(h));
                if previous.fields != parameters {
                    self.error(
                        site,
                        slot.syntax(),
                        "E410",
                        "same-name slot branches must use identical parameter types",
                    );
                }
            } else {
                self.slots.insert(
                    key,
                    SlotSignature {
                        fields: parameters,
                        axes: (w, h),
                    },
                );
            }
        }
        if let Some(fill) = ast::FillSlot::cast(node.clone())
            && let Some((component, parent)) = env.attached_component
        {
            let name = fill.name().map(|n| key(&n)).unwrap_or_default();
            env.parent_axes = self.slot_parent_axes(component, name.clone(), parent);
            let fields = self
                .slots
                .get(&(component, name))
                .map(|slot| slot.fields.clone())
                .unwrap_or_default();
            for (position, bind) in fill.arguments().filter(|a| !a.is_relay()).enumerate() {
                let Some((field, ty)) = port_argument(&fields, bind.key(), position) else {
                    self.error(site, bind.syntax(), "E410", "unknown slot payload field");
                    continue;
                };
                if let Some(slot) =
                    self.bind_port_argument(site, &mut env, bind.syntax(), bind.binder(), ty)
                    && let Ok(field) = u16::try_from(field)
                {
                    self.checked
                        .fill_arguments
                        .insert((site.owner, bind.syntax().range().start), (field, slot));
                }
            }
        }
        self.body(site, &mut env, node);
    }

    fn slot_parent_axes(&self, owner: u16, name: String, (parent_w, parent_h): Axes) -> Axes {
        let Some(slot) = self.slots.get(&(owner, name)) else {
            return (Axis::Intrinsic, Axis::Intrinsic);
        };
        let resolve = |axis, parent| if axis == Axis::Parent { parent } else { axis };
        (
            resolve(slot.axes.0, parent_w),
            resolve(slot.axes.1, parent_h),
        )
    }

    fn bind_port_argument(
        &mut self,
        site: Site,
        env: &mut Env,
        node: &SyntaxNode,
        bind: Option<ast::LocalBind>,
        ty: Ty,
    ) -> Option<u16> {
        let name = bind?.identifier()?;
        let slot = self.alloc_slot(site, node, OP_LOAD_PARAM)?;
        env.bind(name.text().to_owned(), load(ty, OP_LOAD_PARAM, slot, 0));
        Some(slot)
    }

    fn skin_spread(&mut self, site: Site, env: &Env, spread: &ast::SkinSpread) {
        let Some((module, skin)) = spread
            .name()
            .and_then(|symbol| self.program.resolve(site.module, &name(&symbol)))
            .and_then(|symbol| Some((symbol.module, ast::Skin::cast(symbol.node.clone())?)))
        else {
            self.error(
                site,
                spread.syntax(),
                "E416",
                "skin spread must resolve to a skin declaration",
            );
            return;
        };
        if let Some(id) = self.skin_id(site, spread.syntax(), module, skin.syntax())
            && let Some(arguments) = self.skin_arguments(
                site,
                env,
                spread.syntax(),
                (module, &skin),
                spread.arguments(),
            )
        {
            self.checked
                .skin_spreads
                .insert((site.owner, spread.syntax().range().start), id);
            for (index, arg, _, value) in arguments {
                if value.preorder().any(|expr| matches!(expr.kind, ExprKind::Load { opcode, .. } if opcode != OP_LOAD_PARAM)) {
                    self.error(site, arg.syntax(), "E416", "skin spreads accept only parameters and discrete constant values");
                } else {
                    self.emit_value(site, arg.syntax(), "skin_spread", value, Some(index));
                }
            }
        }
    }

    fn directive(
        &mut self,
        site: Site,
        env: &Env,
        directive: &ast::DirectiveAttachment,
    ) -> Option<()> {
        let payload = directive.payload()?;
        let d = directive.key().map(|k| key(&k)).unwrap_or_default();
        if d == "shortcut" {
            return self.shortcut(site, env, directive, payload.arguments());
        }
        let mut layout = Vec::new();
        for (ordinal, a) in payload.arguments().enumerate() {
            let k = a.key().map(|k| key(&k)).unwrap_or_default();
            let ast = a.value()?;
            let needs_handle = matches!(
                (d.as_str(), k.as_str()),
                ("portal", "to") | ("anchor_to" | "attach_to", "target")
            ) || matches!(d.as_str(), "visual_from" | "anchor_to" | "attach_to")
                && ordinal == 0;
            let focus_link = d == "focus" && matches!(k.as_str(), "up" | "down" | "left" | "right");
            if needs_handle && !matches!(&ast, ast::Expr::Handle(_))
                || focus_link && !matches!(&ast, ast::Expr::Handle(_) | ast::Expr::DotEnum(_))
            {
                self.error(
                    site,
                    a.syntax(),
                    if matches!(d.as_str(), "portal" | "anchor_to") {
                        "E310"
                    } else {
                        "E205"
                    },
                    "directive requires a lexical NodeRef",
                );
                continue;
            }
            let value = match (d.as_str(), k.as_str()) {
                ("input_seat", "" | "seat") => match ast {
                    ast::Expr::DotEnum(role) if role.arguments().next().is_none() => {
                        Some(string_expr(role.member()?.text().to_owned()))
                    }
                    _ => {
                        self.error(
                            site,
                            a.syntax(),
                            "E205",
                            "input_seat requires a named seat role",
                        );
                        None
                    }
                },
                ("focus", "request") => self
                    .expr(site, env, ast, Some(TY_INT_ID))
                    .filter(|value| self.public(site, a.syntax(), value, "focus request", false)),
                ("animation", "restart") => {
                    let value = self.expr(site, env, ast, None)?;
                    if !self.public(site, a.syntax(), &value, "animation restart", false) {
                        return None;
                    }
                    let ty = base(value.ty);
                    let discrete = matches!(ty, TY_BOOL_ID | TY_INT_ID | TY_U64_ID | TY_STRING_ID)
                        || self
                            .checked
                            .types
                            .get(ty)
                            .is_some_and(|ty| ty.kind == NominalTypeKind::Enum);
                    if !discrete {
                        self.error(
                            site,
                            a.syntax(),
                            "E205",
                            "animation restart requires a discrete value",
                        );
                        None
                    } else {
                        Some(value)
                    }
                }
                ("animation" | "transition", "curve")
                    if matches!(&ast, ast::Expr::DotEnum(curve)
                        if curve.arguments().next().is_none()
                            && curve.member().is_some_and(|name| matches!(name.text(), "steps" | "spring" | "cubic_bezier"))) =>
                {
                    self.error(
                        site,
                        a.syntax(),
                        "E205",
                        "this timing curve requires arguments",
                    );
                    None
                }
                ("container", "axis") => {
                    self.expr(site, env, ast, Some(TY_U64_ID)).filter(|value| {
                        self.validate_native_property(
                            site,
                            a.syntax(),
                            "axis",
                            NativeProperty::Keyword(&["inline", "block", "both"]),
                            value,
                        ) && self.public(site, a.syntax(), value, "container axis", true)
                    })
                }
                ("animation", "direction") => {
                    self.expr(site, env, ast, Some(TY_U64_ID)).filter(|value| {
                        self.validate_native_property(
                            site,
                            a.syntax(),
                            "direction",
                            NativeProperty::Keyword(&[
                                "normal",
                                "reverse",
                                "alternate",
                                "alternate_reverse",
                            ]),
                            value,
                        ) && self.public(site, a.syntax(), value, "animation direction", true)
                    })
                }
                ("animation", "fill") => {
                    self.expr(site, env, ast, Some(TY_U64_ID)).filter(|value| {
                        self.validate_native_property(
                            site,
                            a.syntax(),
                            "fill",
                            NativeProperty::Keyword(&["none", "forwards", "backwards", "both"]),
                            value,
                        ) && self.public(site, a.syntax(), value, "animation fill", true)
                    })
                }
                _ => self.property(site, env, &k, ast, None, true),
            };
            if let Some(v) = value {
                if d == "material" {
                    if k == "params" {
                        layout.push(("params".to_owned(), v.ty));
                    } else if k.is_empty()
                        && let Some(name) = super::expr::text(&v)
                    {
                        layout.push((name.to_owned(), TY_STRING_ID));
                    }
                }
                self.emit_value(site, a.syntax(), &format!("@{d}:{k}"), v, None);
            }
        }
        if d == "material"
            && let Some((name, _)) = layout.iter().find(|(n, _)| n != "params")
        {
            let params = layout
                .iter()
                .find_map(|(n, ty)| (n == "params").then_some(*ty));
            let size = if let Some(ty) = params {
                wire_layout(&self.checked.types, ty, 0)
                    .and_then(|(n, _)| n.checked_next_multiple_of(16))
                    .unwrap_or(u32::MAX)
            } else {
                0
            };
            if size > MAX_MATERIAL_PARAM_BYTES {
                self.error(
                    site,
                    directive.syntax(),
                    "E613",
                    "material reflection exceeds 64 bytes",
                );
            } else {
                self.checked.bus.materials.insert(
                    name.clone(),
                    MaterialParamLayout {
                        material_name_hash: 0,
                        param_schema_hash: params.map_or(0, |t| self.checked.types.abi_hash(t)),
                        byte_size: size,
                        flags: 0,
                    },
                );
            }
        }
        for option in payload.virtual_options() {
            let k = option.key().map(|k| key(&k)).unwrap_or_default();
            if let Some(e) = option.value() {
                let v = if k == "when" {
                    self.condition(site, env, e)
                } else {
                    let expected = match k.as_str() {
                        "rows" | "cols" | "capacity" | "overscan" | "frozen_rows"
                        | "frozen_cols" => Some(TY_INT_ID),
                        "extent" | "row_extent" | "col_extent" => Some(TY_LENGTH_ID),
                        "fill" if d == "animation" => Some(TY_U64_ID),
                        _ => property_type(&k),
                    };
                    self.property(site, env, &k, e, expected, true)
                };
                if let Some(v) = v.map(tokens::fold) {
                    if matches!(
                        k.as_str(),
                        "rows" | "cols" | "capacity" | "overscan" | "frozen_rows" | "frozen_cols"
                    ) && scalar(&v).is_none_or(|bits| {
                        (bits as i64)
                            < i64::from(matches!(k.as_str(), "rows" | "cols" | "capacity"))
                    }) {
                        self.error(
                            site,
                            option.syntax(),
                            "E205",
                            "virtual window budgets require a static integer in range",
                        );
                        continue;
                    }
                    if matches!(k.as_str(), "extent" | "row_extent" | "col_extent")
                        && (v.ty != TY_LENGTH_ID
                            || scalar(&v).is_none_or(|bits| {
                                let (unit, size) = super::expr::length_parts(bits);
                                let size = f32::from_bits(size);
                                unit == super::expr::LENGTH_PERCENT
                                    || !size.is_finite()
                                    || size <= 0.0
                            }))
                    {
                        self.error(
                            site,
                            option.syntax(),
                            "E205",
                            "virtual extent requires a static positive non-percent length",
                        );
                        continue;
                    }
                    self.emit_value(site, option.syntax(), &format!("@{d}:{k}"), v, None);
                }
            }
        }
        Some(())
    }

    fn shortcut(
        &mut self,
        site: Site,
        env: &Env,
        directive: &ast::DirectiveAttachment,
        mut args: impl Iterator<Item = ast::Arg>,
    ) -> Option<()> {
        let chord = args.next()?;
        let chord = self.expr(site, env, chord.value()?, Some(TY_STRING_ID))?;
        let target = args.next()?;
        let expr = target.value()?;
        let (name, values) = match expr {
            ast::Expr::Name(path) => (name(&path.name()?), Vec::new()),
            ast::Expr::Call(call) => (name(&call.name()?), call.arguments().collect::<Vec<_>>()),
            _ => {
                self.error(site, target.syntax(), "E205", "shortcut requires an action");
                return None;
            }
        };
        let Some((module, action)) = self
            .program
            .resolve(site.module, &name)
            .and_then(|symbol| Some((symbol.module, ast::Action::cast(symbol.node.clone())?)))
        else {
            self.error(
                site,
                target.syntax(),
                "E202",
                "shortcut action is undeclared",
            );
            return None;
        };
        let fields =
            self.payload_arguments(Site { module, ..site }, &Env::default(), action.payload())?;
        let host = action
            .host_name()
            .and_then(string)
            .unwrap_or_else(|| decl_name(action.syntax()));
        let syntax = directive.syntax();
        self.emit_value(site, syntax, "chord", chord, None);
        self.emit_value(site, syntax, "action", string_expr(host), None);
        let mut written = BTreeSet::new();
        for (ordinal, arg) in values.into_iter().enumerate() {
            let Some((index, ty)) = port_argument(&fields, arg.key(), ordinal)
                .filter(|(index, _)| written.insert(*index))
            else {
                self.error(
                    site,
                    arg.syntax(),
                    "E205",
                    "invalid shortcut action argument",
                );
                return None;
            };
            let name = fields.get(index)?.0.as_deref().map_or_else(
                || "positional".to_owned(),
                |name| format!("argument:{name}"),
            );
            let value = self.expr(site, env, arg.value()?, Some(ty))?;
            if self.public(site, arg.syntax(), &value, "shortcut payload", false) {
                self.emit_value(site, syntax, &name, value, None);
            }
        }
        if written.len() != fields.len() {
            self.error(
                site,
                target.syntax(),
                "E205",
                "missing shortcut action arguments",
            );
        }
        for arg in args {
            let name = key(&arg.key()?);
            let ty = match name.as_str() {
                "route" => TY_U64_ID,
                "allow_in_text_input" => TY_BOOL_ID,
                _ => {
                    self.error(site, arg.syntax(), "E205", "unknown shortcut option");
                    continue;
                }
            };
            let value = self.expr(site, env, arg.value()?, Some(ty))?;
            self.emit_value(site, syntax, &name, value, None);
        }
        Some(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Axis {
    Intrinsic,
    // Relative to the component's enclosing axis. Each call checks this
    // requirement, and a surface root gets both axes from the viewport.
    #[default]
    Parent,
    Extrinsic,
}

pub(super) type Axes = (Axis, Axis);

fn has_root_props(component: &ast::Component) -> bool {
    component.parameters().is_some_and(|parameters| {
        parameters
            .parameters()
            .any(|param| param.mode() == ast::ParamMode::RootProps)
    })
}

fn child_axes(tag: &str, values: &BTreeMap<String, Expr>, (w, h): Axes) -> Axes {
    if values.get("wrap").is_some_and(|v| scalar(v) != Some(0)) {
        return match tag {
            "row" => (w, Axis::Intrinsic),
            "col" => (Axis::Intrinsic, h),
            "flow" => match values.get("dir").and_then(scalar) {
                Some(dir) if dir == blake3_64(b"row") => (w, Axis::Intrinsic),
                Some(dir) if dir == blake3_64(b"col") => (Axis::Intrinsic, h),
                _ => (Axis::Intrinsic, Axis::Intrinsic),
            },
            _ => (w, h),
        };
    }
    (w, h)
}

fn extrinsic(value: &Expr, parent: Axis) -> Axis {
    use super::expr::{LENGTH_PERCENT, SIZE_TAG_FR, length_parts};
    use crate::emit::dag::{ARITH_LENGTH_TO_SIZE, ARITH_PCT, SIZE_FR, SIZE_FROM_LENGTH};

    if !matches!(value.ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID) {
        return Axis::Intrinsic;
    }
    match &value.kind {
        ExprKind::Constant(Constant::Bits(bits)) => match length_parts(*bits).0 {
            SIZE_TAG_FR | LENGTH_PERCENT => parent,
            LEN_TAG_PX | LEN_TAG_DP | LEN_TAG_REM | LEN_TAG_VW..=LEN_TAG_VMAX | 7 => {
                Axis::Extrinsic
            }
            _ => Axis::Intrinsic,
        },
        ExprKind::Branch { yes, no, .. } => extrinsic(yes, parent).min(extrinsic(no, parent)),
        ExprKind::Unary {
            opcode: OP_PURE_ARITH,
            mode: ARITH_LENGTH_TO_SIZE,
            value,
        } => extrinsic(value, parent),
        ExprKind::Load {
            opcode: OP_LOAD_TOKEN,
            a: 2..,
            ..
        } if value.ty == TY_LENGTH_ID => Axis::Extrinsic,
        ExprKind::Apply {
            opcode: OP_CONSTRUCT_SIZE,
            mode: SIZE_FROM_LENGTH,
            args,
        } if let [length] = args.as_slice() => extrinsic(length, parent),
        ExprKind::Apply {
            opcode: OP_CONSTRUCT_SIZE,
            mode: SIZE_FR,
            args,
        } if args.len() == 1 => parent,
        ExprKind::Apply {
            opcode: OP_PURE_ARITH,
            mode: ARITH_PCT,
            ..
        } => parent,
        ExprKind::Apply {
            opcode: OP_CONSTRUCT_SIZE | OP_PURE_CLAMP,
            args,
            ..
        } if let [min, preferred, max] = args.as_slice() => {
            let max = if max.ty == TY_SIZE_SPEC_ID
                && scalar(max).is_some_and(|v| length_parts(v).0 == 8)
            {
                Axis::Extrinsic
            } else {
                extrinsic(max, parent)
            };
            extrinsic(min, parent)
                .min(extrinsic(preferred, parent))
                .min(max)
        }
        ExprKind::Binary {
            opcode: OP_PURE_ARITH,
            left,
            right,
            ..
        } if value.ty == TY_LENGTH_ID => [left.as_ref(), right.as_ref()]
            .into_iter()
            .filter(|arg| arg.ty == TY_LENGTH_ID)
            .map(|arg| extrinsic(arg, parent))
            .min()
            .unwrap_or(parent),
        _ if value.ty == TY_LENGTH_ID => parent,
        _ => Axis::Intrinsic,
    }
}

fn port_argument(
    fields: &PortArguments,
    label: Option<ast::SurfaceKey>,
    position: usize,
) -> Option<(usize, Ty)> {
    if let Some(label) = label {
        let label = key(&label);
        let (index, (_, ty)) = fields
            .iter()
            .enumerate()
            .find(|(_, (name, _))| name.as_ref() == Some(&label))?;
        Some((index, *ty))
    } else {
        fields.get(position).map(|(_, ty)| (position, *ty))
    }
}

fn wire_layout(types: &Types, ty: Ty, depth: usize) -> Option<(u32, u16)> {
    if depth > 128 {
        return None;
    }
    if optional(ty) {
        let (size, align) = wire_layout(types, base(ty), depth + 1)?;
        return Some((size.checked_add(u32::from(align))?, align));
    }
    if let Some(inner) = types.secret_inner(ty) {
        return wire_layout(types, inner, depth + 1);
    }
    if let Some(nominal) = types.get(ty) {
        if nominal.kind == NominalTypeKind::List || nominal.adapter {
            return Some((16, 8));
        }
        let mut size = 0u32;
        let mut align = 1u16;
        for (_, ty) in &nominal.members {
            let (child_size, child_align) = wire_layout(types, *ty, depth + 1)?;
            align = align.max(child_align);
            size = if nominal.kind == NominalTypeKind::Enum {
                size.max(child_size)
            } else {
                size.checked_next_multiple_of(u32::from(child_align))?
                    .checked_add(child_size)?
            };
        }
        if nominal.kind == NominalTypeKind::Enum {
            align = align.max(2);
            size = size
                .checked_next_multiple_of(u32::from(align))?
                .checked_add(u32::from(align))?;
        }
        return Some((size.checked_next_multiple_of(u32::from(align))?, align));
    }
    Some(match ty {
        TY_BOOL_ID => (1, 1),
        TY_COLOR_ID => (16, 4),
        TY_STRING_ID | TY_RICH_SPAN_ID | TY_RICH_TEXT_ID => (16, 8),
        TY_ASSET_ICON_ID | TY_ASSET_IMAGE_ID | TY_ASSET_CUE_ID | TY_ASSET_FONT_ID
        | TY_ASSET_CURSOR_ID => (16, 1),
        _ => (8, 8),
    })
}
