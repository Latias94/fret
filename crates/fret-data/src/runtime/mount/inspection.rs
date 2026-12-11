use std::collections::BTreeSet;

use fret_core::{NodeId, PathId, PseudoState, UiTree};
use fret_loader::{
    OP_IS_PROVIDED, OP_LOAD_CONTAINER, OP_LOAD_CONTEXT, OP_LOAD_EXTERN, OP_LOAD_I18N,
    OP_LOAD_PARAM, OP_LOAD_PSEUDO_STATE, OP_LOAD_STATE, OP_LOAD_TOKEN, TAINT_PUBLIC,
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    BundleError, DataStore, LiveBinding, MountedBundle, UiValue, WriteTarget, ports, rom, style,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StyleOrigin {
    Skin,
    Inline,
    Caller,
    Mod,
}

impl StyleOrigin {
    fn name(self) -> &'static str {
        match self {
            Self::Skin => "skin",
            Self::Inline => "inline",
            Self::Caller => "caller",
            Self::Mod => "mod",
        }
    }
}

#[derive(PartialEq)]
pub(super) struct PropertySample {
    pub(super) key: SmolStr,
    pub(super) name: SmolStr,
    pub(super) origin: StyleOrigin,
    pub(super) published: PublishedValue,
}

#[derive(PartialEq)]
pub(super) struct PublishedValue {
    pub(super) value: Option<UiValue>,
    pub(super) reads: PropertyReads,
    pub(super) known: bool,
}

pub(super) struct ControlProperty {
    pub(super) key: SmolStr,
    pub(super) active: bool,
    pub(super) previous: Option<Option<UiValue>>,
    pub(super) published: PublishedValue,
}

pub(super) type PropertyReads = SmallVec<[(Option<usize>, u32); 4]>;

pub(super) struct Origins {
    pub(super) targets: SmallVec<[WriteTarget; 4]>,
    pub(super) native_outputs: SmallVec<[ports::PortSlot; 4]>,
    pub(super) virtual_rows: SmallVec<[usize; 4]>,
    known: bool,
}

impl PublishedValue {
    fn public<'a>(
        &'a self,
        store: &DataStore,
        known: bool,
        paths: &[PathId],
    ) -> Option<&'a UiValue> {
        self.value.as_ref().filter(|_| {
            self.known
                && known
                && paths
                    .iter()
                    .all(|&path| !store.is_diagnostic_redacted(path))
        })
    }
}

impl MountedBundle {
    #[cfg(feature = "source")]
    #[doc(hidden)]
    pub fn visit_pending_control_bindings(
        &self,
        store: &DataStore,
        include: impl FnMut(NodeId, &str) -> bool,
        visit: impl FnMut(NodeId),
    ) {
        if let Some(dirty) = &self.invalidation {
            dirty.pending_controls(store, include, visit);
        }
    }

    #[cfg(feature = "source")]
    pub(super) fn control_binding_readers(
        &self,
    ) -> rustc_hash::FxHashMap<PathId, Vec<(NodeId, SmolStr)>> {
        let mut readers = rustc_hash::FxHashMap::<_, Vec<_>>::default();
        for node in &self.nodes {
            if !(node.host_container && node.host_slot.is_none() || node.part_name.is_some()) {
                continue;
            }
            let mut register = |key: SmolStr, reads: PropertyReads| {
                for path in self.property_reads(&reads).1 {
                    readers
                        .entry(path)
                        .or_default()
                        .push((node.node, key.clone()));
                }
            };
            for prop in &node.props {
                if prop.directive.is_some() {
                    continue;
                }
                let Some(name) = self.bundle.string(prop.binding.name) else {
                    continue;
                };
                let mut reads: PropertyReads = node
                    .gates
                    .iter()
                    .chain(&prop.guards)
                    .map(|guard| (Some(guard.instance), guard.dag))
                    .collect();
                reads.push((Some(prop.instance), prop.binding.dag));
                register(style::property_key(&node.tag, name), reads);
            }
            for property in self
                .control_properties
                .get(&node.node)
                .into_iter()
                .flatten()
            {
                register(property.key.clone(), property.published.reads.clone());
            }
        }
        for properties in readers.values_mut() {
            properties.sort_unstable();
            properties.dedup();
        }
        readers
    }

