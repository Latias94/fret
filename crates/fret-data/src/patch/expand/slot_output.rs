use super::*;

impl Expansion<'_> {
    pub(super) fn slot_has_output(
        &mut self,
        scope: &Scope<'_>,
        name: &str,
        span: Span,
    ) -> Checked<bool> {
        let Some(frame) = std::iter::successors(Some(scope), |scope| scope.outer)
            .find(|scope| scope.slot_sites.is_some())
        else {
            return Ok(false);
        };
        let key = (frame.group.clone(), name.into(), scope.rows.to_vec());
        if let Some(output) = self.slot_outputs.get(&key) {
            return Ok(*output);
        }
        span.ensure(
            self.active_slot_probes.insert(key.clone()),
            "cyclic slot_has_output dependency",
        )?;
        let previous = self.measuring_output.replace(false);
        let result = self.measure_projections(scope, frame.slot_sites.unwrap_or_default(), name);
        let output = self.measuring_output.unwrap_or_default();
        self.measuring_output = previous;
        self.active_slot_probes.remove(&key);
        result?;
        self.slot_outputs.insert(key, output);
        Ok(output)
    }

    pub(super) fn measure_projections(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        key: &str,
    ) -> Checked<()> {
        let contains = |node: &Node| projection_in(node, key);
        if !nodes.iter().any(contains) {
            return Ok(());
        }
        let mut bindings = Vec::new();
        let mut index = 0;
        while let Some(node) = nodes.get(index) {
            if self.measuring_output == Some(true) {
                break;
            }
            index += 1;
            if node.tag == "let" {
                self.bind_let(scope, node, &mut bindings)?;
                continue;
            }
            let lexical = (!bindings.is_empty()).then(|| scope.with_bindings(&bindings));
            let scope = lexical.as_deref().unwrap_or(scope);
            if node.tag == "if" {
                let start = index - 1;
                while nodes
                    .get(index)
                    .is_some_and(|arm| matches!(arm.tag.as_str(), "else-if" | "else"))
                {
                    index += 1;
                }
                let arms = &nodes[start..index];
                if arms.iter().any(contains) {
                    for arm in arms {
                        if arm.tag == "else" || self.condition(scope, arm.require_arg(0)?)? {
                            self.measure_projections(scope, &arm.children, key)?;
                            break;
                        }
                    }
                }
                continue;
            }
            if !contains(node) {
                continue;
            }
            if let Some(guard) = node.prop("when")
                && !self.condition(scope, guard)?
            {
                continue;
            }
            match node.tag.as_str() {
                "slot" if node.name()? == key => {
                    if node.flag("@slot-anchor") {
                        self.measuring_output = Some(true);
                    } else {
                        self.expand_body(scope, std::slice::from_ref(node), &mut Vec::new(), 1)?;
                    }
                }
                "match" => self.visit_match(
                    scope,
                    scope.boxed_child(scope.group.clone()),
                    node,
                    |expansion, branch, arm| {
                        expansion.measure_projections(branch, &arm.children, key)
                    },
                )?,
                "for" => {
                    let child = scope.child(scope.group.clone());
                    self.visit_rows(&child, node, true, |expansion, row| {
                        expansion.measure_projections(row, &node.children, key)
                    })?;
                }
                "use" => {
                    let child = scope.child(scope.group.clone());
                    self.expand_use(scope, Box::new(child), node, &mut Vec::new(), 2, Some(key))?;
                }
                _ => self.measure_projections(scope, &node.children, key)?,
            }
        }
        Ok(())
    }
}

fn projection_in(node: &Node, name: &str) -> bool {
    (node.tag == "slot" && node.name().ok() == Some(name))
        || if node.tag == "use" {
            node.children
                .iter()
                .any(|child| child.flag("@slot-relay") && child.name().ok() == Some(name))
        } else {
            node.children.iter().any(|child| projection_in(child, name))
        }
}
