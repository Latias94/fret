//! Static source admission estimates for `fret check --sandbox`.

use std::collections::{BTreeMap, BTreeSet};

use fret_core::layout::Length;
use fret_data::{
    BlueprintNode, PropExpr, SandboxPolicy, SandboxTags, SourceSpan, SymbolKind, UiBlueprint,
    UiValue, patch::CustomTagSpec, schema::BUILTIN_TAGS,
};

use crate::{Diagnostic, RelatedSpan, Severity};

/// Applies the policy's authored node, rule, blur, and tag ceilings before mounting an entry.
/// A dynamic blur counts as a possible request. Runtime admission checks actual retained and GPU demand.
pub fn preflight(
    blueprint: &UiBlueprint,
    tags: &[CustomTagSpec],
    policy: &SandboxPolicy,
    uri: &str,
) -> Vec<Diagnostic> {
    let mut scan = Scan {
        blueprint,
        tags,
        policy,
        uri,
        modules: BTreeMap::new(),
        templates: BTreeMap::new(),
        diagnostics: Vec::new(),
    };
    let reachable = reachable_template_indices(blueprint);
    for (index, node) in blueprint.declarations.iter().enumerate() {
        if node.tag == "template"
            && node.span.file_id != 0
            && reachable.as_ref().is_some_and(|set| !set.contains(&index))
        {
            continue;
        }
        scan.node(node, Scope::Module);
    }
    scan.quota(0, "E070_SANDBOX_NODES", "node", policy.limits.max_nodes);
    scan.quota(
        1,
        "E071_SANDBOX_RULES",
        "style rule",
        policy.limits.max_style_rules,
    );
    scan.quota(
        2,
        "E072_SANDBOX_BLURS",
        "backdrop blur",
        policy.limits.gpu.max_backdrop_blurs as usize,
    );
    scan.diagnostics
}

#[derive(Clone, Copy)]
enum Scope {
    Module,
    Theme,
    Layer,
    Body,
    Rule,
    Other,
}

#[derive(Clone, Copy, Default)]
struct Count {
    total: usize,
    span: SourceSpan,
}

impl Count {
    fn add(&mut self, amount: usize, span: SourceSpan) {
        if self.total == 0 {
            self.span = span;
        }
        self.total = self.total.saturating_add(amount);
    }
}