    #[cfg(feature = "source")]
    pub(crate) fn property_is_bound(&self, id: NodeId, name: &str) -> bool {
        self.node_index(id).is_some_and(|index| {
            let node = &self.nodes[index];
            node.props
                .iter()
                .rev()
                .find(|prop| {
                    self.bundle.string(prop.binding.name).is_some_and(|key| {
                        style::property_matches(&node.tag, key, name)
                            || style::property_matches(&node.tag, name, key)
                    })
                })
                .is_some_and(|prop| super::rom::literal(&self.bundle, prop.binding.dag).is_none())
        })
    }
    #[cfg(feature = "source")]
    pub(crate) fn virtual_row(
        &self,
        tree: &UiTree,
        node: NodeId,
    ) -> Option<(&str, u64, &crate::patch::VirtualItemKey)> {
        let index = self.live_node_index(node)?;
        let parent = self.nodes[index]
            .parent
            .map_or(self.root, |index| self.nodes[index].node);
        (self.tree == tree.id() && tree.parent(node) == Some(parent)).then_some(())?;
        let row = self.virtual_row_roots.get(&index)?;
        Some((&row.adapter, row.generation, &row.key))
    }

    #[cfg(feature = "source")]
    pub(crate) fn virtual_viewport_snapshot(
        &self,
        node: NodeId,
    ) -> Option<&super::VirtualAdapterSnapshot> {
        let index = self.live_node_index(node)?;
        let mut adapters = self.virtual_budgets.get(&index)?.keys();
        let adapter = adapters.next()?;
        if adapters.next().is_some() {
            return None;
        }
        self.virtual_adapters.get(adapter)
    }

    #[cfg(feature = "source")]
    pub(crate) fn authored_row_key(&self, store: &DataStore, node: NodeId) -> Option<u64> {
        let mut instance = self
            .nodes
            .iter()
            .find(|retained| retained.node == node)?
            .instance;
        loop {
            let frame = self.instances.get(instance)?;
            if let Some(inputs) = &frame.loop_inputs {
                let (dag, key) = inputs.row_key?;
                let (known, paths) =
                    self.property_reads(&smallvec::smallvec![(Some(instance), dag)]);
                return (known
                    && paths
                        .iter()
                        .all(|&path| !store.is_diagnostic_redacted(path)))
                .then_some(key);
            }
            instance = frame.caller?.0;
        }
    }

    /// Captures active declarations for one inspected occupant, including on untracked mounts.
    pub fn inspect_style(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        node: Option<NodeId>,
    ) -> Result<(), BundleError> {
        self.check_owner(tree, store)?;
        let occupant = node
            .filter(|&id| self.tag(id).is_some())
            .and_then(|id| tree.occupant_id(id));
        if self.inspected_node == occupant {
            return Ok(());
        }
        let previous = std::mem::replace(&mut self.inspected_node, occupant);
        if !self.capture_properties
            && let Some(previous) = previous
        {
            self.properties.remove(&previous.node);
        }
        if let Some(occupant) = occupant {
            self.capture_inspected_node(tree, store, occupant.node)?;
        }
        Ok(())
    }

    /// Returns the last published public value for a property on a tracked node or host control.
    pub fn active_property(&self, store: &DataStore, id: NodeId, name: &str) -> Option<&UiValue> {
        if self.store != store.id() {
            return None;
        }
        let published = self.active_sample(id, name)?;
        let (known, paths) = self.property_reads(&published.reads);
        published.public(store, known, &paths)
    }

    pub(super) fn candidate_property(
        &self,
        previous: Option<&Self>,
        store: &DataStore,
        id: NodeId,
        name: &str,
    ) -> Option<&UiValue> {
        let published = self.active_sample(id, name)?;
        let origins = self.walk_property_reads(&mut published.reads.clone());
        let public = origins.known
            && origins.targets.into_iter().all(|target| {
                let path = match target {
                    WriteTarget::Extern(path) => Some(path),
                    _ => previous.and_then(|previous| {
                        super::reload::prior_diagnostic_path(self, previous, target)
                    }),
                };
                path.is_none_or(|path| !store.is_diagnostic_redacted(path))
            });
        published.public(store, public, &[])
    }

    fn active_sample(&self, id: NodeId, name: &str) -> Option<&PublishedValue> {
        let tag = self.tag(id)?;
        self.properties
            .get(&id)
            .and_then(|samples| {
                samples
                    .iter()
                    .find(|sample| style::property_matches(tag, name, &sample.key))
            })
            .map(|sample| &sample.published)
            .or_else(|| {
                self.control_properties
                    .get(&id)?
                    .iter()
                    .find(|property| {
                        property.active && style::property_matches(tag, name, &property.key)
                    })
                    .map(|property| &property.published)
            })
    }

