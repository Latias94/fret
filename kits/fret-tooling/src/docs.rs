use std::fmt::Write as _;

use fret_core::semantics::SemanticsRole;
use fret_data::{
    BlueprintEntry, BlueprintNode, PathId, PropExpr, UiBlueprint, UiValue,
    expr::CompiledExpr,
    patch::CustomTagSpec,
    schema::{PartPlacement, PartSpec, canonical_property, property_kind},
};
use serde_json::{Value, json};

/// The semantic token contract shared by the official palettes.
pub const SEMANTIC_TOKENS: [&str; 36] = [
    "surface.base",
    "surface.raised",
    "surface.elevated",
    "surface.overlay",
    "surface.input",
    "text.primary",
    "text.secondary",
    "text.muted",
    "text.disabled",
    "text.on-accent",
    "accent.primary",
    "accent.hover",
    "accent.active",
    "accent.subtle",
    "border.subtle",
    "border.default",
    "border.strong",
    "border.focus",
    "status.info",
    "status.success",
    "status.warning",
    "status.danger",
    "space.xs",
    "space.sm",
    "space.md",
    "space.lg",
    "space.xl",
    "radius.sm",
    "radius.md",
    "radius.lg",
    "radius.pill",
    "font.ui",
    "font.mono",
    "font.size-sm",
    "font.size-md",
    "font.size-lg",
];

// The runtime's expression descriptor is private. Keep each documentation candidate paired
// with a compiler probe so only signatures that compile are exposed by the tools.
pub(crate) fn expression_docs() -> Vec<Value> {
    const EXPRESSIONS: &[(&str, &str, &str)] = &[
        ("abs", "abs(value)", "abs(1)"),
        ("alpha", "alpha(color, factor)", "alpha(c, 0.5)"),
        ("ceil", "ceil(value)", "ceil(1)"),
        ("clamp", "clamp(value, low, high)", "clamp(2, 0, 1)"),
        ("darken", "darken(color, amount)", "darken(c, 0.2)"),
        ("floor", "floor(value)", "floor(1)"),
        ("len", "len(value)", "len('x')"),
        ("lighten", "lighten(color, amount)", "lighten(c, 0.2)"),
        ("lerp", "lerp(from, to, amount)", "lerp(0, 1, 0.5)"),
        ("max", "max(a, b)", "max(0, 1)"),
        ("min", "min(a, b)", "min(0, 1)"),
        ("mix", "mix(a, b, amount)", "mix(c, c, 0.5)"),
        ("rgba", "rgba(r, g, b, a)", "rgba(1, 0, 0, 1)"),
        ("round", "round(value)", "round(1)"),
        (
            "with_alpha",
            "with_alpha(color, opacity)",
            "with_alpha(c, 0.2)",
        ),
        ("pct", "pct(number)", "pct(50)"),
        ("px", "px(number)", "px(16)"),
        ("contains", "contains(text, query)", "contains('ab', 'a')"),
        ("lower", "lower(text)", "lower('AB')"),
        ("trim", "trim(text)", "trim(' AB ' )"),
        (
            "filter_contains",
            "filter_contains(list, field, query)",
            "filter_contains(rows, 'label', 'x')",
        ),
        ("has_slot", "has_slot(name)", "has_slot('label')"),
        (
            "t",
            "t(key, label=value, fallback=message)",
            "t('example.label', label='X', fallback='X')",
        ),
    ];
    EXPRESSIONS
        .iter()
        .filter_map(|&(name, signature, probe)| {
            CompiledExpr::compile_expr(&format!("{{{probe}}}"), |_| PathId(0)).ok()?;
            Some(json!({"name": name, "signature": signature}))
        })
        .collect()
}

