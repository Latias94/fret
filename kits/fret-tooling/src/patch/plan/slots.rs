use super::syntax::declaration_range;
use super::*;
use crate::catalog::canonical_descriptor_property;

impl Planner<'_> {
    pub(super) fn property(
        &mut self,
        target: &Resolved,
        slot: &PatchPropertySlot,
        expect: &PatchExpect,
        replacement: &str,
    ) -> Result<()> {
        let (path, actual) = match slot {
            PatchPropertySlot::Bare { property } => (property, false),
            PatchPropertySlot::Actual { property } => (property, true),
        };
        let mut segments = path.split('.');
        let property = segments
            .next()
            .filter(|name| fret_syntax::is_value_name(name))
            .ok_or_else(|| conflict("expected a property key"))?;
        let fields: Vec<_> = segments.collect();
        if !fields.iter().all(|name| fret_syntax::is_value_name(name)) {
            return Err(conflict("invalid record field path"));
        }
        let body =
            if actual {
                if target.node.kind() != K::Node {
                    return Err(conflict("named arguments require a node"));
                }
                child(&target.node, K::Actuals)
            } else {
                Some(property_body(&target.node).ok_or_else(|| {
                    conflict("bare properties require a skin, when, part, or frame")
                })?)
            };
        let list = body.as_ref();
        let property_name = self.canonical(target, property)?;
        let mut candidates = Vec::new();
        for node in list
            .into_iter()
            .flat_map(SyntaxNode::children)
            .filter(|node| node.kind() == if actual { K::Actual } else { K::Property })
        {
            if let Some(key) = key(&node)
                && self.canonical(target, &key)? == property_name
            {
                candidates.push(node);
            }
        }
        let old = slot_candidate(candidates)?;
        if !fields.is_empty() {
            let old = old.ok_or_else(|| conflict("record property is missing"))?;
            return self.record_property(target, &old, &fields, expect, replacement);
        }
        self.claim_slot(target, SlotFamily::Property, &property_name)?;
        check_expect(old.as_ref(), expect, true)?;
        let fragment = if actual {
            Fragment::actual(replacement)?
        } else {
            Fragment::property(replacement)?
        };
        let new_name =
            key(&fragment.node).ok_or_else(|| conflict("replacement must name a property"))?;
        if self.canonical(target, &new_name)? != property_name {
            return Err(conflict(
                "replacement changes the addressed canonical property",
            ));
        }
        if let Some(old) = old {
            return self.replace_syntax(&target.input, &old, &fragment.node);
        }
        let text = declaration(&fragment.node);
        if actual {
            if let Some(list) = list {
                self.append_comma(&target.input, list, K::RParen, text)
            } else {
                let end = target
                    .node
                    .children()
                    .filter(|node| matches!(node.kind(), K::Ref | K::Name))
                    .last()
                    .ok_or_else(|| conflict("node has no name"))?
                    .range()
                    .end;
                self.insert_at(&target.input, end, format!("({text})"))
            }
        } else {
            self.append_to_list(
                &target.input,
                list.ok_or_else(|| conflict("missing property body"))?,
                text,
            )
        }
    }

    fn record_property(
        &mut self,
        target: &Resolved,
        root_property: &SyntaxNode,
        fields: &[&str],
        expect: &PatchExpect,
        replacement: &str,
    ) -> Result<()> {
        let mut record = record_value(root_property)
            .ok_or_else(|| conflict("property has no explicit record value"))?;
        let Some((field, parents)) = fields.split_last() else {
            return Err(conflict("expected a record field"));
        };
        for parent in parents {
            let old =
                find_field(&record, parent)?.ok_or_else(|| conflict("record path is missing"))?;
            record = record_value(&old)
                .ok_or_else(|| conflict("record path crosses a non-record value"))?;
        }
        let old = find_field(&record, field)?;
        let location = Resolved {
            input: target.input.clone(),
            node: record.clone(),
        };
        self.claim_slot(&location, SlotFamily::Property, field)?;
        check_expect(old.as_ref(), expect, false)?;
        let fragment = Fragment::record_field(replacement)?;
        if key(&fragment.node).as_deref() != Some(*field) {
            return Err(conflict("replacement changes the addressed record field"));
        }
        if let Some(old) = old {
            self.replace_syntax(&target.input, &old, &fragment.node)
        } else {
            self.append_comma(
                &target.input,
                &record,
                K::RBrace,
                declaration(&fragment.node),
            )
        }
    }

    fn append_comma(
        &mut self,
        input: &Input,
        list: &SyntaxNode,
        closer: K,
        text: &str,
    ) -> Result<()> {
        let close = closing_token(list, closer)?;
        let previous = list
            .children_with_tokens()
            .filter(|element| !element.kind().is_trivia() && element.range().start < close)
            .last();
        let separator = if previous
            .is_some_and(|token| matches!(token.kind(), K::LParen | K::LBrace | K::Comma))
        {
            ""
        } else {
            ", "
        };
        self.insert_at(input, close, format!("{separator}{text}"))
    }

    fn canonical(&self, target: &Resolved, name: &str) -> Result<String> {
        canonical(
            self.snapshot,
            self.document(&target.input),
            &target.node,
            name,
        )
    }

    pub(super) fn value(
        &mut self,
        target: &PatchTarget,
        family: SlotFamily,
        name: &str,
        expect: &PatchExpect,
        replacement: &str,
    ) -> Result<()> {
        let target = self.resolve(target)?;
        let kind = match family {
            SlotFamily::State => K::State,
            SlotFamily::Default if matches!(target.node.kind(), K::Skin | K::SkinParam) => {
                K::SkinParam
            }
            SlotFamily::Default => K::Param,
            SlotFamily::Computed => K::Computed,
            _ => return Err(conflict("expected state, default, or computed slot")),
        };
        let direct = target.node.kind() == kind;
        let list = if direct {
            target.node.parent().cloned()
        } else {
            match target.node.kind() {
                K::Component if family == SlotFamily::Default => child(&target.node, K::CompParams),
                K::Component => child(&target.node, K::ComponentBody),
                K::Module | K::CompParams | K::ComponentBody | K::Skin => Some(target.node.clone()),
                _ => None,
            }
        }
        .ok_or_else(|| {
            conflict("value slot requires a module, component, skin, or named declaration")
        })?;
        let old = if direct {
            if declaration_name(&target.node).as_deref() != Some(name) {
                return Err(conflict("target declaration has a different name"));
            }
            Some(target.node.clone())
        } else {
            slot_candidate(
                list.children()
                    .filter(|node| {
                        node.kind() == kind && declaration_name(node).as_deref() == Some(name)
                    })
                    .collect(),
            )?
        };
        let container = Resolved {
            input: target.input.clone(),
            node: list.clone(),
        };
        self.claim_slot(&container, family, name)?;
        if family == SlotFamily::Default {
            return self.default_value(target, old, expect, replacement);
        }
        check_expect(old.as_ref(), expect, false)?;
        let parent = &list;
        let fragment = Fragment::in_parent(
            parent,
            old.as_ref().unwrap_or(parent),
            old.is_some(),
            replacement,
        )?;
        if fragment.node.kind() != kind || declaration_name(&fragment.node).as_deref() != Some(name)
        {
            return Err(conflict("replacement changes the declaration slot"));
        }
        if let Some(old) = old {
            self.replace_syntax(&target.input, &old, &fragment.node)
        } else {
            self.append_to_list(&target.input, &list, declaration(&fragment.node))
        }
    }

    fn default_value(
        &mut self,
        target: Resolved,
        old: Option<SyntaxNode>,
        expect: &PatchExpect,
        replacement: &str,
    ) -> Result<()> {
        let param = old.ok_or_else(|| conflict("default target parameter is missing"))?;
        let old_default = ast::child::<ast::Expr>(&param)
            .map(|expression| ast::AstNode::syntax(&expression).clone());
        check_expect(old_default.as_ref(), expect, false)?;
        let parsed = check_parse(fret_syntax::parse_expr(replacement))?;
        let new_default = ast::child::<ast::Expr>(&parsed.root())
            .ok_or_else(|| conflict("replacement is not a default expression"))?;
        let new_default = ast::AstNode::syntax(&new_default);
        if let Some(old_default) = old_default {
            self.replace_syntax(&target.input, &old_default, new_default)
        } else {
            let typ = child(&param, K::TypeExpr)
                .ok_or_else(|| conflict("parameter has no declared type"))?;
            self.insert_at(
                &target.input,
                declaration_range(&typ).end,
                format!(" = {}", declaration(new_default)),
            )
        }
    }

    pub(super) fn endpoint(
        &mut self,
        target: &PatchTarget,
        endpoint: &str,
        expect: &PatchExpect,
        replacement: &str,
    ) -> Result<()> {
        let target = self.resolve(target)?;
        if target.node.kind() != K::Node {
            return Err(conflict("public endpoint requires a node attachment"));
        }
        self.claim_slot(&target, SlotFamily::Endpoint, endpoint)?;
        let old = slot_candidate(
            target
                .node
                .children()
                .filter(|node| endpoint_name(node).as_deref() == Some(endpoint))
                .collect(),
        )?;
        check_expect(old.as_ref(), expect, false)?;
        let fragment = Fragment::part_spec(replacement)?;
        if endpoint_name(&fragment.node).as_deref() != Some(endpoint) {
            return Err(conflict(
                "replacement must declare the addressed public endpoint",
            ));
        }
        if let Some(old) = old {
            self.replace_syntax(&target.input, &old, &fragment.node)
        } else {
            let header = target
                .node
                .children()
                .take_while(|node| node.kind() != K::NodeBody)
                .last()
                .ok_or_else(|| conflict("node has no header"))?;
            self.insert_at(
                &target.input,
                declaration_range(&header).end,
                format!(" {}", declaration(&fragment.node)),
            )
        }
    }

    fn append_to_list(&mut self, input: &Input, list: &SyntaxNode, text: &str) -> Result<()> {
        let source = self.source(input);
        let newline = line_ending(source);
        if list.kind() == K::Module {
            let end = list.range().end;
            let prefix = if source.ends_with('\n') { "" } else { newline };
            return self.insert_at(input, end, format!("{prefix}{text}{newline}"));
        }
        let close = closing_token(list, K::RBrace)?;
        let (pos, prefix, suffix) = super::insertion_layout(source, close, "    ");
        self.insert_at(input, pos, format!("{prefix}{text}{suffix}"))
    }

    fn insert_at(&mut self, input: &Input, offset: u32, text: String) -> Result<()> {
        self.write(input, TextRange::new(offset, offset), text)
    }
}

