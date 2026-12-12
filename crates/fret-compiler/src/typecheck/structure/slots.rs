//! Slot interfaces, fill validation, and layout cardinality.

use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SlotConfig {
    anchor: bool,
    handle: Option<String>,
    pub(super) part: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct Slot {
    pub(super) config: SlotConfig,
    params: Vec<(String, Option<String>)>,
    repeated: bool,
    exact: bool,
    can_omit: bool,
    pub(super) part_caps: u8,
    pub(super) fallback: Cardinality,
}

pub(super) type Slots = BTreeMap<String, Slot>;

#[derive(Debug)]
pub(super) struct Fill {
    pub(super) name: String,
    pub(super) explicit: Option<ast::FillSlot>,
    pub(super) nodes: Vec<SyntaxNode>,
}

impl Fill {
    fn span(&self) -> Option<(u32, u32)> {
        Some((
            self.nodes.first()?.range().start,
            self.nodes.last()?.range().end,
        ))
    }

    pub(super) fn relay(&self) -> bool {
        self.explicit
            .as_ref()
            .is_some_and(|fill| fill.arguments().any(|arg| arg.is_relay()))
    }
}

pub(super) fn fills(node: &ast::Node) -> Vec<Fill> {
    let mut fills = Vec::new();
    let Some(body) = node.body() else {
        return fills;
    };
    let mut free = Vec::new();
    let mut has_items = false;
    for item in body.items() {
        has_items = true;
        if let Some(explicit) = ast::FillSlot::cast(item.syntax().clone()) {
            let nodes = explicit
                .body()
                .into_iter()
                .flat_map(|body| body.syntax().children().collect::<Vec<_>>())
                .collect();
            fills.push(Fill {
                name: key(explicit.name()).unwrap_or_default(),
                explicit: Some(explicit),
                nodes,
            });
        } else if flow_item(item.syntax()) {
            free.push(item.syntax().clone());
        }
    }
    if !free.is_empty() || !has_items {
        fills.push(Fill {
            name: String::new(),
            explicit: None,
            nodes: free,
        });
    }
    fills
}

pub(super) struct Flow<'a, 's> {
    pub(super) source: Source<'a>,
    pub(super) components: &'s Components,
    pub(super) slots: &'s Slots,
}

impl Flow<'_, '_> {
    fn items(&self, items: impl IntoIterator<Item = SyntaxNode>) -> Cardinality {
        items
            .into_iter()
            .fold(Cardinality::ZERO, |count, item| count.add(self.one(&item)))
    }

    pub(super) fn one(&self, node: &SyntaxNode) -> Cardinality {
        match node.kind() {
            K::Node => {
                ast::Node::cast(node.clone()).map_or(Cardinality::ANY, |node| self.node(&node))
            }
            K::IfNode | K::MatchNode => branches(node)
                .map(|body| body.map_or(Cardinality::ZERO, |body| self.one(&body)))
                .reduce(Cardinality::either)
                .unwrap_or(Cardinality::ZERO),
            K::Body | K::NodeBody | K::ComponentBody => self.items(node.children()),
            K::ForNode => Cardinality::ANY,
            K::Slot => ast::Slot::cast(node.clone()).map_or(Cardinality::ANY, |slot| {
                let name = key(slot.key()).unwrap_or_default();
                if self.slots.get(&name).is_some_and(|contract| contract.exact) {
                    Cardinality::ONE
                } else {
                    Cardinality::ANY
                }
            }),
            _ => Cardinality::ZERO,
        }
    }

    fn node(&self, node: &ast::Node) -> Cardinality {
        if has_directive(node, BuiltinDirective::Portal) {
            return Cardinality::ZERO;
        }
        if actual(node, "display")
            .and_then(|value| dot(&value))
            .as_deref()
            == Some("contents")
        {
            return node
                .body()
                .map_or(Cardinality::ZERO, |body| self.one(body.syntax()));
        }
        self.source
            .component(node)
            .and_then(|callee| self.components.get(&callee))
            .map_or(Cardinality::ONE, |callee| {
                if let Some(slot) = &callee.root_slot {
                    if let Some(fill) = fills(node).into_iter().find(|fill| fill.name == *slot) {
                        return self.items(fill.nodes);
                    }
                    return callee
                        .slots
                        .get(slot)
                        .map_or(Cardinality::ANY, |slot| slot.fallback);
                }
                callee.roots
            })
    }
}

fn slot_label(name: &str) -> &str {
    if name.is_empty() { "(default)" } else { name }
}

// This check compares known storage types. Nominal and expression checking
// remains responsible for contextual typing and unknown types.
fn slot_value_type(source: Source<'_>, component: &ast::Component, expr: Expr) -> Option<String> {
    let value = ungroup(expr)?;
    let ty = match value {
        Expr::Literal(value) => {
            let token = value.value()?;
            match token.kind() {
                K::String | K::Raw => "String",
                K::Color => "Color",
                K::Ident if token.text() != "null" => "Bool",
                K::NumCandidate => match split_numeric(token.text())?.1 {
                    "u64" => "u64",
                    "ms" | "s" => "Duration",
                    "deg" | "rad" | "turn" => "Angle",
                    "x" => "RatioScale",
                    "px" | "dp" | "rem" | "vw" | "vh" | "vmin" | "vmax" => "Length",
                    "" if token.text().contains('.') => "Number",
                    "" => "Int",
                    _ => return None,
                },
                _ => return None,
            }
        }
        Expr::Name(value) => {
            let identifier = name(value.name()?);
            let ty = component
                .parameters()
                .into_iter()
                .flat_map(|params| params.parameters().collect::<Vec<_>>())
                .find(|param| param.name().map(name).as_ref() == Some(&identifier))
                .and_then(|param| param.type_expr())
                .or_else(|| {
                    source
                        .resolve(&identifier)
                        .and_then(|(_, node)| ast::child::<ast::TypeExpr>(node))
                })?;
            let type_name = name(ty.name()?);
            let nullable = ty.is_nullable();
            // A source spelling alone cannot equate or distinguish nominal aliases.
            return matches!(
                type_name.as_str(),
                "String"
                    | "Color"
                    | "Bool"
                    | "u64"
                    | "Int"
                    | "Number"
                    | "Duration"
                    | "Angle"
                    | "Ratio"
                    | "RatioScale"
                    | "Length"
            )
            .then(|| {
                if nullable {
                    format!("{type_name}?")
                } else {
                    type_name
                }
            });
        }
        Expr::Prefix(value) if value.operator()?.kind() == K::Bang => "Bool",
        Expr::Prefix(value) => return slot_value_type(source, component, value.operand()?),
        Expr::Binary(value)
            if matches!(
                value.operator()?.kind(),
                K::And | K::Or | K::Lt | K::Le | K::Gt | K::Ge | K::EqEq | K::NotEq
            ) =>
        {
            "Bool"
        }
        Expr::Format(_) => "String",
        _ => return None,
    };
    Some(ty.to_owned())
}

fn slot_from_decl(
    source: Source<'_>,
    component: &ast::Component,
    declaration: &ast::Slot,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Slot {
    let mut config = SlotConfig::default();
    let mut params = Vec::new();
    let mut keys = BTreeSet::new();
    for arg in declaration
        .arguments()
        .into_iter()
        .flat_map(|args| args.arguments().collect::<Vec<_>>())
    {
        let Some(parameter) = key(arg.key()).or_else(|| arg.parameter().map(name)) else {
            continue;
        };
        if !keys.insert(parameter.clone()) {
            source.error(
                diagnostics,
                "E410",
                arg.syntax(),
                format!("duplicate slot argument `{parameter}`"),
            );
        }
        match parameter.as_str() {
            "anchor" => config.anchor = arg.is_anchor(),
            "handle" => {
                config.handle = arg
                    .reference()
                    .and_then(|reference| reference.name())
                    .map(|token| token.text().to_owned())
            }
            "part" => config.part = key(arg.part()),
            "relay" => source.error(
                diagnostics,
                "E410",
                arg.syntax(),
                "relay is reserved for fill arguments",
            ),
            _ => params.push((
                parameter,
                arg.expression()
                    .and_then(|expr| slot_value_type(source, component, expr)),
            )),
        }
    }
    let exact = config.anchor || config.handle.is_some() || config.part.is_some();
    Slot {
        config,
        params,
        exact,
        repeated: false,
        can_omit: declaration.body().is_some(),
        part_caps: 0,
        fallback: Cardinality::ZERO,
    }
}

fn merge_slots(
    source: Source<'_>,
    site: &SyntaxNode,
    slots: &mut Slots,
    other: Slots,
    exclusive: bool,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    for (name, mut incoming) in other {
        if let Some(known) = slots.get_mut(&name) {
            let compatible =
                known.config == incoming.config
                    && known.params.len() == incoming.params.len()
                    && known.params.iter().zip(&incoming.params).all(
                        |((left, lhs), (right, rhs))| {
                            left == right && (lhs.is_none() || rhs.is_none() || lhs == rhs)
                        },
                    );
            if !exclusive || !compatible {
                let label = slot_label(&name);
                let message = if exclusive {
                    format!("slot `{label}` has different contracts across branches")
                } else {
                    format!("slot `{label}` can occur at multiple sites in the same branch")
                };
                source.error(diagnostics, "E410", site, message);
            }
            for ((_, lhs), (_, rhs)) in known.params.iter_mut().zip(&mut incoming.params) {
                if lhs.is_none() {
                    *lhs = rhs.take();
                }
            }
            known.repeated |= incoming.repeated;
            known.exact |= incoming.exact;
            known.can_omit &= incoming.can_omit;
        } else {
            slots.insert(name, incoming);
        }
    }
}

pub(super) fn collect_slots(
    source: Source<'_>,
    component: &ast::Component,
    node: &SyntaxNode,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> Slots {
    let mut slots = Slots::new();
    let alternatives = matches!(node.kind(), K::IfNode | K::MatchNode);
    if let Some(slot) = ast::Slot::cast(node.clone()) {
        slots.insert(
            key(slot.key()).unwrap_or_default(),
            slot_from_decl(source, component, &slot, diagnostics),
        );
    }
    let children: Vec<_> = if alternatives {
        branches(node).flatten().collect()
    } else {
        node.children()
            .filter(|child| {
                flow_item(child) || matches!(child.kind(), K::Body | K::NodeBody | K::FillSlot)
            })
            .collect()
    };
    for child in children {
        let other = collect_slots(source, component, &child, diagnostics);
        merge_slots(source, &child, &mut slots, other, alternatives, diagnostics);
    }
    if node.kind() == K::ForNode {
        for slot in slots.values_mut() {
            slot.repeated = true;
        }
    }
    slots
}

fn validate_fill_params(
    source: Source<'_>,
    fill: &ast::FillSlot,
    slot: &Slot,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let has_parens = fill
        .syntax()
        .children_with_tokens()
        .any(|item| item.kind() == K::LParen);
    let mut named = BTreeSet::new();
    let mut count = 0;
    let mut relay = false;
    let mut valid = true;
    for arg in fill.arguments() {
        if arg.is_relay() {
            valid &= !relay;
            relay = true;
        } else {
            count += 1;
            if let Some(name) = key(arg.key()) {
                valid &= slot.params.iter().any(|(param, _)| *param == name);
                named.insert(name);
            }
        }
    }
    let exact = relay || (count > 0 && named.is_empty());
    if !valid || (has_parens && count == 0 && !relay) || (exact && count != slot.params.len()) {
        source.error(
            diagnostics,
            "E410",
            fill.syntax(),
            "fill binders do not match the slot parameters",
        );
    }
}

pub(in crate::typecheck) fn parent_nodes(
    node: &SyntaxNode,
) -> impl Iterator<Item = ast::Node> + '_ {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .filter_map(|parent| ast::Node::cast(parent.clone()))
}

pub(super) fn check_slot_root(
    flow: &Flow<'_, '_>,
    slot: &Slot,
    owner: &SyntaxNode,
    nodes: &[SyntaxNode],
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let count = flow.items(nodes.iter().cloned());
    if slot.exact && count != Cardinality::ONE {
        flow.source.error(
            diagnostics,
            "E410",
            owner,
            "this slot requires exactly one flow root",
        );
    }
    if slot.config.part.is_some() {
        for child in nodes {
            for root in flow_roots(child) {
                if let Some(callee) = flow
                    .source
                    .component(&root)
                    .and_then(|site| flow.components.get(&site))
                {
                    root_style(flow.source, &root, callee, slot.part_caps, diagnostics);
                }
            }
        }
    }
}

pub(super) fn flow_roots(node: &SyntaxNode) -> Vec<ast::Node> {
    let mut pending = vec![node.clone()];
    let mut output = Vec::new();
    while let Some(item) = pending.pop() {
        match item.kind() {
            K::Node => {
                if let Some(node) = ast::Node::cast(item)
                    && !has_directive(&node, BuiltinDirective::Portal)
                {
                    if actual(&node, "display")
                        .and_then(|value| dot(&value))
                        .as_deref()
                        == Some("contents")
                    {
                        pending.extend(
                            node.body()
                                .into_iter()
                                .flat_map(|body| body.syntax().children().collect::<Vec<_>>()),
                        );
                    } else {
                        output.push(node);
                    }
                }
            }
            K::IfNode | K::MatchNode => pending.extend(branches(&item).flatten()),
            K::Body | K::NodeBody => pending.extend(item.children()),
            _ => {}
        }
    }
    output
}

pub(super) fn check_fills(
    flow: &Flow<'_, '_>,
    node: &ast::Node,
    callee: &Component,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    let mut supplied = BTreeSet::new();
    for fill in fills(node) {
        let report = fill
            .explicit
            .as_ref()
            .map_or_else(|| node.syntax(), AstNode::syntax);
        let Some(slot) = callee.slots.get(&fill.name) else {
            let code = if fill.explicit.is_none() && !fill.nodes.is_empty() {
                "E_NO_DEFAULT_SLOT"
            } else {
                "E410"
            };
            if fill.explicit.is_some() || !fill.nodes.is_empty() {
                flow.source.error(
                    diagnostics,
                    code,
                    report,
                    format!("component has no slot `{}`", slot_label(&fill.name)),
                );
            }
            continue;
        };
        if !supplied.insert(fill.name.clone()) {
            flow.source.error(
                diagnostics,
                "E410",
                report,
                format!("slot `{}` is filled more than once", slot_label(&fill.name)),
            );
        }
        if let Some(explicit) = &fill.explicit {
            validate_fill_params(flow.source, explicit, slot, diagnostics);
        }
        check_slot_root(flow, slot, report, &fill.nodes, diagnostics);
    }
    for (name, slot) in &callee.slots {
        if slot.exact && !slot.can_omit && !supplied.contains(name) {
            flow.source.error(
                diagnostics,
                "E410",
                node.syntax(),
                format!("slot `{}` requires a fill", slot_label(name)),
            );
        }
    }
}

pub(super) fn root_style(
    source: Source<'_>,
    node: &ast::Node,
    callee: &Component,
    caps: u8,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) {
    if let Some(grant) = callee
        .root_caps
        .filter(|_| callee.roots == Cardinality::ONE)
    {
        subset(source, diagnostics, node.syntax(), caps, grant);
    } else {
        source.error(
            diagnostics,
            "E412",
            node.syntax(),
            "caller root styling requires a single root and an explicit ...root: Props grant",
        );
    }
}

pub(super) fn repeated_fills(
    source: Source<'_>,
    components: &Components,
    component: &ast::Component,
    slots: &mut Slots,
) -> Vec<(u32, u32)> {
    let mut scopes = Vec::new();
    for item in component.syntax().descendants() {
        if item.kind() == K::ForNode {
            if let Some(body) = ast::ForNode::cast(item).and_then(|loop_node| loop_node.body()) {
                let range = body.syntax().range();
                scopes.push((range.start, range.end));
            }
        } else if let Some(node) = ast::Node::cast(item)
            && let Some(callee) = source
                .component(&node)
                .and_then(|site| components.get(&site))
        {
            for fill in fills(&node) {
                let Some(destination) = callee.slots.get(&fill.name) else {
                    continue;
                };
                if destination.repeated
                    && let Some(span) = fill.span()
                {
                    scopes.push(span);
                }
                if fill.relay() || destination.repeated {
                    for upstream in fill
                        .nodes
                        .iter()
                        .flat_map(SyntaxNode::descendants)
                        .filter_map(ast::Slot::cast)
                    {
                        if let Some(slot) = slots.get_mut(&key(upstream.key()).unwrap_or_default())
                        {
                            slot.repeated |= destination.repeated;
                            if fill.relay() {
                                slot.exact |= destination.exact;
                                slot.part_caps |= destination.part_caps;
                                if slot.config.part.is_none() {
                                    slot.config.part.clone_from(&destination.config.part);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    scopes
}
