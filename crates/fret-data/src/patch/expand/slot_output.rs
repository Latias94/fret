use super::*;

struct ProjectionBlock<'a> {
    scope: ScopeFrame<'a>,
    nodes: &'a [Node],
    next: usize,
    bindings: Option<Rc<Vec<(SmolStr, Expr)>>>,
    rows: Option<RowCursor<'a>>,
}

impl<'a> ProjectionBlock<'a> {
    fn containing(scope: ScopeFrame<'a>, nodes: &'a [Node], key: &str) -> Option<Self> {
        nodes
            .iter()
            .any(|node| projection_in(node, key))
            .then_some(Self {
                scope,
                nodes,
                next: 0,
                bindings: None,
                rows: None,
            })
    }
}

impl<'program> Expansion<'program> {
    pub(super) fn slot_has_output(
        &mut self,
        scope: &Scope<'_>,
        name: &str,
        span: Span,
    ) -> Checked<bool> {
        let Some(frame) = std::iter::successors(Some(scope), |scope| scope.parent())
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

    fn measure_projections<'a>(
        &mut self,
        scope: &'a Scope<'a>,
        nodes: &'a [Node],
        key: &str,
    ) -> Checked<()>
    where
        'program: 'a,
    {
        let mut pending = SmallVec::<[_; 4]>::new();
        pending.extend(ProjectionBlock::containing(
            FrameRef::Borrowed(scope),
            nodes,
            key,
        ));
        while let Some(block) = pending.last_mut() {
            if let Some(cursor) = block.rows.as_mut() {
                if let Some(row) = self.next_row(cursor)? {
                    if self.measuring_output != Some(true) {
                        let children = &cursor.node.children;
                        pending.extend(ProjectionBlock::containing(
                            FrameRef::Shared(Rc::new(row)),
                            children,
                            key,
                        ));
                    }
                    continue;
                }
                block.rows = None;
            }
            let Some(node) = block
                .nodes
                .get(block.next)
                .filter(|_| self.measuring_output != Some(true))
            else {
                pending.pop();
                continue;
            };
            block.next += 1;
            let scope = block.scope.lexical(block.bindings.as_ref(), None);
            if node.tag == "let" {
                let value = self.bind(&scope, node.require_arg(1)?)?.read_only();
                let name = node.name()?;
                if name != "_" {
                    Rc::make_mut(block.bindings.get_or_insert_with(Rc::default))
                        .push((name.into(), value));
                }
                continue;
            }
            if node.tag == "if" {
                let start = block.next - 1;
                while block
                    .nodes
                    .get(block.next)
                    .is_some_and(|arm| matches!(arm.tag.as_str(), "else-if" | "else"))
                {
                    block.next += 1;
                }
                let arms = &block.nodes[start..block.next];
                if arms.iter().any(|arm| projection_in(arm, key)) {
                    for arm in arms {
                        if arm.tag == "else" || self.condition(&scope, arm.require_arg(0)?)? {
                            pending.extend(ProjectionBlock::containing(scope, &arm.children, key));
                            break;
                        }
                    }
                }
                continue;
            }
            if !projection_in(node, key) {
                continue;
            }
            if let Some(guard) = node.prop("when")
                && !self.condition(&scope, guard)?
            {
                continue;
            }
            let child = || Scope {
                outer: Some(scope.clone()),
                ..scope.child_frame(scope.group.clone())
            };
            let projection = match node.tag.as_str() {
                "slot" if node.name()? == key => {
                    if node.flag("@slot-anchor") {
                        self.measuring_output = Some(true);
                    } else {
                        self.walk_blocks(
                            scope,
                            std::slice::from_ref(node),
                            &mut Vec::new(),
                            1,
                            false,
                        )?;
                    }
                    continue;
                }
                "match" => {
                    let (child, arm) = self.prepare_match(&scope, Box::new(child()), node)?;
                    (FrameRef::Shared(Rc::from(child)), arm.children.as_slice())
                }
                "for" => {
                    block.rows = self.row_cursor(FrameRef::Shared(Rc::new(child())), node, true)?;
                    continue;
                }
                "use" => {
                    let child = child();
                    self.prepare_use(scope, Box::new(child), node, 2)?
                }
                _ => (scope, node.children.as_slice()),
            };
            pending.extend(ProjectionBlock::containing(projection.0, projection.1, key));
        }
        Ok(())
    }
}

fn projection_in(node: &Node, name: &str) -> bool {
    let mut pending = SmallVec::<[_; 8]>::new();
    pending.push(node);
    while let Some(node) = pending.pop() {
        if node.tag == "slot" && node.name().ok() == Some(name) {
            return true;
        }
        if node.tag == "use" {
            if node
                .children
                .iter()
                .any(|child| child.flag("@slot-relay") && child.name().ok() == Some(name))
            {
                return true;
            }
        } else {
            pending.extend(&node.children);
        }
    }
    false
}
