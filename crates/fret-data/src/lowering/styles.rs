use super::aliases::{STYLE_LET, StyleAliases};
use super::*;
use crate::motion::choreography::syntax::keyframes_reference;
use rustc_hash::FxHashSet;

impl Lower {
    fn layer(&self, node: &SyntaxNode, enclosing: Option<&str>) -> Parsed<Option<SmolStr>> {
        let mut head =
            tokens(node).take_while(|token| !matches!(token.kind(), K::LParen | K::LBrace));
        let explicit = head
            .find(|token| token.text() == "layer")
            .and_then(|_| head.next())
            .map(|token| SmolStr::new(token.text()));
        self.at(node).ensure(
            explicit
                .as_deref()
                .is_none_or(|layer| enclosing.is_none_or(|outer| layer == outer)),
            "conflicting enclosing style layer",
        )?;
        Ok(explicit.or_else(|| enclosing.map(Into::into)))
    }

    pub(super) fn style(
        &self,
        node: &SyntaxNode,
        enclosing: Option<&str>,
        out: &mut Vec<Node>,
    ) -> Parsed<()> {
        self.validate_declaration_attachments(node)?;
        let mut entries = Vec::new();
        for selector in children(node, K::Selector) {
            entries.push(self.literal(&selector, None, selector.text().trim()));
        }
        let layer = self
            .layer(node, enclosing)?
            .or_else(|| self.module_layer.clone());
        if let Some(layer) = layer {
            entries.push(self.literal(node, Some("layer"), layer));
        }
        let start = out.len();
        let mut checks = Vec::new();
        self.style_runs(
            node,
            node,
            &entries,
            (&mut Vec::new(), StyleAliases::default()),
            out,
            &mut checks,
        )?;
        if let Some(first) = out.get_mut(start) {
            first.span = self.at(node);
        }
        let mut anchors = children(node, K::DirectiveAttachment)
            .filter(|attachment| directive_key(attachment).as_deref() == Some("anchor"))
            .peekable();
        if anchors.peek().is_some() {
            if out.len() == start {
                out.push(self.node(node, "style", entries, Vec::new()));
            }
            let mut entries = out[start].entries.to_vec();
            for anchor in anchors {
                self.push_source_anchor(&anchor, &mut entries)?;
            }
            out[start].entries = entries.into();
        }
        out.extend(checks);
        Ok(())
    }

    fn style_runs(
        &self,
        root: &SyntaxNode,
        node: &SyntaxNode,
        entries: &[Entry],
        (token_blocks, mut aliases): (&mut Vec<Node>, StyleAliases),
        out: &mut Vec<Node>,
        checks: &mut Vec<Node>,
    ) -> Parsed<()> {
        let depth = token_blocks.len();
        let declarations: Vec<_> = items(node).collect();
        let is_token_block = |item: &SyntaxNode| {
            item.kind() == K::StandaloneBlock && directive_key(item).as_deref() == Some("tokens")
        };
        if let Some(last) = declarations.iter().rposition(is_token_block) {
            // Tokens scope to the entire block. Their initializers see the aliases above them.
            let mut visible = aliases.clone();
            let mut names = FxHashSet::default();
            for item in &declarations[..=last] {
                if item.kind() == K::Let {
                    visible.declare(self, item, &mut names)?;
                } else if is_token_block(item) {
                    let mut block = self.token_block(item)?;
                    visible.inline_node(&mut block)?;
                    token_blocks.push(block);
                }
            }
        }

        let mut run = Vec::new();
        let mut first = None;
        let emit = |run: &mut Vec<Node>,
                    first: &mut Option<SourceSpan>,
                    blocks: &[Node],
                    out: &mut Vec<Node>| {
            if let Some(span) = first.take() {
                let children = blocks.iter().cloned().chain(run.drain(..)).collect();
                let mut rule = self.node(root, "style", entries.to_vec(), children);
                rule.span = span;
                out.push(rule);
            }
        };
        let mut names = FxHashSet::default();
        for item in declarations {
            match item.kind() {
                K::StandaloneBlock if is_token_block(&item) => {}
                K::NestedStyle => {
                    emit(&mut run, &mut first, token_blocks, out);
                    let predicates = self.get(&item, K::PredRun)?;
                    let mut nested = entries.to_vec();
                    nested.push(self.literal(
                        &predicates,
                        Some("@predicates"),
                        predicates.text().trim(),
                    ));
                    self.style_runs(
                        root,
                        &item,
                        &nested,
                        (token_blocks, aliases.clone()),
                        out,
                        checks,
                    )?;
                }
                K::Let => {
                    let entry = aliases.declare(self, &item, &mut names)?;
                    checks.push(self.node(&item, STYLE_LET, vec![entry], Vec::new()));
                }
                _ => {
                    first.get_or_insert(self.at(&item));
                    let start = run.len();
                    self.style_item(&item, &mut run)?;
                    for declaration in &mut run[start..] {
                        aliases.inline_node(declaration)?;
                    }
                }
            }
        }
        emit(&mut run, &mut first, token_blocks, out);
        token_blocks.truncate(depth);
        Ok(())
    }