struct Scan<'a> {
    blueprint: &'a UiBlueprint,
    tags: &'a [CustomTagSpec],
    policy: &'a SandboxPolicy,
    uri: &'a str,
    modules: BTreeMap<&'a str, [Count; 3]>,
    templates: BTreeMap<u32, BTreeSet<String>>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Scan<'a> {
    fn allows(&self, tag: SandboxTags) -> bool {
        tag != SandboxTags::NONE && (self.policy.allowed_tags | tag) == self.policy.allowed_tags
    }

    fn module(&self, span: SourceSpan) -> &'a str {
        self.blueprint
            .source_snapshot(span.file_id)
            .and_then(|snapshot| snapshot.uri())
            .map_or(self.uri, |uri| uri.as_str())
    }

    fn error(&self, span: SourceSpan, code: &'static str, message: String) -> Diagnostic {
        let mut diagnostic =
            Diagnostic::warning(self.blueprint, span, self.uri, code, message, String::new());
        diagnostic.severity = Severity::Error;
        diagnostic.fix = None;
        diagnostic
    }

    fn nodes(&mut self, nodes: &[BlueprintNode], scope: Scope) {
        for node in nodes {
            self.node(node, scope);
        }
    }

    fn node(&mut self, node: &BlueprintNode, scope: Scope) {
        use Scope::*;
        let span = node.span;
        let module = self.module(span);
        let tag = node.tag.as_str();
        let zero_ui = matches!(
            (scope, tag),
            (Rule | Other, _)
                | (
                    Module,
                    "theme" | "layer" | "keyframes" | "tokens" | "style" | "import"
                )
                | (Theme, "layer" | "tokens" | "style" | "import")
                | (Layer, "tokens" | "style")
                | (Body, "tokens" | "style")
        );
        if !zero_ui {
            let authored_count = node.entries.iter().fold(1usize, |sum, entry| {
                sum.saturating_add(1).saturating_add(match &entry.value {
                    PropExpr::Literal(value) => value_members(value),
                    _ => 0,
                })
            });
            self.modules.entry(module).or_default()[0].add(authored_count, span);
        }
        let children = match (scope, tag) {
            (Module, "template") => Body,
            (Module, "theme") => Theme,
            (Module | Theme, "layer") => Layer,
            (Module | Theme | Layer | Body, "style") => {
                self.modules.entry(module).or_default()[1].add(1, span);
                Rule
            }
            (
                Body,
                "if" | "else-if" | "else" | "for" | "virtual-for" | "match" | "match-arm" | "slot"
                | "use",
            ) => Body,
            (
                Body,
                "on" | "tokens" | "state" | "param" | "computed" | "out" | "let" | "event"
                | "provide" | "consume" | "@root" | "@choreography" | "@style-let",
            ) => Other,
            (Body, _) => {
                self.check_tag(node);
                Body
            }
            _ => Other,
        };
        let is_element = matches!(scope, Body) && matches!(children, Body);
        let is_style_property = matches!(scope, Rule);
        if is_element || is_style_property {
            let property = |key| {
                if is_style_property && tag == key {
                    node.arg(0)
                } else {
                    node.prop(key)
                }
            };
            if let Some(entry) = property("material")
                && !self.allows(SandboxTags::CUSTOM)
            {
                self.diagnostics.push(self.error(
                    entry.span,
                    "E073_SANDBOX_CAPABILITY",
                    "material capability is not allowed".into(),
                ));
            }
            if let Some(entry) = property("backdrop-blur")
                && may_blur(&entry.value)
            {
                self.modules.entry(module).or_default()[2].add(1, entry.span);
            }
        }
        self.nodes(&node.children, children);
    }

    fn check_tag(&mut self, node: &BlueprintNode) {
        let templates = self.templates.entry(node.span.file_id).or_insert_with(|| {
            self.blueprint
                .visible_bindings(node.span.file_id)
                .into_iter()
                .filter(|binding| binding.kind == SymbolKind::Template)
                .map(|binding| binding.spelling.to_owned())
                .collect()
        });
        let tag = node.tag.split("::<").next().unwrap_or(&node.tag);
        if templates.contains(tag) {
            return;
        }
        let mut matches = BUILTIN_TAGS
            .iter()
            .chain(self.tags)
            .filter(|spec| {
                tag.split_once("::")
                    .map_or(spec.tag == tag, |(package, key)| {
                        spec.tag == key
                            && spec
                                .authoring_descriptor()
                                .is_some_and(|tag| tag.package == package)
                    })
            })
            .peekable();
        if matches.peek().is_none() || !matches.all(|spec| self.allows(spec.sandbox_tag)) {
            self.diagnostics.push(self.error(
                node.span,
                "E073_SANDBOX_CAPABILITY",
                format!("tag `{tag}` is not allowed by the sandbox policy"),
            ));
        }
    }

    fn quota(&mut self, index: usize, code: &'static str, name: &str, max: usize) {
        let mut counts: Vec<_> = self
            .modules
            .iter()
            .filter_map(|(uri, counts)| (counts[index].total > 0).then_some((uri, counts[index])))
            .collect();
        let total = counts
            .iter()
            .fold(0usize, |sum, (_, count)| sum.saturating_add(count.total));
        if total <= max {
            return;
        }
        counts
            .sort_by(|(a_uri, a), (b_uri, b)| b.total.cmp(&a.total).then_with(|| a_uri.cmp(b_uri)));
        let top = &counts[..counts.len().min(3)];
        let attribution = top
            .iter()
            .map(|(uri, count)| format!("{uri} ({})", count.total))
            .collect::<Vec<_>>()
            .join(", ");
        let mut issue = self.error(
            top[0].1.span,
            code,
            format!("sandbox {name} limit of {max} exceeded ({total}); top modules: {attribution}"),
        );
        issue
            .related_spans
            .extend(top.iter().map(|(uri, count)| RelatedSpan {
                uri: (*uri).to_string(),
                span: count.span.into(),
                message: format!("{} authored {name} contributions", count.total),
            }));
        self.diagnostics.push(issue);
    }
}

