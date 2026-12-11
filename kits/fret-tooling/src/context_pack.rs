//! A bounded, hostless authoring reference for a set of Fret targets.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Write as _,
};

use fret_data::{
    UiBlueprint,
    schema::{BindingMode, DescriptorCatalog, OutputVisibility, PayloadDescriptor, TagDescriptor},
};
use fret_syntax::ast::{self, AstNode};
use serde::Serialize;

use crate::{
    SEMANTIC_TOKENS,
    catalog::{canonical_descriptor_property, general_descriptor_properties},
    docs::source_key,
    project_docs::{SourceModules, component_slots, name, payload_signature, token_fields},
};

pub const CONTEXT_PACK_SCHEMA_VERSION: u32 = 1;
pub const CONTEXT_PACK_TOKEN_LIMIT: usize = 1_200;

const GRAMMAR: &[&str] = &[
    "@fret(1) starts the file. A newline, `;` or `}` ends a leaf.",
    r#"export component Main() { col(gap: 8dp) { text("Ready") } }"#,
    r#"import "./widgets.fret" as ui; component Panel() { ui::Widget() }"#,
    "Use tag &handle(prop: expr) { on event(v) => emit action(v) }.",
    "Token paths use $AppTokens.space.md. Scope a theme with @theme(apply: light).",
];

const CONTRACTS: &[&str] = &[
    "Use row, col, flow, grid, stack or frame. Size with w/h, .fit, 1fr or clamp(min, val, max).",
    "Use skin and when .hover for paint. Expose as export part name: Skin<Paint> for override part.",
    "...root: Props<Layout> grants ...root. Supply slot content with fill.",
    ": supplies a value, <=> binds a writer, <=>? forwards an optional writer. inout! requires a writer.",
    "Use set for state and emit write_intent(place, value) for inout.",
];

const DEFAULT_TARGETS: &[&str] = &[
    "fret-data::row",
    "fret-data::col",
    "fret-data::grid",
    "fret-data::text",
    "fret-data::spacer",
];
const COMMON_PROPERTIES: &[&str] = &[
    "w", "h", "align_x", "align_y", "bg", "color", "gap", "pad", "overflow", "radius",
];

/// An immutable projection whose compact JSON and text share the same budget.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ContextPack {
    schema_version: u32,
    grammar: &'static [&'static str],
    contracts: &'static [&'static str],
    properties: Vec<String>,
    tokens: Vec<String>,
    targets: Vec<Target>,
    unresolved_targets: usize,
    truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Target {
    id: String,
    kind: TargetKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    contract: Option<u32>,
    members: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum TargetKind {
    Descriptor,
    Component,
}

impl ContextPack {
    /// Serializes the budgeted wire format without any extra whitespace.
    pub fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }

    pub fn to_text(&self) -> String {
        let mut output = format!("Fret context pack v{}\n", self.schema_version);
        for (title, lines) in [("Grammar", self.grammar), ("Contracts", self.contracts)] {
            let _ = writeln!(output, "{title}");
            for line in lines {
                let _ = writeln!(output, "{line}");
            }
        }
        let _ = writeln!(output, "Properties\n{}", self.properties.join(", "));
        let _ = writeln!(output, "Token paths\n{}", self.tokens.join(", "));
        for target in &self.targets {
            let kind = match target.kind {
                TargetKind::Descriptor => "descriptor",
                TargetKind::Component => "component",
            };
            let _ = write!(output, "{} [{kind}", target.id);
            if let Some(contract) = target.contract {
                let _ = write!(output, " v{contract}");
            }
            let _ = writeln!(output, "]");
            for member in &target.members {
                let _ = writeln!(output, "  {member}");
            }
        }
        let _ = writeln!(
            output,
            "Unresolved targets {}\nTruncated {}",
            self.unresolved_targets, self.truncated
        );
        output
    }

    fn fits(&self) -> bool {
        self.to_json()
            .is_ok_and(|json| estimate_tokens(&json) <= CONTEXT_PACK_TOKEN_LIMIT)
            && estimate_tokens(&self.to_text()) <= CONTEXT_PACK_TOKEN_LIMIT
    }

    fn add_token(&mut self, token: String) {
        if !self.tokens.contains(&token) {
            self.tokens.push(token);
            if !self.fits() {
                self.tokens.pop();
                self.truncated = true;
            }
        }
    }
}

