use rustc_hash::{FxHashMap, FxHashSet};

use super::{K, Node, Parsed, PropExpr, SmolStr, SpanCheck, compact};
use crate::{blueprint::parameter_name, schema::OutputDescriptor};

type Templates = FxHashMap<(u32, SmolStr), usize>;
type Dependencies = FxHashMap<SmolStr, Vec<SmolStr>>;

pub(super) fn check(
    nodes: &[Node],
    templates: &Templates,
    outputs: &FxHashMap<SmolStr, Vec<OutputDescriptor>>,
) -> Parsed<()> {
    let mut linker = Linker {
        nodes,
        templates,
        outputs,
        active: FxHashSet::default(),
        summaries: FxHashMap::default(),
    };
    for &index in templates.values() {
        linker.summarize(index)?;
    }
    Ok(())
}

struct Linker<'a> {
    nodes: &'a [Node],
    templates: &'a Templates,
    outputs: &'a FxHashMap<SmolStr, Vec<OutputDescriptor>>,
    active: FxHashSet<usize>,
    summaries: FxHashMap<usize, Dependencies>,
}

impl Linker<'_> {
    fn summarize(&mut self, index: usize) -> Parsed<()> {
        if self.summaries.contains_key(&index) {
            return Ok(());
        }
        let template = &self.nodes[index];
        template.span.ensure(
            self.active.len() < 126,
            "component dependency depth exceeded",
        )?;
        if !self.active.insert(index) {
            return Ok(()); // Invocation cycles are checked by the template linker.
        }
        let params = template
            .children
            .iter()
            .filter(|node| node.tag == "param")
            .map(|node| node.name().map(SmolStr::new))
            .collect::<Parsed<FxHashSet<_>>>()?;
        let mut cache = self.check_block(template, &Dependencies::default(), &params)?;
        let mut outputs = Dependencies::default();
        for node in template.children.iter().filter(|node| node.tag == "out") {
            let name = node.name()?;
            outputs.insert(name.into(), cache.remove(name).unwrap_or_default());
        }
        self.summaries.insert(index, outputs);
        self.active.remove(&index);
        Ok(())
    }

    fn check_block(
        &mut self,
        owner: &Node,
        enclosing: &Dependencies,
        params: &FxHashSet<SmolStr>,
    ) -> Parsed<Dependencies> {
        let mut graph = Dependencies::default();
        for node in &owner.children {
            if matches!(node.tag.as_str(), "computed" | "out" | "let") {
                graph.insert(node.name()?.into(), reads(node.arg(1)));
            }
        }
        for (call, guards) in output_sites(&owner.children) {
            let handle = call.text("@handle").expect("handle was collected");
            if call.tag == "use" {
                let Some(&callee) = self
                    .templates
                    .get(&(call.span.file_id, call.name()?.into()))
                else {
                    continue;
                };
                self.summarize(callee)?;
                let mut actuals = Dependencies::default();
                for parameter in self.nodes[callee]
                    .children
                    .iter()
                    .filter(|node| node.tag == "param")
                {
                    let name = parameter.name()?;
                    let mut dependencies = if let Some(entry) = argument(call, name) {
                        reads(Some(entry))
                    } else {
                        reads(parameter.arg(1).or_else(|| parameter.prop("default")))
                            .into_iter()
                            .filter_map(|dependency| actuals.get(&dependency))
                            .flatten()
                            .cloned()
                            .collect()
                    };
                    dependencies.sort_unstable();
                    dependencies.dedup();
                    actuals.insert(name.into(), dependencies);
                }
                for (output, params) in self.summaries.get(&callee).into_iter().flatten() {
                    let dependencies = guards
                        .iter()
                        .cloned()
                        .chain(
                            params
                                .iter()
                                .filter_map(|param| actuals.get(param))
                                .flatten()
                                .cloned(),
                        )
                        .collect();
                    graph.insert(format!("&{handle}.{output}").into(), dependencies);
                }
            } else if let Some(outputs) = self.outputs.get(&call.tag) {
                for output in outputs.iter().filter(|output| output.source == "root") {
                    let dependencies = guards
                        .iter()
                        .cloned()
                        .chain(reads(argument(call, &output.key)))
                        .collect();
                    graph.insert(format!("&{handle}.{}", output.key).into(), dependencies);
                }
            }
        }
        let mut cache = enclosing.clone();
        for name in graph.keys() {
            cache.remove(name);
        }
        for name in graph.keys() {
            dependencies(
                owner,
                name,
                &graph,
                params,
                &mut FxHashSet::default(),
                &mut cache,
            )?;
        }
        for child in owner
            .children
            .iter()
            .filter(|child| !child.children.is_empty())
        {
            self.check_block(child, &cache, params)?;
        }
        Ok(cache)
    }
}

