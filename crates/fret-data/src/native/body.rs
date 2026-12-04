use super::*;
use rustc_hash::FxHashSet;

impl Lower {
    pub(super) fn body(&mut self, items: &[SyntaxNode], call: bool) -> Parsed<Vec<Node>> {
        let mut output = Vec::new();
        for item in items {
            match item.kind() {
                K::Node => output.push(self.retained(item)?),
                K::Param if has_token(item, K::Ellipsis) => {}
                K::State | K::Computed | K::Param => output.push(self.value_declaration(item)?),
                K::IfNode => self.branches(item, false, &mut output)?,
                K::MatchNode => output.push(self.node_match(item)?),
                K::ForNode => output.push(self.iteration(item)?),
                K::Slot => output.push(self.slot(item, call)?),
                K::On => output.push(self.event(item)?),
                K::InlineStyle => output.push(self.style(item, None, &[], true)?),
                K::Provide | K::Consume => output.push(self.context(item)?),
                K::StandaloneBlock if directive_key(item).as_deref() == Some("tokens") => {
                    output.push(self.token_block(item)?)
                }
                K::StandaloneBlock if directive_key(item).as_deref() == Some("when") => {
                    let payload = self.get(item, K::DirectivePayload)?;
                    let test = need(
                        expressions(&payload).next(),
                        self.at(&payload),
                        "missing guard",
                    )?;
                    let nested = self.body(&items_of(item), call)?;
                    output.push(self.node(item, "if", vec![self.value(&test, None)?], nested));
                }
                _ => return Err(self.error(item, "declaration is not supported here")),
            }
        }
        Ok(output)
    }

    pub(super) fn property(&self, node: &SyntaxNode) -> Parsed<Vec<Entry>> {
        let name = compact(&self.get(node, K::SurfaceKey)?);
        let binding = self.get(node, K::Binding)?;
        let entry = self.binding(&binding, &name)?;
        if name != "padding-inline" {
            return Ok(vec![entry]);
        }
        self.at(node).ensure(
            !has_token(&binding, K::Bind),
            "padding-inline cannot be a write target",
        )?;
        Ok(["padding-start", "padding-end"]
            .into_iter()
            .map(|name| Entry {
                name: Some(name.into()),
                ..entry.clone()
            })
            .collect())
    }

    fn binding(&self, node: &SyntaxNode, name: &str) -> Parsed<Entry> {
        if let Some(target) = child(node, K::Writable) {
            let path = self.writable(&target)?;
            let field = format!("bind:{name}");
            let mut entry = self.entry(&target, Some(&field), PropExpr::Expression(path.into()));
            if let Some(commit) = tokens(node)
                .skip_while(|token| token.text() != "using")
                .nth(1)
            {
                entry.annotation = Some(commit.text().into());
            }
            Ok(entry)
        } else {
            let value = need(
                expressions(node).next(),
                self.at(node),
                "missing bound value",
            )?;
            self.value(&value, Some(name))
        }
    }

    fn writable(&self, node: &SyntaxNode) -> Parsed<String> {
        let path = compact(node);
        for token in tokens(node).filter(|token| token.kind() == K::NumCandidate) {
            token
                .text()
                .parse::<u64>()
                .map_err(|_| self.error(node, "writable index exceeds u64"))?;
        }
        Ok(path)
    }

    fn rest(&self, syntax: &SyntaxNode) -> Parsed<Entry> {
        let name = self.ident(syntax, 0)?;
        self.at(syntax)
            .ensure(self.pack.as_ref() == Some(&name), "unknown Props pack")?;
        Ok(self.literal(syntax, None, "...rest"))
    }