fn closing_token(node: &SyntaxNode, kind: K) -> Result<u32> {
    tokens(node)
        .filter(|token| token.kind() == kind)
        .last()
        .map(|token| token.range().start)
        .ok_or_else(|| conflict("missing closing delimiter"))
}

fn property_body(node: &SyntaxNode) -> Option<SyntaxNode> {
    match node.kind() {
        K::Skin => child(node, K::SkinBody),
        K::PartSkin | K::OverridePart => child(node, K::SkinLeafBody),
        K::ModPart => child(node, K::ModPartBody),
        K::SkinBody | K::SkinLeafBody | K::ModPartBody | K::WhenBlock | K::Frame => {
            Some(node.clone())
        }
        _ => None,
    }
}

fn record_value(node: &SyntaxNode) -> Option<SyntaxNode> {
    if node.kind() == K::Actual {
        child(&child(node, K::Binding)?, K::RecordExpr)
    } else {
        child(node, K::RecordExpr)
    }
}

fn find_field(record: &SyntaxNode, name: &str) -> Result<Option<SyntaxNode>> {
    slot_candidate(
        record
            .children()
            .filter(|field| field.kind() == K::RecordField && key(field).as_deref() == Some(name))
            .collect(),
    )
}

fn canonical(snapshot: &PatchSnapshot, uri: &str, node: &SyntaxNode, name: &str) -> Result<String> {
    if node.kind() == K::Node
        && let Some(tag_name) = crate::semantic::index::name(node)
    {
        let default_scope = TagScope::default();
        let scope = snapshot.tag_scopes.get(uri).unwrap_or(&default_scope);
        if let Some(descriptor) = scope
            .resolve(&snapshot.catalog, &tag_name)
            .map_err(|error| PatchError::Ambiguous(error.to_string()))?
        {
            return Ok(canonical_descriptor_property(descriptor, name)
                .map_or(name, |property| &property.key)
                .into());
        }
    }
    Ok(name.into())
}

