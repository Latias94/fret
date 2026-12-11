use fret_data::{
    asset::AssetUri,
    schema::{BindingMode, PortDescriptor, TagDescriptor},
};
use fret_syntax::ast::{self, AstNode};

use super::*;
use crate::{
    catalog::canonical_descriptor_property,
    semantic::index::{child, key, name, trimmed},
};

const CODE: &str = "machine.read-only-inout";

pub(super) fn proposals(analysis: &Analysis<'_>, root: &SyntaxNode, out: &mut Vec<Proposal>) {
    for node in root.descendants().filter(|node| node.kind() == K::Node) {
        let Some(owner) = name(&node) else { continue };
        let Some(Some(tag)) = analysis.tag(&owner, node.range().start as usize) else {
            continue;
        };
        if read_only(&node) {
            continue;
        }
        for site in bindings(&node) {
            let Some((property, key_range)) = binding_key(&site) else {
                continue;
            };
            let Some((operator, expression)) = read_binding(&site) else {
                continue;
            };
            let Some(state) = writable_root(&expression) else {
                continue;
            };
            if !analysis
                .value(state.text(), state.range().start as usize)
                .is_some_and(|symbol| symbol.kind == SymbolKind::State)
            {
                continue;
            }
            let required = match tag {
                ProjectedTag::Descriptor(tag) => {
                    let Some(port) = writable_port(tag, &property) else {
                        continue;
                    };
                    if port.request.as_deref().is_some_and(|event| {
                        handlers(&node).any(|handler| handles(&handler, event))
                    }) {
                        continue;
                    }
                    false
                }
                ProjectedTag::Template { index, symbol } => {
                    let Some(template) = declaration(index, &index.symbols()[symbol], K::Component)
                    else {
                        continue;
                    };
                    let Some(param) = ast::Component::cast(template.clone())
                        .and_then(|component| component.parameters())
                        .and_then(|parameters| {
                            parameters.parameters().find(|param| {
                                matches!(
                                    param.mode(),
                                    ast::ParamMode::Inout | ast::ParamMode::RequiredInout
                                ) && name(param.syntax()).as_deref() == Some(&property)
                            })
                        })
                    else {
                        continue;
                    };
                    let required = param.mode() == ast::ParamMode::RequiredInout;
                    if !required
                        && handlers(&node).next().is_some()
                        && has_template_request(
                            analysis,
                            index,
                            &template,
                            &node,
                            &property,
                            state.text(),
                        )
                    {
                        continue;
                    }
                    required
                }
            };
            let range = operator.range();
            let before = if range.start == key_range.end {
                " "
            } else {
                ""
            };
            let after = if expression.text().starts_with(char::is_whitespace)
                || expression.range().start > range.end
            {
                ""
            } else {
                " "
            };
            let message = if required {
                format!(
                    "`{owner}.{property}` requires a writer, but `:` only reads `{}`.",
                    state.text()
                )
            } else {
                format!(
                    "`{owner}.{property}` only reads state `{}` and has no matching request handler.",
                    state.text()
                )
            };
            out.push(
                Proposal::new(
                    CODE,
                    if required { Severity::Error } else { Severity::Warning },
                    range,
                    message,
                    "Use `<=>` if the control should write this state. Otherwise use a typed request handler or explicitly make the specimen read-only.",
                )
                .with_edits(
                    FixConfidence::NeedsReview,
                    vec![edit(range, format!("{before}<=>{after}"))],
                ),
            );
        }
    }
}

pub(super) fn declaration(index: &DocumentIndex, symbol: &Symbol, kind: K) -> Option<SyntaxNode> {
    index.parse().root().children().find(|node| {
        node.kind() == kind
            && bytes(node.range()).start <= symbol.span.bytes.start
            && bytes(node.range()).end >= symbol.span.bytes.end
    })
}

pub(crate) fn read_only(node: &SyntaxNode) -> bool {
    bindings(node).any(|site| {
        binding_key(&site).is_some_and(|(key, _)| {
            matches!(key.as_str(), "readonly" | "read_only" | "disabled")
                && read_binding(&site).is_some_and(|(_, value)| value.text().trim() == "true")
        })
    })
}

pub(crate) fn bindings(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children()
        .filter(|child| child.kind() == K::Actuals)
        .flat_map(|child| {
            child
                .children()
                .filter(|node| node.kind() == K::Actual)
                .collect::<Vec<_>>()
        })
}

pub(crate) fn binding_key(site: &SyntaxNode) -> Option<(String, TextRange)> {
    let key = key(site)?;
    let token = ast::token(&key, K::Ident)?;
    Some((token.text().to_owned(), token.range()))
}

pub(crate) fn read_binding(site: &SyntaxNode) -> Option<(SyntaxToken, SyntaxNode)> {
    let node = if site.kind() == K::Actual {
        child(site, K::Binding)?
    } else {
        site.clone()
    };
    let token =
        tokens(&node).find(|token| matches!(token.kind(), K::Colon | K::Bind | K::BindForward))?;
    let expression = ast::child::<ast::Expr>(&node)?;
    (token.kind() == K::Colon).then_some((token, expression.syntax().clone()))
}

