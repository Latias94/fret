//! Walks active blocks in authoring order, completing each element after its children.

use super::*;

type LoopCounts<'a> = FxHashMap<(&'a str, &'a str), usize>;

struct Block<'a, 'program> {
    scope: ScopeFrame<'a>,
    nodes: &'a [Node],
    next: usize,
    depth: usize,
    ordinals: FxHashMap<&'a str, usize>,
    loops: LoopCounts<'a>,
    bindings: Option<Rc<Vec<(SmolStr, Expr)>>>,
    row_key: Option<ValueKey>,
    branch: Option<bool>,
    output: Option<BlockOutput<'a>>,
    rows: Option<Box<Rows<'a, 'program>>>,
}

struct Rows<'a, 'program> {
    cursor: RowCursor<'a>,
    archetype: Option<RowArchetype<'program>>,
}

enum BlockOutput<'a> {
    Element(Element<'a>),
    SlotWrapper(Box<Desired>),
}

struct Element<'a> {
    scope: ScopeFrame<'a>,
    node: &'a Node,
    prepared: Box<PreparedElement>,
    conditional_before: usize,
    rtl: bool,
}

impl<'program> Expansion<'program> {
    pub(super) fn expand<'a>(
        &mut self,
        scope: &'a Scope<'a>,
        nodes: &'a [Node],
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()>
    where
        'program: 'a,
    {
        self.walk_blocks(FrameRef::Borrowed(scope), nodes, out, depth, true)
    }