/// A nullable output depends on the guards that decide whether its owner is present.
fn output_sites(nodes: &[Node]) -> Vec<(&Node, Vec<SmolStr>)> {
    fn collect<'a>(
        nodes: &'a [Node],
        outer: &[SmolStr],
        sites: &mut Vec<(&'a Node, Vec<SmolStr>)>,
    ) {
        let mut arms = Vec::new();
        for node in nodes {
            if !matches!(node.tag.as_str(), "else-if" | "else") {
                arms.clear();
            }
            if matches!(node.tag.as_str(), "if" | "else-if" | "match") {
                arms.extend(reads(node.arg(0)));
            }
            let mut guards = outer.to_vec();
            guards.extend(arms.iter().cloned());
            guards.extend(reads(node.prop("when")));
            if node.text("@handle").is_some() {
                sites.push((node, guards.clone()));
            }
            if matches!(
                node.tag.as_str(),
                "if" | "else-if" | "else" | "match" | "match-arm"
            ) {
                collect(&node.children, &guards, sites);
            }
        }
    }
    let mut sites = Vec::new();
    collect(nodes, &[], &mut sites);
    sites
}

fn argument<'a>(node: &'a Node, name: &str) -> Option<&'a crate::BlueprintEntry> {
    node.entries
        .iter()
        .find(|entry| parameter_name(entry.field()) == name)
}

fn reads(entry: Option<&crate::BlueprintEntry>) -> Vec<SmolStr> {
    let Some(entry) = entry else {
        return Vec::new();
    };
    match &entry.value {
        PropExpr::Expression(text) => fret_syntax::parse_expr(text)
            .root()
            .descendants()
            .filter_map(|node| {
                let text = compact(&node);
                match node.kind() {
                    K::NameExpr => Some(text.into()),
                    K::PostfixField if text.starts_with('&') => Some(text.into()),
                    _ => None,
                }
            })
            .collect(),
        PropExpr::WriteTarget(path) => vec![path.clone()],
        _ => Vec::new(),
    }
}

fn dependencies(
    template: &Node,
    name: &SmolStr,
    graph: &Dependencies,
    params: &FxHashSet<SmolStr>,
    active: &mut FxHashSet<SmolStr>,
    cache: &mut Dependencies,
) -> Parsed<Vec<SmolStr>> {
    if let Some(found) = cache.get(name) {
        return Ok(found.clone());
    }
    let Some(reads) = graph.get(name) else {
        return Ok(params
            .contains(name)
            .then(|| name.clone())
            .into_iter()
            .collect());
    };
    template.span.ensure(
        active.insert(name.clone()) && active.len() < 126,
        "cyclic or excessively deep output dependency",
    )?;
    let mut found = Vec::new();
    for dependency in reads {
        found.extend(dependencies(
            template, dependency, graph, params, active, cache,
        )?);
    }
    found.sort_unstable();
    found.dedup();
    active.remove(name);
    cache.insert(name.clone(), found.clone());
    Ok(found)
}