/// Model-independent estimate: one per three ASCII word bytes, one per whitespace
/// run, and one per remaining byte (including punctuation and every non-ASCII byte).
pub fn estimate_tokens(text: &str) -> usize {
    let mut tokens = 0;
    let mut letters = 0;
    let mut whitespace = false;
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() {
            tokens += usize::from(letters == 0);
            letters = (letters + 1) % 3;
            whitespace = false;
        } else {
            letters = 0;
            tokens += usize::from(!whitespace || !byte.is_ascii_whitespace());
            whitespace = byte.is_ascii_whitespace();
        }
    }
    tokens
}

/// Resolves exact `package::key` descriptor IDs, visible component names, or unique
/// short names, and exact semantic or authored token paths. With no explicit targets,
/// includes standard layout and text tags if present. Blueprint data must be from
/// the caller's resolved project projections.
pub fn context_pack(
    catalog: &DescriptorCatalog,
    targets: &[&str],
    blueprints: &[&UiBlueprint],
) -> ContextPack {
    let implicit = targets.is_empty();
    let targets = if implicit { DEFAULT_TARGETS } else { targets };
    let queries: BTreeSet<_> = targets.iter().copied().collect();
    let mut matches = BTreeMap::<_, BTreeSet<Target>>::new();
    let mut consider = |id: &str, short: &str, build: &dyn Fn() -> Target| {
        if queries.contains(id) || queries.contains(short) {
            let target = build();
            for query in [id, short]
                .into_iter()
                .filter(|query| queries.contains(query))
            {
                matches
                    .entry(query.to_owned())
                    .or_default()
                    .insert(target.clone());
            }
        }
    };
    for descriptor in catalog.iter() {
        let id = format!("{}::{}", descriptor.package, descriptor.key);
        consider(&id, &descriptor.key, &|| descriptor_target(&id, descriptor));
    }
    let mut authored = BTreeSet::new();
    for blueprint in blueprints {
        let modules = SourceModules::new(blueprint);
        for (spelling, binding) in modules.visible(modules.root()) {
            if let Some(component) =
                ast::Component::cast(binding.node.clone()).filter(|_| !implicit)
            {
                let short = spelling.rsplit("::").next().unwrap_or(spelling);
                consider(spelling, short, &|| component_target(spelling, &component));
            }
            if ast::Tokens::cast(binding.node.clone()).is_some() {
                authored.extend(
                    token_fields(&binding.node)
                        .into_iter()
                        .map(|(path, _)| format!("{spelling}{path}")),
                );
            }
        }
    }
    let mut requested_tokens = BTreeSet::new();
    let mut resolved = BTreeSet::new();
    let mut unresolved_targets = 0;
    for query in queries {
        let path = query.strip_prefix('$').unwrap_or(query);
        match matches.remove(query) {
            Some(candidates) if candidates.len() == 1 => resolved.extend(candidates),
            None if authored.contains(path) => {
                requested_tokens.insert(path.to_owned());
            }
            None => {
                if let Some(path) = semantic_token(path) {
                    requested_tokens.insert(format!("AppTokens.{path}"));
                } else if !implicit {
                    unresolved_targets += 1;
                }
            }
            _ if !implicit => unresolved_targets += 1,
            _ => {}
        }
    }

    let mut pack = ContextPack {
        schema_version: CONTEXT_PACK_SCHEMA_VERSION,
        grammar: GRAMMAR,
        contracts: CONTRACTS,
        properties: COMMON_PROPERTIES
            .iter()
            .filter_map(|&name| {
                let descriptor = catalog.get("fret-data", "col")?;
                canonical_descriptor_property(descriptor, name).map(|_| name.to_owned())
            })
            .collect(),
        tokens: Vec::new(),
        targets: Vec::new(),
        unresolved_targets,
        truncated: false,
    };
    for token in requested_tokens {
        authored.remove(&token);
        pack.add_token(token);
    }
    let mut families = BTreeSet::new();
    for token in SEMANTIC_TOKENS {
        if let Some((family, _)) = token.split_once('.')
            && families.insert(family)
        {
            pack.add_token(format!("AppTokens.{token}"));
        }
    }
    let mut pending = VecDeque::new();
    for mut target in resolved {
        let mut members = std::mem::take(&mut target.members).into_iter();
        target.members.extend(members.next());
        pack.targets.push(target);
        if pack.fits() {
            pending.push_back((pack.targets.len() - 1, members));
        } else {
            pack.targets.pop();
            pack.truncated = true;
        }
    }

    let mut authored = authored.into_iter();
    while !pending.is_empty() || authored.len() != 0 {
        if let Some(token) = authored.next() {
            pack.add_token(token);
        }
        for _ in 0..pending.len() {
            if let Some((index, mut members)) = pending.pop_front()
                && let Some(member) = members.next()
            {
                pack.targets[index].members.push(member);
                if pack.fits() {
                    pending.push_back((index, members));
                } else {
                    pack.targets[index].members.pop();
                    pack.truncated = true;
                }
            }
        }
    }
    for token in SEMANTIC_TOKENS {
        pack.add_token(format!("AppTokens.{token}"));
    }
    pack
}

