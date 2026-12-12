//! Lexical node handles and portal dependency checks.

use super::*;

fn portal_reference(reference: &ast::Ref) -> Option<BuiltinDirective> {
    std::iter::successors(reference.syntax().parent(), |node| node.parent())
        .take_while(|node| node.kind() != K::Node)
        .find_map(|node| ast::DirectiveAttachment::cast(node.clone()))?
        .builtin()
        .filter(|directive| {
            matches!(
                directive,
                BuiltinDirective::Portal | BuiltinDirective::AnchorTo
            )
        })
}

pub(super) fn lacks_portal_host(
    node: &ast::Node,
    callee: Option<Site>,
    components: &Components,
) -> bool {
    !has_directive(node, BuiltinDirective::PortalHost)
        && callee.is_none_or(|site| {
            components
                .get(&site)
                .is_some_and(|contract| contract.root_lacks_portal_host)
        })
}

pub(super) fn check_handles(
    source: Source<'_>,
    components: &Components,
    component: &ast::Component,
    repeated: &[(u32, u32)],
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let mut declarations = BTreeMap::<String, Vec<Option<(u32, u32)>>>::new();
    let mut siblings = BTreeSet::new();
    let mut uses = Vec::new();
    let mut targets = BTreeMap::<String, Vec<ast::Node>>::new();
    for reference in component.syntax().descendants().filter_map(ast::Ref::cast) {
        let Some(name) = reference.name().map(|name| name.text().to_owned()) else {
            continue;
        };
        let range = reference.syntax().range();
        if reference
            .syntax()
            .parent()
            .is_some_and(|parent| matches!(parent.kind(), K::Node | K::SlotHeadArg))
        {
            let scope = repeated
                .iter()
                .copied()
                .filter(|(start, end)| range.start >= *start && range.end <= *end)
                .min_by_key(|(start, end)| end - start);
            let parent = reference.syntax().parent().and_then(|node| node.parent());
            let boundary = std::iter::successors(parent, |node| node.parent())
                .find(|node| matches!(node.kind(), K::Node | K::FillSlot | K::ForNode | K::Slot));
            if !siblings.insert((name.clone(), boundary.map(|node| node.range().start))) {
                source.error(
                    diagnostics,
                    "E202",
                    reference.syntax(),
                    format!("duplicate sibling handle `&{name}`"),
                );
            }
            if let Some(target) = reference
                .syntax()
                .parent()
                .cloned()
                .and_then(ast::Node::cast)
            {
                targets.entry(name.clone()).or_default().push(target);
            }
            declarations.entry(name).or_default().push(scope);
        } else {
            uses.push((name, reference));
        }
    }
    let mut dependencies = BTreeMap::<u32, (SyntaxNode, BTreeSet<u32>)>::new();
    for (name, reference) in uses {
        let range = reference.syntax().range();
        let Some(scopes) = declarations.get(&name) else {
            source.error(
                diagnostics,
                if portal_reference(&reference).is_some() {
                    "E310"
                } else {
                    "E202"
                },
                reference.syntax(),
                format!("unknown NodeRef `&{name}`"),
            );
            continue;
        };
        if !scopes
            .iter()
            .any(|scope| scope.is_none_or(|(start, end)| range.start >= start && range.end <= end))
        {
            source.error(
                diagnostics,
                "E_LOOP_SCOPED_HANDLE",
                reference.syntax(),
                format!("handle `&{name}` is local to a repeated slot or loop"),
            );
            continue;
        }
        let Some(directive) = portal_reference(&reference) else {
            continue;
        };
        let Some([target]) = targets.get(&name).map(Vec::as_slice) else {
            continue;
        };
        if directive == BuiltinDirective::Portal {
            let callee = source.component(target);
            // A slot declaration can also supply this handle.
            if (callee.is_none() || scopes.len() == 1)
                && lacks_portal_host(target, callee, components)
            {
                source.error(
                    diagnostics,
                    "E310",
                    reference.syntax(),
                    "@portal target requires @portal_host",
                );
                continue;
            }
        }
        let Some(portal) = std::iter::successors(reference.syntax().parent(), |node| node.parent())
            .find_map(|node| ast::Node::cast(node.clone()))
        else {
            continue;
        };
        let (_, edges) = dependencies
            .entry(portal.syntax().range().start)
            .or_insert_with(|| (portal.syntax().clone(), BTreeSet::new()));
        edges.extend(
            std::iter::successors(Some(target.syntax()), |node| node.parent())
                .filter_map(|node| ast::Node::cast(node.clone()))
                .filter(|node| {
                    node_directives(node)
                        .iter()
                        .any(|directive| directive.builtin() == Some(BuiltinDirective::Portal))
                })
                .map(|node| node.syntax().range().start),
        );
    }
    let mut done = BTreeSet::new();
    for (&root, (syntax, _)) in &dependencies {
        let mut active = BTreeSet::new();
        let mut pending = vec![(root, false)];
        while let Some((node, leaving)) = pending.pop() {
            if leaving {
                active.remove(&node);
                done.insert(node);
            } else if !done.contains(&node) {
                if !active.insert(node) {
                    source.error(
                        diagnostics,
                        "E310",
                        syntax,
                        "portal host and anchor dependencies form a cycle",
                    );
                    return;
                }
                pending.push((node, true));
                if let Some((_, edges)) = dependencies.get(&node) {
                    pending.extend(edges.iter().map(|&target| (target, false)));
                }
            }
        }
    }
}