    fn retained(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let authored = compact(&self.get(node, K::Name)?);
        let call =
            authored.contains("::") || authored.starts_with(|ch: char| ch.is_ascii_uppercase());
        let tag = if call {
            "use"
        } else if authored == "render_slot" {
            "render-slot"
        } else {
            &authored
        };
        let mut entries = Vec::new();
        let mut nested = Vec::new();
        if call {
            entries.push(self.literal(node, None, authored.as_str()));
        }
        if let Some(reference) = child(node, K::Ref) {
            let name = self.ident(&reference, 0)?;
            let field = if tag == "render-slot" { "key" } else { "id" };
            entries.push(self.literal(&reference, Some(field), name.as_str()));
        }
        if let Some(actuals) = child(node, K::Actuals) {
            for actual in children(&actuals, K::Actual) {
                if let Some(binding) = child(&actual, K::Binding) {
                    let name = self.ident(&actual, 0)?;
                    entries.push(self.binding(&binding, &name)?);
                } else {
                    let field = match tag {
                        "text" | "button" => "value",
                        "icon" => "path",
                        _ => {
                            return Err(self.error(
                                &actual,
                                "positional argument requires a native shorthand",
                            ));
                        }
                    };
                    let expr = need(
                        expressions(&actual).next(),
                        self.at(&actual),
                        "missing argument",
                    )?;
                    entries.push(self.value(&expr, Some(field))?);
                }
            }
        }
        for attachment in children(node, K::DirectiveAttachment) {
            self.node_directive(&attachment, &mut entries, &mut nested)?;
        }
        for pack in children(node, K::Pack) {
            if !has_token(&pack, K::LBrace) {
                entries.push(self.rest(&pack)?);
                continue;
            }
            self.at(&pack)
                .ensure(call, "inline Props pack is only allowed at a template call")?;
            for item in pack.children() {
                match item.kind() {
                    K::Property => {
                        for mut entry in self.property(&item)? {
                            let field = crate::blueprint::parameter_name(entry.field());
                            self.at(&item).ensure(
                                !matches!(field, "id" | "key" | "part" | "visual-from" | "anchor"),
                                "Props cannot grant ownership or author identity",
                            )?;
                            entry.annotation = Some(
                                format!(
                                    "@native-pack:{}",
                                    entry.annotation.as_deref().unwrap_or_default()
                                )
                                .into(),
                            );
                            entries.push(entry);
                        }
                    }
                    K::On => {
                        let mut handler = self.event(&item)?;
                        let mut entries = handler.entries.to_vec();
                        entries.push(self.literal(&item, Some("@pack-event"), true));
                        handler.entries = entries.into();
                        nested.push(handler);
                    }
                    _ => return Err(self.error(&item, "unsupported Props declaration")),
                }
            }
        }
        for item in items(node) {
            match item.kind() {
                K::Property if !call => {
                    for mut entry in self.property(&item)? {
                        match (tag, entry.field()) {
                            ("hold_button", "hold-duration") => entry.name = Some("hold-ms".into()),
                            ("hover_card", "delay") => entry.name = Some("delay-ms".into()),
                            ("hold_button", "cancel-threshold") => {
                                if let PropExpr::Literal(UiValue::Length(
                                    fret_core::layout::Length::Px(value),
                                )) = entry.value
                                {
                                    self.at(&item).ensure(
                                        value >= 0.0,
                                        "cancel threshold must be nonnegative",
                                    )?;
                                    entry.value = PropExpr::Literal(UiValue::F64(f64::from(value)));
                                }
                            }
                            _ => {}
                        }
                        if crate::schema::property_kind(tag, entry.field(), &[])
                            == Some(crate::schema::PropType::Asset)
                            && let PropExpr::Literal(UiValue::Str(uri)) = &entry.value
                        {
                            entry.value = PropExpr::Asset(
                                AssetRef::new(uri)
                                    .map_err(|error| self.error(&item, error.to_string()))?,
                            );
                        }
                        entries.push(entry);
                    }
                }
                K::CommandContext => {
                    let mut keys = FxHashSet::default();
                    for context in children(&item, K::ContextEntry) {
                        let key = compact(&self.get(&context, K::SurfaceKey)?);
                        self.at(&context)
                            .ensure(keys.insert(key.clone()), "duplicate command context key")?;
                        if let Some(value) = expressions(&context).next() {
                            entries.push(self.value(&value, Some(&format!("context-slot:{key}")))?);
                        } else {
                            entries.push(self.literal(
                                &context,
                                Some(&format!("context-slot:@mask:{key}")),
                                true,
                            ));
                        }
                    }
                }
                K::PackSpread if !call => entries.push(self.rest(&item)?),
                K::StandaloneBlock
                    if matches!(directive_key(&item).as_deref(), Some("a11y" | "focus")) =>
                {
                    for prop in children(&item, K::Property) {
                        entries.extend(self.property(&prop)?);
                    }
                }
                K::StandaloneLeaf
                    if matches!(
                        directive_key(&item).as_deref(),
                        Some("transition" | "animation" | "cue" | "material")
                    ) =>
                {
                    self.node_directive(&item, &mut entries, &mut nested)?;
                }
                _ => nested.extend(self.body(&[item], call)?),
            }
        }
        let mut bindings = FxHashSet::default();
        for entry in &entries {
            if let Some(name) = entry.name.as_deref() {
                let name =
                    crate::schema::canonical_property(tag, crate::blueprint::parameter_name(name));
                let packed = entry
                    .annotation
                    .as_deref()
                    .is_some_and(|annotation| annotation.starts_with("@native-pack:"));
                let is_shorthand = !packed
                    && entry.span.len != 0
                    && matches!(name, "padding-start" | "padding-end");
                entry.span.ensure(
                    bindings.insert((name, packed)) || is_shorthand,
                    "duplicate canonical binding",
                )?;
            }
        }
        let mut writers = FxHashSet::default();
        for on in nested.iter().filter(|item| item.tag == "on") {
            on.span.ensure(
                writers.insert((on.name()?, on.flag("@pack-event"))),
                "duplicate event writer",
            )?;
        }
        Ok(self.node(node, tag, entries, nested))
    }

