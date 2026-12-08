use super::*;

/// Controller integration at the two sides of mount admission.
/// `stage` runs against journaled values. `commit` installs controller state after admission.
#[doc(hidden)]
pub trait MountPublication {
    fn pending(&self, _tree: &UiTree, _store: &DataStore, _mount: &MountedBlueprint) -> bool {
        false
    }

    fn stage(
        &mut self,
        _tree: &UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
        _settlements: &[crate::frame::EditSettlement],
    ) {
    }

    fn prepare(
        &mut self,
        _tree: &UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
        _candidate: ControllerCandidate<'_>,
        _edits: &mut ControllerProjections<'_>,
    ) {
    }

    fn admission(&mut self, _mount: &MountedBlueprint) -> Option<&mut dyn MountAdmission> {
        None
    }

    fn has_resident_mounts(&self, _mount: &MountedBlueprint, _reloading: bool) -> bool {
        false
    }

    fn prepare_resident_mounts(
        &mut self,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
        _candidate: &ResidentMountCandidate<'_>,
    ) -> Result<SmallVec<[NodeId; 4]>> {
        Ok(SmallVec::new())
    }

    fn publish_resident_mounts(
        &mut self,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _mount: &MountedBlueprint,
    ) {
    }

    fn commit(
        &mut self,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _mount: &mut MountedBlueprint,
        _retirements: &[NodeId],
        _settlements: &[crate::frame::EditSettlement],
    ) {
    }
}

impl MountPublication for () {}

/// Lets a kit validate typed parts before reload and install bindings after publication.
pub trait MountAdmission {
    /// Reads the candidate while the old controller and tree bindings are still live.
    /// Store access is for evaluating candidate properties. Do not mutate live bindings here.
    fn prepare(
        &mut self,
        tree: &UiTree,
        store: &mut DataStore,
        mount: &MountedBlueprint,
        candidate: &ResidentMountCandidate<'_>,
    ) -> Result<()>;

    /// Installs the prepared state after successful publication.
    fn commit(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        delta: &MountDelta,
    );
}

pub(super) type RetainedCandidatePaths = FxHashMap<NodeId, SmallVec<[usize; 8]>>;

#[doc(hidden)]
#[derive(Debug)]
pub struct ResidentMountCandidate<'a> {
    pub(super) mount: &'a MountedBlueprint,
    pub(super) program: &'a Arc<CompiledModule>,
    pub(super) candidate: Option<(&'a [Desired], RetainedCandidatePaths)>,
    pub(super) reloading: bool,
}

impl ResidentMountCandidate<'_> {
    pub fn reloading(&self) -> bool {
        self.reloading
    }

    pub fn has_tree(&self) -> bool {
        self.candidate.is_some()
    }

    pub fn program(&self) -> &Arc<CompiledModule> {
        self.program
    }

    pub fn retains(&self, node: NodeId) -> bool {
        self.candidate.as_ref().map_or_else(
            || self.mount.is_live_node(node),
            |(_, paths)| paths.contains_key(&node),
        )
    }

    fn node(&self, id: NodeId) -> Option<&MountedNode> {
        match &self.candidate {
            Some((roots, paths)) => {
                let (&first, rest) = paths.get(&id)?.split_first()?;
                let desired = rest
                    .iter()
                    .fold(&roots[first], |node, &index| &node.children[index]);
                Some(&desired.node)
            }
            None => self.mount.nodes.get(id),
        }
    }

    pub fn property(&self, store: &mut DataStore, id: NodeId, name: &str) -> Option<UiValue> {
        let node = self.node(id)?;
        let (_, Property(_, value, _)) = node.properties().rfind(|(_, prop)| prop.0 == name)?;
        Some(value.evaluate(store, node.max_string_bytes))
    }

    pub fn resolve_entry_template(&self, id: NodeId, name: &str) -> Option<&str> {
        resolve_row_template(self.program, self.node(id)?, name)
    }

    pub fn row_themes(&self, id: NodeId, module: &CompiledModule) -> ThemeStack {
        self.node(id).map_or_else(ThemeStack::new, |node| {
            self.mount.row_themes_for_scope(&node.style.theme, module)
        })
    }

    pub fn controllers<'a>(
        &'a self,
        tree: &'a UiTree,
        tag: &'a str,
    ) -> impl Iterator<Item = ControllerCandidate<'a>> {
        let mut pending: SmallVec<[_; 16]> = self
            .candidate
            .iter()
            .flat_map(|(nodes, _)| {
                ControllerCandidate::siblings(
                    tree,
                    self.mount,
                    self.program,
                    nodes,
                    Some(self.mount.root()),
                    &[],
                )
                .rev()
            })
            .collect();
        std::iter::from_fn(move || {
            while let Some(node) = pending.pop() {
                let mounted = node.node.controller_children_mounted.unwrap_or_else(|| {
                    node.previous
                        .is_none_or(|id| !self.mount.dormant_children.contains(&id))
                });
                if mounted {
                    pending.extend(node.children(tree, self.mount).rev());
                }
                if node.tag() == tag {
                    return Some(node);
                }
            }
            None
        })
    }

    /// Resolves the retained root and the candidate's direction declarations before
    /// admitting a nested module with its own direction selectors.
    pub fn effective_rtl(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        node: &ControllerCandidate<'_>,
    ) -> bool {
        if self.program.rtl_rules {
            return node.node.node.style.rtl;
        }
        let fallback = store
            .locale_direction()
            .unwrap_or_else(|| tree.root_direction())
            .is_rtl();
        let mut rtl = style::inherited_rtl(tree, Some(self.mount.root()), fallback);
        if let Some((roots, _)) = &self.candidate {
            let mut siblings = *roots;
            for &index in &node.path {
                let desired = &siblings[index];
                let node = &desired.node;
                if let Some(Property(_, direction, _)) = node.rules.direction(&node.props) {
                    rtl = match direction.evaluate(store, node.max_string_bytes).as_str() {
                        Some("rtl") => true,
                        Some("ltr") => false,
                        _ => rtl,
                    };
                }
                siblings = &desired.children;
            }
        }
        rtl
    }
}

