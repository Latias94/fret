use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::CompiledModule;
use crate::{
    BlueprintEntry, BlueprintNode, PathId, ValueKey,
    store::{LocalKind, next_id},
};

#[derive(Debug)]
pub(super) struct Definition {
    pub name: SmolStr,
    pub entry: BlueprintEntry,
    pub computed: bool,
    pub kind: Option<LocalKind>,
    pub linked: Option<crate::lowering::types::LinkedType>,
}

/// Identifies one live template or projected slot instance. IDs are never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub struct InstanceId(pub(super) u64);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct InstanceKey {
    pub parent: InstanceId,
    pub site: SmolStr,
    pub rows: SmallVec<[ValueKey; 4]>,
}

#[derive(Debug, Default)]
pub(super) struct Instances {
    ids: FxHashMap<InstanceKey, InstanceId>,
    owners: FxHashMap<InstanceId, SmolStr>,
    values: FxHashMap<InstanceId, FxHashMap<SmolStr, (Option<LocalKind>, PathId)>>,
}

impl Instances {
    pub fn preserve(
        &mut self,
        previous: &Self,
        staged: Option<&Self>,
        key: InstanceKey,
        owner: Option<&str>,
        singleton_site: Option<SmolStr>,
    ) -> InstanceId {
        let singleton_key = singleton_site.map(|site| InstanceKey {
            site,
            ..key.clone()
        });
        let existing = |instances: &Self| {
            instances
                .ids
                .get(&key)
                .or_else(|| {
                    singleton_key
                        .as_ref()
                        .and_then(|key| instances.ids.get(key))
                })
                .copied()
                .filter(|&instance| instances.owner(instance) == owner)
        };
        let instance = existing(previous)
            .or_else(|| staged.and_then(existing))
            .unwrap_or_else(|| InstanceId(next_id()));
        let instance = *self.ids.entry(key).or_insert(instance);
        if let Some(key) = singleton_key {
            self.ids.insert(key, instance);
        }
        if let Some(owner) = owner {
            self.set_owner(instance, owner);
        }
        instance
    }

    pub fn set_owner(&mut self, instance: InstanceId, template: &str) {
        self.owners.insert(instance, template.into());
    }

    pub fn owner(&self, instance: InstanceId) -> Option<&str> {
        self.owners.get(&instance).map(SmolStr::as_str)
    }

    pub fn get(&self, instance: InstanceId, name: &str) -> Option<(Option<LocalKind>, PathId)> {
        self.values.get(&instance)?.get(name).copied()
    }