    fn node_directive(
        &self,
        node: &SyntaxNode,
        entries: &mut Vec<Entry>,
        nested: &mut Vec<Node>,
    ) -> Parsed<()> {
        let key = directive_key(node).unwrap_or_default();
        let payload = self.get(node, K::DirectivePayload)?;
        match key.as_str() {
            "anchor" => {}
            "export-part" => {
                let mut names = children(&payload, K::SurfaceKey);
                let public = need(names.next(), self.at(node), "missing public part name")?;
                let private = names
                    .next()
                    .map_or_else(|| compact(&public), |name| compact(&name));
                let cardinality = self.get(&payload, K::DirectiveField)?;
                let mut endpoint = self.literal(
                    node,
                    Some(&format!("@export-part:{}", compact(&public))),
                    private,
                );
                endpoint.annotation = Some(self.ident(&cardinality, 1)?);
                entries.push(endpoint);
            }
            "part" => {
                if let Some(name) = child(&payload, K::SurfaceKey) {
                    entries.push(self.literal(node, Some("part"), compact(&name)));
                } else {
                    let field = self.get(&payload, K::DirectiveField)?;
                    entries.push(self.field_entry(&field, "part")?);
                }
            }
            "anchor-to" => {
                let expr = need(
                    expressions(&payload).next(),
                    self.at(node),
                    "missing anchor reference",
                )?;
                entries.push(self.value(&expr, Some("anchor"))?);
            }
            "theme" => {
                entries.push(self.field_entry(&self.get(&payload, K::DirectiveField)?, "theme")?)
            }
            "container" => {
                let field = self.get(&payload, K::DirectiveField)?;
                let axis = compact(&self.get(&field, K::SurfaceKey)?);
                self.at(&field).ensure(
                    matches!(axis.as_str(), "inline" | "block"),
                    "expected inline or block container axis",
                )?;
                entries.push(self.literal(&field, Some("@container-axis"), axis));
            }
            "virtual" => {
                for field in children(&payload, K::DirectiveField) {
                    let name = self.ident(&field, 0)?;
                    if name == "adapter" {
                        let value = need(
                            strings(&field).next(),
                            self.at(&field),
                            "missing adapter ID",
                        )?;
                        entries.push(self.literal(
                            &field,
                            Some("@virtual-adapter"),
                            self.string(&value)?,
                        ));
                    } else if name == "when" {
                        let value = need(
                            expressions(&field).next(),
                            self.at(&field),
                            "missing adapter guard",
                        )?;
                        entries.push(self.value(&value, Some("@virtual-when"))?);
                    }
                }
            }
            "forward" => {
                let property = compact(&self.get(&payload, K::SurfaceKey)?);
                let target = tokens(&payload)
                    .skip_while(|token| token.kind() != K::Comma)
                    .nth(1)
                    .ok_or_else(|| self.error(node, "missing forwarded parameter"))?;
                let mut omitted = "absent";
                let mut policy = None;
                for field in children(&payload, K::DirectiveField) {
                    match self.ident(&field, 0)?.as_str() {
                        "omitted"
                            if strings(&field)
                                .next()
                                .is_some_and(|value| value.text() == "\"default\"") =>
                        {
                            omitted = "default"
                        }
                        "using" => policy = Some(self.ident(&field, 1)?),
                        _ => {}
                    }
                }
                let mut entry = self.entry(
                    node,
                    Some(&property),
                    PropExpr::NativeExpression(target.text().into()),
                );
                entry.annotation =
                    Some(format!("@forward:{omitted}:{}", policy.as_deref().unwrap_or("")).into());
                entries.push(entry);
            }
            "class" => {
                let class = compact(&self.get(&payload, K::SurfaceKey)?);
                let expr = need(
                    expressions(&payload).next(),
                    self.at(node),
                    "missing class guard",
                )?;
                entries.push(self.value(&expr, Some(&format!("class:{class}")))?);
            }
            "visual-from" => {
                let id = self.ident(&self.get(&payload, K::Ref)?, 0)?;
                let states = children(&payload, K::SurfaceKey)
                    .map(|key| compact(&key))
                    .collect::<Vec<_>>()
                    .join(" ");
                entries.push(self.literal(node, Some("visual-from"), format!("#{id} {states}")));
            }
            "transition" | "animation" | "cue" => {
                let property = self.motion(node)?;
                if let Some(style) = nested
                    .iter_mut()
                    .find(|style| style.tag == "style" && style.entries.is_empty())
                {
                    style.children.push(property);
                } else {
                    nested.push(self.node(node, "style", Vec::new(), vec![property]));
                }
            }
            "material" => {
                let material = need(
                    expressions(&payload).next(),
                    self.at(node),
                    "missing material",
                )?;
                let entry = if material.kind() == K::NameExpr
                    && compact(&material) == "Material::Pending"
                {
                    self.literal(&material, Some("material"), 0_i64)
                } else {
                    let mut entry = self.value(&material, Some("material"))?;
                    if let PropExpr::Literal(UiValue::Str(uri)) = &entry.value {
                        entry.value = PropExpr::Asset(
                            AssetRef::new(uri)
                                .map_err(|error| self.error(&material, error.to_string()))?,
                        );
                    }
                    entry
                };
                entries.push(entry);
                if let Some(field) = child(&payload, K::DirectiveField) {
                    let record = self.get(&field, K::RecordExpr)?;
                    for field in children(&record, K::RecordField) {
                        let alias = self.ident(&field, 0)?;
                        let (ty, offset) = alias
                            .split_once('_')
                            .ok_or_else(|| self.error(&field, "invalid material field alias"))?;
                        let expr = need(
                            expressions(&field).next(),
                            self.at(&field),
                            "missing material field value",
                        )?;
                        let name = format!("material-param.{ty}.{offset}");
                        let entry = if ty == "vec4" && expr.kind() == K::ListExpr {
                            let values = expressions(&expr)
                                .map(|component| {
                                    let value = crate::expr::native_leaf_literal(&component)
                                        .map_err(|error| {
                                            self.error(&component, error.to_string())
                                        })?;
                                    need(
                                        value
                                            .and_then(|value| match value {
                                                UiValue::I64(number) => Some(number as f64),
                                                value => value.as_f64(),
                                            })
                                            .map(|value| value as f32)
                                            .filter(|value| value.is_finite()),
                                        self.at(&component),
                                        "expected a finite vector component",
                                    )
                                })
                                .collect::<Parsed<Vec<_>>>()?;
                            let vector = <[f32; 4]>::try_from(values).map_err(|_| {
                                self.error(&expr, "expected four vector components")
                            })?;
                            self.literal(&expr, Some(&name), UiValue::Vec4(vector))
                        } else {
                            self.value(&expr, Some(&name))?
                        };
                        entries.push(entry);
                    }
                }
            }
            _ => return Err(self.error(node, format!("unsupported node directive @{key}"))),
        }
        Ok(())
    }

