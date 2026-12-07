use super::*;
use rustc_hash::FxHashSet;

impl Lower {
    pub(super) fn body(&mut self, items: &[SyntaxNode], call: bool) -> Parsed<Vec<Node>> {
        let mut output = Vec::new();
        for item in items {
            match item.kind() {
                K::Node => output.push(self.retained(item)?),
                K::Forward => {}
                K::State | K::Computed | K::Param | K::Out | K::Let | K::Event => {
                    output.push(self.value_declaration(item)?)
                }
                K::IfNode => self.branches(item, false, &mut output)?,
                K::MatchNode => output.push(self.node_match(item)?),
                K::ForNode => output.push(self.iteration(item)?),
                K::Slot => output.push(self.slot(item, call)?),
                K::On => output.push(self.event(item)?),
                K::Choreo => output.push(crate::motion::choreography::syntax::lower(
                    item,
                    self.file_id,
                    |node, name| self.value(node, name),
                )?),
                K::InlineStyle => self.style(item, None, &mut output)?,
                K::Provide | K::Consume => output.push(self.context(item)?),
                K::StandaloneBlock if directive_key(item).as_deref() == Some("tokens") => {
                    output.push(self.token_block(item)?)
                }
                _ => return Err(self.error(item, "declaration is not supported here")),
            }
        }
        Ok(output)
    }

