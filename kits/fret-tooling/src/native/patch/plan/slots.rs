use super::syntax::declaration_range;
use super::*;
use crate::native::catalog::canonical_descriptor_property;

impl Planner<'_> {
    pub(super) fn property(
        &mut self,
        target: &Resolved,
        slot: &PatchPropertySlot,
        expect: &PatchExpect,
        replacement: &str,
    ) -> Result<()> {
        let (name, actual) = match slot {
            PatchPropertySlot::Bare { property } => (property, false),
            PatchPropertySlot::Actual { property } => (property, true),
        };
        if !matches!(
            target.node.kind(),
            K::Node | K::SharedStyle | K::InlineStyle
        ) || actual && target.node.kind() != K::Node
        {
            return Err(conflict("property slot requires a node or a style rule"));
        }
        let canonical = self.canonical(target, name)?;
        self.claim_slot(target, SlotFamily::Property, &canonical)?;
        let mut matching = Vec::new();
        let actuals = child(&target.node, K::Actuals);
        for node in property_nodes(&target.node) {
            if let Some(key) = property_name(&node)
                && self.canonical(target, &key)? == canonical
            {
                matching.push(node);
            }
        }
        let old = slot_candidate(matching)?;
        if old
            .as_ref()
            .is_some_and(|node| node.kind() != if actual { K::Actual } else { K::Property })
        {
            return Err(conflict("canonical slot exists in another binding site"));
        }
        check_expect(old.as_ref(), expect, true)?;
        let fragment = if actual {
            Fragment::actual(replacement)?
        } else {
            Fragment::property(replacement)?
        };
        let new_name = property_name(&fragment.node)
            .ok_or_else(|| conflict("replacement must name a property"))?;
        if self.canonical(target, &new_name)? != canonical {
            return Err(conflict(
                "replacement changes the addressed canonical property",
            ));
        }
        if let Some(old) = old {
            return self.replace_syntax(&target.input, &old, &fragment.node);
        }
        let text = self.print_fragment(&fragment)?;
        if actual {
            if let Some(actuals) = actuals {
                let close = closing_token(&actuals, K::RParen)?;
                let previous = actuals
                    .children_with_tokens()
                    .filter(|element| !element.kind().is_trivia() && element.range().start < close)
                    .last();
                let separator = if previous
                    .as_ref()
                    .is_some_and(|token| matches!(token.kind(), K::LParen | K::Comma))
                {
                    ""
                } else {
                    ", "
                };
                let edit = format!("{separator}{text}");
                self.insert_at(&target.input, close, edit)
            } else {
                let offset = child(&target.node, K::Ref)
                    .or_else(|| child(&target.node, K::Name))
                    .ok_or_else(|| conflict("node has no name"))?
                    .range()
                    .end;
                self.insert_at(&target.input, offset, format!("({text})"))
            }
        } else {
            self.append_body(target, &text)
        }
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
            SlotFamily::Default => K::Param,
            SlotFamily::Computed => K::Computed,
            _ => return Err(conflict("expected state, default, or computed slot")),
        };
        self.claim_slot(&target, family, name)?;
        let old = if target.node.kind() == kind {
            if declaration_name(&target.node).as_deref() != Some(name) {
                return Err(conflict("target declaration has a different name"));
            }
            Some(target.node.clone())
        } else if matches!(target.node.kind(), K::Module | K::Template) {
            slot_candidate(
                target
                    .node
                    .children()
                    .filter(|node| {
                        node.kind() == kind && declaration_name(node).as_deref() == Some(name)
                    })
                    .collect(),
            )?
        } else {
            return Err(conflict(
                "value slot requires a module, template, or named declaration",
            ));
        };
        if family == SlotFamily::Default {
            return self.default_value(target, old, expect, replacement);
        }
        check_expect(old.as_ref(), expect, false)?;
        let parent = if target.node.kind() == kind {
            target
                .node
                .parent()
                .ok_or_else(|| conflict("missing declaration parent"))?
        } else {
            &target.node
        };
        let fragment = Fragment::in_parent(parent, replacement)?;
        if fragment.node.kind() != kind || declaration_name(&fragment.node).as_deref() != Some(name)
        {
            return Err(conflict("replacement changes the declaration slot"));
        }
        if let Some(old) = old {
            self.replace_syntax(&target.input, &old, &fragment.node)
        } else {
            let text = self.print_fragment(&fragment)?;
            self.append_body(&target, &text)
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
        let owner = ancestors(&target.node)
            .find(|node| node.kind() == K::Template)
            .ok_or_else(|| conflict("endpoint has no owning template"))?;
        let slot_owner = Resolved {
            input: target.input.clone(),
            node: owner.clone(),
        };
        self.claim_slot(&slot_owner, SlotFamily::Endpoint, endpoint)?;
        let old = slot_candidate(
            owner
                .descendants()
                .filter(|node| endpoint_name(node).as_deref() == Some(endpoint))
                .collect(),
        )?;
        if old.as_ref().is_some_and(|node| {
            !node
                .parent()
                .is_some_and(|parent| same(parent, &target.node))
        }) {
            return Err(conflict("endpoint is already declared at another site"));
        }
        check_expect(old.as_ref(), expect, false)?;
        let fragment = Fragment::attachment(K::Node, replacement)?;
        if endpoint_name(&fragment.node).as_deref() != Some(endpoint) {
            return Err(conflict(
                "replacement must declare the addressed public endpoint",
            ));
        }
        if let Some(old) = old {
            self.replace_syntax(&target.input, &old, &fragment.node)
        } else {
            let start = target
                .node
                .children_with_tokens()
                .find(|element| element.kind() == K::LBrace)
                .map_or_else(
                    || declaration_range(&target.node).end,
                    |element| element.range().start,
                );
            self.insert_at(
                &target.input,
                start,
                format!(" {} ", declaration(&fragment.node)),
            )
        }
    }

    fn append_body(&mut self, target: &Resolved, text: &str) -> Result<()> {
        let source = self.source(&target.input);
        let newline = line_ending(source);
        if target.node.kind() == K::Module {
            let end = target.node.range().end;
            let prefix = if source.ends_with('\n') { "" } else { newline };
            return self.insert_at(&target.input, end, format!("{prefix}{text}{newline}"));
        }
        if let Ok(close) = closing_token(&target.node, K::RBrace) {
            let (pos, prefix, suffix) = super::insertion_layout(source, close, "    ");
            return self.insert_at(&target.input, pos, format!("{prefix}{text}{suffix}"));
        }
        if target.node.kind() != K::Node {
            return Err(conflict("target has no declaration list"));
        }
        let end = declaration_range(&target.node).end;
        self.insert_at(&target.input, end, format!(" {{ {text} }}"))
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

fn property_name(node: &SyntaxNode) -> Option<String> {
    match node.kind() {
        K::Property => key(node),
        K::Actual if child(node, K::Binding).is_some() => head_tokens(node)
            .find(|token| token.kind() == K::Ident)
            .map(|token| token.text().into()),
        K::DirectiveAttachment => {
            child(node, K::DirectivePayload).and_then(|payload| key(&payload))
        }
        _ => None,
    }
}

fn property_nodes(node: &SyntaxNode) -> Vec<SyntaxNode> {
    let mut properties = Vec::new();
    for child in node.children() {
        match child.kind() {
            K::Property => properties.push(child),
            K::Actuals => {
                properties.extend(child.children().filter(|node| node.kind() == K::Actual))
            }
            K::StandaloneBlock if matches!(key(&child).as_deref(), Some("a11y" | "focus")) => {
                properties.extend(child.children().filter(|node| node.kind() == K::Property))
            }
            K::DirectiveAttachment if key(&child).as_deref() == Some("forward") => {
                properties.push(child)
            }
            _ => {}
        }
    }
    properties
}

fn canonical(
    snapshot: &NativePatchSnapshot,
    uri: &str,
    node: &SyntaxNode,
    name: &str,
) -> Result<String> {
    if let Some(tag_name) = child(node, K::Name).map(|name| compact_name(&name)) {
        let default_scope = TagScope::default();
        let scope = snapshot.tag_scopes.get(uri).unwrap_or(&default_scope);
        if let Some(descriptor) = scope
            .resolve(&snapshot.catalog, &tag_name)
            .map_err(|error| NativePatchError::Ambiguous(error.to_string()))?
        {
            return Ok(canonical_descriptor_property(descriptor, name)
                .map_or(name, |property| &property.key)
                .into());
        }
    }
    Ok(fret_data::schema::canonical_property("", name).into())
}

pub(super) fn validate_candidate_slots(
    snapshot: &NativePatchSnapshot,
    uri: &str,
    parsed: &Parse,
) -> Result<()> {
    let mut endpoints = BTreeSet::new();
    for node in parsed.root().descendants() {
        if matches!(node.kind(), K::Node | K::InlineStyle | K::SharedStyle) {
            let mut properties = BTreeSet::new();
            for property in property_nodes(&node) {
                if let Some(name) = property_name(&property)
                    && !properties.insert(canonical(snapshot, uri, &node, &name)?)
                {
                    return Err(conflict(format!(
                        "candidate has duplicate canonical property `{name}`"
                    )));
                }
            }
        }
        if matches!(node.kind(), K::Module | K::Template) {
            let mut values = BTreeSet::new();
            for value in node
                .children()
                .filter(|node| matches!(node.kind(), K::State | K::Param | K::Computed | K::Extern))
            {
                if let Some(name) = declaration_name(&value)
                    && !values.insert(name.clone())
                {
                    return Err(conflict(format!("candidate has duplicate value `{name}`")));
                }
            }
        }
        if let Some(endpoint) = endpoint_name(&node)
            && let Some(owner) = ancestors(&node).find(|node| node.kind() == K::Template)
            && !endpoints.insert((owner.range().start, endpoint.clone()))
        {
            return Err(conflict(format!(
                "candidate has duplicate endpoint `{endpoint}`"
            )));
        }
    }
    Ok(())
}

fn endpoint_name(node: &SyntaxNode) -> Option<String> {
    if node.kind() != K::DirectiveAttachment || key(node).as_deref() != Some("export-part") {
        return None;
    }
    key(&child(node, K::DirectivePayload)?)
}

fn declaration_name(node: &SyntaxNode) -> Option<String> {
    tokens(node)
        .filter(|token| token.kind() == K::Ident)
        .nth(1)
        .map(|token| token.text().into())
}

fn slot_candidate(mut candidates: Vec<SyntaxNode>) -> Result<Option<SyntaxNode>> {
    match candidates.len() {
        0 | 1 => Ok(candidates.pop()),
        _ => Err(NativePatchError::Ambiguous(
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
    let binding = child(node, K::Binding)?;
    if child(&binding, K::Writable).is_some() {
        return Some(BindingMode::Write);
    }
    let expression = ast::child::<ast::Expr>(&binding)?;
    let expression = ast::AstNode::syntax(&expression);
    let dynamic = expression
        .descendants()
        .any(|node| matches!(node.kind(), K::NameExpr | K::Query | K::Ref | K::CallExpr));
    Some(if dynamic {
        BindingMode::Read
    } else {
        BindingMode::Fixed
    })
}