    fn branches(
        &mut self,
        node: &SyntaxNode,
        continuation: bool,
        out: &mut Vec<Node>,
    ) -> Parsed<()> {
        let test = need(
            expressions(node).next(),
            self.at(node),
            "missing branch condition",
        )?;
        let else_at = tokens(node)
            .find(|token| token.text() == "else")
            .map(|token| token.range().start);
        let (first, second): (Vec<_>, Vec<_>) =
            items(node).partition(|item| else_at.is_none_or(|at| item.range().start < at));
        let mut entries = vec![self.value(&test, None)?];
        self.branch_key(node, &mut entries, |directive| {
            else_at.is_none_or(|at| directive.range().start < at)
        })?;
        let body = self.body(&first, false)?;
        out.push(self.node(
            node,
            if continuation { "else-if" } else { "if" },
            entries,
            body,
        ));
        if let Some(at) = else_at {
            if let [branch] = second.as_slice()
                && branch.kind() == K::IfNode
            {
                return self.branches(branch, true, out);
            }
            let mut entries = Vec::new();
            self.branch_key(node, &mut entries, |directive| directive.range().start > at)?;
            let body = self.body(&second, false)?;
            out.push(self.node(node, "else", entries, body));
        }
        Ok(())
    }

    fn branch_key(
        &self,
        node: &SyntaxNode,
        entries: &mut Vec<Entry>,
        test: impl Fn(&SyntaxNode) -> bool,
    ) -> Parsed<()> {
        if let Some(branch) = children(node, K::DirectiveAttachment)
            .filter(test)
            .find(|directive| directive_key(directive).as_deref() == Some("branch"))
        {
            let payload = self.get(&branch, K::DirectivePayload)?;
            let label = need(
                strings(&payload).next(),
                self.at(&branch),
                "missing branch label",
            )?;
            entries.push(self.literal(&branch, Some("id"), self.string(&label)?));
        }
        Ok(())
    }

