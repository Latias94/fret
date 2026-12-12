//! Dependency analysis for retained component and controller outputs.

use super::*;

impl Checker<'_> {
    pub(in crate::typecheck) fn check_output_cycles(&mut self) {
        let mut errors = Vec::new();
        for (owner, template) in self.checked.owners.iter().enumerate() {
            let Ok(owner) = u16::try_from(owner) else {
                break;
            };
            let reads = self
                .checked
                .output_reads
                .range((owner, 0)..=(owner, u32::MAX));
            if reads.clone().next().is_none() {
                continue;
            }
            let bindings = self
                .checked
                .bindings
                .iter()
                .filter(|binding| binding.owner == owner)
                .collect::<Vec<_>>();
            let mut state = BTreeMap::new();
            let nodes: BTreeMap<_, _> = template
                .node
                .descendants()
                .filter_map(|node| {
                    if matches!(node.kind(), K::Let | K::State | K::Computed | K::Out) {
                        for binding in bindings
                            .iter()
                            .filter(|binding| binding.span == node.range().start)
                        {
                            if let Some(slot) = binding.slot {
                                state.insert(slot, binding.dag);
                            }
                        }
                    }
                    (node.kind() == K::Node).then_some((node.range().start, node))
                })
                .collect();
            let slots = reads
                .clone()
                .flat_map(|(_, ports)| ports.values().map(|port| port.slot))
                .collect::<BTreeSet<_>>();
            let mut dependencies = BTreeMap::new();
            for (&(_, start), ports) in reads {
                let Some(node) = nodes.get(&start) else {
                    continue;
                };
                let mut pending = Vec::new();
                if let Some(actuals) = ast::child::<ast::Actuals>(node) {
                    let span = actuals.syntax().range();
                    pending.extend(
                        bindings
                            .iter()
                            .filter(|binding| (span.start..span.end).contains(&binding.span))
                            .map(|binding| binding.dag),
                    );
                }
                for parent in std::iter::successors(node.parent(), |node| node.parent()) {
                    let test = match parent.kind() {
                        K::IfNode => ast::child::<ast::IfCond>(parent)
                            .map(|cond| cond.syntax().range().start),
                        K::MatchNode | K::ForSource => Some(parent.range().start),
                        K::ForNode => ast::child::<ast::ForSource>(parent)
                            .map(|source| source.syntax().range().start),
                        _ => None,
                    };
                    if let Some(start) = test {
                        pending.extend(
                            bindings
                                .iter()
                                .filter(|binding| binding.span == start)
                                .map(|binding| binding.dag),
                        );
                    }
                }
                let mut seen = BTreeSet::new();
                let mut inputs = BTreeSet::new();
                while let Some(id) = pending.pop() {
                    if !seen.insert(id) {
                        continue;
                    }
                    let Some(dag) = self.checked.dags.get(id as usize) else {
                        continue;
                    };
                    for expr in dag.root.preorder() {
                        if let ExprKind::Load { opcode, a, .. } = expr.kind {
                            if opcode == OP_LOAD_PARAM && slots.contains(&a) {
                                inputs.insert(a);
                            } else if opcode == OP_LOAD_STATE
                                && let Some(&next) = state.get(&a)
                            {
                                pending.push(next);
                            }
                        }
                    }
                }
                for port in ports.values() {
                    dependencies.insert(port.slot, inputs.clone());
                }
            }
            let mut reverse = BTreeMap::<u16, Vec<u16>>::new();
            let mut ready = Vec::new();
            let mut indegree = BTreeMap::new();
            for (slot, reads) in &dependencies {
                if reads.is_empty() {
                    ready.push(*slot);
                }
                indegree.insert(*slot, reads.len());
                for read in reads {
                    reverse.entry(*read).or_default().push(*slot);
                }
            }
            let mut visited = 0;
            while let Some(slot) = ready.pop() {
                visited += 1;
                for next in reverse.get(&slot).into_iter().flatten() {
                    if let Some(degree) = indegree.get_mut(next) {
                        *degree -= 1;
                        if *degree == 0 {
                            ready.push(*next);
                        }
                    }
                }
            }
            if visited != dependencies.len() {
                errors.push((template.module, template.node.clone()));
            }
        }
        for (module, node) in errors {
            self.error(
                Site {
                    module,
                    owner: 0,
                    scope: Scope::Component,
                    pseudo: false,
                },
                &node,
                "E216",
                "cyclic component output dependency",
            );
        }
    }
}
