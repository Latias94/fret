//! A bounded, hostless authoring reference for a set of Fret targets.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Write as _,
};

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, UiBlueprint, UiValue,
    schema::{BindingMode, DescriptorCatalog, OutputVisibility, PayloadDescriptor, TagDescriptor},
};
use serde::Serialize;

use crate::{
    SEMANTIC_TOKENS,
    catalog::{canonical_descriptor_property, general_descriptor_properties},
};

pub const CONTEXT_PACK_SCHEMA_VERSION: u32 = 1;
pub const CONTEXT_PACK_TOKEN_LIMIT: usize = 1_200;

const GRAMMAR: &[&str] = &[
    "@fret(1) starts the file. Newline, ; or } ends a leaf.",
    r#"template Main { state n: Int = 0; col { text(f"{n}") } }"#,
    r#"import "pkg/file.fret" as ui; ui::Widget(name: expr)"#,
    "tag &handle { key: expr; on event(v) => emit action(v) }",
    r#""text", true, #fff, 12px, $(space.md)"#,
];

const CONTRACTS: &[&str] = &[
    "row/col/grid/spacer lay out nodes. style (.item:hover) { bg: #fff } matches one node.",
    "reset < base < components < overrides < fixed. ::part(name) styles public parts.",
    "forward root: Props<Layout> grants ...root.",
    ": reads; <=> writes; <=>? forwards mode. inout! requires a writer.",
    "Handle requests on read ports. set writes state; emit write_intent(path, value) asks the host.",
    "Inject assets, time and data. Use pseudo-states and motion for visuals.",
];

