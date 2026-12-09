//! Exports linked declaration identities and checked expressions without source files.

use super::*;

impl CompiledModule {
    /// Extracts executable records and a separately owned map to authoring sites.
    pub fn compiled_ir(&self) -> Result<(CompiledIr, DebugMap), FretbError> {
        if self.portable_expressions {
            return Err(FretbError::Unsupported);
        }
        let names = self.portable_template_names();
        let mut map = DebugMap {
            locations: Vec::new(),
        };
        let paths = self.portable_local_paths()?;
        let mut export = Export {
            program: self,
            names: &names,
            paths: &paths,
            debug: &mut map,
        };
        let declarations = export.declarations()?;
        let ir = CompiledIr { declarations };
        ir.verify(self.custom_tags(), &SandboxPolicy::trusted())?;
        Ok((ir, map))
    }

    fn portable_template_names(&self) -> BTreeMap<usize, SmolStr> {
        self.source
            .declarations
            .iter()
            .enumerate()
            .filter(|(_, node)| node.tag == "template")
            .map(|(index, node)| {
                let name = self
                    .entry_template_spellings
                    .get(&index)
                    .cloned()
                    .unwrap_or_else(|| {
                        let name = node.name().unwrap_or_default();
                        if name.starts_with(crate::lowering::types::SPECIALIZED_TEMPLATE) {
                            name.into()
                        } else {
                            smol_str::format_smolstr!("{INTERNAL_TEMPLATE}{index}")
                        }
                    });
                (index, name)
            })
            .collect()
    }

    fn portable_local_paths(&self) -> Result<BTreeMap<String, SmolStr>, FretbError> {
        let mut paths = BTreeMap::new();
        let mut used = self.externs.keys().cloned().collect::<BTreeSet<_>>();
        for (index, node) in self.source.declarations.iter().enumerate() {
            if !matches!(node.tag.as_str(), "state" | "computed") {
                continue;
            }
            let name = self.source.qualified(node).map_err(invalid)?.into_owned();
            let mut key = SmolStr::new(&name);
            if crate::expr::resolve_path_access(&name, |_| None).is_err() || used.contains(&key) {
                key = smol_str::format_smolstr!("__fretb_local_{index}");
                while used.contains(&key) || self.local.contains(&key) {
                    key = smol_str::format_smolstr!("_{key}");
                }
            }
            used.insert(key.clone());
            paths.insert(name, key);
        }
        Ok(paths)
    }
}

struct Export<'a> {
    program: &'a CompiledModule,
    names: &'a BTreeMap<usize, SmolStr>,
    paths: &'a BTreeMap<String, SmolStr>,
    debug: &'a mut DebugMap,
}