    pub(super) fn style_properties(&self, node: &SyntaxNode) -> Parsed<Vec<Node>> {
        let mut properties = Vec::new();
        for item in items(node) {
            self.style_item(&item, &mut properties)?;
        }
        Ok(properties)
    }

    fn style_item(&self, item: &SyntaxNode, properties: &mut Vec<Node>) -> Parsed<()> {
        match item.kind() {
            K::Property => {
                for mut entry in self.property(item)? {
                    let tag = entry.name.take().unwrap_or_default();
                    if crate::schema::property_kind("", &tag, &[])
                        == Some(crate::schema::PropType::Asset)
                        && let PropExpr::Literal(UiValue::Str(uri)) = &entry.value
                    {
                        entry.value = PropExpr::Asset(
                            AssetRef::new(uri)
                                .map_err(|error| self.error(item, error.to_string()))?,
                        );
                    }
                    properties.push(self.node(item, tag, vec![entry], Vec::new()));
                }
            }
            K::StandaloneLeaf => properties.push(self.motion(item)?),
            K::EmitOp => {
                let mut marker = self.operation(item)?;
                let target = &mut Arc::make_mut(&mut marker.entries)[0];
                if target.annotation.as_deref() == Some("@emit-bare")
                    && let PropExpr::Expression(alias) = &target.value
                    && let Some((action, _)) = self.actions.get(alias)
                {
                    target.value = PropExpr::Literal(UiValue::from(action.as_str()));
                }
                properties.push(marker);
            }
            _ => return Err(self.error(item, "unsupported style declaration")),
        }
        Ok(())
    }

    pub(super) fn token_block(&self, node: &SyntaxNode) -> Parsed<Node> {
        let mut values = Vec::new();
        let mut seen = FxHashSet::default();
        for prop in node.children().filter(|child| {
            matches!(
                child.kind(),
                K::TokenDefinition | K::TokenExport | K::TokenOverride
            )
        }) {
            let key = self.get(&prop, K::TokenPath)?;
            let parse = fret_syntax::parse_expr(&format!("$({})", key.text()));
            let query = self.get(&parse.root(), K::Query)?;
            let path = crate::expr::query_path(&query)
                .map_err(|error| self.error(&prop, error.to_string()))?;
            let mut path = need(path, self.at(&key), "missing token path")?;
            if prop.kind() == K::TokenOverride {
                let prefix = tokens(&prop)
                    .filter(|token| matches!(token.kind(), K::Ident | K::ColonColon))
                    .skip(1)
                    .map(|token| token.text().to_owned())
                    .collect::<String>();
                path = format!("${prefix}{}", &path[1..]).into();
            }
            self.at(&prop)
                .ensure(seen.insert(path.clone()), "duplicate token")?;
            let expr = need(
                expressions(&prop).next(),
                self.at(&prop),
                "missing token value",
            )?;
            let mut entries = vec![self.value(&expr, None)?];
            match prop.kind() {
                K::TokenExport => {
                    let ty = self.get(&prop, K::TypeExpr)?;
                    entries.push(self.literal(&ty, Some("@type"), compact(&ty)));
                }
                K::TokenOverride => {
                    entries.push(self.literal(&prop, Some("@token-override"), true))
                }
                _ => {}
            }
            let mut token = self.node(&prop, path, entries, Vec::new());
            token.exported = prop.kind() == K::TokenExport;
            values.push(token);
        }
        Ok(self.node(node, "tokens", Vec::new(), values))
    }

