use super::*;
use rustc_hash::FxHashSet;

const MAX_THEME_LIST_WORK: usize = 4096;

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
                    |node, name| {
                        if matches!(name, Some("duration" | "at" | "overlap")) {
                            self.value_with_unit(node, name)
                        } else {
                            self.value(node, name)
                        }
                    },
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
        let mut path = String::new();
        for token in tokens(node) {
            if token.kind() == K::NumCandidate {
                let index = token.text().replace('_', "");
                index
                    .parse::<u64>()
                    .map_err(|_| self.error(node, "writable index exceeds u64"))?;
                path.push_str(&index);
            } else {
                path.push_str(token.text());
            }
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
                    let name =
                        crate::schema::grid_track_property(&authored, &name).unwrap_or(&name);
                    entries.push(self.binding(&binding, name)?);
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
        let mut has_root = false;
        let mut has_body_items = false;
        for item in node.children() {
            if matches!(item.kind(), K::Name | K::Actuals) {
                continue;
            }
            has_body_items = true;
            match item.kind() {
                K::Ref => continue,
                K::DirectiveAttachment => {
                    self.node_directive(&item, &mut entries, &mut nested)?;
                    continue;
                }
                K::ExportPart | K::RootSpread => {
                    self.node_self_modifier(&item, &mut entries)?;
                    continue;
                }
                _ => {}
            }
            match item.kind() {
                K::NodeSelfMod => {
                    let modifier = need(
                        item.children().next(),
                        self.at(&item),
                        "missing node self-modifier",
                    )?;
                    self.node_self_modifier(&modifier, &mut entries)?;
                }
                K::Property if !call => {
                    for mut entry in self.property(&item)? {
                        if let Some(name) =
                            crate::schema::grid_track_property(&authored, entry.field())
                        {
                            entry.name = Some(name.into());
                        }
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
                    let first = entries.len();
                    let mut unavailable = None;
                    for field in children(&item, K::FocusEntry) {
                        let name = compact(&self.get(&field, K::SurfaceKey)?);
                        if name == "request" {
                            let value = need(
                                expressions(&field).next(),
                                self.at(&field),
                                "missing focus request expression",
                            )?;
                            entries.push(self.value(&value, Some(crate::motion::FOCUS_REQUEST))?);
                            continue;
                        }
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
                            if crate::schema::FocusScopePolicy::named(&name).is_none() {
                                return Err(self.error(
                                    &field,
                                    format!("unimplemented focus scope policy `{name}`"),
                                ));
                            }
                            entries.push(self.literal(&field, Some("focus-scope"), name));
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
                        } else if let Some(target) =
                            tokens(&field).find(|token| matches!(token.text(), "auto" | "block"))
                        {
                            entries.push(self.literal(&field, Some(&property), target.text()));
                        }
                    }
                    if unavailable.as_deref() == Some("block") {
                        entries.push(self.literal(&item, Some("@focus-unavailable"), true));
                    }
                    if call {
                        for entry in &mut entries[first..] {
                            entry.annotation = Some("@call-root".into());
                        }
                    }
                }
                K::StandaloneLeaf => {
                    self.node_directive(&item, &mut entries, &mut nested)?;
                }
                _ => nested.extend(self.body(&[item], call)?),
            }
        }
        if !has_body_items && has_token(node, K::LBrace) {
            self.empty_call_body(node, call, &authored, &mut entries, &mut nested)?;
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

    fn node_self_modifier(&self, modifier: &SyntaxNode, entries: &mut Vec<Entry>) -> Parsed<()> {
        match modifier.kind() {
            K::RootSpread => {
                self.at(modifier).ensure(
                    !entries
                        .iter()
                        .any(|entry| entry.name.is_none() && entry.as_str() == Some("...rest")),
                    "duplicate root spread",
                )?;
                entries.push(self.literal(modifier, None, "...rest"));
            }
            K::ExportPart => {
                let mut names = children(modifier, K::SurfaceKey);
                let public = compact(&need(
                    names.next(),
                    self.at(modifier),
                    "missing public part name",
                )?);
                let target = names
                    .next()
                    .map_or_else(|| public.clone(), |name| compact(&name));
                let field = format!("@export-part:{public}");
                self.at(modifier).ensure(
                    !entries.iter().any(|entry| entry.field() == field),
                    "duplicate public endpoint",
                )?;
                let mut entry = self.literal(modifier, Some(&field), target);
                entry.annotation = Some(child(modifier, K::DirectiveField).map_or_else(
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
                let start = entries.len();
                self.push_deprecation(modifier, entries)?;
                for entry in &mut entries[start..] {
                    entry.name = Some(format!("{}:part:{public}", entry.field()).into());
                }
            }
            _ => return Err(self.error(modifier, "unsupported node self-modifier")),
        }
        Ok(())
    }

    fn empty_call_body(
        &self,
        node: &SyntaxNode,
        call: bool,
        authored: &str,
        entries: &mut Vec<Entry>,
        nested: &mut Vec<Node>,
    ) -> Parsed<()> {
        if !call
            && !authored.contains("::")
            && !authored
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_uppercase)
        {
            return Ok(());
        }
        let open = need(
            tokens(node).find(|token| token.kind() == K::LBrace),
            self.at(node),
            "missing body opener",
        )?;
        let close = need(
            tokens(node).find(|token| token.kind() == K::RBrace),
            self.at(node),
            "missing body closer",
        )?;
        let span = span(
            self.file_id,
            TextRange::new(open.range().start, close.range().end),
        );
        if call {
            let mut name = self.literal(node, None, "default");
            name.span = span;
            name.annotation = Some("@empty-call-body".into());
            let mut slot = self.node(node, "slot", vec![name], Vec::new());
            slot.span = span;
            nested.push(slot);
        } else {
            // The linker decides whether a qualified or external name is a template.
            let mut marker = self.literal(node, Some("@empty-body"), true);
            marker.span = span;
            entries.push(marker);
        }
        Ok(())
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
            "key" => self.push_site_key(node, entries)?,
            "input-seat" => self.input_seat(node, entries)?,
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
                    child(&field, K::Name).or_else(|| expressions(&field).next()),
                    self.at(&field),
                    "missing theme name",
                )?;
                let names = if value.kind() == K::ListExpr {
                    let mut names = Vec::new();
                    let mut remaining = MAX_THEME_LIST_WORK;
                    self.append_theme_list(&value, &mut names, &mut remaining, 0)?;
                    UiValue::List(names.into())
                } else {
                    self.theme_name(&value)?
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
            "virtual" => self.virtual_fields(node, &payload, entries)?,
            "class" => {
                let class = compact(&self.get(&payload, K::SurfaceKey)?);
                let expr = need(
                    expressions(&payload).next(),
                    self.at(node),
                    "missing class guard",
                )?;
                let mut entry = self.value(&expr, Some(&format!("class:{class}")))?;
                entry.annotation = Some("@call-root".into());
                entries.push(entry);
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

    fn theme_name(&self, node: &SyntaxNode) -> Parsed<UiValue> {
        if matches!(node.kind(), K::Name | K::NameExpr) {
            let name = if node.kind() == K::Name {
                node.clone()
            } else {
                self.get(node, K::Name)?
            };
            self.at(&name).ensure(
                child(&name, K::Turbofish).is_none(),
                "theme names cannot take type arguments",
            )?;
            return Ok(UiValue::from(compact(&name)));
        }
        // TODO(wave-4-cutover): Require nominal theme names.
        let token = need(
            strings(node)
                .next()
                .filter(|_| node.kind() == K::LiteralExpr),
            self.at(node),
            "expected a theme name",
        )?;
        self.string(&token).map(UiValue::from)
    }

    fn append_theme_list(
        &self,
        list: &SyntaxNode,
        names: &mut Vec<UiValue>,
        remaining: &mut usize,
        depth: usize,
    ) -> Parsed<()> {
        for item in list.children() {
            let span = self.at(&item);
            let spread = item.kind() == K::ListSpread;
            if depth != 0 || spread {
                span.ensure(*remaining > 0, "theme list expansion limit exceeded")?;
                *remaining -= 1;
            }
            if !spread {
                names.push(self.theme_name(&item)?);
                continue;
            }
            let operand = need(
                expressions(&item).next(),
                span,
                "missing theme spread operand",
            )?;
            let span = self.at(&operand);
            span.ensure(
                depth < ParseLimits::default().max_depth,
                "theme list nesting limit exceeded",
            )?;
            let value = if operand.kind() == K::NameExpr {
                let name = compact(&self.get(&operand, K::Name)?);
                self.const_initializers.get(name.as_str()).ok_or_else(|| {
                    invalid(
                        span,
                        format!("theme spread `{name}` must name a local const list"),
                    )
                })?
            } else {
                &operand
            };
            span.ensure(
                value.kind() == K::ListExpr,
                "theme spread requires a list literal or a local const with a list literal initializer",
            )?;
            self.append_theme_list(value, names, remaining, depth + 1)?;
        }
        Ok(())
    }

    pub(super) fn input_seat(&self, node: &SyntaxNode, entries: &mut Vec<Entry>) -> Parsed<()> {
        self.at(node).ensure(
            !entries.iter().any(|entry| entry.field() == "@input-seat"),
            "duplicate input seat role",
        )?;
        let role = self.ident(&self.get(node, K::DirectivePayload)?, 0)?;
        entries.push(self.literal(node, Some("@input-seat"), role));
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
        let mut tail = tokens(node);
        let else_at = tail
            .find(|token| token.text() == "else")
            .map(|token| token.range().start);
        let else_has_block = tail.any(|token| token.kind() == K::LBrace);
        let (first, second): (Vec<_>, Vec<_>) = structural_items(node)
            .partition(|item| else_at.is_none_or(|at| item.range().start < at));
        let mut entries = vec![self.value(&test, None)?];
        self.structural_directives(node, &mut entries, |directive| {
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
            if !else_has_block
                && let [branch] = second.as_slice()
                && branch.kind() == K::IfNode
            {
                return self.branches(branch, true, out);
            }
            let mut entries = Vec::new();
            self.structural_directives(node, &mut entries, |directive| {
                directive.range().start > at
            })?;
            if !entries.iter().any(|entry| entry.field() == "@site-key") {
                entries.push(self.literal(node, Some("@derived-key"), format!("{anchor}:else")));
            }
            let body = self.body(&second, false)?;
            out.push(self.node(node, "else", entries, body));
        }
        Ok(())
    }

    fn structural_directives(
        &self,
        node: &SyntaxNode,
        entries: &mut Vec<Entry>,
        test: impl Fn(&SyntaxNode) -> bool,
    ) -> Parsed<()> {
        let directives = node
            .children()
            .filter(|child| matches!(child.kind(), K::DirectiveAttachment | K::StandaloneLeaf));
        for branch in directives.filter(test) {
            match directive_key(&branch).as_deref() {
                Some("anchor") => self.push_source_anchor(&branch, entries)?,
                Some("bounded") => {
                    self.at(&branch).ensure(
                        !entries.iter().any(|entry| entry.field() == "@bounded-max"),
                        "duplicate bounded loop maximum",
                    )?;
                    let payload = self.get(&branch, K::DirectivePayload)?;
                    let field = self.get(&payload, K::DirectiveField)?;
                    let entry =
                        self.static_count(&field, "@bounded-max", "invalid bounded loop maximum")?;
                    entry.span.ensure(
                        !matches!(&entry.value, PropExpr::Literal(UiValue::U64(max)) if *max > u64::from(u32::MAX)),
                        "invalid bounded loop maximum",
                    )?;
                    entries.push(entry);
                }
                Some("key" | "branch") => self.push_site_key(&branch, entries)?,
                Some("virtual") => {
                    let payload = self.get(&branch, K::DirectivePayload)?;
                    self.virtual_fields(&branch, &payload, entries)?;
                }
                Some("deprecated") if node.kind() == K::Slot => {}
                key => {
                    return Err(self.error(
                        &branch,
                        format!(
                            "unsupported structural directive @{}",
                            key.unwrap_or_default()
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn push_site_key(&self, node: &SyntaxNode, entries: &mut Vec<Entry>) -> Parsed<()> {
        self.at(node).ensure(
            !entries.iter().any(|entry| entry.field() == "@site-key"),
            "duplicate structural key attachment",
        )?;
        let payload = self.get(node, K::DirectivePayload)?;
        let label = need(
            strings(&payload).next(),
            self.at(node),
            "missing structural key",
        )?;
        entries.push(self.literal(node, Some("@site-key"), self.string(&label)?));
        Ok(())
    }

    fn node_match(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let mut entries = self.match_tests(node)?;
        self.structural_directives(node, &mut entries, |_| true)?;
        if !entries.iter().any(|entry| entry.field() == "@site-key") {
            let scrutinees = expressions(node)
                .map(|expr| compact(&expr))
                .collect::<Vec<_>>()
                .join(",");
            entries.push(self.literal(node, Some("@derived-key"), format!("match:{scrutinees}")));
        }
        let mut arms = Vec::new();
        for arm in structural_items(node) {
            if arm.kind() == K::NodeArm {
                let mut entries = vec![self.arm_pattern(&arm)?];
                self.structural_directives(&arm, &mut entries, |_| true)?;
                let body = self.body(&structural_items(&arm).collect::<Vec<_>>(), false)?;
                arms.push(self.node(&arm, "match-arm", entries, body));
            } else {
                arms.extend(self.body(&[arm], false)?);
            }
        }
        Ok(self.node(node, "match", entries, arms))
    }

    fn match_tests(&self, node: &SyntaxNode) -> Parsed<Vec<Entry>> {
        let tests = expressions(node).collect::<Vec<_>>();
        self.at(node)
            .ensure(!tests.is_empty(), "missing match scrutinee")?;
        let name = (tests.len() > 1).then_some("test");
        tests
            .iter()
            .map(|test| self.value_with_unit(test, name))
            .collect()
    }

    fn arm_pattern(&self, arm: &SyntaxNode) -> Parsed<Entry> {
        let mut patterns = arm
            .children()
            .filter(|child| matches!(child.kind(), K::Pattern | K::TuplePattern));
        let first = need(patterns.next(), self.at(arm), "missing match pattern")?;
        let end = patterns
            .last()
            .map_or(first.range().end, |last| last.range().end);
        let range = TextRange::new(first.range().start, end);
        let offset = arm.range().start;
        let pattern = &arm.text()[(range.start - offset) as usize..(range.end - offset) as usize];
        let mut entry = self.literal(&first, Some("@pattern"), pattern.trim());
        entry.span = span(self.file_id, range);
        Ok(entry)
    }

    fn iteration(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let mut values = expressions(node);
        let Some(list) = values.next() else {
            return self.virtual_iteration(node);
        };
        let key = need(values.next(), self.at(node), "missing key expression")?;
        let item = self.ident(node, 1)?;
        let key_text = compact(&key);
        let field = if key_text == item.as_str() {
            ""
        } else {
            let path = if item == "_" {
                Some(key_text.as_str())
            } else {
                key_text
                    .strip_prefix(item.as_str())
                    .and_then(|path| path.strip_prefix('.'))
            };
            path.filter(|path| path.split('.').all(crate::blueprint::namespace_segment))
                .ok_or_else(|| self.error(&key, "loop key must be a stable field of the row"))?
        };
        let mut entries = vec![
            self.value(&list, Some("in"))?,
            self.literal(node, Some("item"), item.as_str()),
            self.literal(&key, Some("key"), field),
        ];
        entries.extend(self.loop_index_entry(node)?);
        self.structural_directives(node, &mut entries, |_| true)?;
        let nested = self.body(&structural_items(node).collect::<Vec<_>>(), false)?;
        Ok(self.node(node, "for", entries, nested))
    }

    fn virtual_iteration(&mut self, node: &SyntaxNode) -> Parsed<Node> {
        let item = self.ident(node, 1)?;
        let mut entries = vec![self.literal(node, Some("item"), item.as_str())];
        entries.extend(self.loop_index_entry(node)?);
        self.structural_directives(node, &mut entries, |_| true)?;
        self.at(node).ensure(
            entries
                .iter()
                .any(|entry| entry.field() == "@virtual-adapter"),
            "adapter-owned loop requires @virtual",
        )?;
        let nested = self.body(&structural_items(node).collect::<Vec<_>>(), false)?;
        Ok(self.node(node, "virtual-for", entries, nested))
    }

    fn loop_index_entry(&self, node: &SyntaxNode) -> Parsed<Option<Entry>> {
        if !has_token(node, K::Comma) {
            return Ok(None);
        }
        let index = self.ident(node, 2)?;
        Ok((index != "_").then(|| self.literal(node, Some("@index"), index.as_str())))
    }

    fn virtual_fields(
        &self,
        directive: &SyntaxNode,
        payload: &SyntaxNode,
        entries: &mut Vec<Entry>,
    ) -> Parsed<()> {
        self.at(directive).ensure(
            !entries
                .iter()
                .any(|entry| entry.field() == "@virtual-adapter"),
            "duplicate virtual adapter attachment",
        )?;
        for field in children(payload, K::DirectiveField) {
            entries.push(self.virtual_field(&field)?);
        }
        Ok(())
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
                let name = match name {
                    "frozen-rows" => "@virtual-frozen-rows",
                    "frozen-cols" => "@virtual-frozen-cols",
                    _ => name,
                };
                self.static_count(field, name, "invalid virtual budget")
            }
            _ => Err(self.error(field, "unsupported virtual field")),
        }
    }

    fn static_count(&self, field: &SyntaxNode, name: &str, message: &'static str) -> Parsed<Entry> {
        if let Some(symbol) = child(field, K::Name) {
            return Ok(self.entry(
                &symbol,
                Some(name),
                PropExpr::Expression(symbol.text().into()),
            ));
        }
        let value = self
            .field_token(field)?
            .text()
            .replace('_', "")
            .parse::<u64>()
            .ok();
        let value = need(value, self.at(field), message)?;
        Ok(self.literal(field, Some(name), UiValue::U64(value)))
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
        self.structural_directives(node, &mut entries, |_| true)?;
        self.push_deprecation(node, &mut entries)?;
        if !entries.iter().any(|entry| entry.field() == "@site-key") {
            let name = entries[0].as_str().unwrap_or_default();
            entries.push(self.literal(node, Some("@derived-key"), format!("slot:{name}")));
        }
        let body = self.body(&structural_items(node).collect::<Vec<_>>(), false)?;
        let mut slot = self.node(node, "slot", entries, body);
        slot.has_block |= slot.flag("@slot-relay");
        Ok(slot)
    }

    fn context(&self, node: &SyntaxNode) -> Parsed<Node> {
        let nominal = child(node, K::Name);
        let mut entries = if let Some(name) = &nominal {
            vec![
                self.literal(name, None, compact(name)),
                self.literal(name, Some("@nominal-context"), true),
            ]
        } else {
            // TODO(wave-4-cutover): Remove quoted context keys after migrating the registries.
            let key = need(strings(node).next(), self.at(node), "missing context key")?;
            vec![self.literal(node, None, self.string(&key)?)]
        };
        let lower_value = |value: &SyntaxNode, field| {
            if nominal.is_some() {
                self.value_with_unit(value, field)
            } else {
                self.value(value, field)
            }
        };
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
                entries.push(lower_value(&value, None)?);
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
            if nominal.is_some()
                && let Some(ty) = child(node, K::TypeExpr)
            {
                entries.push(self.literal(&ty, Some("@type"), compact(&ty)));
            }
            if let Some(value) = expressions(node).next() {
                entries.push(lower_value(&value, Some("default"))?);
            }
            let mut modifiers = tokens(node).skip(1);
            if modifiers
                .next()
                .is_some_and(|token| token.text() == "inout")
            {
                entries.push(self.literal(node, Some("inout"), true));
                if modifiers
                    .next()
                    .is_some_and(|token| token.kind() == K::Bang)
                {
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
        let mut entries = vec![self.literal(node, None, event)];
        let fields = children(node, K::BindField).collect::<Vec<_>>();
        let mut bound_fields = FxHashSet::default();
        let mut bindings = FxHashSet::default();
        for field in &fields {
            let name = self.ident(field, 0)?;
            if fields.len() == 1 && !has_token(field, K::Colon) {
                entries.push(self.literal(field, Some("@event-binder"), name));
                continue;
            }
            let binder = if has_token(field, K::Colon) {
                self.ident(field, 1)?
            } else {
                name.clone()
            };
            self.at(field).ensure(
                bound_fields.insert(name.clone()),
                "duplicate event payload field binding",
            )?;
            self.at(field).ensure(
                binder == "_" || bindings.insert(binder.clone()),
                "duplicate lexical event binding",
            )?;
            entries.push(self.literal(field, Some(&format!("@bind:{name}")), binder));
        }
        Ok(self.node(node, "on", entries, self.event_operations(node)?))
    }

    fn event_operations(&self, node: &SyntaxNode) -> Parsed<Vec<Node>> {
        let owner = child(node, K::Handler).unwrap_or_else(|| node.clone());
        items(&owner).map(|op| self.operation(&op)).collect()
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
                        let mut entry = self.entry(
                            &target,
                            None,
                            PropExpr::Expression(compact(&target).into()),
                        );
                        entry.annotation = Some("@emit-bare".into());
                        entry
                    } else {
                        let mut entry = self.value(&required(values.next())?, None)?;
                        entry.annotation = Some("@emit-dynamic".into());
                        entry
                    };
                    let mut args = vec![action];
                    self.emit_actuals(node, &mut args)?;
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
            K::MatchHandler => {
                let entries = self.match_tests(node)?;
                let arms = children(node, K::HandlerArm)
                    .map(|arm| {
                        Ok(self.node(
                            &arm,
                            "event-arm",
                            vec![self.arm_pattern(&arm)?],
                            self.event_operations(&arm)?,
                        ))
                    })
                    .collect::<Parsed<_>>()?;
                return Ok(self.node(node, "event-match", entries, arms));
            }
            _ => return Err(self.error(node, "unsupported compound event operation")),
        };
        Ok(self.node(node, tag, entries, Vec::new()))
    }

    fn emit_actuals(&self, node: &SyntaxNode, args: &mut Vec<Entry>) -> Parsed<()> {
        let actuals = node.children().filter(|child| {
            child.kind() == K::RecordField || fret_syntax::ast::Expr::cast(child.clone()).is_some()
        });
        // The parenthesized action target is the first expression in the CST.
        let actuals = actuals.skip(usize::from(child(node, K::Name).is_none()));
        let mut fields = FxHashSet::default();
        let mut positional = false;
        for actual in actuals {
            if actual.kind() == K::RecordField {
                self.at(&actual).ensure(
                    !positional,
                    "action payload cannot mix positional and named arguments",
                )?;
                let name = self.ident(&actual, 0)?;
                self.at(&actual).ensure(
                    fields.insert(name.clone()),
                    "duplicate named action payload field",
                )?;
                let value = need(
                    expressions(&actual).next(),
                    self.at(&actual),
                    "missing action payload field value",
                )?;
                args.push(self.value(&value, Some(&format!("@arg:{name}")))?);
            } else {
                self.at(&actual).ensure(
                    fields.is_empty(),
                    "action payload cannot mix positional and named arguments",
                )?;
                self.at(&actual).ensure(
                    !positional,
                    "an action accepts at most one positional payload",
                )?;
                args.push(self.value(&actual, Some("arg"))?);
                positional = true;
            }
        }
        Ok(())
    }
}

fn structural_items(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    items(node).filter(|item| item.kind() != K::StandaloneLeaf)
}