    fn node_match(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        use std::fmt::Write as _;

        let scrutinee = need(
            expressions(node).next(),
            self.at(node),
            "missing match scrutinee",
        )?;
        let mut program = format!("match ({}) {{", scrutinee.text());
        let mut arms = Vec::new();
        for (index, arm) in children(node, K::NodeArm).enumerate() {
            let pattern = self.get(&arm, K::Pattern)?;
            write!(&mut program, "{} => {index},", pattern.text()).expect("format into String");
            let mut entries = vec![self.literal(&pattern, None, true)];
            self.branch_key(&arm, &mut entries, |_| true)?;
            if !entries.iter().any(|entry| entry.field() == "id") {
                entries.push(self.literal(&pattern, Some("id"), format!("arm-{index}")));
            }
            let body = self.body(&items_of(&arm), false)?;
            arms.push(self.node(&arm, "if", entries, body));
        }
        program.push('}');
        let select = self.entry(node, None, PropExpr::NativeExpression(program.into()));
        Ok(self.node(node, "match", vec![select], arms))
    }

    fn iteration(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let mut values = expressions(node);
        let Some(list) = values.next() else {
            return self.virtual_iteration(node);
        };
        let key = need(values.next(), self.at(node), "missing key expression")?;
        let item = self.ident(node, 1)?;
        let key_text = compact(&key);
        let field = key_text
            .strip_prefix(item.as_str())
            .and_then(|value| value.strip_prefix('.'))
            .filter(|value| {
                !value.is_empty() && value.split('.').all(crate::blueprint::namespace_segment)
            })
            .ok_or_else(|| self.error(&key, "loop key must be a stable field of the row"))?;
        let mut entries = vec![
            self.value(&list, Some("in"))?,
            self.literal(node, Some("item"), item.as_str()),
            self.literal(&key, Some("key"), field),
        ];
        self.branch_key(node, &mut entries, |_| true)?;
        let nested = self.body(&items_of(node), false)?;
        Ok(self.node(node, "for", entries, nested))
    }