    pub(super) fn motion(&self, node: &SyntaxNode) -> Parsed<Node> {
        let tag = directive_key(node).unwrap_or_default();
        let payload = self.get(node, K::DirectivePayload)?;
        let mut entries = Vec::new();
        let tag = match tag.as_str() {
            "transition" => {
                entries.push(self.literal(
                    &payload,
                    None,
                    compact(&self.get(&payload, K::SurfaceKey)?),
                ));
                let duration = need(
                    tokens(&payload).find(|token| token.kind() == K::NumCandidate),
                    self.at(node),
                    "missing duration",
                )?;
                let curve = need(
                    strings(&payload).next(),
                    self.at(node),
                    "missing transition curve",
                )?;
                let span = span(self.file_id, duration.range());
                let milliseconds = crate::value::normalize_numeric(duration.text())
                    .and_then(|text| crate::blueprint::literal_string(&text).flatten())
                    .filter(|value| matches!(value, UiValue::F64(_)));
                entries.push(Entry {
                    name: None,
                    value: PropExpr::Literal(need(
                        milliseconds,
                        span,
                        "expected a duration in ms or s",
                    )?),
                    annotation: None,
                    span,
                });
                entries.push(self.literal(&payload, None, self.string(&curve)?));
                tag
            }
            "cue" => {
                let trigger = compact(&self.get(&payload, K::SurfaceKey)?);
                let uri = need(
                    expressions(&payload).next(),
                    self.at(node),
                    "missing cue URI",
                )?;
                let mut entry = self.value(&uri, None)?;
                if let Some(uri) = entry.as_str() {
                    entry.value = PropExpr::Asset(
                        AssetRef::new(uri).map_err(|error| self.error(node, error.to_string()))?,
                    );
                }
                entries.push(entry);
                for field in children(&payload, K::DirectiveField) {
                    let name = self.field_name(&field)?;
                    entries.push(self.field_entry(&field, &name)?);
                }
                if node
                    .parent()
                    .is_some_and(|parent| parent.kind() == K::Frame)
                {
                    self.at(node)
                        .ensure(trigger == "marker", "expected a frame marker cue")?;
                    "cue".into()
                } else {
                    format!("cue-{trigger}").into()
                }
            }
            "animation" => {
                let mut phase = None;
                for field in children(&payload, K::DirectiveField) {
                    let name = self.field_name(&field)?;
                    match name.as_str() {
                        "phase" => {
                            phase = self.field_entry(&field, &name)?.as_str().map(SmolStr::new);
                        }
                        "frames" => entries.insert(0, keyframes_reference(&field, self.file_id)?),
                        "delay" => {
                            let expr = need(
                                expressions(&field).next(),
                                self.at(&field),
                                "missing animation delay",
                            )?;
                            entries.push(self.value_with_unit(&expr, Some(&name))?);
                        }
                        _ => entries.push(self.field_entry(&field, &name)?),
                    }
                }
                match phase.as_deref() {
                    Some("exit") => {
                        entries.retain(|entry| entry.field() != "track");
                        "exit".into()
                    }
                    Some("layout") => {
                        return Err(self.error(node, "layout keyframe tracks are not supported"));
                    }
                    _ => tag,
                }
            }
            _ => return Err(self.error(node, format!("unsupported style directive @{tag}"))),
        };
        Ok(self.node(node, tag, entries, Vec::new()))
    }

    pub(super) fn field_entry(&self, field: &SyntaxNode, name: &str) -> Parsed<Entry> {
        if let Some(expr) = expressions(field).next() {
            return self.value(&expr, Some(name));
        }
        if let Some(value) = strings(field).next() {
            return Ok(self.literal(field, Some(name), self.string(&value)?));
        }
        if let Some(key) = children(field, K::SurfaceKey).nth(1) {
            return Ok(self.literal(field, Some(name), compact(&key)));
        }
        let value = self.field_token(field)?;
        Ok(match value.text() {
            "true" => self.literal(field, Some(name), true),
            "false" => self.literal(field, Some(name), false),
            text if value.kind() == K::NumCandidate => {
                let number = crate::value::normalize_numeric(text).and_then(|text| {
                    text.parse::<i64>()
                        .map(UiValue::I64)
                        .or_else(|_| text.parse::<u64>().map(UiValue::U64))
                        .ok()
                });
                self.literal(
                    field,
                    Some(name),
                    need(number, self.at(field), "directive integer is out of range")?,
                )
            }
            text => self.literal(field, Some(name), text),
        })
    }