    /// Reports whether the mount has an active declaration even when its value is unavailable.
    pub fn has_active_property(&self, id: NodeId, name: &str) -> bool {
        let Some(tag) = self.tag(id) else {
            return false;
        };
        self.properties.get(&id).is_some_and(|samples| {
            samples
                .iter()
                .any(|sample| style::property_matches(tag, name, &sample.key))
        }) || self.control_properties.get(&id).is_some_and(|properties| {
            properties.iter().any(|property| {
                property.active && style::property_matches(tag, name, &property.key)
            })
        })
    }

    /// Returns the last evaluated property name, value, origin and reactive reads.
    /// Private or diagnostically redacted values are omitted.
    pub fn style_trace<'a>(
        &'a self,
        tree: &UiTree,
        store: &'a DataStore,
        node: NodeId,
    ) -> Option<impl Iterator<Item = (&'a str, Option<&'a UiValue>, &'static str, Vec<PathId>)>>
    {
        self.check_owner(tree, store).ok()?;
        tree.kind(node)?;
        self.tag(node)?;
        if tree.is_exiting_snapshot(node) {
            return None;
        }
        let samples = self
            .preview_properties
            .get(&node)
            .or_else(|| self.properties.get(&node))?;
        Some(samples.iter().map(|sample| {
            let (known, dependencies) = self.property_reads(&sample.published.reads);
            let value = sample.published.public(store, known, &dependencies);
            (
                sample.name.as_str(),
                value,
                sample.origin.name(),
                dependencies.into_vec(),
            )
        }))
    }

    fn property_reads(&self, reads: &PropertyReads) -> (bool, SmallVec<[PathId; 4]>) {
        let origins = self.walk_property_reads(&mut reads.clone());
        let mut known = origins.known;
        let mut paths: SmallVec<[_; 4]> = origins
            .targets
            .into_iter()
            .filter_map(|target| {
                let path = self.diagnostic_target_path(target);
                known &= path.is_some();
                path
            })
            .collect();
        paths.sort_unstable();
        paths.dedup();
        (known, paths)
    }

    pub(super) fn public_property_sample<'a>(
        &self,
        store: &DataStore,
        sample: &'a PropertySample,
    ) -> Option<&'a UiValue> {
        let (known, paths) = self.property_reads(&sample.published.reads);
        sample.published.public(store, known, &paths)
    }

    pub(super) fn walk_property_reads(&self, pending: &mut PropertyReads) -> Origins {
        let mut origins = Origins {
            targets: SmallVec::new(),
            native_outputs: SmallVec::new(),
            virtual_rows: SmallVec::new(),
            known: true,
        };
        let mut visited = SmallVec::<[_; 8]>::new();
        while let Some((instance, id)) = pending.pop() {
            if visited.contains(&(instance, id)) {
                continue;
            }
            visited.push((instance, id));
            let Some(dag) = self.bundle.dag(id) else {
                origins.known = false;
                continue;
            };
            origins.known &= dag.taint == TAINT_PUBLIC;
            for source in dag.sources() {
                let known =
                    self.trace_source(instance, source.opcode, source.a, pending, &mut origins);
                origins.known &= known;
            }
        }
        origins
    }

    pub(super) fn collect_structure_reads(
        &mut self,
        dags: impl IntoIterator<Item = (usize, u32)>,
    ) -> BTreeSet<WriteTarget> {
        let origins = self.walk_property_reads(
            &mut dags
                .into_iter()
                .map(|(instance, dag)| (Some(instance), dag))
                .collect(),
        );
        self.port_schedule.watch_native(origins.native_outputs);
        self.structural_virtual_rows.extend(origins.virtual_rows);
        origins.targets.into_iter().collect()
    }

    fn trace_source(
        &self,
        mut instance: Option<usize>,
        opcode: u8,
        slot: u16,
        pending: &mut PropertyReads,
        origins: &mut Origins,
    ) -> bool {
        match opcode {
            OP_LOAD_EXTERN => {
                let Some(path) = self.extern_path(slot) else {
                    return false;
                };
                origins.targets.push(WriteTarget::Extern(path));
                return true;
            }
            OP_LOAD_TOKEN | OP_LOAD_PSEUDO_STATE | OP_LOAD_CONTAINER | OP_LOAD_I18N
            | OP_IS_PROVIDED => return true,
            OP_LOAD_PARAM | OP_LOAD_STATE | OP_LOAD_CONTEXT => {}
            _ => return false,
        }
        while let Some(index) = instance {
            let Some(frame) = self.instances.get(index) else {
                return false;
            };
            if opcode == OP_LOAD_PARAM {
                if let Some(read) = self.port_schedule.read(index, slot) {
                    match &read.output {
                        ports::Output::Component(binding) => {
                            pending.push((Some(read.instance), binding.dag))
                        }
                        ports::Output::Native(output) => {
                            origins.native_outputs.push((index, slot));
                            origins
                                .targets
                                .extend(output.paths().map(WriteTarget::Extern));
                            pending.extend(
                                output
                                    .reads(self)
                                    .map(|(instance, dag)| (Some(instance), dag)),
                            );
                        }
                    }
                    pending.extend(
                        read.guards
                            .iter()
                            .map(|guard| (Some(guard.instance), guard.dag)),
                    );
                    return true;
                }
                if let Some(loop_inputs) = &frame.loop_inputs
                    && [loop_inputs.item, loop_inputs.index].contains(&Some(slot))
                {
                    if let Some(dag) = loop_inputs.source {
                        pending.push((Some(loop_inputs.parent), dag));
                    } else {
                        origins.virtual_rows.push(loop_inputs.frame);
                    }
                    return true;
                }
                if let Some(&(caller, _, binding)) =
                    frame.actuals.iter().find(|(_, key, _)| *key == slot)
                {
                    pending.push((Some(caller), binding.dag));
                    return true;
                }
                if let Some(channel) = frame.channels.get(&slot)
                    && let WriteTarget::Backing {
                        instance: backing,
                        slot,
                    } = channel.target
                {
                    origins.targets.push(channel.target);
                    let owner = &self.rom.owners[&self.instances[backing].owner];
                    let Some((_, _, Some(default), _)) =
                        super::build::parameters(&self.bundle, owner)
                            .ok()
                            .and_then(|parameters| {
                                parameters.into_iter().find(|&(key, ..)| key == slot)
                            })
                    else {
                        return false;
                    };
                    pending.push((Some(backing), default.dag));
                    return true;
                }
                if frame.host_parameters.contains(&slot) {
                    return true;
                }
            } else if let Some((origin, dag)) =
                frame
                    .live_bindings
                    .iter()
                    .find_map(|binding| match *binding {
                        LiveBinding::Value(binding)
                            if opcode == OP_LOAD_STATE && binding.slot == Some(slot) =>
                        {
                            Some((index, binding.dag))
                        }
                        LiveBinding::Context {
                            slot: key,
                            source,
                            binding,
                        } if opcode == OP_LOAD_CONTEXT && key == slot => {
                            Some((source, binding.dag))
                        }
                        _ => None,
                    })
            {
                pending.push((Some(origin), dag));
                return true;
            }
            if let Some(inputs) = &frame.loop_inputs {
                instance = Some(inputs.parent);
                continue;
            }
            if opcode == OP_LOAD_PARAM && self.absent_output(index, slot).is_some() {
                return true;
            }
            if opcode == OP_LOAD_STATE {
                let owner = &self.rom.owners[&frame.owner];
                if let Some(binding) = owner
                    .records
                    .iter()
                    .filter(|record| record.tag == rom::STATE)
                    .flat_map(|record| owner.refs(record))
                    .find(|binding| binding.slot == Some(slot))
                {
                    origins.targets.push(WriteTarget::State {
                        instance: frame.state_scope,
                        slot,
                    });
                    pending.push((Some(index), binding.dag));
                    return true;
                }
            }
            break;
        }
        if opcode == OP_LOAD_STATE {
            for owner in self.rom.globals.iter().map(|id| &self.rom.owners[id]) {
                let record = &owner.records[0];
                if record.tag != rom::EXTERN
                    && let Some(binding) = owner
                        .refs(record)
                        .find(|binding| binding.slot == Some(slot))
                {
                    if record.tag == rom::STATE {
                        // State targets fall back to the shared global slot.
                        origins.targets.push(WriteTarget::State {
                            instance: usize::MAX,
                            slot,
                        });
                    }
                    pending.push((None, binding.dag));
                    return true;
                }
            }
        }
        false
    }

    /// Forces presentation predicates for an authored node until cleared.
    pub fn force_pseudo(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        node: NodeId,
        mask: Option<PseudoState>,
    ) -> Result<bool, BundleError> {
        self.check_owner(tree, store)?;
        let Some(occupant) = tree
            .occupant_id(node)
            .filter(|_| self.tag(node).is_some() && !tree.is_exiting_snapshot(node))
        else {
            return Ok(false);
        };
        let next = mask
            .filter(|mask| !mask.is_empty())
            .map(|mask| (occupant, mask));
        let previous = self.pseudo_previews.remove(&node);
        self.pseudo_previews
            .extend(next.map(|preview| (node, preview)));
        if previous != next
            && let Err(error) = self.refresh_pseudo_preview(tree, store)
        {
            self.pseudo_previews.remove(&node);
            self.pseudo_previews
                .extend(previous.map(|preview| (node, preview)));
            return Err(error);
        }
        Ok(true)
    }

    pub(super) fn preview_pseudo(&self, tree: &UiTree, node: NodeId) -> PseudoState {
        self.pseudo_previews
            .get(&node)
            .filter(|(occupant, _)| occupant.is_live_in(tree))
            .map_or_else(PseudoState::empty, |(_, mask)| *mask)
    }
}