    pub(super) fn property(&self, node: &SyntaxNode) -> Parsed<Vec<Entry>> {
        let name = compact(&self.get(node, K::SurfaceKey)?);
        self.at(node).ensure(
            name != "arg" && !name.starts_with("on-"),
            "event properties are unavailable in source; use an on handler",
        )?;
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
            let mut entry = self.entry(&target, Some(&field), PropExpr::WriteTarget(path.into()));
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
            let mut entry = self.value(&value, Some(name))?;
            if has_token(node, K::BindForward) {
                let policy = tokens(node)
                    .skip_while(|token| token.text() != "using")
                    .nth(1);
                entry.annotation = Some(
                    format!(
                        "@forward:absent:{}",
                        policy.as_ref().map_or("", |token| token.text())
                    )
                    .into(),
                );
            }
            Ok(entry)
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

    fn retained(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let authored = compact(&self.get(node, K::Name)?);
        let call = self.templates.contains(authored.as_str());
        let layout = match authored.as_str() {
            "row" => Some(("flex-direction", UiValue::from("row"))),
            "col" => Some(("flex-direction", UiValue::from("column"))),
            "grid" => Some(("display", UiValue::from("grid"))),
            "spacer" => Some(("flex-grow", UiValue::F64(1.0))),
            _ => None,
        };
        let tag = if call {
            "use"
        } else if layout.is_some() {
            "box"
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
            entries.push(self.literal(&reference, Some("@handle"), name.as_str()));
        }
        if let Some(actuals) = child(node, K::Actuals) {
            for actual in children(&actuals, K::Actual) {
                if let Some(binding) = child(&actual, K::Binding) {
                    let name = self.ident(&actual, 0)?;
                    entries.push(self.binding(&binding, &name)?);
                } else {
                    let field = match tag {
                        "text" | "button" | "rich_text" => Some("value"),
                        "icon" => Some("path"),
                        _ => None,
                    };
                    let expr = need(
                        expressions(&actual).next(),
                        self.at(&actual),
                        "missing argument",
                    )?;
                    entries.push(self.value(&expr, field)?);
                }
            }
        }
        for attachment in children(node, K::DirectiveAttachment) {
            self.node_directive(&attachment, &mut entries, &mut nested)?;
        }
        for part in children(node, K::ExportPart) {
            let mut names = children(&part, K::SurfaceKey);
            let public = compact(&need(
                names.next(),
                self.at(&part),
                "missing public part name",
            )?);
            let target = names
                .next()
                .map_or_else(|| public.clone(), |name| compact(&name));
            let mut entry = self.literal(&part, Some(&format!("@export-part:{public}")), target);
            entry.annotation = Some(child(&part, K::DirectiveField).map_or_else(
                || "auto".into(),
                |field| {
                    children(&field, K::SurfaceKey)
                        .map(|key| compact(&key))
                        .collect::<Vec<_>>()
                        .join(",")
                        .into()
                },
            ));
            entries.push(entry);
        }
        if child(node, K::RootSpread).is_some() {
            entries.push(self.literal(node, None, "...rest"));
        }
        let mut has_root = false;
        for item in items(node) {
            match item.kind() {
                K::Property if !call => {
                    for mut entry in self.property(&item)? {
                        if let Some(name) =
                            crate::schema::duration_runtime_property(tag, entry.field())
                        {
                            entry.name = Some(name.into());
                        }
                        if (tag, entry.field()) == ("hold_button", "cancel-threshold")
                            && let PropExpr::Literal(UiValue::Length(
                                fret_core::layout::Length::Px(value),
                            )) = entry.value
                        {
                            self.at(&item)
                                .ensure(value >= 0.0, "cancel threshold must be nonnegative")?;
                            entry.value = PropExpr::Literal(UiValue::F64(f64::from(value)));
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
                K::RootBlock => {
                    self.at(&item).ensure(
                        !has_root,
                        "only one root override block is allowed on a template call",
                    )?;
                    has_root = true;
                    let mut values = Vec::new();
                    for prop in children(&item, K::Property) {
                        for mut entry in self.property(&prop)? {
                            entry.span.ensure(
                                !entry.field().starts_with("bind:") && entry.annotation.is_none(),
                                "root overrides require one-way properties",
                            )?;
                            entry.annotation = Some("@args-pack:".into());
                            values.push(entry);
                        }
                    }
                    nested.push(self.node(&item, "@root", values, Vec::new()));
                }
                K::StandaloneBlock if directive_key(&item).as_deref() == Some("focus") => {
                    self.at(&item)
                        .ensure(!call, "focus topology requires a retained node")?;
                    let mut unavailable = None;
                    for field in children(&item, K::FocusEntry) {
                        let name = compact(&self.get(&field, K::SurfaceKey)?);
                        if name == "unavailable" {
                            unavailable =
                                tokens(&field).last().map(|token| token.text().to_owned());
                            continue;
                        }
                        if name == "scope" {
                            let value = need(
                                strings(&field).next(),
                                self.at(&field),
                                "focus scope requires a string",
                            )?;
                            let name = self.string(&value)?;
                            self.at(&field)
                                .ensure(name == "remember", "unknown focus scope policy")?;
                            entries.push(self.literal(&field, Some("focus-scope"), true));
                            continue;
                        }
                        let property = format!("nav-{name}");
                        if let Some(reference) = child(&field, K::Ref) {
                            let name = self.ident(&reference, 0)?;
                            entries.push(
                                self.literal(
                                    &field,
                                    Some(&property),
                                    UiValue::Object(Arc::new(
                                        [("@node-ref".into(), UiValue::from(name.as_str()))]
                                            .into_iter()
                                            .collect(),
                                    )),
                                ),
                            );
                        } else if tokens(&field).any(|token| token.text() == "block") {
                            entries.push(self.literal(&field, Some(&property), "block"));
                        }
                    }
                    if unavailable.as_deref() == Some("block") {
                        entries.push(self.literal(&item, Some("@focus-unavailable"), true));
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
        if let Some((field, value)) = layout
            && !entries
                .iter()
                .any(|entry| crate::schema::canonical_property(tag, entry.field()) == field)
        {
            entries.push(self.literal(node, Some(field), value));
        }
        let mut bindings = FxHashSet::default();
        for entry in &entries {
            if let Some(name) = entry.name.as_deref() {
                let name =
                    crate::schema::canonical_property(tag, crate::blueprint::parameter_name(name));
                let packed = entry
                    .annotation
                    .as_deref()
                    .is_some_and(|annotation| annotation.starts_with("@args-pack:"));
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
            "anchor" => self.push_source_anchor(node, entries)?,
            "fact" => {
                let name = compact(&self.get(&payload, K::SurfaceKey)?);
                let name = format!("@fact:{name}");
                self.at(node).ensure(
                    !entries.iter().any(|entry| entry.field() == name),
                    "duplicate style fact contribution",
                )?;
                let value = need(
                    expressions(&payload).next(),
                    self.at(node),
                    "missing style fact value",
                )?;
                entries.push(self.value(&value, Some(&name))?);
            }
            "part" => {
                if let Some(name) = child(&payload, K::SurfaceKey) {
                    entries.push(self.literal(node, Some("part"), compact(&name)));
                } else {
                    let field = self.get(&payload, K::DirectiveField)?;
                    entries.push(self.field_entry(&field, "part")?);
                }
            }
            "attach-to" => {
                let reference = self.get(&payload, K::Ref)?;
                let target = self.ident(&reference, 0)?;
                entries.push(self.literal(&reference, Some("@attach-target"), target.as_str()));
                if let Some(route) = child(&payload, K::DirectiveField) {
                    let value = need(
                        children(&route, K::SurfaceKey).nth(1),
                        self.at(&route),
                        "missing attachment route",
                    )?;
                    entries.push(self.literal(node, Some("@attach-route"), compact(&value)));
                }
            }
            "portal-host" | "portal" => self.portal_directive(node, &payload, &key, entries)?,
            "anchor-to" => {
                let expr = need(
                    expressions(&payload).next(),
                    self.at(node),
                    "missing anchor reference",
                )?;
                entries.push(self.value(&expr, Some("anchor"))?);
            }
            "theme" => {
                let field = self.get(&payload, K::DirectiveField)?;
                let value = need(
                    expressions(&field).next(),
                    self.at(&field),
                    "missing theme name",
                )?;
                let read_name = |node: &SyntaxNode| {
                    let token = need(
                        strings(node)
                            .next()
                            .filter(|_| node.kind() == K::LiteralExpr),
                        self.at(node),
                        "expected a quoted theme name",
                    )?;
                    self.string(&token).map(UiValue::from)
                };
                let names = if value.kind() == K::ListExpr {
                    UiValue::List(
                        expressions(&value)
                            .map(|item| read_name(&item))
                            .collect::<Parsed<_>>()?,
                    )
                } else {
                    read_name(&value)?
                };
                entries.push(self.literal(&value, Some("theme"), names));
            }
            "container" => {
                let field = self.get(&payload, K::DirectiveField)?;
                let axis = self.field_token(&field)?;
                self.at(&field).ensure(
                    matches!(axis.text(), "inline" | "block"),
                    "expected inline or block container axis",
                )?;
                entries.push(self.literal(&field, Some("@container-axis"), axis.text()));
            }
            "virtual" => {
                for field in children(&payload, K::DirectiveField) {
                    entries.push(self.virtual_field(&field)?);
                }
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
                entries.push(self.literal(node, Some("@material-directive"), true));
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
                        let expr = need(
                            expressions(&field).next(),
                            self.at(&field),
                            "missing material field value",
                        )?;
                        entries.push(self.value(&expr, Some(&format!("@uniform:{alias}")))?);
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
        let anchor = entries
            .iter()
            .find(|entry| entry.field() == "@site-key")
            .and_then(Entry::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("if:{}", compact(&test)));
        if !entries.iter().any(|entry| entry.field() == "@site-key") {
            entries.push(self.literal(node, Some("@derived-key"), format!("{anchor}:then")));
        }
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
            if !entries.iter().any(|entry| entry.field() == "@site-key") {
                entries.push(self.literal(node, Some("@derived-key"), format!("{anchor}:else")));
            }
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
        for branch in children(node, K::DirectiveAttachment).filter(test) {
            match directive_key(&branch).as_deref() {
                Some("anchor") => self.push_source_anchor(&branch, entries)?,
                Some("bounded") => {
                    let payload = self.get(&branch, K::DirectivePayload)?;
                    let field = self.get(&payload, K::DirectiveField)?;
                    let max = self.field_token(&field)?.text().parse::<u32>().ok();
                    let max = need(max, self.at(&field), "invalid bounded loop maximum")?;
                    entries.push(self.literal(
                        &field,
                        Some("@bounded-max"),
                        UiValue::U64(max.into()),
                    ));
                }
                Some("key") => {
                    let payload = self.get(&branch, K::DirectivePayload)?;
                    let label = need(
                        strings(&payload).next(),
                        self.at(&branch),
                        "missing structural key",
                    )?;
                    entries.push(self.literal(&branch, Some("@site-key"), self.string(&label)?));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn node_match(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let scrutinee = need(
            expressions(node).next(),
            self.at(node),
            "missing match scrutinee",
        )?;
        let mut arms = Vec::new();
        for arm in children(node, K::NodeArm) {
            let pattern = self.get(&arm, K::Pattern)?;
            let mut entries = vec![self.literal(&pattern, Some("@pattern"), pattern.text().trim())];
            self.branch_key(&arm, &mut entries, |_| true)?;
            let body = self.body(&items_of(&arm), false)?;
            arms.push(self.node(&arm, "match-arm", entries, body));
        }
        let mut entries = vec![self.value(&scrutinee, None)?];
        self.branch_key(node, &mut entries, |_| true)?;
        if !entries.iter().any(|entry| entry.field() == "@site-key") {
            entries.push(self.literal(
                node,
                Some("@derived-key"),
                format!("match:{}", compact(&scrutinee)),
            ));
        }
        Ok(self.node(node, "match", entries, arms))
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
        if has_token(node, K::Comma) {
            entries.push(self.literal(node, Some("@index"), self.ident(node, 2)?.as_str()));
        }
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
            entries.push(self.virtual_field(&field)?);
        }
        if has_token(node, K::Comma) {
            entries.push(self.literal(node, Some("@index"), self.ident(node, 2)?.as_str()));
        }
        self.branch_key(node, &mut entries, |_| true)?;
        let nested = self.body(&items_of(node), false)?;
        Ok(self.node(node, "virtual-for", entries, nested))
    }

    fn virtual_field(&self, field: &SyntaxNode) -> Parsed<Entry> {
        match self.field_name(field)?.as_str() {
            "adapter" => {
                let id = need(strings(field).next(), self.at(field), "missing adapter ID")?;
                Ok(self.literal(field, Some("@virtual-adapter"), self.string(&id)?))
            }
            "when" => {
                let value = need(
                    expressions(field).next(),
                    self.at(field),
                    "missing adapter guard",
                )?;
                self.value(&value, Some("@virtual-when"))
            }
            name @ ("capacity" | "rows" | "cols" | "overscan" | "frozen-rows" | "frozen-cols") => {
                let value = self.field_token(field)?.text().parse::<u64>().ok();
                let value = need(value, self.at(field), "invalid virtual budget")?;
                let name = match name {
                    "frozen-rows" => "@virtual-frozen-rows",
                    "frozen-cols" => "@virtual-frozen-cols",
                    _ => name,
                };
                Ok(self.literal(field, Some(name), UiValue::U64(value)))
            }
            _ => Err(self.error(field, "unsupported virtual field")),
        }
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
                self.at(&arg).ensure(
                    super::bindable(&alias),
                    "slot alias must be a bindable name",
                )?;
                entries.push(self.literal(&arg, Some(&format!("@slot-import:{name}")), alias));
                continue;
            }
            match name.as_str() {
                "part" => entries.push(self.literal(
                    &arg,
                    Some("part"),
                    if let Some(value) = strings(&arg).next() {
                        self.string(&value)?
                    } else {
                        self.ident(&arg, 1)?.into()
                    },
                )),
                "anchor" => entries.push(self.literal(
                    &arg,
                    Some("@slot-anchor"),
                    self.ident(&arg, 1)? == "true",
                )),
                "handle" => {
                    entries.push(self.literal(&arg, Some("@handle"), self.ident(&arg, 1)?.as_str()))
                }
                "relay" if call => entries.push(self.literal(
                    &arg,
                    Some("@slot-relay"),
                    self.ident(&arg, 1)? == "true",
                )),
                _ => {
                    let entry = if let Some(value) = expressions(&arg).next() {
                        self.value(&value, Some(&name))?
                    } else {
                        self.entry(&arg, Some(&name), PropExpr::Expression(name.clone()))
                    };
                    entries.push(entry);
                }
            }
        }
        self.branch_key(node, &mut entries, |_| true)?;
        if !entries.iter().any(|entry| entry.field() == "@site-key") {
            let name = entries[0].as_str().unwrap_or_default();
            entries.push(self.literal(node, Some("@derived-key"), format!("slot:{name}")));
        }
        let body = self.body(&items_of(node), false)?;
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
                    PropExpr::WriteTarget(self.writable(&path)?.into()),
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
            entries.push(
                self.literal(
                    node,
                    Some("as"),
                    tokens(node)
                        .skip_while(|token| token.text() != "as")
                        .nth(1)
                        .ok_or_else(|| self.error(node, "missing consume bindable"))?
                        .text(),
                ),
            );
            if let Some(value) = expressions(node).next() {
                entries.push(self.value(&value, Some("default"))?);
            }
            if tokens(node).any(|token| token.text() == "inout") {
                entries.push(self.literal(node, Some("inout"), true));
                if has_token(node, K::Bang) {
                    self.at(node).ensure(
                        expressions(node).next().is_none(),
                        "required write route cannot have a default",
                    )?;
                    entries.push(self.literal(node, Some("inout-required"), true));
                }
            }
            "consume"
        };
        Ok(self.node(node, tag, entries, Vec::new()))
    }

    fn event(&self, node: &SyntaxNode) -> Parsed<Node> {
        let event = compact(&self.get(node, K::EventKey)?);
        let owner = child(node, K::Handler).unwrap_or_else(|| node.clone());
        let operations = items(&owner)
            .map(|op| self.operation(&op))
            .collect::<Parsed<_>>()?;
        let mut entries = vec![self.literal(node, None, event)];
        if let Some(binder) = tokens(node)
            .skip_while(|token| token.kind() != K::LParen)
            .nth(1)
            .filter(|token| token.kind() == K::Ident)
            && tokens(node)
                .find(|token| matches!(token.kind(), K::LParen | K::Arrow))
                .is_some_and(|token| token.kind() == K::LParen)
        {
            entries.push(self.literal(node, Some("@event-binder"), binder.text()));
        }
        Ok(self.node(node, "on", entries, operations))
    }

    pub(super) fn operation(&self, node: &SyntaxNode) -> Parsed<Node> {
        if node.kind() == K::Let {
            return self.value_declaration(node);
        }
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
                if let Some(path) = child(node, K::Writable) {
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
                            self.entry(&target, None, PropExpr::Expression(alias.into()))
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