    pub(super) fn keyframes(&self, node: &SyntaxNode) -> Parsed<Node> {
        let offset = usize::from(
            tokens(node)
                .next()
                .is_some_and(|token| token.text() == "export"),
        );
        let name = self.ident(node, offset + 1)?;
        let mut offsets = FxHashSet::default();
        let mut frames = Vec::new();
        for frame in children(node, K::Frame) {
            let value = need(
                tokens(&frame).next(),
                self.at(&frame),
                "missing keyframe offset",
            )?;
            let spelling = need(
                crate::value::normalize_numeric(value.text()),
                self.at(&frame),
                "invalid keyframe offset",
            )?;
            let spelling = spelling.as_ref();
            let value = match spelling {
                "from" => 0.,
                "to" => 1.,
                text => text
                    .strip_suffix('%')
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|value| (0. ..=100.).contains(value))
                    .map(|value| value / 100.)
                    .ok_or_else(|| {
                        self.error(&frame, "keyframe offset must be from, to or 0%..100%")
                    })?,
            };
            self.at(&frame)
                .ensure(offsets.insert(value.to_bits()), "duplicate keyframe offset")?;
            if spelling != "to"
                && (value != 1.0 || !exact_terminal_percent(spelling))
                && let Some(emit) = child(&frame, K::EmitOp)
            {
                return Err(self.error(&emit, "keyframes emit is allowed only at to or 100%"));
            }
            frames.push(self.node(
                &frame,
                "at",
                vec![self.literal(&frame, None, value)],
                self.style_properties(&frame)?,
            ));
        }
        Ok(self.node(
            node,
            "keyframes",
            vec![self.literal(node, None, name.as_str())],
            frames,
        ))
    }

    pub(super) fn keymap(&self, node: &SyntaxNode) -> Parsed<Node> {
        let mut bindings = Vec::new();
        for item in items(node) {
            self.at(&item).ensure(
                directive_key(&item).as_deref() == Some("shortcut"),
                "expected @shortcut",
            )?;
            let payload = self.get(&item, K::DirectivePayload)?;
            let chord = need(
                strings(&payload).next(),
                self.at(&item),
                "missing shortcut chord",
            )?;
            let action = need(
                expressions(&payload).next(),
                self.at(&item),
                "missing shortcut action",
            )?;
            self.at(&action).ensure(
                matches!(action.kind(), K::NameExpr | K::CallExpr),
                "shortcut requires an action name or call",
            )?;
            let alias = compact(&self.get(&action, K::Name)?);
            let command = self
                .actions
                .get(alias.as_str())
                .map_or(alias.as_str(), |(name, _)| name.as_str());
            let mut entries = vec![
                self.literal(&item, None, self.string(&chord)?),
                self.literal(&action, None, command),
            ];
            if action.kind() == K::CallExpr {
                entries[1].annotation = Some("@shortcut-call".into());
                if let Some(args) = self.shortcut_arguments(&action)? {
                    entries.push(args);
                }
            }
            for field in children(&payload, K::DirectiveField) {
                let name = self.field_name(&field)?;
                entries.push(self.field_entry(&field, &name)?);
            }
            bindings.push(self.node(&item, "bind", entries, Vec::new()));
        }
        let entries = tokens(node)
            .filter(|token| token.kind() == K::Ident)
            .nth(1)
            .map(|token| self.literal(node, None, token.text()))
            .into_iter()
            .collect();
        Ok(self.node(node, "keymap", entries, bindings))
    }

    fn shortcut_arguments(&self, call: &SyntaxNode) -> Parsed<Option<Entry>> {
        let mut positional = expressions(call);
        let first = positional.next();
        if child(call, K::RecordField).is_none() {
            self.at(call).ensure(
                positional.next().is_none(),
                "shortcut expects one positional payload",
            )?;
            return first
                .map(|value| self.value(&value, Some("args")))
                .transpose();
        }
        self.at(call).ensure(
            first.is_none(),
            "shortcut cannot mix positional and named payload arguments",
        )?;
        let mut delimiters = tokens(call);
        let open = need(
            delimiters.find(|token| token.kind() == K::LParen),
            self.at(call),
            "missing opening shortcut delimiter",
        )?;
        let close = need(
            delimiters.find(|token| token.kind() == K::RParen),
            self.at(call),
            "missing closing shortcut delimiter",
        )?;
        let text = call.text();
        let start = call.range().start;
        let fields =
            &text[(open.range().end - start) as usize..(close.range().start - start) as usize];
        Ok(Some(Entry {
            name: Some("args".into()),
            annotation: Some("@shortcut-fields".into()),
            value: PropExpr::Expression(format!("{{{fields}}}").into()),
            span: span(
                self.file_id,
                TextRange::new(open.range().start, close.range().end),
            ),
        }))
    }
}

fn exact_terminal_percent(spelling: &str) -> bool {
    let Some(number) = spelling.strip_suffix('%') else {
        return false;
    };
    let (mantissa, exponent) = number
        .split_once(['e', 'E'])
        .map_or((number, Some(0)), |(m, e)| (m, e.parse::<i64>().ok()));
    let significant = mantissa.trim_start_matches(['0', '.']);
    let Some(trailing) = significant.strip_prefix('1') else {
        return false;
    };
    // The first significant digit must be the hundreds digit after applying the exponent.
    let integer_digits = mantissa.split('.').next().unwrap_or_default().len() as i64;
    let leading_zeros = mantissa[..mantissa.len() - significant.len()]
        .bytes()
        .filter(|&byte| byte == b'0')
        .count() as i64;
    exponent == Some(3 - integer_digits + leading_zeros)
        && trailing.bytes().all(|byte| matches!(byte, b'0' | b'.'))
}