/// Resolves a symbol against the same schema emitted by `check --schema-json`.
pub fn symbol_docs(
    schema: &crate::ProjectSchema,
    symbol: &str,
    tags: &[CustomTagSpec],
) -> Option<String> {
    let query = symbol.strip_prefix('$').unwrap_or(symbol);
    if query == "tokens" {
        return Some(
            SEMANTIC_TOKENS
                .iter()
                .map(|name| format!("${name}\n"))
                .collect(),
        );
    }
    if query == "expressions" {
        return Some(
            expression_docs()
                .iter()
                .filter_map(|item| item["signature"].as_str())
                .map(|signature| format!("{signature}\n"))
                .collect(),
        );
    }
    if query == "extern" {
        return Some(
            schema
                .extern_entries()
                .map(|entry| format!("{}\n", extern_line(entry)))
                .collect(),
        );
    }
    if let Some(entry) = schema.extern_entries().find(|entry| entry["name"] == query) {
        return Some(format!("{}\n", extern_line(entry)));
    }
    if SEMANTIC_TOKENS.contains(&query) {
        return Some(format!("${query} · semantic design token\n"));
    }
    if let Some(item) = expression_docs()
        .into_iter()
        .find(|item| item["name"] == query)
    {
        return Some(format!("{}\n", item["signature"].as_str()?));
    }
    if let Some(tag) = schema.tag(query) {
        let mut output = format!("{}\n", tag["name"].as_str()?);
        for (section, key) in [
            ("Properties", "properties"),
            ("Parts", "parts"),
            ("Ports", "ports"),
            ("Projected states and attributes", "projections"),
        ] {
            let entries = tag[key].as_array()?;
            if entries.is_empty() {
                continue;
            }
            writeln!(output, "\n{section}").ok()?;
            for entry in entries {
                let line = match key {
                    "properties" => prop_line(entry)?,
                    "parts" => {
                        let placement = entry["placement"].as_str()?;
                        let parent = entry["parent_part"]
                            .as_str()
                            .map_or_else(String::new, |parent| format!(" part={parent}"));
                        format!(
                            "{} ({placement}{parent}, min {}, max {})",
                            entry["name"].as_str()?,
                            entry["min_count"],
                            entry["max_count"]
                                .as_u64()
                                .map_or_else(|| "unbounded".to_owned(), |max| max.to_string())
                        )
                    }
                    "ports" => format!("{} ({})", entry["name"].as_str()?, entry["kind"].as_str()?),
                    _ => format!(
                        "{}: {} | {} | {}",
                        entry["part"].as_str().unwrap_or("root"),
                        entry["role"].as_str()?,
                        words(&entry["pseudo_states"]),
                        words(&entry["state_attrs"])
                    ),
                };
                writeln!(output, "- {line}").ok()?;
            }
        }
        let tag = tag["name"].as_str()?;
        if let Some(spec) = tags.iter().find(|spec| spec.tag == tag) {
            writeln!(output, "\nMinimal skin\n\n{}", skin(spec)).ok()?;
        }
        return Some(output);
    }
    if let Some(property) = schema.property(query) {
        return Some(format!("{}\n", prop_line(property)?));
    }
    let declarations = schema.authored(query);
    authored_docs(&declarations)
}

pub(crate) fn property_docs(tag: &str, name: &str, tags: &[CustomTagSpec]) -> Option<String> {
    let canonical = canonical_property(tag, name);
    let (kind, values) = crate::schema::property_type(property_kind(tag, canonical, tags)?);
    Some(property_line(canonical, &kind, &values.join(", ")))
}

pub(crate) fn part_docs(tag: &str, part: &PartSpec) -> String {
    let placement = match part.placement {
        PartPlacement::Descendant => "descendant".to_owned(),
        PartPlacement::DescendantOf(parent) => format!("descendant-of part={parent}"),
        PartPlacement::DirectChild => "direct-child".to_owned(),
        PartPlacement::DirectChildOrChildOf(parent) => {
            format!("direct-child-or-child-of part={parent}")
        }
    };
    let max = part
        .max_count
        .map_or_else(|| "unbounded".to_owned(), |max| max.to_string());
    format!(
        "{} part={} ({placement}, min {}, max {max})",
        tag, part.name, part.min_count
    )
}

pub(crate) fn declaration_docs(
    blueprint: &UiBlueprint,
    node: &BlueprintNode,
    name: &str,
    source: &str,
    token: bool,
) -> Option<String> {
    if token {
        return authored_docs(&[json!({
            "name": format!("${name}"), "source_uri": source,
            "value": node.arg(0).map(|entry| crate::schema::entry_value(blueprint, entry)),
        })]);
    }
    let kind = node.prop("type").and_then(BlueprintEntry::as_str);
    let suffix = kind.map_or_else(String::new, |kind| format!(": {kind}"));
    match node.tag.as_str() {
        "template" => {
            let namespace = name
                .rsplit_once("::")
                .map_or("", |(namespace, _)| namespace);
            authored_docs(&[crate::schema::template_entry(
                blueprint,
                node,
                name,
                Some(source),
                namespace,
            )])
        }
        "extern" => Some(extern_line(&json!({
            "name": name, "kind": node.arg(1).and_then(BlueprintEntry::as_str),
            "writable": !node.prop("read-only").is_some_and(|entry| matches!(entry.value, PropExpr::Literal(UiValue::Bool(true)))),
        }))),
        "state" | "computed" | "param" | "slot" | "for" | "consume" => {
            Some(format!("{} {name}{suffix}", node.tag))
        }
        "style" => Some(format!("style {}", node.arg(0)?.as_str()?)),
        _ => None,
    }
}

fn authored_docs<T: serde::Serialize>(declarations: &[T]) -> Option<String> {
    if declarations.is_empty() {
        return None;
    }
    serde_json::to_string_pretty(declarations)
        .ok()
        .map(|output| output + "\n")
}

fn extern_line(entry: &Value) -> String {
    let name = entry["name"].as_str().unwrap_or_default();
    let kind = entry["kind"].as_str().unwrap_or_default();
    let access = if entry["writable"] == true {
        "read/write"
    } else {
        "read-only"
    };
    format!("extern {name}: {kind} ({access})")
}

fn prop_line(property: &Value) -> Option<String> {
    let values = words(&property["enum_values"]);
    let kind = property["kind"].as_str()?;
    let name = property["name"].as_str()?;
    Some(property_line(name, kind, &values))
}

