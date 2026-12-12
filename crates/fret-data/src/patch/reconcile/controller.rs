use super::*;
#[cfg(feature = "source")]
use crate::runtime::mount::BundleCandidate;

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

    #[cfg(feature = "source")]
    fn retained_output(
        &self,
        _mount: &MountedBlueprint,
        _node: NodeId,
        _name: &str,
    ) -> Option<UiValue> {
        None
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
pub struct ResidentMountCandidate<'a> {
    pub(super) mount: &'a MountedBlueprint,
    pub(super) program: &'a Arc<CompiledModule>,
    pub(super) candidate: Option<(&'a [Desired], RetainedCandidatePaths)>,
    #[cfg(feature = "source")]
    pub(super) bundle: Option<BundleCandidate<'a>>,
    pub(super) reloading: bool,
}

impl std::fmt::Debug for ResidentMountCandidate<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentMountCandidate")
            .field("root", &self.mount.root())
            .field("reloading", &self.reloading)
            .finish_non_exhaustive()
    }
}

impl ResidentMountCandidate<'_> {
    pub fn reloading(&self) -> bool {
        self.reloading
    }

    pub fn has_tree(&self) -> bool {
        #[cfg(feature = "source")]
        if self.bundle.is_some_and(BundleCandidate::is_rebuilt) {
            return true;
        }
        self.candidate.is_some()
    }

    pub fn program(&self) -> &Arc<CompiledModule> {
        self.program
    }

    pub fn retains(&self, node: NodeId) -> bool {
        #[cfg(feature = "source")]
        if let Some(bundle) = self.bundle {
            return bundle.staged(node).is_some();
        }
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

    pub fn property(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        id: NodeId,
        name: &str,
    ) -> Option<UiValue> {
        #[cfg(feature = "source")]
        if let Some(bundle) = self.bundle_view(tree) {
            return bundle.property(store, bundle.staged(id)?, name);
        }
        #[cfg(not(feature = "source"))]
        let _ = tree;
        let node = self.node(id)?;
        let (_, Property(_, value, _)) = node.properties().rfind(|(_, prop)| prop.0 == name)?;
        Some(value.evaluate(store, node.max_string_bytes))
    }

    pub fn resolve_entry_template(&self, id: NodeId, name: &str) -> Option<&str> {
        #[cfg(feature = "source")]
        if let Some(bundle) = self.bundle {
            return resolve_bundle_row_template(
                self.program,
                bundle.mount(),
                bundle.staged(id)?,
                name,
            );
        }
        #[cfg(feature = "source")]
        if self.mount.mounted_bundle.is_some() {
            return self.mount.resolve_entry_template(id, name);
        }
        resolve_row_template(self.program, self.node(id)?, name)
    }

    pub fn row_themes(&self, id: NodeId, module: &CompiledModule) -> ThemeStack {
        #[cfg(feature = "source")]
        if let Some(bundle) = self.bundle {
            return bundle
                .staged(id)
                .map_or_else(ThemeStack::new, |id| bundle.mount().row_theme_names(id));
        }
        #[cfg(feature = "source")]
        if self.mount.mounted_bundle.is_some() {
            return self.mount.row_theme_overrides(id, module);
        }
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
        #[cfg(feature = "source")]
        if let Some(bundle) = self.bundle_view(tree) {
            pending.extend(ControllerCandidate::bundle_roots(bundle, Some(self.program)).rev());
        }
        std::iter::from_fn(move || {
            while let Some(node) = pending.pop() {
                let mounted = node.desired().is_none_or(|desired| {
                    desired.controller_children_mounted.unwrap_or_else(|| {
                        node.previous
                            .is_none_or(|id| !self.mount.dormant_children.contains(&id))
                    })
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

    #[cfg(feature = "source")]
    fn bundle_view<'a>(&'a self, tree: &'a UiTree) -> Option<BundleCandidate<'a>> {
        self.bundle.or_else(|| {
            self.mount
                .mounted_bundle
                .as_ref()
                .map(|bundle| BundleCandidate::retained(bundle, tree))
        })
    }

    /// Resolves the retained root and the candidate's direction declarations before
    /// admitting a nested mount.
    pub fn effective_rtl(
        &self,
        tree: &UiTree,
        store: &mut DataStore,
        node: &ControllerCandidate<'_>,
    ) -> bool {
        #[cfg(feature = "source")]
        if let CandidateSite::Bundle(bundle, id) = node.site {
            return bundle.tree().resolved_layout_direction(id).is_rtl();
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
                if let Some(Property(_, direction, _)) = node
                    .props
                    .iter()
                    .rfind(|Property(name, ..)| name == "direction")
                {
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
    resolve_scoped_row_template(program, span.file_id, name)
}

fn resolve_scoped_row_template<'a>(
    program: &'a CompiledModule,
    file: u32,
    name: &str,
) -> Option<&'a str> {
    program.scoped_entry_template_name(file, name).or_else(|| {
        (file != 0 && name.contains("::"))
            .then(|| program.scoped_entry_template_name(0, name))
            .flatten()
    })
}

#[cfg(feature = "source")]
pub(super) fn resolve_bundle_row_template<'a>(
    program: &'a CompiledModule,
    bundle: &crate::runtime::MountedBundle,
    id: NodeId,
    name: &str,
) -> Option<&'a str> {
    let file = bundle_source_span(program, bundle, id)
        .unwrap_or_default()
        .file_id;
    if let Some(compilation) = program.source.compilation.as_deref() {
        let root_file = compilation.standalone_file.unwrap_or(0);
        let key = SmolStr::new(name);
        if let Some(entry) = compilation.row_templates.get(&(file, key.clone())) {
            return Some(entry.as_str());
        }
        if file != root_file
            && name.contains("::")
            && let Some(entry) = compilation.row_templates.get(&(root_file, key))
        {
            return Some(entry.as_str());
        }
        if file == root_file {
            return program.entry_template_name(name);
        }
        return None;
    }
    resolve_scoped_row_template(program, file, name)
}

#[cfg(feature = "source")]
fn bundle_source_span(
    program: &CompiledModule,
    bundle: &crate::runtime::MountedBundle,
    id: NodeId,
) -> Option<Span> {
    program
        .source
        .compilation
        .as_ref()?
        .node_sources
        .get(bundle.node_source_key(id)?)
}

#[doc(hidden)]
pub struct ControllerCandidate<'a> {
    pub(super) site: CandidateSite<'a>,
    pub(super) previous: Option<NodeId>,
    program: Option<&'a CompiledModule>,
    pub(super) path: SmallVec<[usize; 8]>,
}

impl std::fmt::Debug for ControllerCandidate<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControllerCandidate")
            .field("tag", &self.tag())
            .field("previous", &self.previous)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
pub(super) enum CandidateSite<'a> {
    Desired(&'a Desired),
    #[cfg(feature = "source")]
    Bundle(BundleCandidate<'a>, NodeId),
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
    ) -> impl DoubleEndedIterator<Item = Self> + 'a + use<'a> {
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
                            .handle
                            .as_ref()
                            .zip(next.style.handle.as_ref())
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
                site: CandidateSite::Desired(node),
                previous,
                program: Some(program),
                path,
            }
        })
    }

    pub(super) fn desired(&self) -> Option<&'a Desired> {
        match self.site {
            CandidateSite::Desired(node) => Some(node),
            #[cfg(feature = "source")]
            CandidateSite::Bundle(..) => None,
        }
    }

    #[cfg(feature = "source")]
    pub(super) fn bundle_roots(
        bundle: BundleCandidate<'a>,
        program: Option<&'a CompiledModule>,
    ) -> impl DoubleEndedIterator<Item = Self> + 'a {
        Self::bundle_children(bundle, program, bundle.mount().root())
    }

    #[cfg(feature = "source")]
    fn bundle_children(
        bundle: BundleCandidate<'a>,
        program: Option<&'a CompiledModule>,
        parent: NodeId,
    ) -> impl DoubleEndedIterator<Item = Self> + 'a {
        bundle
            .tree()
            .children(parent)
            .iter()
            .filter(move |&&id| bundle.mount().is_live_node(id))
            .map(move |&id| Self {
                site: CandidateSite::Bundle(bundle, id),
                previous: bundle.previous(id),
                program,
                path: SmallVec::new(),
            })
    }

    pub fn tag(&self) -> &str {
        match self.site {
            CandidateSite::Desired(node) => &node.node.tag,
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => bundle.mount().tag(id).expect("staged node"),
        }
    }

    pub fn key(&self) -> Option<&str> {
        match self.site {
            CandidateSite::Desired(node) => node.public_key.as_deref(),
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => bundle.tree().key(id),
        }
    }

    pub fn is_part(&self, part: &str) -> bool {
        self.part() == Some(part)
    }

    fn part(&self) -> Option<&str> {
        match self.site {
            CandidateSite::Desired(node) => node.node.style.part.as_deref(),
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => bundle.mount().part(id),
        }
    }

    /// Authored parts in presentation order, stopping at nested controller and host boundaries.
    pub fn owned_parts<'b>(
        &'b self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
    ) -> impl Iterator<Item = Self> + 'b {
        self.parts(Some((tree, mount)))
    }

    #[cfg(feature = "source")]
    #[doc(hidden)]
    pub fn bundle_parts(&self) -> impl Iterator<Item = Self> + '_ {
        self.parts(None)
    }

    fn parts(
        &self,
        source: Option<(&'a UiTree, &'a MountedBlueprint)>,
    ) -> impl Iterator<Item = Self> + '_ {
        let mut pending: SmallVec<[_; 8]> = self.children_in(source).rev().collect();
        std::iter::from_fn(move || {
            while let Some(part) = pending.pop() {
                if part.tag() != "host_slot" && !part.is_part_boundary() {
                    pending.extend(part.children_in(source).rev());
                }
                if part.part().is_some() {
                    return Some(part);
                }
            }
            None
        })
    }

    fn is_part_boundary(&self) -> bool {
        #[cfg(feature = "source")]
        if let CandidateSite::Bundle(bundle, _) = self.site {
            return bundle
                .mount()
                .registered_tags()
                .iter()
                .any(|tag| tag.tag == self.tag() && tag.is_part_boundary());
        }
        self.source_program()
            .custom_tag(self.tag())
            .is_some_and(|tag| tag.is_part_boundary())
    }

    pub(super) fn source_program(&self) -> &'a CompiledModule {
        self.program.expect("source candidate program")
    }

    pub(super) fn children(
        &self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
    ) -> impl DoubleEndedIterator<Item = Self> + 'a + use<'a> {
        self.children_in(Some((tree, mount)))
    }

    fn children_in(
        &self,
        source: Option<(&'a UiTree, &'a MountedBlueprint)>,
    ) -> impl DoubleEndedIterator<Item = Self> + 'a + use<'a> {
        let desired = self
            .desired()
            .zip(source)
            .map(|(node, (tree, mount))| {
                Self::siblings(
                    tree,
                    mount,
                    self.source_program(),
                    &node.children,
                    self.previous,
                    &self.path,
                )
            })
            .into_iter()
            .flatten();
        #[cfg(feature = "source")]
        let desired = desired.chain(
            match self.site {
                CandidateSite::Bundle(bundle, id) => {
                    Some(Self::bundle_children(bundle, self.program, id))
                }
                CandidateSite::Desired(_) => None,
            }
            .into_iter()
            .flatten(),
        );
        desired
    }

    pub fn span(&self) -> Span {
        match self.site {
            CandidateSite::Desired(node) => node.node.span,
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => self
                .program
                .and_then(|program| bundle_source_span(program, bundle.mount(), id))
                .unwrap_or_default(),
        }
    }

    pub fn previous(&self) -> Option<NodeId> {
        self.previous
    }

    pub fn anchor(&self) -> ControllerAnchor {
        match self.site {
            CandidateSite::Desired(node) => node
                .publication_anchor
                .get_or_init(Default::default)
                .clone(),
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => ControllerAnchor(bundle.anchor(id)),
        }
    }

    pub fn is_host_container(&self) -> bool {
        match self.site {
            CandidateSite::Desired(node) => node.node.host_container,
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => bundle.mount().is_host_container(id),
        }
    }

    pub fn resolve_entry_template(&self, name: &str) -> Option<&str> {
        match self.site {
            CandidateSite::Desired(node) => {
                resolve_row_template(self.source_program(), &node.node, name)
            }
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => {
                resolve_bundle_row_template(self.program?, bundle.mount(), id, name)
            }
        }
    }

    pub fn row_themes(&self, mount: &MountedBlueprint, module: &CompiledModule) -> ThemeStack {
        match self.site {
            CandidateSite::Desired(node) => {
                mount.row_themes_for_scope(&node.node.style.theme, module)
            }
            #[cfg(feature = "source")]
            CandidateSite::Bundle(bundle, id) => bundle.mount().row_theme_names(id),
        }
    }

    /// Returns the nearest scroll viewport and its candidate height on the path to a part.
    pub fn vertical_scroll_viewport(
        &self,
        part: &Self,
        tree: &'a UiTree,
        mount: &'a MountedBlueprint,
        store: &mut DataStore,
    ) -> Option<(Option<NodeId>, Option<fret_core::layout::AxisSizing>)> {
        #[cfg(feature = "source")]
        if let CandidateSite::Bundle(bundle, root) = self.site {
            let CandidateSite::Bundle(_, part) = part.site else {
                return None;
            };
            return std::iter::successors(Some(part), |&id| {
                (id != root).then(|| bundle.tree().parent(id)).flatten()
            })
            .find_map(|id| {
                let style = bundle.tree().style(id)?;
                (style.overflow_y == fret_core::layout::Overflow::Scroll)
                    .then_some((bundle.previous(id), style.h))
            });
        }
        let path = part.path.strip_prefix(self.path.as_slice())?;
        let mut current = Self {
            site: self.site,
            previous: self.previous,
            program: self.program,
            path: self.path.clone(),
        };
        let mut viewport = None;
        for index in path.iter().copied().map(Some).chain([None]) {
            let desired = current.desired()?;
            let mut style = NodeStyle::default();
            style.overflow_y = style::default_overflow(self.source_program(), current.tag())
                .map(|[_, vertical]| vertical)
                .unwrap_or_default();
            for (_, Property(key, value, _)) in desired.node.properties() {
                if matches!(key.as_str(), "overflow" | "overflow-y" | "height" | "h") {
                    let value = value.evaluate(store, desired.node.max_string_bytes);
                    style::apply_node_style_property(&mut style, key, &value);
                }
            }
            if style.overflow_y == fret_core::layout::Overflow::Scroll {
                viewport = Some((
                    current.previous,
                    style.h.or_else(|| {
                        (style.height != fret_core::layout::Length::Auto)
                            .then_some(fret_core::layout::AxisSizing::Fixed(style.height))
                    }),
                ));
            }
            if let Some(index) = index {
                current = Self::siblings(
                    tree,
                    mount,
                    self.source_program(),
                    &desired.children,
                    current.previous,
                    &current.path,
                )
                .nth(index)?;
            }
        }
        viewport
    }

    pub fn has_output(&self, name: &str) -> bool {
        self.desired().is_some_and(|node| {
            node.node
                .controller_outputs
                .iter()
                .any(|(key, _)| key == name)
        })
    }

    pub fn write_binding(&self, name: &str) -> Option<fret_core::WriteBinding> {
        #[cfg(feature = "source")]
        if let CandidateSite::Bundle(bundle, id) = self.site {
            return bundle.mount().node_write_binding(id, name);
        }
        self.desired()?
            .node
            .writes
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, write)| *write)
    }

    pub fn read_binding(&self, name: &str) -> Option<&BindingExpr> {
        match self
            .desired()?
            .node
            .properties()
            .rfind(|(_, Property(key, ..))| key == name)?
            .1
        {
            Property(_, PropertyValue::Bound(binding), _) => Some(binding),
            _ => None,
        }
    }

    pub fn property_is_bound(&self, name: &str) -> bool {
        #[cfg(feature = "source")]
        if let CandidateSite::Bundle(bundle, id) = self.site {
            return bundle.mount().property_is_bound(id, name);
        }
        self.read_binding(name).is_some()
    }

    pub fn evaluated_properties(&self, store: &mut DataStore) -> SmallVec<[(&str, UiValue); 16]> {
        let Some(node) = self.desired() else {
            return SmallVec::new();
        };
        node.node
            .properties()
            .map(|(_, Property(key, value, _))| {
                (
                    key.as_str(),
                    value.evaluate(store, node.node.max_string_bytes),
                )
            })
            .collect()
    }

    pub fn property(&self, store: &mut DataStore, name: &str) -> Option<UiValue> {
        #[cfg(feature = "source")]
        if let CandidateSite::Bundle(bundle, id) = self.site {
            return bundle.property(store, id, name);
        }
        let node = &self.desired()?.node;
        let (_, Property(_, value, _)) = node
            .properties()
            .rfind(|(_, Property(key, ..))| key == name)?;
        Some(value.evaluate(store, node.max_string_bytes))
    }
}