pub(super) fn resolve_row_template<'a>(
    program: &'a CompiledModule,
    node: &MountedNode,
    name: &str,
) -> Option<&'a str> {
    let span = node
        .properties()
        .rfind(|(_, Property(property, ..))| property == "row-template")
        .and_then(|(_, Property(_, _, span))| *span)
        .unwrap_or(node.span);
    program
        .scoped_entry_template_name(span.file_id, name)
        .or_else(|| {
            (span.file_id != 0 && name.contains("::"))
                .then(|| program.scoped_entry_template_name(0, name))
                .flatten()
        })
}

#[doc(hidden)]
#[derive(Debug)]
pub struct ControllerCandidate<'a> {
    pub(super) node: &'a Desired,
    pub(super) previous: Option<NodeId>,
    pub(super) program: &'a CompiledModule,
    pub(super) path: SmallVec<[usize; 8]>,
}

/// The live node assigned to a prepared controller or part in Phase B.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct ControllerAnchor(pub(super) Arc<OnceLock<NodeId>>);

impl ControllerAnchor {
    pub fn node(&self) -> Option<NodeId> {
        self.0.get().copied()
    }
}

impl<'a> ControllerCandidate<'a> {
    pub(super) fn siblings(
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
        program: &'a CompiledModule,
        nodes: &'a [Desired],
        parent: Option<NodeId>,
        path: &[usize],
    ) -> impl DoubleEndedIterator<Item = Self> + 'a {
        let siblings = parent.map_or(&[][..], |parent| tree.children(parent));
        let find_node = move |id| mount.nodes.get(id).filter(|_| mount.is_live_node(id));
        let by_identity: Option<FxHashMap<_, _>> =
            (nodes.len() > 16 && siblings.len() > 16).then(|| {
                siblings
                    .iter()
                    .filter_map(|&id| Some((&find_node(id)?.identity, id)))
                    .collect()
            });
        let parent_path = SmallVec::<[usize; 8]>::from_slice(path);
        nodes.iter().enumerate().map(move |(index, node)| {
            let matches = |old: &MountedNode| {
                let next = &node.node;
                if old.identity != next.identity || old.owner != next.owner {
                    return false;
                }
                if old.tag == next.tag {
                    return true;
                }
                // Traverse retained wrappers after a retag. Matching controller tags
                // also protects the state read through `previous()` during preparation.
                old.tag != "host_slot"
                    && (mount.program.custom_tag(&old.tag).is_none()
                        || program.custom_tag(&next.tag).is_none())
                    && (next.identity.key_kind != crate::patch::IdentityKeyKind::Derived
                        || old
                            .style
                            .selector_id
                            .as_ref()
                            .zip(next.style.selector_id.as_ref())
                            .is_none_or(|(old, next)| old == next))
            };
            let previous = if let Some(by_identity) = &by_identity {
                by_identity
                    .get(&node.node.identity)
                    .copied()
                    .filter(|&id| find_node(id).is_some_and(matches))
            } else {
                siblings
                    .iter()
                    .copied()
                    .find(|&id| find_node(id).is_some_and(matches))
            };
            let mut path = parent_path.clone();
            path.push(index);
            Self {
                node,
                previous,
                program,
                path,
            }
        })
    }

    pub fn tag(&self) -> &str {
        &self.node.node.tag
    }

    pub fn key(&self) -> Option<&str> {
        self.node.public_key.as_deref()
    }

    pub fn is_part(&self, part: &str) -> bool {
        self.node.node.style.part.as_deref() == Some(part)
    }

    /// Authored parts in presentation order, stopping at nested controller and host boundaries.
    pub fn owned_parts<'b>(
        &'b self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
    ) -> impl Iterator<Item = Self> + 'b {
        let mut pending: SmallVec<[_; 8]> = self.children(tree, mount).rev().collect();
        std::iter::from_fn(move || {
            while let Some(part) = pending.pop() {
                if part.tag() != "host_slot"
                    && !part
                        .program
                        .custom_tag(part.tag())
                        .is_some_and(|tag| tag.is_part_boundary())
                {
                    pending.extend(part.children(tree, mount).rev());
                }
                if part.node.node.style.part.is_some() {
                    return Some(part);
                }
            }
            None
        })
    }

    pub(super) fn children(
        &self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
    ) -> impl DoubleEndedIterator<Item = Self> + 'a {
        Self::siblings(
            tree,
            mount,
            self.program,
            &self.node.children,
            self.previous,
            &self.path,
        )
    }

    pub fn span(&self) -> Span {
        self.node.node.span
    }

    pub fn previous(&self) -> Option<NodeId> {
        self.previous
    }

    pub fn anchor(&self) -> ControllerAnchor {
        self.node
            .publication_anchor
            .get_or_init(Default::default)
            .clone()
    }

    pub fn is_host_container(&self) -> bool {
        self.node.node.host_container
    }

    pub fn resolve_entry_template(&self, name: &str) -> Option<&str> {
        resolve_row_template(self.program, &self.node.node, name)
    }

    pub fn row_themes(&self, mount: &MountedBlueprint, module: &CompiledModule) -> ThemeStack {
        mount.row_themes_for_scope(&self.node.node.style.theme, module)
    }

    /// Returns the nearest scroll viewport and its candidate height on the path to a part.
    pub fn vertical_scroll_viewport(
        &self,
        part: &Self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
        store: &mut DataStore,
    ) -> Option<(Option<NodeId>, fret_core::layout::Length)> {
        let path = part.path.strip_prefix(self.path.as_slice())?;
        let mut current = Self {
            node: self.node,
            previous: self.previous,
            program: self.program,
            path: self.path.clone(),
        };
        let mut viewport = None;
        for index in path.iter().copied().map(Some).chain([None]) {
            let mut style = NodeStyle::default();
            style.overflow_y = style::default_overflow(self.program, current.tag())
                .map(|[_, vertical]| vertical)
                .unwrap_or_default();
            for (_, Property(key, value, _)) in current.node.node.properties() {
                if matches!(key.as_str(), "overflow" | "overflow-y" | "height") {
                    let value = value.evaluate(store, current.node.node.max_string_bytes);
                    style::apply_node_style_property(&mut style, key, &value);
                }
            }
            if style.overflow_y == fret_core::layout::Overflow::Scroll {
                viewport = Some((current.previous, style.height));
            }
            if let Some(index) = index {
                current = Self::siblings(
                    tree,
                    mount,
                    self.program,
                    &current.node.children,
                    current.previous,
                    &current.path,
                )
                .nth(index)?;
            }
        }
        viewport
    }

    pub fn has_output(&self, name: &str) -> bool {
        self.node
            .node
            .controller_outputs
            .iter()
            .any(|(key, _)| key == name)
    }

    pub fn write_binding(&self, name: &str) -> Option<fret_core::WriteBinding> {
        self.node
            .node
            .writes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, write)| *write)
    }

    pub fn read_binding(&self, name: &str) -> Option<&BindingExpr> {
        match self
            .node
            .node
            .properties()
            .rfind(|(_, Property(key, ..))| key == name)?
            .1
        {
            Property(_, PropertyValue::Bound(binding), _) => Some(binding),
            _ => None,
        }
    }

    pub fn evaluated_properties(&self, store: &mut DataStore) -> SmallVec<[(&str, UiValue); 16]> {
        self.node
            .node
            .properties()
            .map(|(_, Property(key, value, _))| {
                (
                    key.as_str(),
                    value.evaluate(store, self.node.node.max_string_bytes),
                )
            })
            .collect()
    }

    pub fn property(&self, store: &mut DataStore, name: &str) -> Option<UiValue> {
        let (_, Property(_, value, _)) = self
            .node
            .node
            .properties()
            .rfind(|(_, Property(key, ..))| key == name)?;
        Some(value.evaluate(store, self.node.node.max_string_bytes))
    }
}

#[doc(hidden)]
#[derive(Debug)]
pub struct ControllerProjections<'a> {
    pub(super) node: &'a Desired,
    pub(super) outputs: &'a mut SmallVec<[(PathId, UiValue); 4]>,
    pub(super) overrides: &'a mut FxHashMap<SmallVec<[usize; 8]>, bool>,
    pub(super) path: &'a [usize],
}

impl ControllerProjections<'_> {
    pub fn value(&mut self, name: &str, value: UiValue) {
        if let Some((_, path)) = self
            .node
            .node
            .controller_outputs
            .iter()
            .find(|(key, _)| key == name)
        {
            self.outputs.push((*path, value));
        }
    }

    pub fn children_mounted(&mut self, mounted: bool) {
        self.overrides
            .insert(SmallVec::from_slice(self.path), !mounted);
    }

    /// Releases a previous owner's override unless the current owner staged a decision.
    pub fn children_mounted_if_unset(&mut self, mounted: bool) {
        self.overrides
            .entry(SmallVec::from_slice(self.path))
            .or_insert(!mounted);
    }

    pub fn children_mounted_for(&mut self, candidate: &ControllerCandidate<'_>, mounted: bool) {
        self.overrides.insert(candidate.path.clone(), !mounted);
    }
}