impl Export<'_> {
    fn declarations(&mut self) -> Result<Vec<ExecutableNode>, FretbError> {
        let source = &self.program.source;
        let mut host_names = BTreeSet::new();
        let mut nominals = BTreeSet::new();
        let mut declarations = Vec::new();
        for (index, node) in source.declarations.iter().enumerate() {
            let name = match node.tag.as_str() {
                "import" => continue,
                "extern" | "action" => {
                    if !host_names.insert((node.tag.as_str(), node.name().map_err(invalid)?)) {
                        continue;
                    }
                    None
                }
                "@enum" | "@struct" => {
                    let ty = self.nominal(node)?;
                    if !nominals.insert(ty.name) {
                        continue;
                    }
                    None
                }
                "state" | "computed" => self
                    .paths
                    .get(source.qualified(node).map_err(invalid)?.as_ref()),
                _ => self.names.get(&index),
            };
            declarations.push(self.node(node, name, &mut Vec::new())?);
        }
        let aliases = self
            .program
            .named_templates
            .iter()
            .filter(|((file, _), _)| *file == 0)
            .filter_map(|((_, alias), name)| {
                let index = self.program.templates.get(name)?.index()?;
                let target = self.names.get(&index)?;
                (alias != target && entry_name(alias) && entry_name(target))
                    .then_some((alias, (target, source.declarations[index].span)))
            })
            .collect::<BTreeMap<_, _>>();
        for (alias, (target, span)) in aliases {
            self.debug.locations.extend([span; 3]);
            declarations.push(ExecutableNode {
                tag: "@entry".into(),
                entries: [alias, target]
                    .into_iter()
                    .map(|name| ExecutableEntry {
                        name: None,
                        annotation: None,
                        value: Operand::Literal(UiValue::from(name.as_str())),
                    })
                    .collect(),
                children: Vec::new(),
                exported: true,
                has_block: false,
            });
        }
        Ok(declarations)
    }

    fn nominal(&self, node: &BlueprintNode) -> Result<WireNominal, FretbError> {
        let graph = &self.program.type_tables;
        graph
            .declaration_type(node.span)
            .and_then(|ty| graph.wire_nominal(ty))
            .ok_or(FretbError::Unsupported)
    }

    fn wire_name(&self, path: crate::PathId, file: u32, locals: &[&str]) -> Option<String> {
        let name = self.program.symbols.resolve(path)?;
        if locals.contains(&crate::blueprint::path_head(name)) || name.starts_with('$') {
            return Some(name.to_owned());
        }
        let base = crate::blueprint::path_head(name);
        let tail = &name[base.len()..];
        if let Some(local) = self
            .program
            .source
            .local_name(file, base, |key| self.paths.contains_key(key))
        {
            return Some(format!("{}{tail}", self.paths.get(local.as_ref())?));
        }
        if let Some(canonical) = self.program.extern_aliases.get(&(file, base.into())) {
            return Some(format!("{canonical}{tail}"));
        }
        Some(name.to_owned())
    }

    fn children<'a>(
        &mut self,
        parent: &'a BlueprintNode,
        locals: &mut Vec<&'a str>,
    ) -> Result<Vec<ExecutableNode>, FretbError> {
        let previous = locals.len();
        if matches!(parent.tag.as_str(), "for" | "virtual-for") {
            locals.extend(parent.text("item"));
            locals.extend(parent.text("@index"));
        }
        locals.extend(crate::patch::expand::event_binders(parent).map(|(_, name)| name));
        for node in &parent.children {
            if matches!(node.tag.as_str(), "param" | "state" | "computed" | "out")
                && parent.tag == "template"
            {
                locals.push(node.name().map_err(invalid)?);
            } else if node.tag == "consume" {
                locals.extend(node.text("as"));
            }
        }
        let mut children = Vec::new();
        for node in &parent.children {
            children.push(self.node(node, None, locals)?);
            if node.tag == "let" {
                locals.push(node.name().map_err(invalid)?);
            }
        }
        locals.truncate(previous);
        Ok(children)
    }

    fn node<'a>(
        &mut self,
        node: &'a BlueprintNode,
        declaration_name: Option<&SmolStr>,
        locals: &mut Vec<&'a str>,
    ) -> Result<ExecutableNode, FretbError> {
        self.debug
            .locations
            .push(self.program.type_tables.authored_span(node.span));
        let call_name = if node.tag == "use" {
            let name = self
                .program
                .template_name(node.span.file_id, node.name().map_err(invalid)?);
            let index = self
                .program
                .templates
                .get(&name)
                .and_then(crate::patch::Template::index)
                .ok_or(FretbError::Unsupported)?;
            Some(self.names.get(&index).ok_or(FretbError::Unsupported)?)
        } else {
            None
        };
        let entries = node
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                self.debug
                    .locations
                    .push(self.program.type_tables.authored_span(entry.span));
                let encode = |expr| {
                    Expression::encode(expr, &|path| {
                        self.wire_name(path, entry.span.file_id, locals)
                    })
                    .ok_or(FretbError::Unsupported)
                };
                let linked_type = || {
                    self.program
                        .type_tables
                        .declaration_type(node.span)
                        .ok_or(FretbError::Unsupported)
                };
                let value = match &entry.value {
                    PropExpr::Literal(_)
                        if index == 0 && declaration_name.or(call_name).is_some() =>
                    {
                        Operand::Literal(UiValue::from(
                            declaration_name.or(call_name).unwrap().as_str(),
                        ))
                    }
                    PropExpr::Literal(_)
                        if index == 0 && matches!(node.tag.as_str(), "@struct" | "@enum") =>
                    {
                        Operand::Nominal(self.nominal(node)?)
                    }
                    PropExpr::Literal(_) if entry.field() == "@type" => Operand::Type(
                        self.program
                            .type_tables
                            .wire_type(linked_type()?)
                            .ok_or(FretbError::Unsupported)?,
                    ),
                    PropExpr::Literal(_)
                        if index == 0 && matches!(node.tag.as_str(), "set" | "write-intent") =>
                    {
                        let target = crate::patch::events::target(node).map_err(invalid)?;
                        Operand::Target(
                            entry.as_str().ok_or(FretbError::Unsupported)?.into(),
                            encode(
                                self.program
                                    .expression(&target)
                                    .ok_or(FretbError::Unsupported)?,
                            )?,
                        )
                    }
                    PropExpr::Literal(value)
                        if fret_core::layout::CalcLengths::has_expression_tag(value)
                            && !(node.tag == "@context" && entry.field() == "default") =>
                    {
                        Operand::Eval(encode(&CompiledExpr::literal(value.clone()))?)
                    }
                    PropExpr::Literal(value)
                        if portable_literal(value)
                            || node.tag == "@context" && entry.field() == "default"
                            || focus_reference(entry.field(), value).is_some() =>
                    {
                        Operand::Literal(value.clone())
                    }
                    PropExpr::Token(path) => Operand::ReadToken(path.clone()),
                    PropExpr::WriteTarget(_)
                        if entry.field().starts_with("bind:")
                            || node.tag == "provide" && node.flag("writable") =>
                    {
                        Operand::Binding(encode(
                            self.program
                                .expression(entry)
                                .ok_or(FretbError::Unsupported)?,
                        )?)
                    }
                    PropExpr::Expression(_)
                        if node.tag == "emit"
                            && index == 0
                            && crate::patch::expand::template_event(entry).is_some() =>
                    {
                        Operand::TemplateEvent(
                            crate::patch::expand::template_event(entry)
                                .expect("local event")
                                .into(),
                        )
                    }
                    PropExpr::Expression(_) => Operand::Eval(encode(
                        self.program
                            .expression(entry)
                            .ok_or(FretbError::Unsupported)?,
                    )?),
                    _ => return Err(FretbError::Unsupported),
                };
                Ok(ExecutableEntry {
                    name: entry.name.clone(),
                    annotation: if index == 0 && matches!(node.tag.as_str(), "action" | "extern") {
                        None
                    } else {
                        entry.annotation.clone()
                    },
                    value,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(ExecutableNode {
            tag: node.tag.clone(),
            entries,
            exported: node.exported,
            has_block: node.has_block,
            children: self.children(node, locals)?,
        })
    }
}