#[doc(hidden)]
pub struct ControllerProjections<'a> {
    pub(super) site: CandidateSite<'a>,
    pub(super) outputs: &'a mut SmallVec<[(PathId, UiValue); 4]>,
    pub(super) overrides: &'a mut FxHashMap<SmallVec<[usize; 8]>, bool>,
    pub(super) path: &'a [usize],
    #[cfg(feature = "source")]
    pub(super) bundle_overrides: &'a mut FxHashMap<u64, bool>,
}

impl std::fmt::Debug for ControllerProjections<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControllerProjections")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ControllerProjections<'_> {
    pub fn value(&mut self, name: &str, value: UiValue) {
        if let CandidateSite::Desired(node) = self.site
            && let Some((_, path)) = node
                .node
                .controller_outputs
                .iter()
                .find(|(key, _)| key == name)
        {
            self.outputs.push((*path, value));
        }
    }

    pub fn children_mounted(&mut self, mounted: bool) {
        self.set_children_mounted(self.site, self.path, mounted, false);
    }

    /// Releases a previous owner's override unless the current owner staged a decision.
    pub fn children_mounted_if_unset(&mut self, mounted: bool) {
        self.set_children_mounted(self.site, self.path, mounted, true);
    }

    pub fn children_mounted_for(&mut self, candidate: &ControllerCandidate<'_>, mounted: bool) {
        self.set_children_mounted(candidate.site, &candidate.path, mounted, false);
    }

    fn set_children_mounted(
        &mut self,
        site: CandidateSite<'_>,
        path: &[usize],
        mounted: bool,
        if_unset: bool,
    ) {
        #[cfg(feature = "source")]
        if let CandidateSite::Bundle(bundle, id) = site {
            let Some(identity) = bundle.identity(id) else {
                return;
            };
            let entry = self.bundle_overrides.entry(identity);
            if if_unset {
                entry.or_insert(!mounted);
            } else {
                entry.insert_entry(!mounted);
            }
            return;
        }
        #[cfg(not(feature = "source"))]
        let _ = site;
        let entry = self.overrides.entry(SmallVec::from_slice(path));
        if if_unset {
            entry.or_insert(!mounted);
        } else {
            entry.insert_entry(!mounted);
        }
    }
}

#[cfg(feature = "source")]
impl crate::runtime::mount::PreparedReload {
    pub(crate) fn prepare_controllers(
        &self,
        current: &crate::runtime::MountedBundle,
        program: Option<&CompiledModule>,
        mut prepare: impl FnMut(ControllerCandidate<'_>, &mut ControllerProjections<'_>),
    ) -> Option<FxHashSet<u64>> {
        let mut overrides = FxHashMap::default();
        let mut pending: SmallVec<[_; 16]> =
            ControllerCandidate::bundle_roots(self.controller_view(current), program)
                .rev()
                .collect();
        while let Some(candidate) = pending.pop() {
            pending.extend(candidate.children_in(None).rev());
            let site = candidate.site;
            prepare(
                candidate,
                &mut ControllerProjections {
                    site,
                    path: &[],
                    outputs: &mut SmallVec::new(),
                    overrides: &mut FxHashMap::default(),
                    bundle_overrides: &mut overrides,
                },
            );
        }
        self.next_dormancy(overrides)
    }
}
