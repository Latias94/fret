use super::*;
use rustc_hash::FxHashSet;

impl Lower {
    pub(super) fn recipe(
        &self,
        node: &SyntaxNode,
        out: &mut Vec<Node>,
        enclosing: Option<&str>,
    ) -> Parsed<()> {
        let layer = self.layer(node, enclosing)?;
        let mut axes = FxHashMap::default();
        for axis in children(node, K::RecipeAxis) {
            let name = compact(&self.get(&axis, K::SurfaceKey)?);
            let mut values = FxHashSet::default();
            for value in strings(&axis) {
                let value = self.string(&value)?;
                self.at(&axis)
                    .ensure(values.insert(value), "duplicate recipe axis value")?;
            }
            self.at(&axis)
                .ensure(axes.insert(name, values).is_none(), "duplicate recipe axis")?;
        }
        let exported = tokens(node)
            .next()
            .is_some_and(|token| token.text() == "export");
        for case in children(node, K::RecipeCase) {
            let mut tests = Vec::new();
            if let Some(value) = strings(&case).next() {
                self.at(&case).ensure(
                    axes.len() == 1,
                    "positional recipe case requires exactly one axis",
                )?;
                let name = need(axes.keys().next(), self.at(&case), "missing recipe axis")?;
                tests.push((name.clone(), self.string(&value)?));
            }
            for test in children(&case, K::AxisTest) {
                let name = compact(&self.get(&test, K::SurfaceKey)?);
                let value = need(strings(&test).next(), self.at(&test), "missing case value")?;
                self.at(&test).ensure(
                    !tests.iter().any(|(previous, _)| *previous == name),
                    "duplicate axis in recipe case",
                )?;
                tests.push((name, self.string(&value)?));
            }
            for (axis, value) in &tests {
                self.at(&case).ensure(
                    axes.get(axis).is_some_and(|values| values.contains(value)),
                    "recipe test is outside its declared axis",
                )?;
            }
            for rule in children(&case, K::SharedStyle) {
                let mut rule = self.style(&rule, layer.as_deref(), &tests, false)?;
                rule.exported = exported;
                out.push(rule);
            }
        }
        Ok(())
    }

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
        axes: &[(String, String)],
        _inline: bool,
    ) -> Parsed<Node> {
        let mut entries = Vec::new();
        for selector in children(node, K::Selector) {
            entries.push(self.literal(&selector, None, selector.text().trim()));
        }
        if let Some(layer) = self.layer(node, enclosing)? {
            entries.push(self.literal(node, Some("layer"), layer.as_str()));
        }
        for (axis, value) in axes {
            entries.push(self.literal(node, Some(&format!("@axis:{axis}")), value.as_str()));
        }
        let properties = self.style_properties(node)?;
        Ok(self.node(node, "style", entries, properties))
    }

    pub(super) fn style_properties(&self, node: &SyntaxNode) -> Parsed<Vec<Node>> {
        let mut properties = Vec::new();
        for item in items(node) {
            match item.kind() {
                K::Property => {
                    for mut entry in self.property(&item)? {
                        let tag = entry.name.take().unwrap_or_default();
                        if crate::schema::property_kind("", &tag, &[])
                            == Some(crate::schema::PropType::Asset)
                            && let PropExpr::Literal(UiValue::Str(uri)) = &entry.value
                        {
                            entry.value = PropExpr::Asset(
                                AssetRef::new(uri)
                                    .map_err(|error| self.error(&item, error.to_string()))?,
                            );
                        }
                        properties.push(self.node(&item, tag, vec![entry], Vec::new()));
                    }
                }
                K::StandaloneLeaf => properties.push(self.motion(&item)?),
                K::StandaloneBlock if directive_key(&item).as_deref() == Some("tokens") => {
                    properties.push(self.token_block(&item)?)
                }
                K::EmitOp => properties.push(self.operation(&item)?),
                _ => return Err(self.error(&item, "unsupported Native style declaration")),
            }
        }
        Ok(properties)
    }

    pub(super) fn token_block(&self, node: &SyntaxNode) -> Parsed<Node> {
        let mut values = Vec::new();
        let mut seen = FxHashSet::default();
        for prop in children(node, K::Property) {
            let key = self.get(&prop, K::TokenPath)?;
            let parse = fret_syntax::parse_expr(&format!("$({})", key.text()));
            let query = self.get(&parse.root(), K::Query)?;
            let path = crate::expr::native_query_path(&query)
                .map_err(|error| self.error(&prop, error.to_string()))?;
            let path = need(path, self.at(&key), "missing token path")?;
            self.at(&prop)
                .ensure(seen.insert(path.clone()), "duplicate token")?;
            let expr = need(
                expressions(&prop).next(),
                self.at(&prop),
                "missing token value",
            )?;
            values.push(self.node(&prop, path, vec![self.value(&expr, None)?], Vec::new()));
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
                let milliseconds = crate::blueprint::literal_string(duration.text())
                    .flatten()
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
                    let name = self.ident(&field, 0)?;
                    entries.push(self.field_entry(&field, &name)?);
                }
                format!("cue-{trigger}").into()
            }
            "animation" => {
                let mut phase = None;
                for field in children(&payload, K::DirectiveField) {
                    let name = self.ident(&field, 0)?;
                    let mut entry = self.field_entry(&field, &name)?;
                    match name.as_str() {
                        "phase" => phase = entry.as_str().map(SmolStr::new),
                        "frames" => {
                            entry.name = None;
                            entries.insert(0, entry);
                        }
                        _ => entries.push(entry),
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
        let value = need(
            tokens(field).nth(2),
            self.at(field),
            "missing directive field value",
        )?;
        Ok(match value.text() {
            "true" => self.literal(field, Some(name), true),
            "false" => self.literal(field, Some(name), false),
            text => {
                if let Ok(number) = text.parse::<i64>() {
                    self.literal(field, Some(name), number)
                } else {
                    self.literal(field, Some(name), text)
                }
            }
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
            let value = match value.text() {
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
            let mut entries = vec![
                self.literal(&item, None, self.string(&chord)?),
                self.value(&action, None)?,
            ];
            for field in children(&payload, K::DirectiveField) {
                let name = self.ident(&field, 0)?;
                entries.push(self.field_entry(&field, &name.replace('_', "-"))?);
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
}