pub(super) fn validate_candidate_slots(
    snapshot: &PatchSnapshot,
    uri: &str,
    parsed: &Parse,
) -> Result<()> {
    for node in parsed.root().descendants() {
        if matches!(
            node.kind(),
            K::Actuals
                | K::SkinBody
                | K::SkinLeafBody
                | K::ModPartBody
                | K::WhenBlock
                | K::RecordExpr
                | K::Frame
        ) {
            let owner = if node.kind() == K::Actuals {
                node.parent().unwrap_or(&node)
            } else {
                &node
            };
            let mut properties = BTreeSet::new();
            for property in node.children() {
                if matches!(
                    property.kind(),
                    K::RootSpread | K::SkinSpread | K::RecordSpread
                ) {
                    properties.clear();
                }
                if matches!(property.kind(), K::Actual | K::Property | K::RecordField)
                    && let Some(name) = key(&property)
                    && !properties.insert(canonical(snapshot, uri, owner, &name)?)
                {
                    return Err(conflict(format!(
                        "candidate has duplicate canonical property `{name}`"
                    )));
                }
            }
        }
        if matches!(node.kind(), K::Module | K::Component | K::Skin) {
            let mut values = BTreeSet::new();
            let params = child(&node, K::CompParams);
            let body = child(&node, K::ComponentBody);
            for value in node
                .children()
                .chain(params.iter().flat_map(SyntaxNode::children))
                .chain(body.iter().flat_map(SyntaxNode::children))
                .filter(|node| {
                    matches!(
                        node.kind(),
                        K::State | K::Param | K::SkinParam | K::Computed | K::Extern | K::Out
                    )
                })
            {
                if let Some(name) = declaration_name(&value)
                    && !values.insert(name.clone())
                {
                    return Err(conflict(format!("candidate has duplicate value `{name}`")));
                }
            }
        }
        if node.kind() == K::Node {
            let mut parts = BTreeSet::new();
            let body = child(&node, K::NodeBody);
            for part in node
                .children()
                .chain(body.iter().flat_map(SyntaxNode::children))
            {
                if let Some(endpoint) = endpoint_name(&part)
                    && !parts.insert(endpoint.clone())
                {
                    return Err(conflict(format!(
                        "candidate has duplicate endpoint `{endpoint}`"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn endpoint_name(node: &SyntaxNode) -> Option<String> {
    (matches!(node.kind(), K::PartSpec | K::ExportPart)
        && head_tokens(node).any(|token| token.text() == "export"))
    .then(|| key(node))
    .flatten()
}

fn declaration_name(node: &SyntaxNode) -> Option<String> {
    crate::semantic::index::name(node)
}

fn slot_candidate(mut candidates: Vec<SyntaxNode>) -> Result<Option<SyntaxNode>> {
    match candidates.len() {
        0 | 1 => Ok(candidates.pop()),
        _ => Err(PatchError::Ambiguous(
            "multiple matching declarations in canonical slot".into(),
        )),
    }
}

fn check_expect(old: Option<&SyntaxNode>, expect: &PatchExpect, property: bool) -> Result<()> {
    match (old, expect.presence) {
        (None, PatchPresence::Absent)
            if expect.declaration.is_none() && expect.binding.is_none() =>
        {
            Ok(())
        }
        (Some(old), PatchPresence::Present)
            if expect.declaration.as_deref() == Some(declaration(old)) =>
        {
            let binding = if property { binding_mode(old) } else { None };
            if binding == expect.binding {
                Ok(())
            } else {
                Err(conflict("expected binding mode differs"))
            }
        }
        _ => Err(conflict("expected presence or exact declaration differs")),
    }
}

fn binding_mode(node: &SyntaxNode) -> Option<BindingMode> {
    let value = if node.kind() == K::Actual {
        let binding = ast::child::<ast::Binding>(node)?;
        match binding.mode()? {
            // The wire mode represents a writable route. The exact declaration
            // precondition distinguishes `<=>` from `<=>?` and pins its policy.
            ast::BindingMode::Write | ast::BindingMode::Forward => return Some(BindingMode::Write),
            ast::BindingMode::Read => binding.expression()?,
        }
    } else {
        ast::child::<ast::Expr>(node)?
    };
    let dynamic = ast::AstNode::syntax(&value)
        .descendants()
        .any(|node| matches!(node.kind(), K::NameExpr | K::Query | K::Ref | K::CallExpr));
    Some(if dynamic {
        BindingMode::Read
    } else {
        BindingMode::Fixed
    })
}