fn semantic_token(query: &str) -> Option<&str> {
    let path = query.strip_prefix("AppTokens.").unwrap_or(query);
    SEMANTIC_TOKENS.contains(&path).then_some(path)
}

fn descriptor_target(id: &str, tag: &TagDescriptor) -> Target {
    let mut rows = Vec::new();
    for port in &tag.ports {
        let Some(property) = tag.properties.iter().find(|prop| prop.key == port.property) else {
            continue;
        };
        let mode = if property.modes.contains(&BindingMode::Write) {
            "<=>"
        } else {
            ":"
        };
        let mut row = format!(
            "port {} {mode} {}",
            source_key(&property.key),
            property.kind
        );
        if property.nullable {
            row.push('?');
        }
        if let Some(request) = &port.request {
            let _ = write!(row, " on {}", source_key(request));
        }
        if let Some(default) = &port.default {
            let _ = write!(row, " default via {}", source_key(default));
        }
        let policies = port
            .commit
            .iter()
            .map(|policy| match policy {
                fret_data::schema::CommitPolicy::Change => ".change",
                fret_data::schema::CommitPolicy::Blur => ".blur",
                fret_data::schema::CommitPolicy::Enter => ".enter",
            })
            .collect::<Vec<_>>();
        if !policies.is_empty() {
            let _ = write!(row, " using {}", policies.join("|"));
        }
        rows.push((0, row));
    }
    for property in tag.properties.iter().filter(|property| {
        property.port.is_none()
            && (tag.positional.as_deref() == Some(&property.key)
                || !general_descriptor_properties().contains(property))
    }) {
        let nullable = if property.nullable { "?" } else { "" };
        let required = if property.required { " required" } else { "" };
        let mut row = format!(
            "prop {}: {}{nullable}{required}",
            source_key(&property.key),
            property.kind
        );
        if tag.positional.as_deref() == Some(&property.key) {
            row.push_str(" positional");
        }
        rows.push((if property.required { 1 } else { 6 }, row));
    }
    for event in &tag.events {
        let payload = match &event.payload {
            PayloadDescriptor::None {} => String::new(),
            PayloadDescriptor::Value { kind, nullable, .. } => {
                format!("{kind}{}", if *nullable { "?" } else { "" })
            }
            PayloadDescriptor::Fields { fields } => fields
                .iter()
                .map(|field| {
                    let nullable = if field.nullable { "?" } else { "" };
                    format!("{}: {}{nullable}", field.name, field.kind)
                })
                .collect::<Vec<_>>()
                .join(", "),
        };
        rows.push((2, format!("event {}({payload})", source_key(&event.key))));
    }
    for slot in &tag.slots {
        let required = if slot.required { " required" } else { "" };
        rows.push((3, format!("slot {}{required}", source_key(&slot.id))));
    }
    for part in &tag.parts {
        let max = part.max.map_or("*".into(), |max| max.to_string());
        let mut row = format!("as part {} {}..{max}", source_key(&part.id), part.min);
        if let Some(parent) = &part.parent {
            let _ = write!(row, " in {}", source_key(parent));
        }
        if let Some(condition) = &part.required_when {
            let _ = write!(row, " when {}", source_key(condition));
        }
        rows.push((if part.min > 0 { 3 } else { 5 }, row));
    }
    for part in &tag.public_parts {
        rows.push((
            3,
            format!(
                "export part {} styles {}",
                source_key(&part.key),
                part.style_groups
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("|")
            ),
        ));
    }
    for output in &tag.outputs {
        if output.visibility == OutputVisibility::Public {
            rows.push((
                4,
                format!("out {}: {}", source_key(&output.key), output.kind),
            ));
        }
    }
    target(id, TargetKind::Descriptor, Some(tag.contract), rows)
}