const DEFAULT_TARGETS: &[&str] = &[
    "fret-data::row",
    "fret-data::col",
    "fret-data::grid",
    "fret-data::spacer",
    "fret-data::box",
    "fret-data::text",
];
const COMMON_PROPERTIES: &[&str] = &[
    "align-items",
    "bg",
    "class",
    "clip-children",
    "color",
    "gap",
    "padding",
    "pointer-filter",
    "radius",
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
    Template,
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
        let _ = writeln!(output, "Properties: {}", self.properties.join(", "));
        let _ = writeln!(output, "Token paths for $(): {}", self.tokens.join(", "));
        for target in &self.targets {
            let kind = match target.kind {
                TargetKind::Descriptor => "descriptor",
                TargetKind::Template => "template",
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
            "Unresolved targets: {}\nTruncated: {}",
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

/// Resolves exact `package::key` descriptor IDs, canonical template names, or unique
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
    if !implicit {
        for blueprint in blueprints {
            for template in blueprint.declarations("template") {
                if let Some(name) = template.arg(0).and_then(BlueprintEntry::as_str) {
                    let id = blueprint.canonical_name(template.span.file_id, name);
                    consider(&id, name, &|| template_target(&id, template));
                }
            }
        }
    }
    let mut authored = authored_tokens(blueprints);
    let mut requested_tokens = BTreeSet::new();
    let mut resolved = BTreeSet::new();
    let mut unresolved_targets = 0;
    for query in queries {
        if let Some(path) = query
            .strip_prefix("$(")
            .and_then(|path| path.strip_suffix(')'))
        {
            if SEMANTIC_TOKENS.contains(&path) || authored.contains(path) {
                requested_tokens.insert(path.to_owned());
            } else {
                unresolved_targets += 1;
            }
            continue;
        }
        match matches.remove(query) {
            Some(candidates) if candidates.len() == 1 => resolved.extend(candidates),
            None if SEMANTIC_TOKENS.contains(&query) || authored.contains(query) => {
                requested_tokens.insert(query.to_owned());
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
                let descriptor = catalog.get("fret-data", "box")?;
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
            pack.add_token(token.into());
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
        pack.add_token(token.into());
    }
    pack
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
        let mut row = format!("port {} {mode} {}", property.key, property.kind);
        if property.nullable {
            row.push('?');
        }
        if let Some(request) = &port.request {
            let _ = write!(row, " on {request}");
        }
        if let Some(default) = &port.default {
            let _ = write!(row, " default via {default}");
        }
        let policies = port
            .commit
            .iter()
            .map(|policy| match policy {
                fret_data::schema::CommitPolicy::Change => "change",
                fret_data::schema::CommitPolicy::Blur => "blur",
                fret_data::schema::CommitPolicy::Enter => "enter",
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
            property.key, property.kind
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
        rows.push((2, format!("event {}({payload})", event.key)));
    }
    for slot in &tag.slots {
        let required = if slot.required { " required" } else { "" };
        rows.push((3, format!("slot {}{required}", slot.id)));
    }
    for part in &tag.parts {
        let max = part.max.map_or("*".into(), |max| max.to_string());
        let mut row = format!("@part({}) {}..{max}", part.id, part.min);
        if let Some(parent) = &part.parent {
            let _ = write!(row, " in {parent}");
        }
        if let Some(condition) = &part.required_when {
            let _ = write!(row, " when {condition}");
        }
        rows.push((if part.min > 0 { 3 } else { 5 }, row));
    }
    for part in &tag.public_parts {
        rows.push((
            3,
            format!(
                "::part({}) styles {}",
                part.key,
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
            rows.push((4, format!("out {}: {}", output.key, output.kind)));
        }
    }
    target(id, TargetKind::Descriptor, Some(tag.contract), rows)
}

fn template_target(id: &str, template: &BlueprintNode) -> Target {
    let mut rows = Vec::new();
    for child in &template.children {
        let Some(name) = child.arg(0).and_then(BlueprintEntry::as_str) else {
            continue;
        };
        let kind = child.prop("@type").and_then(BlueprintEntry::as_str);
        match child.tag.as_str() {
            "param" => {
                let mode = if flag(child, "inout-required") {
                    "inout! "
                } else if flag(child, "inout") {
                    "inout "
                } else {
                    ""
                };
                let default = if flag(child, "required") {
                    ""
                } else {
                    " default"
                };
                if let Some(kind) = kind {
                    rows.push((0, format!("param {mode}{name}: {kind}{default}")));
                }
            }
            "event" => rows.push((1, format!("event {name}({})", kind.unwrap_or_default()))),
            "out" if kind.is_some() => {
                rows.push((4, format!("out {name}: {}", kind.unwrap_or_default())));
            }
            _ => {}
        }
    }
    if let Some(groups) = template
        .prop("@props-pack")
        .and_then(BlueprintEntry::as_str)
    {
        rows.push((2, format!("forward root: Props<{groups}>")));
    }
    let mut pending: Vec<_> = template.children.iter().collect();
    while let Some(node) = pending.pop() {
        if node.tag == "slot"
            && let Some(name) = node.arg(0).and_then(BlueprintEntry::as_str)
        {
            rows.push((3, format!("slot {name}")));
        }
        for part in node
            .entries
            .iter()
            .filter_map(|entry| entry.name.as_deref()?.strip_prefix("@export-part:"))
        {
            rows.push((3, format!("::part({part})")));
        }
        pending.extend(
            node.children
                .iter()
                .filter(|child| node.tag != "use" || child.tag != "slot"),
        );
    }
    target(id, TargetKind::Template, None, rows)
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

fn flag(node: &BlueprintNode, name: &str) -> bool {
    node.prop(name)
        .is_some_and(|entry| matches!(entry.value, PropExpr::Literal(UiValue::Bool(true))))
}

fn authored_tokens(blueprints: &[&UiBlueprint]) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    for blueprint in blueprints {
        let mut pending: Vec<_> = blueprint.declarations.iter().collect();
        while let Some(node) = pending.pop() {
            if node.tag == "tokens" {
                for token in &node.children {
                    let raw = format!("${}", token.tag.trim_start_matches('$'));
                    let canonical = blueprint.canonical_token(token.span.file_id, &raw);
                    let path = canonical.trim_start_matches('$');
                    if !SEMANTIC_TOKENS.contains(&path) {
                        tokens.insert(path.to_owned());
                    }
                }
            } else {
                pending.extend(&node.children);
            }
        }
    }
    tokens
}