fn property_line(name: &str, kind: &str, values: &str) -> String {
    if values.is_empty() {
        format!("{name} ({kind})")
    } else {
        format!("{name} ({kind}: {values})")
    }
}

fn words(value: &Value) -> String {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn skin(spec: &CustomTagSpec) -> String {
    match spec.tag {
        "select" => return r#"template Skin {
    select default-value=first flex-direction=column {
        button part=trigger label="Choose an option" width=160 height=28
        box part=content width=160 flex-direction=column {
            text "First" part=option item-key=first height=24
            text "Second" part=option item-key=second height=24
        }
    }
}"#.into(),
        "tree_view" => return r#"template Skin {
    tree_view row-template=Row aria-label="Items" width=180 height=128 {
        scroll_view width="100%" height="100%" scroll-axis=vertical {
            host_slot part=content id=rows
        }
    }
}
template Row {
    state row_key: string = ""
    state label: string = ""
    box part=item {
        text "{label}"
    }
}"#.into(),
        "tabs" => return r#"template Skin {
    tabs default-value=first aria-label="Sections" flex-direction=column width=160 {
        button label="First" part=tab item-key=first height=28
        box part=panel item-key=first { text "First panel" height=24; }
    }
}"#.into(),
        "slider" => return r##"template Skin {
    slider min=0 max=100 default-value=50 width=160 height=28 {
        box part=track width="100%" height=4 align-self=center bg="#566277" {
            box part=thumb width=12 height=18 aria-label="Value" bg="#d6e1f2"
        }
    }
}"##.into(),
        "asset_picker" => return r#"extern model object
template Skin {
    asset_picker model="{model}" aria-label="Assets" width=180 flex-direction=column {
        combobox part=search width="100%" flex-direction=column {
            text_input part=input aria-label="Find an asset" height=28
            box part=content width="100%" min-height=24
        }
        tree_view part=results aria-label="Asset results" width="100%" height=96 {
            scroll_view width="100%" height="100%" scroll-axis=vertical {
                host_slot part=content id=results
            }
        }
    }
}"#.into(),
        "hdr_color_picker" => return r#"extern picker_view object
template Skin {
    hdr_color_picker picker-view="{picker_view}" aria-label="Color" width=180 flex-direction=column {
        box part=plane width=180 height=96 focusable=#true aria-label="Saturation and value"
        box part=hue-track width=180 height=24 focusable=#true aria-label="Hue"
        box part=alpha-track width=180 height=24 focusable=#true aria-label="Opacity"
    }
}"#.into(),
        _ => {}
    }
    let mut output = format!(
        "template Skin {{\n    {} aria-label=\"Control\" width=160 min-height=32 flex-direction=column {{\n",
        spec.tag
    );
    if spec
        .parts()
        .iter()
        .any(|part| part.name == "trigger" && part.min_count == 0)
        && spec.presence_property().is_some()
    {
        skin_part(&mut output, spec, "trigger", 2);
    }
    for part in spec
        .parts()
        .iter()
        .filter(|part| part.min_count > 0 && part.required_when.is_none())
    {
        if matches!(part.placement, PartPlacement::DescendantOf(_)) {
            continue;
        }
        skin_part(&mut output, spec, part.name, 2);
    }
    output.push_str("    }\n}");
    output
}

fn skin_part(output: &mut String, spec: &CustomTagSpec, name: &'static str, depth: usize) {
    let children = || {
        spec.parts().iter().filter(move |part| {
            part.min_count > 0 && part.placement == PartPlacement::DescendantOf(name)
        })
    };
    let role = spec
        .projections()
        .iter()
        .find(|projection| projection.part.is_some_and(|part| part.0 == name))
        .map(|projection| projection.role);
    let (tag, props) = match (name, role) {
        (_, Some(SemanticsRole::ScrollView)) => ("scroll_view", " scroll-axis=vertical"),
        ("input", _) => ("text_input", " aria-label=\"Value\""),
        (_, Some(SemanticsRole::ComboBox)) => ("button", " label=\"Open\" aria-label=\"Open\""),
        (_, Some(SemanticsRole::CheckBox | SemanticsRole::Switch)) => {
            ("button", " label=\"Toggle\" aria-label=\"Toggle\"")
        }
        ("item" | "tab", _) | (_, Some(SemanticsRole::Button)) => ("button", " label=\"Activate\""),
        _ => ("box", ""),
    };
    let indent = "    ".repeat(depth);
    let name_hint = match role {
        Some(SemanticsRole::Splitter) => " aria-label=\"Resize panes\"",
        Some(SemanticsRole::ScrollBar) => " aria-label=\"Scroll\"",
        _ => "",
    };
    let header = format!("{indent}{tag} part={name}{props}{name_hint} min-width=24 min-height=24");
    if children().next().is_none() || depth > 6 {
        let _ = writeln!(output, "{header}");
    } else {
        let _ = writeln!(output, "{header} flex-direction=column {{");
        for part in children() {
            skin_part(output, spec, part.name, depth + 1);
        }
        let _ = writeln!(output, "{indent}}}");
    }
}