pub(crate) fn bare_value(expression: &SyntaxNode) -> Option<SyntaxToken> {
    if expression.kind() != K::NameExpr {
        return None;
    }
    let name = child(expression, K::Name)?;
    let mut parts = tokens(&name);
    let token = parts.next()?;
    (token.kind() == K::Ident && parts.next().is_none()).then_some(token)
}

fn writable_root(expression: &SyntaxNode) -> Option<SyntaxToken> {
    match expression.kind() {
        K::PostfixField if ast::token(expression, K::QuestionDot).is_none() => {
            writable_root(&expression.children().next()?)
        }
        K::PostfixIndex => writable_root(&expression.children().next()?),
        _ => bare_value(expression),
    }
}

pub(crate) fn has_pattern_shadow(node: &SyntaxNode, name: &str) -> bool {
    std::iter::successors(node.parent(), |parent| parent.parent()).any(|parent| {
        parent
            .children()
            .filter(|child| {
                matches!(
                    child.kind(),
                    K::LetPattern | K::Pattern | K::BindField | K::FillArg | K::IfCond
                )
            })
            .any(|pattern| {
                pattern
                    .descendants()
                    .filter(|node| node.kind() == K::LocalBind)
                    .any(|binder| tokens(&binder).any(|token| token.text() == name))
            })
    })
}

pub(crate) fn writable_port<'a>(
    tag: &'a TagDescriptor,
    property: &str,
) -> Option<&'a PortDescriptor> {
    let property = canonical_descriptor_property(tag, property)?;
    if !property.modes.contains(&BindingMode::Write) {
        return None;
    }
    tag.ports.iter().find(|port| port.property == property.key)
}

pub(crate) fn handlers(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children()
        .filter(|child| child.kind() == K::NodeBody)
        .flat_map(|child| {
            child
                .children()
                .filter(|node| node.kind() == K::On)
                .collect::<Vec<_>>()
        })
}

fn event_name(handler: &SyntaxNode) -> Option<String> {
    child(handler, K::EventKey).map(|node| trimmed(&node).0.to_owned())
}

fn handles(handler: &SyntaxNode, event: &str) -> bool {
    event_name(handler).is_some_and(|name| name == event)
}

fn has_template_request(
    analysis: &Analysis<'_>,
    index: &DocumentIndex,
    template: &SyntaxNode,
    call: &SyntaxNode,
    parameter: &str,
    state: &str,
) -> bool {
    let scope;
    let projection = if index.uri() == analysis.index().uri() {
        analysis.projection
    } else {
        let Some(projection) = analysis
            .documents
            .iter()
            .find(|item| item.index.uri() == index.uri())
        else {
            return false;
        };
        projection
    };
    let scope = if index.uri() == analysis.index().uri() {
        analysis.scope
    } else {
        scope = TagScope::for_document(index, analysis.catalog, |path| {
            AssetUri::new(projection.imports.get(path)?).ok()
        });
        &scope
    };
    for node in template.descendants().filter(|node| node.kind() == K::Node) {
        let Some(owner) = name(&node) else { continue };
        let Some(Some(ProjectedTag::Descriptor(tag))) =
            analysis.tag_in(projection, scope, &owner, node.range().start as usize)
        else {
            continue;
        };
        for binding in bindings(&node) {
            let Some((property, _)) = binding_key(&binding) else {
                continue;
            };
            let Some(request) =
                writable_port(tag, &property).and_then(|port| port.request.as_deref())
            else {
                continue;
            };
            let Some(route) = child(&binding, K::Binding) else {
                continue;
            };
            let reads_parameter = route.children().any(|expression| {
                bare_value(&expression).is_some_and(|value| value.text() == parameter)
            });
            if reads_parameter
                && handlers(&node)
                    .filter(|handler| handles(handler, request))
                    .any(|handler| {
                        handler
                            .descendants()
                            .filter(|op| op.kind() == K::EmitOp)
                            .any(|op| {
                                name(&op).is_some_and(|reference| {
                                    reference.strip_prefix("self::").is_some_and(|event| {
                                        handlers(call).any(|handler| handles(&handler, event))
                                    })
                                })
                            })
                    })
            {
                return true;
            }
        }
    }
    handlers(call).any(|handler| {
        let Some(event) = event_name(&handler) else {
            return false;
        };
        let payload_binder = ast::On::cast(handler.clone())
            .and_then(|on| on.binding_fields().next())
            .and_then(|field| field.binder())
            .and_then(|binder| binder.identifier());
        payload_binder.is_some_and(|binder| {
            child(template, K::ComponentBody).is_some_and(|body| {
                body.children().any(|declaration| {
                    declaration.kind() == K::Event
                        && name(&declaration).as_deref() == Some(&event)
                        && child(&declaration, K::PayloadDecl).is_some()
                })
            }) && handler
                .descendants()
                .filter(|op| op.kind() == K::SetOp)
                .any(|op| {
                    child(&op, K::Writable).is_some_and(|target| target.text().trim() == state)
                        && child(&op, K::NameExpr)
                            .and_then(|expression| bare_value(&expression))
                            .is_some_and(|value| value.text() == binder.text())
                })
        })
    })
}