    fn virtual_iteration(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let item = self.ident(node, 1)?;
        let directive = need(
            children(node, K::DirectiveAttachment)
                .find(|directive| directive_key(directive).as_deref() == Some("virtual")),
            self.at(node),
            "adapter-owned loop requires @virtual",
        )?;
        let payload = self.get(&directive, K::DirectivePayload)?;
        let mut entries = vec![self.literal(node, Some("item"), item.as_str())];
        for field in children(&payload, K::DirectiveField) {
            match self.ident(&field, 0)?.as_str() {
                "adapter" => {
                    let id = need(
                        strings(&field).next(),
                        self.at(&field),
                        "missing adapter ID",
                    )?;
                    entries.push(self.literal(&field, Some("@virtual-adapter"), self.string(&id)?));
                }
                name @ ("capacity" | "overscan") => {
                    let value = tokens(&field)
                        .find(|token| token.kind() == K::NumCandidate)
                        .and_then(|token| token.text().parse::<u64>().ok());
                    let value = need(value, self.at(&field), "invalid virtual loop budget")?;
                    entries.push(self.literal(&field, Some(name), UiValue::U64(value)));
                }
                _ => return Err(self.error(&field, "unsupported virtual loop field")),
            }
        }
        self.branch_key(node, &mut entries, |_| true)?;
        let nested = self.body(&items_of(node), false)?;
        Ok(self.node(node, "virtual-for", entries, nested))
    }

    fn slot(&mut self, node: &SyntaxNode, call: bool) -> Parsed<Node> {
        let name = compact(&self.get(node, K::SurfaceKey)?);
        let mut entries = vec![self.literal(node, None, name)];
        for arg in child(node, K::SlotArgs)
            .into_iter()
            .flat_map(|args| args.children().collect::<Vec<_>>())
        {
            let name = self.ident(&arg, 0)?;
            if call && name != "relay" {
                let alias = match expressions(&arg).next() {
                    Some(expr) if expr.kind() == K::NameExpr => compact(&expr),
                    Some(expr) => {
                        return Err(self.error(&expr, "slot alias must be a lexical name"));
                    }
                    None => name.to_string(),
                };
                entries.push(self.literal(&arg, Some(&format!("@slot-import:{name}")), alias));
                continue;
            }
            match name.as_str() {
                "merge" => entries.push(self.literal(
                    &arg,
                    Some("merge-props"),
                    self.ident(&arg, 1)? == "true",
                )),
                "part" => entries.push(self.literal(
                    &arg,
                    Some("part"),
                    compact(&self.get(&arg, K::SurfaceKey)?),
                )),
                "anchor" => entries.push(self.literal(
                    &arg,
                    Some("@slot-anchor"),
                    self.ident(&arg, 1)? == "true",
                )),
                "handle" => entries.push(self.literal(
                    &arg,
                    Some("id"),
                    self.ident(&self.get(&arg, K::Ref)?, 0)?.as_str(),
                )),
                "relay" if call => entries.push(self.literal(
                    &arg,
                    Some("@slot-relay"),
                    self.ident(&arg, 1)? == "true",
                )),
                _ => {
                    let value = need(
                        expressions(&arg).next(),
                        self.at(&arg),
                        "missing slot export expression",
                    )?;
                    entries.push(self.value(&value, Some(&name))?);
                }
            }
        }
        if !entries.iter().any(|entry| entry.field() == "id") {
            self.branch_key(node, &mut entries, |_| true)?;
        }
        let merge_props = entries.iter().any(|entry| {
            entry.field() == "merge-props"
                && matches!(entry.value, PropExpr::Literal(UiValue::Bool(true)))
        });
        let mut body_items = Vec::new();
        for item in items_of(node) {
            if !call && merge_props && item.kind() == K::Property {
                entries.extend(self.property(&item)?);
            } else {
                body_items.push(item);
            }
        }
        let body = self.body(&body_items, false)?;
        let mut slot = self.node(node, "slot", entries, body);
        slot.has_block |= slot.flag("@slot-relay");
        Ok(slot)
    }

