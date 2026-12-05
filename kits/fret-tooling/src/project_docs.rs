use std::fmt::Write as _;

use fret_data::{parse_blueprint, patch::CustomTagSpec};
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
        ("alpha", "alpha(color, factor)", "alpha(#000, 0.5)"),
        ("ceil", "ceil(value)", "ceil(1)"),
        ("clamp", "clamp(value, low, high)", "clamp(2, 0, 1)"),
        ("darken", "darken(color, amount)", "darken(#000, 0.2)"),
        ("floor", "floor(value)", "floor(1)"),
        ("len", "len(value)", "len(\"x\")"),
        ("lighten", "lighten(color, amount)", "lighten(#000, 0.2)"),
        ("lerp", "lerp(from, to, amount)", "lerp(0, 1, 0.5)"),
        ("max", "max(a, b)", "max(0, 1)"),
        ("min", "min(a, b)", "min(0, 1)"),
        ("mix", "mix(a, b, amount)", "mix(#000, #fff, 0.5)"),
        ("rgba", "rgba(r, g, b, a)", "rgba(1, 0, 0, 1)"),
        ("round", "round(value)", "round(1)"),
        (
            "with_alpha",
            "with_alpha(color, opacity)",
            "with_alpha(#000, 0.2)",
        ),
        ("pct", "pct(number)", "pct(50)"),
        ("px", "px(number)", "px(16)"),
        (
            "contains",
            "contains(text, query)",
            "contains(\"ab\", \"a\")",
        ),
        ("lower", "lower(text)", "lower(\"AB\")"),
        ("trim", "trim(text)", "trim(\" AB \" )"),
        (
            "filter_contains",
            "filter_contains(list, field, query)",
            "filter_contains([{label: \"x\"}], \"label\", \"x\")",
        ),
        ("has_slot", "has_slot(name)", "has_slot(\"label\")"),
        (
            "t",
            "t(key, args: {label: value}, fallback: message)",
            "t(\"example.label\", args: {label: \"X\"}, fallback: \"X\")",
        ),
    ];
    EXPRESSIONS
        .iter()
        .filter_map(|&(name, signature, probe)| {
            let source =
                format!("@fret(1)\ncomputed result: Any = {probe}\ntemplate Main {{ box }}\n");
            parse_blueprint(&source).ok()?.compile(&[]).ok()?;
            Some(json!({"name": name, "signature": signature}))
        })
        .collect()
}

/// Resolves a symbol against the same schema emitted by `check --schema-json`.
pub fn project_symbol_docs(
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
        return Some(format!("${query} - semantic design token\n"));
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
            let catalog = crate::catalog::standard_catalog();
            let descriptor = spec.authoring_descriptor().or_else(|| {
                crate::catalog::TagScope::default()
                    .resolve(catalog, spec.tag)
                    .ok()
                    .flatten()
                    .cloned()
            });
            if let Some(skin) = descriptor
                .as_ref()
                .and_then(|tag| crate::minimal_skin(tag).ok())
            {
                writeln!(output, "\nMinimal skin\n\n{skin}").ok()?;
            }
        }
        return Some(output);
    }
    if let Some(property) = schema.property(query) {
        return Some(format!("{}\n", prop_line(property)?));
    }
    let declarations = schema.authored(query);
    authored_docs(&declarations)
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