fn reachable_template_indices(blueprint: &UiBlueprint) -> Option<BTreeSet<usize>> {
    let mut by_span = BTreeMap::new();
    let mut by_raw_name: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut queue = Vec::new();
    let mut reachable = BTreeSet::new();
    for (index, node) in blueprint.declarations.iter().enumerate() {
        if node.tag != "template" {
            continue;
        }
        by_span.insert((node.span.file_id, node.span.start, node.span.len), index);
        if let Some(name) = node.arg(0).and_then(|entry| entry.as_str()) {
            by_raw_name.entry(name.to_owned()).or_default().push(index);
        }
        if node.span.file_id == 0 && reachable.insert(index) {
            queue.push(index);
        }
    }
    if queue.is_empty() {
        return None;
    }
    let mut visible_cache: BTreeMap<u32, BTreeMap<String, (u32, usize, usize)>> = BTreeMap::new();
    let mut resolve_visible = |file_id: u32, spelling: &str| -> Option<usize> {
        let map = visible_cache.entry(file_id).or_insert_with(|| {
            blueprint
                .visible_bindings(file_id)
                .into_iter()
                .filter(|binding| binding.kind == SymbolKind::Template)
                .map(|binding| {
                    (
                        binding.spelling.to_owned(),
                        (
                            binding.declaration.file_id,
                            binding.declaration.start,
                            binding.declaration.len,
                        ),
                    )
                })
                .collect()
        });
        map.get(spelling).and_then(|key| by_span.get(key).copied())
    };
    while let Some(index) = queue.pop() {
        let mut stack: Vec<&BlueprintNode> =
            blueprint.declarations[index].children.iter().collect();
        while let Some(node) = stack.pop() {
            let tag = node.tag.as_str();
            if matches!(
                tag,
                "tokens"
                    | "style"
                    | "on"
                    | "state"
                    | "param"
                    | "computed"
                    | "out"
                    | "let"
                    | "event"
                    | "provide"
                    | "consume"
                    | "@root"
                    | "@choreography"
                    | "@style-let"
            ) {
                continue;
            }
            if tag == "use" {
                if let Some(target) = node.arg(0).and_then(|entry| entry.as_str()) {
                    let base = target.split("::<").next().unwrap_or(target);
                    if let Some(callee) = resolve_visible(node.span.file_id, base)
                        && reachable.insert(callee)
                    {
                        queue.push(callee);
                    }
                }
            } else if !matches!(
                tag,
                "if" | "else-if" | "else" | "for" | "virtual-for" | "match" | "match-arm" | "slot"
            ) {
                let base = tag.split("::<").next().unwrap_or(tag);
                if let Some(callee) = resolve_visible(node.span.file_id, base)
                    && reachable.insert(callee)
                {
                    queue.push(callee);
                }
                if let Some(indices) = by_raw_name.get(tag) {
                    for &callee in indices {
                        if blueprint.declarations[callee].span.file_id == node.span.file_id
                            && reachable.insert(callee)
                        {
                            queue.push(callee);
                        }
                    }
                }
            }
            stack.extend(node.children.iter());
        }
    }
    Some(reachable)
}

fn value_members(value: &UiValue) -> usize {
    match value {
        UiValue::List(values) => values.iter().map(|value| 1 + value_members(value)).sum(),
        UiValue::Object(fields) => fields.values().map(|value| 1 + value_members(value)).sum(),
        _ => 0,
    }
}

fn may_blur(value: &PropExpr) -> bool {
    match value {
        PropExpr::Literal(UiValue::Null) => false,
        PropExpr::Literal(value) => {
            !matches!(value.length(), Some(Length::Px(radius)) if radius <= 0.0)
        }
        _ => true,
    }
}