    fn block<'a>(
        &mut self,
        mut scope: ScopeFrame<'a>,
        nodes: &'a [Node],
        depth: usize,
        lexical_context: bool,
    ) -> Checked<Block<'a, 'program>>
    where
        'program: 'a,
    {
        if lexical_context
            && nodes
                .iter()
                .any(|node| matches!(node.tag.as_str(), "provide" | "consume"))
        {
            let consumers = self.consumers(&scope, nodes)?;
            let mut local = Scope {
                outer: Some(scope.clone()),
                locals: FrameRef::Shared(Rc::from(consumers.values.into_vec())),
                routes: FrameRef::Shared(Rc::from(consumers.routes.into_vec())),
                ..scope.child_frame(scope.group.clone())
            };
            let values = self.providers(&local, nodes)?;
            local.context = Some(FrameRef::Shared(Rc::new(Context {
                outer: local.context,
                values,
            })));
            local.skip_named_slots = scope.skip_named_slots;
            local.row_key.clone_from(&scope.row_key);
            local.inherit_root_properties(&scope);
            scope = FrameRef::Shared(Rc::new(local));
        }
        if (self.program.anchors || self.program.style_anchors)
            && scope.instance.is_some()
            && scope.theme_links.is_none()
        {
            let links = ThemeLinks::new(scope.clone(), nodes, scope.skip_named_slots);
            scope = FrameRef::Shared(Rc::new(Scope {
                theme_links: Some(FrameRef::Shared(Rc::new(links))),
                ..(*scope).clone()
            }));
        }
        let row_key = scope
            .row_key
            .as_ref()
            .filter(|_| {
                let mut candidates = nodes.iter().filter(|node| projected_content(node));
                candidates.next().is_some() && candidates.next().is_none()
            })
            .cloned();
        let mut loops = FxHashMap::default();
        for node in nodes
            .iter()
            .filter(|node| node.tag == "for" && node.key().is_none())
        {
            if let Some(key) = self.program.for_source(node) {
                *loops.entry(key).or_insert(0) += 1;
            }
        }
        let outputs = self.block_outputs(&scope, nodes)?;
        let bindings = (!outputs.is_empty()).then(|| {
            Rc::new(
                outputs
                    .into_iter()
                    .map(|(name, path)| (name, Expr::Direct(path)))
                    .collect(),
            )
        });
        Ok(Block {
            scope,
            nodes,
            depth,
            bindings,
            row_key,
            loops,
            next: 0,
            ordinals: FxHashMap::default(),
            branch: None,
            output: None,
            rows: None,
        })
    }

    pub(super) fn walk_blocks<'a>(
        &mut self,
        scope: ScopeFrame<'a>,
        nodes: &'a [Node],
        out: &mut Vec<Desired>,
        depth: usize,
        lexical_context: bool,
    ) -> Checked<()>
    where
        'program: 'a,
    {
        let rtl = self.rtl;
        let result = self.walk_active_blocks(scope, nodes, out, depth, lexical_context);
        self.rtl = rtl;
        result
    }

    fn walk_active_blocks<'a>(
        &mut self,
        scope: ScopeFrame<'a>,
        nodes: &'a [Node],
        out: &mut Vec<Desired>,
        depth: usize,
        lexical_context: bool,
    ) -> Checked<()>
    where
        'program: 'a,
    {
        if nodes.is_empty() {
            return Ok(());
        }
        let mut pending = SmallVec::<[_; 4]>::new();
        pending.push(self.block(scope, nodes, depth, lexical_context)?);
        let mut outputs = SmallVec::<[Vec<Desired>; 8]>::new();
        while let Some(block) = pending.last_mut() {
            if let Some(rows) = block.rows.as_mut() {
                if let Some(row) = self.next_row(&mut rows.cursor)? {
                    let children = &rows.cursor.node.children;
                    let shares_theme = row.theme == rows.cursor.scope.theme;
                    if rows.cursor.index == 2 && shares_theme {
                        rows.archetype = self.bake_row_archetype(&row, children)?;
                    }
                    if let Some(archetype) = &rows.archetype
                        && shares_theme
                    {
                        self.expand_row_archetype(
                            &row,
                            children,
                            archetype,
                            &mut 0,
                            outputs.last_mut().unwrap_or(out),
                        )?;
                    } else {
                        let depth = block.depth + 1;
                        let row = FrameRef::Shared(Rc::new(row));
                        pending.push(self.block(row, children, depth, true)?);
                    }
                    continue;
                }
                block.rows = None;
            }

            let node = block
                .nodes
                .get(block.next)
                .filter(|node| self.measuring_output != Some(true) || node.tag == "let");
            let Some(node) = node else {
                match block.output.take() {
                    Some(BlockOutput::Element(Element {
                        scope,
                        node,
                        mut prepared,
                        conditional_before,
                        rtl,
                    })) => {
                        self.rtl = rtl;
                        prepared.desired.children = outputs.pop().expect("entered an element");
                        Self::validate_siblings(&prepared.desired.children)?;
                        prepared.desired.conditional_children =
                            self.conditional_parts != conditional_before;
                        self.finish_element(
                            &scope,
                            node,
                            prepared,
                            outputs.last_mut().unwrap_or(out),
                        )?;
                    }
                    Some(BlockOutput::SlotWrapper(mut wrapper)) => {
                        wrapper.children = outputs.pop().expect("entered a slot wrapper");
                        outputs.last_mut().unwrap_or(out).push(*wrapper);
                    }
                    None => {}
                }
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
            if node.tag == "@choreography" && self.measuring_output.is_none() {
                self.observe_choreography(&scope, node)?;
            }
            if !projected_content(node) || scope.skip_named_slots && node.slot_input() {
                continue;
            }
            let scope = node.text("@input-seat").map_or(scope.clone(), |role| {
                block.scope.lexical(block.bindings.as_ref(), Some(role))
            });
            let depth = block.depth;
            if !self.select_branch(&scope, node, depth, &mut block.branch)? {
                continue;
            }
            let ordinal = block.ordinals.entry(&node.tag).or_default();
            let (identity, explicit_key) =
                self.child_identity(&scope, block.nodes, node, block.row_key.as_ref(), *ordinal)?;
            *ordinal += 1;
            if !is_flow(&node.tag) {
                if let Some(output) = &mut self.measuring_output {
                    *output = true;
                    continue;
                }
                let child = self.element_frame(scope.clone(), node)?;
                let mut prepared = self.prepare_element(&child, &scope, node, identity)?;
                if let Some(key) = explicit_key {
                    prepared.desired.public_key = Some(key);
                }
                let child = Scope {
                    anchor_wrapper: prepared.anchor_wrapper.unwrap_or(child.anchor_wrapper),
                    virtual_viewport_site: prepared
                        .desired
                        .virtual_viewport
                        .as_ref()
                        .map(|owner| (node.span, owner.is_adapter()))
                        .or(child.virtual_viewport_site),
                    ..child
                };
                if node.children.is_empty() {
                    self.finish_element(&child, node, prepared, outputs.last_mut().unwrap_or(out))?;
                    continue;
                }
                let child = FrameRef::Shared(Rc::new(child));
                let inner = if prepared.child_values.is_empty() {
                    child.clone()
                } else {
                    FrameRef::Shared(Rc::new(Scope {
                        outer: Some(child.clone()),
                        locals: FrameRef::Shared(Rc::from(
                            std::mem::take(&mut prepared.child_values).into_vec(),
                        )),
                        theme_links: None,
                        ..child.child_frame(child.group.clone())
                    }))
                };
                let conditional_before = self.conditional_parts;
                let rtl = std::mem::replace(&mut self.rtl, prepared.desired.node.style.rtl);
                let mut subtree = self.block(inner, &node.children, depth + 1, true)?;
                subtree.output = Some(BlockOutput::Element(Element {
                    scope: child,
                    node,
                    prepared,
                    conditional_before,
                    rtl,
                }));
                outputs.push(Vec::new());
                pending.push(subtree);
                continue;
            }
            let mut child =
                self.flow_scope(scope.clone(), node, &identity, block.row_key.as_ref())?;
            let children = node.children.as_slice();
            let target = outputs.last_mut().unwrap_or(out);
            match node.tag.as_str() {
                "if" | "else-if" | "else" => {
                    let child = FrameRef::Shared(Rc::from(child));
                    pending.push(self.block(child, children, depth + 1, true)?);
                }
                "match" => {
                    let (child, arm) = self.prepare_match(&scope, child, node)?;
                    let child = FrameRef::Shared(Rc::from(child));
                    pending.push(self.block(child, &arm.children, depth + 1, true)?);
                }
                "for" => {
                    let source = self
                        .program
                        .for_source(node)
                        .filter(|key| block.loops.get(key) == Some(&1));
                    if node.key().is_none()
                        && let Some((path, key)) = source
                    {
                        child.group = format_smolstr!("{}/for:{path:?}:{key:?}", scope.group);
                        child.positional = scope.positional;
                    }
                    let child = FrameRef::Shared(Rc::from(child));
                    block.rows = self
                        .row_cursor(child, node, node.key().is_some() || source.is_some())?
                        .map(|cursor| {
                            Box::new(Rows {
                                cursor,
                                archetype: None,
                            })
                        });
                }
                "use" => {
                    let (scope, children) = self.prepare_use(scope, child, node, depth + 1)?;
                    pending.push(self.block(scope, children, depth + 1, false)?);
                }
                "virtual-for" => self.virtual_rows(&child, node, target, depth + 1)?,
                _ => {
                    if let Some(slot) = self.prepare_slot(scope, child, node, identity)? {
                        let mut block = self.block(slot.scope, slot.children, depth + 1, true)?;
                        if let Some(wrapper) = slot.wrapper {
                            block.output = Some(BlockOutput::SlotWrapper(wrapper));
                            outputs.push(Vec::new());
                        }
                        pending.push(block);
                    }
                }
            }
        }
        Ok(())
    }
}