fn component_target(id: &str, component: &ast::Component) -> Target {
    let mut rows = Vec::new();
    for param in component
        .parameters()
        .iter()
        .flat_map(|params| params.parameters())
    {
        if param.mode() == ast::ParamMode::RootProps {
            rows.push((2, param.syntax().text().trim().to_owned()));
            continue;
        }
        if let (Some(key), Some(ty)) = (param.name(), param.type_expr()) {
            let mode = match param.mode() {
                ast::ParamMode::Inout => "inout ",
                ast::ParamMode::RequiredInout => "inout! ",
                _ => "",
            };
            let default = if param.default_value().is_some() {
                " (default)"
            } else {
                ""
            };
            rows.push((
                0,
                format!(
                    "{mode}{}: {}{default}",
                    name(key),
                    ty.syntax().text().trim()
                ),
            ));
        }
    }
    for item in component.items() {
        let syntax = item.syntax();
        if let Some(event) = ast::Event::cast(syntax.clone()) {
            if let Some(key) = event.name() {
                rows.push((
                    1,
                    format!(
                        "event {}({})",
                        name(key),
                        payload_signature(event.payload())
                    ),
                ));
            }
        } else if let Some(out) = ast::Out::cast(syntax.clone())
            && let (Some(key), Some(ty)) = (out.name(), out.type_expr())
        {
            rows.push((
                4,
                format!("out {}: {}", name(key), ty.syntax().text().trim()),
            ));
        }
    }
    for slot in component_slots(component.syntax()) {
        rows.push((3, format!("slot {slot}").trim_end().to_owned()));
    }
    for node in component.syntax().descendants() {
        if ast::PartSpec::cast(node.clone()).is_some_and(|part| part.is_exported())
            || ast::ExportPart::cast(node.clone()).is_some()
        {
            rows.push((3, node.text().trim().to_owned()));
        }
    }
    target(id, TargetKind::Component, None, rows)
}

fn target(
    id: &str,
    kind: TargetKind,
    contract: Option<u32>,
    mut rows: Vec<(u8, String)>,
) -> Target {
    rows.sort_unstable();
    rows.dedup();
    Target {
        id: id.into(),
        kind,
        contract,
        members: rows.into_iter().map(|(_, row)| row).collect(),
    }
}