    fn context(&self, node: &SyntaxNode) -> Parsed<Node> {
        let key = need(strings(node).next(), self.at(node), "missing context key")?;
        let mut entries = vec![self.literal(node, None, self.string(&key)?)];
        let tag = if node.kind() == K::Provide {
            if let Some(path) = child(node, K::Writable) {
                entries.push(self.entry(
                    &path,
                    None,
                    PropExpr::Expression(self.writable(&path)?.into()),
                ));
                entries.push(self.literal(node, Some("writable"), true));
            } else {
                let value = need(
                    expressions(node).next(),
                    self.at(node),
                    "missing provider value",
                )?;
                entries.push(self.value(&value, None)?);
            }
            "provide"
        } else {
            entries.push(self.literal(node, Some("as"), self.ident(node, 2)?.as_str()));
            if let Some(value) = expressions(node).next() {
                entries.push(self.value(&value, Some("default"))?);
            }
            if directive(node, "inout").is_some() {
                entries.push(self.literal(node, Some("inout"), true));
            }
            "consume"
        };
        Ok(self.node(node, tag, entries, Vec::new()))
    }

    fn event(&self, node: &SyntaxNode) -> Parsed<Node> {
        let event = compact(&self.get(node, K::SurfaceKey)?);
        let owner = child(node, K::Handler).unwrap_or_else(|| node.clone());
        let operations = items(&owner)
            .map(|op| self.operation(&op))
            .collect::<Parsed<_>>()?;
        Ok(self.node(
            node,
            "on",
            vec![self.literal(node, None, event)],
            operations,
        ))
    }

    pub(super) fn operation(&self, node: &SyntaxNode) -> Parsed<Node> {
        let mut values = expressions(node);
        let required = |value| need(value, self.at(node), "missing event operand");
        let (tag, entries) = match node.kind() {
            K::SetOp => {
                let target = self.get(node, K::Writable)?;
                let value = required(values.next())?;
                (
                    "set",
                    vec![
                        self.literal(&target, None, self.writable(&target)?),
                        self.value(&value, None)?,
                    ],
                )
            }
            K::EmitOp => {
                let target = child(node, K::Name);
                if target
                    .as_ref()
                    .is_some_and(|name| compact(name) == "write_intent")
                {
                    let path = required(values.next())?;
                    self.at(&path).ensure(
                        matches!(path.kind(), K::NameExpr | K::PostfixField | K::PostfixIndex),
                        "expected a writable host path",
                    )?;
                    let value = required(values.next())?;
                    self.at(node)
                        .ensure(values.next().is_none(), "write_intent takes two operands")?;
                    (
                        "write-intent",
                        vec![
                            self.literal(&path, None, self.writable(&path)?),
                            self.value(&value, None)?,
                        ],
                    )
                } else {
                    let action = if let Some(target) = target {
                        let alias = compact(&target);
                        if let Some((action, signature)) = self.actions.get(alias.as_str()) {
                            self.at(node).ensure(
                                signature.is_some() == expressions(node).next().is_some(),
                                "action payload does not match its signature",
                            )?;
                            self.literal(&target, None, action.as_str())
                        } else {
                            self.entry(&target, None, PropExpr::NativeExpression(alias.into()))
                        }
                    } else {
                        self.value(&required(values.next())?, None)?
                    };
                    let mut args = vec![action];
                    if let Some(arg) = values.next() {
                        args.push(self.value(&arg, Some("arg"))?);
                    }
                    self.at(node).ensure(
                        values.next().is_none(),
                        "an action accepts at most one payload",
                    )?;
                    ("emit", args)
                }
            }
            K::IfHandler => {
                let condition = required(values.next())?;
                let mut blocks = Vec::new();
                for child in node.children() {
                    match child.kind() {
                        K::Handler => {
                            let ops = items(&child)
                                .map(|op| self.operation(&op))
                                .collect::<Parsed<_>>()?;
                            blocks.push(self.node(&child, "event-arm", Vec::new(), ops));
                        }
                        K::IfHandler => {
                            blocks.push(self.node(
                                &child,
                                "event-arm",
                                Vec::new(),
                                vec![self.operation(&child)?],
                            ));
                        }
                        _ => {}
                    }
                }
                return Ok(self.node(
                    node,
                    "event-if",
                    vec![self.value(&condition, None)?],
                    blocks,
                ));
            }
            _ => return Err(self.error(node, "unsupported compound event operation")),
        };
        Ok(self.node(node, tag, entries, Vec::new()))
    }
}

fn items_of(node: &SyntaxNode) -> Vec<SyntaxNode> {
    items(node).collect()
}
