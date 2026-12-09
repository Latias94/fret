use rustc_hash::{FxHashMap, FxHashSet};

use super::types::TypeGraph;
use super::{K, Node, Parsed, PropExpr, SmolStr, SpanCheck, types::entry_body};
use crate::{blueprint::parameter_name, schema::OutputDescriptor};

type Templates = FxHashMap<(u32, SmolStr), usize>;
type Dependencies = FxHashMap<SmolStr, Vec<SmolStr>>;

pub(in crate::lowering) fn check(
    nodes: &[Node],
    templates: &Templates,
    outputs: &FxHashMap<SmolStr, Vec<OutputDescriptor>>,
    types: &TypeGraph,
) -> Parsed<()> {
    let mut linker = Linker {
        nodes,
        templates,
        outputs,
        types,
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
    types: &'a TypeGraph,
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
        let bindings = match_bindings(owner).collect::<Vec<_>>();
        for node in &owner.children {
            if matches!(node.tag.as_str(), "computed" | "out" | "let") {
                graph.insert(
                    node.name()?.into(),
                    reads(self.types, node.arg(1), &bindings),
                );
            }
        }
        for OutputSite {
            node: call,
            guards,
            bindings,
        } in output_sites(self.types, &owner.children, &bindings)
        {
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
                        reads(self.types, Some(entry), &bindings)
                    } else {
                        reads(
                            self.types,
                            parameter.arg(1).or_else(|| parameter.prop("default")),
                            &[],
                        )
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
                        .chain(reads(self.types, argument(call, &output.key), &bindings))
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
struct OutputSite<'a> {
    node: &'a Node,
    guards: Vec<SmolStr>,
    bindings: Vec<SmolStr>,
}

fn match_bindings(node: &Node) -> impl Iterator<Item = SmolStr> + '_ {
    node.entries.iter().filter_map(|entry| {
        (entry.field() == "@pattern-binder")
            .then(|| entry.as_str())
            .flatten()
            .map(Into::into)
    })
}

fn output_sites<'a>(
    types: &TypeGraph,
    nodes: &'a [Node],
    bindings: &[SmolStr],
) -> Vec<OutputSite<'a>> {
    fn collect<'a>(
        types: &TypeGraph,
        nodes: &'a [Node],
        outer: &[SmolStr],
        bindings: &[SmolStr],
        sites: &mut Vec<OutputSite<'a>>,
    ) {
        let mut arms = Vec::new();
        for node in nodes {
            if !matches!(node.tag.as_str(), "else-if" | "else") {
                arms.clear();
            }
            if matches!(node.tag.as_str(), "if" | "else-if") {
                arms.extend(reads(types, node.arg(0), bindings));
            } else if node.tag == "match" {
                for entry in node
                    .entries
                    .iter()
                    .filter(|entry| entry.name.is_none() || entry.field() == "test")
                {
                    arms.extend(reads(types, Some(entry), bindings));
                }
            }
            let bindings: Vec<_> = bindings
                .iter()
                .cloned()
                .chain(match_bindings(node))
                .collect();
            let mut guards = outer.to_vec();
            guards.extend(arms.iter().cloned());
            guards.extend(reads(types, node.prop("when"), &bindings));
            if node.text("@handle").is_some() {
                sites.push(OutputSite {
                    node,
                    guards: guards.clone(),
                    bindings: bindings.clone(),
                });
            }
            if matches!(
                node.tag.as_str(),
                "if" | "else-if" | "else" | "match" | "match-arm"
            ) {
                collect(types, &node.children, &guards, &bindings, sites);
            }
        }
    }
    let mut sites = Vec::new();
    collect(types, nodes, &[], bindings, &mut sites);
    sites
}

fn argument<'a>(node: &'a Node, name: &str) -> Option<&'a crate::BlueprintEntry> {
    node.entries
        .iter()
        .find(|entry| parameter_name(entry.field()) == name)
}

fn reads(
    types: &TypeGraph,
    entry: Option<&crate::BlueprintEntry>,
    bindings: &[SmolStr],
) -> Vec<SmolStr> {
    let Some(entry) = entry else {
        return Vec::new();
    };
    match &entry.value {
        PropExpr::Expression(_) => {
            let mut dependencies = Vec::new();
            if let Ok((body, _)) = entry_body(entry) {
                types.visit_references(
                    entry.span,
                    &body,
                    &mut bindings.to_vec(),
                    &mut |node, path| {
                        if node.kind() != K::CallExpr {
                            dependencies.push(path.into());
                        }
                    },
                );
            }
            dependencies
        }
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
