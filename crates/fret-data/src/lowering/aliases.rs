use super::*;

use rustc_hash::FxHashSet;

const MAX_EXPANDED_BYTES: usize = 16 * 1024;
pub(in crate::lowering) const STYLE_LET: &str = "@style-let";

#[derive(Clone, Default)]
pub(super) struct StyleAliases {
    values: FxHashMap<SmolStr, SmolStr>,
    identifiers: FxHashSet<SmolStr>,
}

impl StyleAliases {
    pub(super) fn declare(
        &mut self,
        lower: &Lower,
        node: &SyntaxNode,
        names: &mut FxHashSet<SmolStr>,
    ) -> Parsed<Entry> {
        let name = lower.ident(node, 1)?;
        lower
            .at(node)
            .ensure(names.insert(name.clone()), "duplicate style let binding")?;
        let expr = need(
            expressions(node).next(),
            lower.at(node),
            "missing let initializer",
        )?;
        // Resolve the initializer in the enclosing scope before introducing the new binding.
        let expanded = self.expand(&expr, lower.at(&expr))?;
        self.values.insert(name, expanded.clone());
        self.identifiers.extend(expr.descendants().flat_map(|node| {
            tokens(&node)
                .filter(|token| token.kind() == K::Ident)
                .map(|token| token.text().into())
                .collect::<Vec<_>>()
        }));
        let mut entry = lower.entry(&expr, None, PropExpr::Expression(expanded));
        entry.annotation = child(node, K::TypeExpr).map(|ty| compact(&ty).into());
        Ok(entry)
    }

    pub(super) fn inline_node(&self, node: &mut Node) -> Parsed<()> {
        if self.values.is_empty() {
            return Ok(());
        }
        for entry in Arc::make_mut(&mut node.entries) {
            self.inline(entry)?;
        }
        for child in &mut node.children {
            self.inline_node(child)?;
        }
        Ok(())
    }

    fn inline(&self, entry: &mut Entry) -> Parsed<()> {
        if self.values.is_empty() {
            return Ok(());
        }
        if let PropExpr::WriteTarget(target) = &entry.value {
            return entry.span.ensure(
                !self
                    .values
                    .contains_key(crate::blueprint::path_head(target)),
                "style let binding is read-only",
            );
        }
        if let PropExpr::Expression(_) = &entry.value {
            let (expr, _) = types::entry_body(entry)?;
            entry.value = PropExpr::Expression(self.expand(&expr, entry.span)?);
        }
        Ok(())
    }

    fn expand(&self, expr: &SyntaxNode, span: SourceSpan) -> Parsed<SmolStr> {
        let source = expr.text();
        if self.values.is_empty() {
            return Ok(source.into());
        }
        let mut out = String::new();
        let mut cursor = 0;
        let mut serial = 0;
        let mut fresh = || loop {
            serial += 1;
            let name = format!("fret_style_local_{serial}");
            if !source.contains(&name) && !self.identifiers.contains(name.as_str()) {
                break name.into();
            }
        };
        self.references(
            expr,
            &mut Vec::new(),
            &mut fresh,
            &mut |node, name, replacement, wrap| {
                let range = node.range();
                let start = (range.start - expr.range().start) as usize;
                let shorthand = node.kind() == K::RecordField;
                span.ensure(
                    out.len() + start - cursor
                        + replacement.len()
                        + if wrap { 2 } else { 0 }
                        + if shorthand { name.len() + 2 } else { 0 }
                        <= MAX_EXPANDED_BYTES,
                    "expanded style let exceeds the expression byte limit",
                )?;
                out.push_str(&source[cursor..start]);
                if shorthand {
                    out.push_str(name);
                    out.push_str(": ");
                }
                if wrap {
                    out.push('(');
                }
                out.push_str(replacement);
                if wrap {
                    out.push(')');
                }
                cursor = (range.end - expr.range().start) as usize;
                Ok(())
            },
        )?;
        if cursor == 0 {
            return Ok(source.into());
        }
        span.ensure(
            out.len() + source.len() - cursor <= MAX_EXPANDED_BYTES,
            "expanded style let exceeds the expression byte limit",
        )?;
        out.push_str(&source[cursor..]);
        Ok(out.into())
    }

    fn references(
        &self,
        node: &SyntaxNode,
        locals: &mut Vec<(SmolStr, Option<SmolStr>)>,
        fresh: &mut impl FnMut() -> SmolStr,
        visit: &mut impl FnMut(&SyntaxNode, &str, &str, bool) -> Parsed<()>,
    ) -> Parsed<()> {
        let depth = locals.len();
        if node.kind() == K::ValueArm {
            // Isolate free names in an initializer from binders at its use site.
            for (case, name) in binding_cases(node) {
                let renamed = locals[depth..]
                    .iter()
                    .find(|(local, _)| local == &name)
                    .map_or_else(
                        || self.identifiers.contains(&name).then(&mut *fresh),
                        |(_, renamed)| renamed.clone(),
                    );
                if let Some(lowered) = &renamed {
                    visit(&case, &name, lowered, false)?;
                }
                locals.push((name, renamed));
            }
        }
        let name = match node.kind() {
            K::NameExpr => child(node, K::Name).map(|name| compact(&name)),
            K::RecordField if node.children().next().is_none() => Some(compact(node)),
            _ => None,
        };
        if let Some(name) = name {
            if let Some((_, renamed)) = locals.iter().rev().find(|(local, _)| local == &name) {
                if let Some(lowered) = renamed {
                    visit(node, &name, lowered, false)?;
                }
            } else if let Some(alias) = self.values.get(name.as_str()) {
                visit(node, &name, alias, true)?;
            }
        } else {
            for child in node
                .children()
                .filter(|child| !matches!(child.kind(), K::Pattern | K::TuplePattern))
            {
                self.references(&child, locals, fresh, visit)?;
            }
        }
        locals.truncate(depth);
        Ok(())
    }
}

pub(in crate::lowering) fn arm_bindings(arm: &SyntaxNode) -> impl Iterator<Item = SmolStr> + '_ {
    binding_cases(arm).map(|(_, name)| name)
}

fn binding_cases(arm: &SyntaxNode) -> impl Iterator<Item = (SyntaxNode, SmolStr)> + '_ {
    arm.children()
        .filter(|node| matches!(node.kind(), K::Pattern | K::TuplePattern))
        .flat_map(|node| node.descendants().collect::<Vec<_>>())
        .filter(|node| node.kind() == K::Case)
        .filter_map(|node| {
            let name = compact(&node);
            (name != "_"
                && !matches!(name.as_str(), "true" | "false" | "null" | "auto")
                && name.starts_with(|ch: char| ch.is_ascii_lowercase() || ch == '_')
                && name
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_'))
            .then(|| (node, name.into()))
        })
}
