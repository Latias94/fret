//! Declarative `.fret` KDL v2 blueprint types and parser (`ADR-0003`, expanded in `P2-U2`).

use std::sync::Arc;

use smol_str::SmolStr;
use thiserror::Error;

use crate::value::UiValue;

/// Bound or literal property value parsed from a `.fret` KDL file.
#[derive(Debug, Clone, PartialEq)]
pub enum PropExpr {
    Literal(UiValue),
    Binding(SmolStr),
}

/// Parsed style rule (`style ".selector" { ... }`).
#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    pub selector: SmolStr,
    pub properties: Vec<(SmolStr, PropExpr)>,
}

/// Parsed element node inside a declarative template.
#[derive(Debug, Clone, PartialEq)]
pub struct BlueprintNode {
    pub tag: SmolStr,
    pub props: Vec<(SmolStr, PropExpr)>,
    pub actions: Vec<(SmolStr, SmolStr)>,
    pub children: Vec<BlueprintNode>,
}

/// Parsed named template (`template "PlayerHud" { ... }`).
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateDef {
    pub name: SmolStr,
    pub roots: Vec<BlueprintNode>,
}

/// Complete declarative UI blueprint loaded from a `.fret` KDL v2 document.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UiBlueprint {
    pub styles: Vec<StyleRule>,
    pub templates: Vec<TemplateDef>,
}

/// Parse errors produced when loading `.fret` KDL assets.
#[derive(Debug, Error)]
pub enum BlueprintError {
    #[error("KDL parse error: {0}")]
    Kdl(#[from] kdl::KdlError),
    #[error("top-level node `{0}` is not supported (expected `style` or `template`)")]
    UnknownTopLevel(String),
    #[error("`{0}` requires a leading string name argument")]
    MissingName(&'static str),
}

/// Parses a `.fret` KDL v2 document into a strongly typed [`UiBlueprint`].
pub fn parse_blueprint(source: &str) -> Result<UiBlueprint, BlueprintError> {
    let doc: kdl::KdlDocument = source.parse()?;
    let mut blueprint = UiBlueprint::default();

    for node in doc.nodes() {
        match node.name().value() {
            "style" => {
                let selector =
                    first_string_arg(node).ok_or(BlueprintError::MissingName("style"))?;
                let mut properties = Vec::new();
                if let Some(children) = node.children() {
                    for prop in children.nodes() {
                        if let Some(entry) = prop.entries().first() {
                            properties.push((
                                SmolStr::new(prop.name().value()),
                                kdl_value_to_expr(entry.value()),
                            ));
                        }
                    }
                }
                blueprint.styles.push(StyleRule {
                    selector: SmolStr::new(selector),
                    properties,
                });
            }
            "template" => {
                let name = first_string_arg(node).ok_or(BlueprintError::MissingName("template"))?;
                let mut roots = Vec::new();
                if let Some(children) = node.children() {
                    for child in children.nodes() {
                        roots.push(parse_element(child));
                    }
                }
                blueprint.templates.push(TemplateDef {
                    name: SmolStr::new(name),
                    roots,
                });
            }
            other => return Err(BlueprintError::UnknownTopLevel(other.to_owned())),
        }
    }

    Ok(blueprint)
}

fn first_string_arg(node: &kdl::KdlNode) -> Option<&str> {
    node.entries()
        .iter()
        .find(|e| e.name().is_none())
        .and_then(|e| e.value().as_string())
}

fn parse_element(node: &kdl::KdlNode) -> BlueprintNode {
    let mut props = Vec::new();
    let mut actions = Vec::new();

    for entry in node.entries() {
        if let Some(name) = entry.name() {
            let key = name.value();
            if key.starts_with("on-")
                && let Some(action) = entry.value().as_string()
            {
                actions.push((SmolStr::new(key), SmolStr::new(action)));
                continue;
            }
            props.push((SmolStr::new(key), kdl_value_to_expr(entry.value())));
        } else {
            props.push((SmolStr::new_static("arg"), kdl_value_to_expr(entry.value())));
        }
    }

    let mut children = Vec::new();
    if let Some(child_doc) = node.children() {
        for child in child_doc.nodes() {
            children.push(parse_element(child));
        }
    }

    BlueprintNode {
        tag: SmolStr::new(node.name().value()),
        props,
        actions,
        children,
    }
}

fn kdl_value_to_expr(value: &kdl::KdlValue) -> PropExpr {
    if let Some(s) = value.as_string() {
        let trimmed = s.trim();
        if let Some(inner) = trimmed.strip_prefix('{').and_then(|v| v.strip_suffix('}'))
            && !inner.is_empty()
        {
            return PropExpr::Binding(SmolStr::new(inner.trim()));
        }
        return PropExpr::Literal(UiValue::Str(Arc::from(s)));
    }
    if let Some(b) = value.as_bool() {
        return PropExpr::Literal(UiValue::Bool(b));
    }
    if let Some(i) = value.as_integer() {
        return PropExpr::Literal(UiValue::I64(i as i64));
    }
    if let Some(f) = value.as_float() {
        return PropExpr::Literal(UiValue::F64(f));
    }
    PropExpr::Literal(UiValue::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hud_and_editor_fret_kdl_blueprints() {
        let hud = parse_blueprint(include_str!("../../../examples/hud.fret"))
            .expect("examples/hud.fret must parse");
        assert_eq!(hud.styles.len(), 2);
        assert_eq!(hud.templates[0].name, "PlayerHud");

        let panel = &hud.templates[0].roots[0].children[0];
        assert_eq!(panel.tag, "nine_slice");
        assert_eq!(
            panel.children[0].props[0],
            (
                SmolStr::new("value"),
                PropExpr::Binding(SmolStr::new("player.name"))
            )
        );
        assert_eq!(
            panel.children[2].actions,
            vec![(SmolStr::new("on-click"), SmolStr::new("cast_skill"))]
        );

        let editor = parse_blueprint(include_str!("../../../examples/editor.fret"))
            .expect("examples/editor.fret must parse");
        assert_eq!(editor.templates[0].name, "EditorWorkspace");
    }
}