    pub fn paths(&self) -> impl Iterator<Item = PathId> + '_ {
        self.values
            .values()
            .flat_map(|values| values.values().map(|&(_, path)| path))
    }

    pub fn insert(
        &mut self,
        instance: InstanceId,
        name: SmolStr,
        kind: Option<LocalKind>,
        path: PathId,
    ) {
        self.values
            .entry(instance)
            .or_default()
            .insert(name, (kind, path));
    }

    pub fn retired<'a>(&'a self, next: &'a Self) -> impl Iterator<Item = PathId> + 'a {
        self.values.iter().flat_map(move |(&instance, values)| {
            values.iter().filter_map(move |(name, &(_, path))| {
                next.get(instance, name)
                    .is_none_or(|(_, next)| path != next)
                    .then_some(path)
            })
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct AuthoredSites {
    indices: FxHashMap<usize, usize>,
    keys: Vec<SmolStr>,
    structural: FxHashSet<usize>,
    ambiguous_matches: FxHashSet<usize>,
    singleton_calls: FxHashMap<usize, SmolStr>,
}

impl AuthoredSites {
    pub fn key(&self, node: &BlueprintNode) -> Option<&SmolStr> {
        let index = self.indices.get(&std::ptr::from_ref(node).addr())?;
        self.keys.get(*index)
    }

    pub fn is_structurally_keyed(&self, node: &BlueprintNode) -> bool {
        self.structural.contains(&std::ptr::from_ref(node).addr())
    }

    pub fn can_flatten_match(&self, node: &BlueprintNode) -> bool {
        !self
            .ambiguous_matches
            .contains(&std::ptr::from_ref(node).addr())
    }

    pub fn singleton_call(&self, node: &BlueprintNode) -> Option<&SmolStr> {
        self.singleton_calls.get(&std::ptr::from_ref(node).addr())
    }

    fn check_match_sites(&mut self, nodes: &[BlueprintNode]) {
        use super::expand::{match_tests, nested_match};

        let mut sites = FxHashMap::<SmolStr, Vec<(usize, Option<usize>)>>::default();
        for node in nodes.iter().filter(|node| node.tag == "match") {
            let Some(axes) = node.text("@derived-key") else {
                continue;
            };
            let root = std::ptr::from_ref(node).addr();
            let mut pending = vec![(node, SmolStr::new(axes), match_tests(node).count(), None)];
            while let Some((node, axes, arity, continuation)) = pending.pop() {
                for next in node.children.iter().filter_map(nested_match) {
                    let combined_arity = arity + match_tests(next).count();
                    if combined_arity <= 8
                        && let Some(suffix) = next
                            .text("@derived-key")
                            .and_then(|key| key.strip_prefix("match:"))
                    {
                        pending.push((
                            next,
                            format_smolstr!("{axes},{suffix}"),
                            combined_arity,
                            Some(std::ptr::from_ref(next).addr()),
                        ));
                    }
                }
                sites.entry(axes).or_default().push((root, continuation));
            }
        }
        for matches in sites.into_values() {
            // Mutually exclusive arms of one match still belong to a single site.
            if matches.iter().any(|(root, _)| *root != matches[0].0) {
                self.ambiguous_matches
                    .extend(matches.into_iter().filter_map(|(_, next)| next));
            }
        }
    }

    fn visit(&mut self, program: &CompiledModule, nodes: &[BlueprintNode], parent: &str) {
        use crate::lowering::types::{SPECIALIZED_TEMPLATE, template_origin};

        self.check_match_sites(nodes);
        let mut sources = FxHashMap::default();
        for node in nodes
            .iter()
            .filter(|node| node.tag == "for" && node.key().is_none())
        {
            if let Some(source) = program.for_source(node) {
                *sources.entry(source).or_insert(0_usize) += 1;
            }
        }
        let mut ordinals = FxHashMap::default();
        let mut derived_keys = FxHashMap::default();
        let mut specializations = FxHashMap::default();
        let mut origins = FxHashMap::default();
        for name in nodes
            .iter()
            .filter(|node| node.tag == "use" && node.key().is_none())
            .filter_map(|node| {
                node.name()
                    .ok()
                    .filter(|name| name.starts_with(SPECIALIZED_TEMPLATE))
            })
        {
            *specializations.entry(name).or_insert(0_usize) += 1;
            *origins.entry(template_origin(name)).or_insert(0_usize) += 1;
        }
        for key in nodes.iter().filter_map(|node| node.text("@derived-key")) {
            *derived_keys.entry(key).or_insert(0_usize) += 1;
        }
        for node in nodes
            .iter()
            .filter(|node| !matches!(node.tag.as_str(), "param" | "state" | "on" | "tokens"))
        {
            let name = matches!(node.tag.as_str(), "use" | "slot")
                .then(|| node.name().ok())
                .flatten();
            let reference = name.map(template_origin);
            let address = std::ptr::from_ref(node).addr();
            let key = if let Some(key) = node.key() {
                self.structural.insert(address);
                format_smolstr!("{parent}/{:?}:{reference:?}:id={key:?}", node.tag)
            } else if let Some(key) = node
                .text("@derived-key")
                .filter(|key| derived_keys.get(key) == Some(&1))
            {
                self.structural.insert(address);
                format_smolstr!("{parent}/{key}")
            } else if node.tag == "for"
                && let Some((path, field)) = program
                    .for_source(node)
                    .filter(|source| sources.get(source) == Some(&1))
            {
                format_smolstr!("{parent}/for:{path:?}:{field:?}")
            } else if let Some(name) = name.filter(|name| specializations.contains_key(name)) {
                let origin = template_origin(name);
                if origins[origin] == 1 {
                    self.singleton_calls
                        .insert(address, format_smolstr!("{parent}/generic:{origin:?}"));
                }
                let count = specializations[name];
                let ordinal = ordinals.entry(("use", Some(name))).or_insert(0_u32);
                let key = format_smolstr!("{parent}/specialization:{name:?}:{count}:{ordinal}");
                *ordinal += 1;
                key
            } else {
                let ordinal = ordinals
                    .entry((node.tag.as_str(), reference))
                    .or_insert(0_u32);
                let key = format_smolstr!("{parent}/{:?}:{reference:?}:{ordinal}", node.tag);
                *ordinal += 1;
                key
            };
            // The immutable module owns these AST nodes. Their addresses only locate the index
            // in this compilation. Reconciliation uses the authored key across revisions.
            self.indices.insert(address, self.keys.len());
            self.keys.push(key.clone());
            self.visit(program, &node.children, &key);
        }
    }

    pub(super) fn compile(program: &CompiledModule) -> Option<Self> {
        fn needs_sites(program: &CompiledModule, nodes: &[BlueprintNode]) -> bool {
            nodes.iter().any(|node| {
                matches!(
                    node.tag.as_str(),
                    "state"
                        | "computed"
                        | "out"
                        | "provide"
                        | "tokens"
                        | "on"
                        | "match"
                        | "@choreography"
                ) || node.prop("theme").is_some()
                    || node.text("@handle").is_some()
                        && program
                            .custom_tag(&node.tag)
                            .map(super::expand::value_outputs::descriptor)
                            .is_some_and(|descriptor| {
                                descriptor.outputs.iter().any(|output| {
                                    output.usage == crate::schema::OutputUse::Value
                                        && output.visibility
                                            == crate::schema::OutputVisibility::Public
                                })
                            })
                    || needs_sites(program, &node.children)
            })
        }

        let source = &program.source;
        let templates = || source.declarations("template");
        if !templates().any(|template| needs_sites(program, &template.children)) {
            return None;
        }
        let mut sites = Self::default();
        for template in templates() {
            let file = source.dependencies.get(template.span.file_id as usize);
            let module = file.map(|file| (file.uri.as_str(), file.namespace.as_str()));
            let name = template
                .name()
                .ok()
                .map(crate::lowering::types::template_origin);
            let key = format_smolstr!("{module:?}:{name:?}");
            sites.visit(program, &template.children, &key);
        }
        Some(sites)
    }
}