#[cfg(all(test, feature = "source"))]
mod tests {
    use fret_compiler::{CompileOptions, HostTypes, MemoryPackageFs, compile_package};
    use fret_core::{
        InputEvent, NodeId, NodeKind, PseudoState, UiTree,
        layout::{DisplayMode, LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        runtime::ModRuntimeState,
        text::TextLayoutCache,
    };
    use fret_loader::MountProfile;
    use fret_render::{DrawCmd, DrawList, MaterialId};

    use crate::{
        DataStore, PathPrivacy, UiValue,
        runtime::{BundleMaterialBinding, BundleMountOptions, FretBundle, ModArchive},
        schema::{UniformDescriptor, UniformType},
    };

    fn app_and_mod(source: &str, patch: &str) -> (FretBundle, ModArchive, HostTypes) {
        let mut fs = MemoryPackageFs::new();
        for (name, source) in [
            ("fret.toml", "[workspace]\nmembers = ['host', 'patch']\n"),
            (
                "host/fret.toml",
                "[package]\nname = 'inspection_app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[exports]\n'.' = 'src/main.fret'\n",
            ),
            ("host/src/main.fret", source),
            (
                "patch/fret.toml",
                "[package]\nname = 'inspection_patch'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'inspection_app'\ntarget_version = '>=1.0, <2.0'\n",
            ),
            ("patch/src/main.fret", patch),
        ] {
            fs.insert_text(name, source);
        }
        let app = compile_package(&fs, "host", None, &CompileOptions::default());
        let app_bytes = app.fretb.unwrap_or_else(|| panic!("{:?}", app.diagnostics));
        let bundle = FretBundle::from_fretb(&app_bytes, &MountProfile::default()).unwrap();
        let patch = compile_package(
            &fs,
            "patch",
            None,
            &CompileOptions {
                pack_mod: true,
                ..Default::default()
            },
        );
        let bytes = patch
            .fretpak
            .unwrap_or_else(|| panic!("{:?}", patch.diagnostics));
        (
            bundle,
            ModArchive::from_fretpak(&bytes, &MountProfile::default()).unwrap(),
            app.host_types,
        )
    }

    #[test]
    fn style_trace_follows_visual_projection_mods_and_runtime_redaction() {
        let (bundle, archive, _) = app_and_mod(
            r#"@fret(1)
extern readonly alpha: Number = "alpha"
extern readonly rows: List<Number> = "rows"
component Probe(inout level: Number = alpha) {
    out result: Number = level
    frame &backed(opacity: level)
}
skin Fade {
    opacity: 0.5
    when .hover { opacity: 0.625 }
}
export component App() {
    col &content {
        button &trigger(w: 60dp, h: 20dp)
        Probe &probe()
        frame &via_port(opacity: &probe.result)
        for item, index in rows key index {
            frame(opacity: item, z_index: index)
        }
        frame &sample(w: 60dp, h: 20dp, skin: Fade, border_color: with_alpha(#fff, ratio(alpha)))
            @visual_from(&trigger, .hover, .focus_visible) as export part sample: Skin<Paint> {
            when .focus_visible { opacity: alpha }
        }
    }
}"#,
            "@fret(1)\n@mod override App { part sample { when .hover { opacity: 0.875 } } }",
        );

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let alpha = store.path("alpha");
        let rows = store.path("rows");
        assert!(store.set(alpha, 0.75.into()));
        assert!(store.set(rows, UiValue::List([0.625.into()].into())));
        let paths: Vec<_> = (0..2)
            .map(|index| {
                let hash = bundle
                    .host_bus()
                    .unwrap()
                    .extern_slot(index)
                    .unwrap()
                    .key_hash;
                if hash == fret_loader::blake3_64(b"alpha") {
                    alpha
                } else {
                    rows
                }
            })
            .collect();
        let mut mount = bundle
            .mount(
                "App",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    package: Some("inspection_app"),
                    extern_paths: &paths,
                    ..Default::default()
                },
            )
            .unwrap();
        let sample = mount.named_node("sample").unwrap();
        let trigger = mount.named_node("trigger").unwrap();
        let opacity = |mount: &super::MountedBundle, tree: &UiTree, store: &DataStore| {
            mount
                .style_trace(tree, store, sample)
                .unwrap()
                .find(|(name, ..)| *name == "opacity")
                .map(|(_, value, origin, dependencies)| (value.cloned(), origin, dependencies))
                .unwrap()
        };

        assert!(mount.style_trace(&tree, &store, sample).is_none());
        mount
            .inspect_style(&mut tree, &store, Some(sample))
            .unwrap();
        assert_eq!(
            opacity(&mount, &tree, &store),
            (Some(0.5.into()), "skin", vec![])
        );
        let actual = tree.pseudo_state(trigger);
        assert!(
            mount
                .force_pseudo(&mut tree, &store, trigger, Some(PseudoState::HOVERED))
                .unwrap()
        );
        assert_eq!(tree.pseudo_state(trigger), actual);
        assert_eq!(tree.style(sample).unwrap().opacity, 0.625);
        let layer = mount
            .mount_mod(&archive, &mut tree, &mut store)
            .unwrap()
            .id
            .unwrap();
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            opacity(&mount, &tree, &store),
            (Some(0.875.into()), "mod", vec![])
        );
        assert!(
            mount
                .force_pseudo(&mut tree, &store, trigger, Some(PseudoState::FOCUS_VISIBLE))
                .unwrap()
        );
        assert_eq!(
            opacity(&mount, &tree, &store),
            (Some(UiValue::F64(0.75)), "inline", vec![alpha])
        );
        assert!(store.set_privacy(alpha, PathPrivacy::Secret));
        assert_eq!(tree.mod_runtime_state(layer), Some(ModRuntimeState::Active));
        assert_eq!(mount.active_property(&store, sample, "border_color"), None);
        assert_eq!(
            opacity(&mount, &tree, &store),
            (None, "inline", vec![alpha])
        );
        let backing = mount.named_node("probe").unwrap();
        let port = mount.named_node("via_port").unwrap();
        let row = tree.children(mount.named_node("content").unwrap())[3];
        for (id, property, path, expected) in [
            (backing, "opacity", alpha, UiValue::F64(0.75)),
            (port, "opacity", alpha, UiValue::F64(0.75)),
            (row, "opacity", rows, UiValue::F64(0.625)),
            (row, "z_index", rows, UiValue::I64(0)),
        ] {
            mount.inspect_style(&mut tree, &store, Some(id)).unwrap();
            assert!(
                store.set_privacy(path, PathPrivacy::Public)
                    || store.privacy(path) == Some(PathPrivacy::Public)
            );
            assert_eq!(mount.active_property(&store, id, property), Some(&expected));
            assert!(store.set_privacy(path, PathPrivacy::Secret));
            assert_eq!(mount.active_property(&store, id, property), None);
            let (_, value, _, reads) = mount
                .style_trace(&tree, &store, id)
                .unwrap()
                .find(|(name, ..)| *name == property)
                .unwrap();
            assert!(reads.contains(&path));
            assert_eq!(value, None);
        }
        assert!(
            mount
                .force_pseudo(&mut tree, &store, trigger, None)
                .unwrap()
        );
        assert_eq!(tree.style(sample).unwrap().opacity, 0.5);
        mount.inspect_style(&mut tree, &store, None).unwrap();
        assert!(mount.style_trace(&tree, &store, sample).is_none());
    }

    #[test]
    fn forced_visibility_and_mod_usage_do_not_change_live_input_or_quotas() {
        let (bundle, archive, _) = app_and_mod(
            r#"@fret(1)
export component Card() {
    frame &paint(w: 30dp, h: 20dp) as export part paint: Skin<Paint, Composite>
}
export component App() {
    col {
        text_input &edit(value: "original", w: 160dp, h: 32dp) {
            when .hover { display: .none }
        }
        Card &first()
        Card &second()
    }
}"#,
            r#"@fret(1)
@mod override Card {
    part paint { when .hover { backdrop_blur: 4dp; opacity: 0.75 } }
}"#,
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut mount = bundle
            .mount(
                "App",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    package: Some("inspection_app"),
                    ..Default::default()
                },
            )
            .unwrap();
        let layer = mount
            .mount_mod(&archive, &mut tree, &mut store)
            .unwrap()
            .id
            .unwrap();
        let [edit, first, second] =
            ["edit", "first", "second"].map(|name| mount.named_node(name).unwrap());
        mount.flush(&mut tree, &mut store).unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])));
        assert!(tree.set_focus_in(mount.root(), edit));
        assert!(
            tree.dispatch(
                mount.root(),
                InputEvent::TextCommit(" draft".into()),
                Default::default()
            )
            .consumed
        );
        let draft = tree.text_edit(edit).unwrap().draft().to_owned();
        for node in [edit, first, second] {
            assert!(
                mount
                    .force_pseudo(&mut tree, &store, node, Some(PseudoState::HOVERED))
                    .unwrap()
            );
        }
        assert_eq!(tree.style(edit).unwrap().display_mode, DisplayMode::Auto);
        assert_eq!(tree.style(first).unwrap().opacity, 0.75);
        assert_eq!(tree.mod_runtime_state(layer), Some(ModRuntimeState::Active));
        mount.flush(&mut tree, &mut store).unwrap();
        for node in [edit, first, second] {
            assert!(mount.force_pseudo(&mut tree, &store, node, None).unwrap());
        }
        assert!(tree.is_text_editing(edit));
        assert_eq!(tree.focused(), Some(edit));
        assert_eq!(tree.text_edit(edit).unwrap().draft(), draft);
        assert_eq!(tree.style(first).unwrap().opacity, 1.0);
        assert_eq!(tree.mod_runtime_state(layer), Some(ModRuntimeState::Active));
        assert!(tree.check_mod_frame_quotas().is_empty());
        for node in [first, second] {
            tree.set_pseudo_state(node, PseudoState::HOVERED, true);
        }
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.mod_runtime_state(layer),
            Some(ModRuntimeState::Quarantined)
        );
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            tree.mod_runtime_state(layer),
            Some(ModRuntimeState::RolledBack)
        );
    }

    fn material_binding(
        store: &mut DataStore,
        name: &str,
        id: MaterialId,
    ) -> BundleMaterialBinding {
        let path = store.path(name);
        assert!(store.set(path, 0.into()));
        let fields = [("right", 0), ("left", 4)].map(|(name, offset)| UniformDescriptor {
            name: name.into(),
            kind: UniformType::Float,
            offset,
            required: true,
            semantic: None,
            default: None,
        });
        let binding = BundleMaterialBinding::new(name, path, &fields).unwrap();
        let generation = store
            .material_registry_mut()
            .register(id, binding.layout().clone())
            .unwrap();
        assert!(store.set_registered_material(path, id, generation).unwrap());
        binding
    }

    fn material_draws(tree: &mut UiTree, root: NodeId) -> Vec<(MaterialId, [f32; 2])> {
        tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 100.0])));
        let mut draw = DrawList::new();
        extract_draw_list(
            tree,
            root,
            &mut TextLayoutCache::new(),
            &mut PaintCache::new(),
            1.0,
            &mut draw,
        );
        draw.commands()
            .iter()
            .filter_map(|command| {
                let DrawCmd::CustomMaterial {
                    material, payload, ..
                } = command
                else {
                    return None;
                };
                let bytes = draw.material_payload(*payload).unwrap();
                Some((
                    *material,
                    [0, 4].map(|offset| {
                        f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
                    }),
                ))
            })
            .collect()
    }

    #[test]
    fn mod_material_uses_composite_capability_and_keeps_the_app_fallback() {
        let (app, patch, types) = app_and_mod(
            r#"@fret(1)
export component App() {
    frame &sample(w: 100dp, h: 40dp) as export part sample: Skin<Composite>
        @material("base", params: {left: 1.0, right: 2.0}) {}
}"#,
            r#"@fret(1)
@mod override App {
    part sample { @material("override", params: {right: 4.0, left: 3.0}) }
}"#,
        );
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let [original, override_id] = [MaterialId(17), MaterialId(18)];
        let materials = [
            material_binding(&mut store, "base", original),
            material_binding(&mut store, "override", override_id),
        ];
        let (&ty, record) = types
            .nominal
            .iter()
            .find(|(_, ty)| {
                ty.kind == fret_loader::NominalTypeKind::Struct
                    && ty
                        .members
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .eq(["left", "right"])
            })
            .unwrap();
        let fields: Vec<_> = record
            .members
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        let mut mount = app
            .mount(
                "App",
                &mut tree,
                &mut store,
                BundleMountOptions {
                    package: Some("inspection_app"),
                    materials: &materials,
                    record_fields: &[(ty, &fields)],
                    ..Default::default()
                },
            )
            .unwrap();
        let root = mount.root();
        assert_eq!(material_draws(&mut tree, root), [(original, [2.0, 1.0])]);
        let layer = mount
            .mount_mod(&patch, &mut tree, &mut store)
            .unwrap()
            .id
            .unwrap();
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(material_draws(&mut tree, root), [(override_id, [4.0, 3.0])]);
        let path = store.find_path("override").unwrap();
        assert!(store.set(path, 0.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(material_draws(&mut tree, root), [(original, [2.0, 1.0])]);
        let wrong_layout = BundleMaterialBinding::new(
            "override",
            path,
            &[UniformDescriptor {
                name: "left".into(),
                kind: UniformType::Float,
                offset: 0,
                required: true,
                semantic: None,
                default: None,
            }],
        )
        .unwrap();
        let generation = store
            .material_registry_mut()
            .register(override_id, wrong_layout.layout().clone())
            .unwrap();
        assert!(
            store
                .set_registered_material(path, override_id, generation)
                .unwrap()
        );
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(material_draws(&mut tree, root), [(original, [2.0, 1.0])]);
        assert!(mount.unmount_mod(layer, &mut tree).unwrap());
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(material_draws(&mut tree, root), [(original, [2.0, 1.0])]);
    }

    #[test]
    fn reopened_row_clears_a_now_pending_material_projection() {
        use crate::patch::MountOptions;

        let app = crate::parse_blueprint(
            r#"@fret(1)
extern readonly rows: List<Int>
keyframes leave { to { opacity: 0.0 } }
export component App() {
    col &list {
        for item in rows key item {
            frame(w: 100dp, h: 24dp, bg: #fff)
                @material("ink", params: {left: 1.0, right: 2.0})
                @animation(frames: leave, track: "leave", duration: 1s, phase: .exit) {}
        }
    }
}"#,
        )
        .unwrap();
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let rows = store.path("rows");
        let one = UiValue::List([UiValue::I64(1)].into());
        assert!(store.set(rows, one.clone()));
        let material_id = MaterialId(17);
        let binding = material_binding(&mut store, "ink", material_id);
        let mut mount = app
            .compile(&[])
            .unwrap()
            .mount_with_admission(
                &mut tree,
                &mut store,
                "App",
                MountOptions::default().with_materials(vec![binding]),
            )
            .unwrap();
        let root = mount.root();
        let list = mount.named_node("list").unwrap();
        let row = tree.children(list)[0];
        assert_eq!(material_draws(&mut tree, root), [(material_id, [2.0, 1.0])]);
        assert!(store.set(rows, UiValue::List([].into())));
        mount.flush(&mut tree, &mut store).unwrap();
        assert!(tree.is_exiting_snapshot(row));
        assert!(tree.tick_animations(0.25));
        let path = store.find_path("ink").unwrap();
        assert!(store.set(path, 0.into()));
        assert!(store.set(rows, one));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.children(list), [row]);
        assert!(!tree.is_exiting_snapshot(row));
        assert_eq!(tree.kind(row), Some(&NodeKind::Box));
        assert!(material_draws(&mut tree, root).is_empty());
    }
}
