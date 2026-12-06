//! Deterministic data for stress-testing a linked entry in a fresh preview store.

mod values;

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fmt::Write as _,
};

use fret_data::{
    BlueprintEntry, BlueprintError, BlueprintNode, DataStore, PathOrigin, PathPrivacy, PropExpr,
    UiBlueprint, UiValue,
    patch::{CompiledModule, MountedBlueprint},
};
use serde::Serialize;

use crate::Source;
use values::Synthesizer;

/// A data or presentation axis. Presentation variants use the Dense collection sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StressVariant {
    Empty,
    Dense,
    Overflow,
    Rtl,
    #[serde(rename = "text-scale-2x")]
    TextScale2x,
    HighContrast,
}

impl StressVariant {
    pub const ALL: [Self; 6] = [
        Self::Empty,
        Self::Dense,
        Self::Overflow,
        Self::Rtl,
        Self::TextScale2x,
        Self::HighContrast,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Dense => "dense",
            Self::Overflow => "overflow",
            Self::Rtl => "rtl",
            Self::TextScale2x => "text-scale-2x",
            Self::HighContrast => "high-contrast",
        }
    }

    pub const fn rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }

    pub const fn text_scale(self) -> f32 {
        if matches!(self, Self::TextScale2x) {
            2.0
        } else {
            1.0
        }
    }

    pub const fn high_contrast(self) -> bool {
        matches!(self, Self::HighContrast)
    }
}

/// A declaration or host capability that the synthesizer cannot fully exercise.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct StressLimit {
    pub name: String,
    pub reason: &'static str,
}

/// Linked values are kept as `UiValue` so nested scalars retain their storage kinds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StressFixture {
    pub host_data: BTreeMap<String, UiValue>,
    pub limits: Vec<StressLimit>,
    secrets: BTreeSet<String>,
    module_state: BTreeMap<String, UiValue>,
    instance_state: BTreeMap<(String, String), UiValue>,
}

impl StressFixture {
    /// Installs data before admission and returns the host paths that were supplied.
    pub fn install_host_data(&self, store: &mut DataStore) -> BTreeSet<String> {
        self.host_data
            .iter()
            .filter_map(|(name, value)| {
                let path = store.path(name);
                if store.origin(path) != Some(PathOrigin::Host) {
                    return None;
                }
                if self.secrets.contains(name) {
                    let _ = store.set_privacy(path, PathPrivacy::Secret);
                    if store.privacy(path) != Some(PathPrivacy::Secret) {
                        return None;
                    }
                }
                let _ = store.set(path, value.clone());
                (store.get(path) == Some(value)).then(|| name.clone())
            })
            .collect()
    }

    /// Seeds live mutable state in the fresh mount and its owning store. The next
    /// ordinary flush settles these writes. Instances mounted later use authored defaults.
    pub fn install_local_state(
        &self,
        mounted: &MountedBlueprint,
        store: &mut DataStore,
    ) -> Vec<StressLimit> {
        let rejected = |name| StressLimit {
            name,
            reason: "live state did not accept the synthetic value",
        };
        let mut limits = Vec::new();
        for (name, value) in &self.module_state {
            let path = store.find_path(&mounted.namespace().qualify(name));
            if let Some(path) = path.filter(|path| store.origin(*path) == Some(PathOrigin::Local)) {
                let _ = store.set(path, value.clone());
                if store.get(path) == Some(value) {
                    continue;
                }
            }
            limits.push(rejected(name.clone()));
        }
        if !self.instance_state.is_empty() {
            let mut instances = vec![mounted.root_instance()];
            let mut seen = HashSet::from([mounted.root_instance()]);
            instances.extend(
                mounted
                    .live_nodes()
                    .filter_map(|node| mounted.instance(node))
                    .filter(|instance| seen.insert(*instance)),
            );
            for ((owner, name), value) in &self.instance_state {
                let mut failed = false;
                for &instance in &instances {
                    if mounted.local_path_for(owner, instance, name).is_some()
                        && !mounted.set_local_for(store, owner, instance, name, value.clone())
                        && mounted.get_local_for(store, owner, instance, name) != Some(value)
                    {
                        failed = true;
                    }
                }
                if failed {
                    limits.push(rejected(format!("{owner}::{name}")));
                }
            }
        }
        limits
    }
}

/// Builds an in-memory caller in the template's own type scope. An ordinary
/// root mount cannot supply template parameters or typed write routes.
pub fn parameter_fixture(blueprint: &UiBlueprint, entry: &str) -> Option<(String, Source)> {
    let canonical = blueprint.canonical_name(0, entry);
    let template = blueprint.declarations("template").find(|template| {
        let file = template.span.file_id;
        (file == 0 || template.exported)
            && declaration_name(template).is_some_and(|name| {
                let name = blueprint.canonical_name(file, name);
                name == entry || name == canonical
            })
    })?;
    let mut params = template
        .children
        .iter()
        .filter(|node| node.tag == "param")
        .peekable();
    params.peek()?;
    let file = template.span.file_id;
    let snapshot = blueprint.source_snapshot(file)?;
    let uri = snapshot.uri()?.as_str();
    let mut text = std::str::from_utf8(snapshot.bytes()).ok()?.to_owned();
    let (name, prefix) = (0..)
        .map(|index| {
            (
                format!("FretStressFixture{index}"),
                format!("fret_stress_fixture{index}"),
            )
        })
        .find(|(name, prefix)| !text.contains(name) && !text.contains(prefix))?;
    let entry_name = declaration_name(template)?;
    let mut actuals = Vec::new();
    for param in params {
        let param_name = declaration_name(param)?;
        let kind = param.prop("@type").and_then(BlueprintEntry::as_str)?;
        let binding = format!("{prefix}_{param_name}");
        let writable = flag(param, "inout") || flag(param, "inout-required");
        let direction = if writable { "" } else { "readonly " };
        writeln!(
            text,
            "\nextern {direction}{binding}: {kind} = \"{prefix}.{param_name}\""
        )
        .ok()?;
        let mode = if writable { " <=> " } else { ": " };
        actuals.push(format!("{param_name}{mode}{binding}"));
    }
    let export = if file == 0 { "" } else { "export " };
    writeln!(
        text,
        "\n{export}template {name} {{ {entry_name}({}); }}",
        actuals.join(", ")
    )
    .ok()?;
    Some((
        blueprint.canonical_name(file, &name).into_owned(),
        Source::new(uri, text),
    ))
}

/// Synthesizes data from a compiled entry without evaluating its authored defaults,
/// registering resources, or taking ownership of mounting and presentation.
pub fn synthesize(
    compiled: &CompiledModule,
    entry: &str,
    variant: StressVariant,
) -> Result<StressFixture, BlueprintError> {
    let manifest = compiled.manifest(entry)?;
    let documents = compiled.documents();
    let templates: Vec<_> = documents
        .declarations("template")
        .filter_map(|node| {
            let owner = manifest
                .templates
                .iter()
                .find(|site| site.span == node.span)?;
            Some((owner.name.as_str(), node))
        })
        .collect();
    let mut fixture = StressFixture::default();
    let mut synth = Synthesizer::new(compiled, variant, templates.iter().map(|(_, node)| *node));
    let paths = manifest.read_paths.iter().chain(&manifest.write_paths);
    let host_paths: BTreeSet<_> = paths
        .clone()
        .filter(|site| !site.instance_local)
        .map(|site| site.name.as_str())
        .collect();
    for node in documents.declarations("extern") {
        let Some(name) = declaration_name(node).filter(|name| host_paths.contains(name)) else {
            continue;
        };
        if fixture.host_data.contains_key(name) {
            continue;
        }
        let secret = node.prop("@secret").is_some();
        let label = node
            .arg(0)
            .and_then(|arg| arg.annotation.as_deref())
            .unwrap_or(name);
        if let Some(value) = synth.declaration(node, name, label, secret) {
            fixture.host_data.insert(name.to_owned(), value);
            if secret {
                fixture.secrets.insert(name.to_owned());
            }
        }
    }

    let module_writes: BTreeMap<_, _> = manifest
        .write_paths
        .iter()
        .filter(|site| !site.instance_local && site.channel.is_none())
        .map(|site| {
            (
                (site.span.file_id, site.span.start, site.span.len),
                site.name.as_str(),
            )
        })
        .collect();
    let module_reads: BTreeSet<_> = manifest
        .read_paths
        .iter()
        .filter(|site| !site.instance_local)
        .map(|site| site.name.as_str())
        .collect();
    for state in documents.declarations("state") {
        let Some(name) = state
            .arg(0)
            .and_then(|arg| module_writes.get(&(arg.span.file_id, arg.span.start, arg.span.len)))
        else {
            continue;
        };
        if module_reads.contains(name)
            && synth.is_state_input(state)
            && let Some(value) = synth.declaration(state, name, name, false)
        {
            fixture.module_state.insert((*name).to_owned(), value);
        }
    }

    let local_declarations: HashSet<_> = paths.filter_map(|site| site.local_declaration).collect();
    for (owner, template) in templates {
        let addressable =
            template.exported || template.span.file_id == 0 || documents.dependencies.is_empty();
        for node in &template.children {
            let Some(name) = declaration_name(node) else {
                continue;
            };
            if node.tag == "param" && addressable && owner == entry && flag(node, "required") {
                synth.limit(
                    &format!("{owner}::{name}"),
                    "entry parameter needs an authored caller",
                );
            }
            if node.tag != "state"
                || !local_declarations.contains(&node.span)
                || !synth.is_state_input(node)
            {
                continue;
            }
            let qualified = format!("{owner}::{name}");
            if !addressable {
                synth.limit(
                    &qualified,
                    "private imported state keeps its authored default",
                );
            } else if let Some(value) = synth.declaration(node, &qualified, name, false) {
                fixture
                    .instance_state
                    .insert((owner.to_owned(), name.to_owned()), value);
            }
        }
    }
    fixture.limits = synth.into_limits();
    Ok(fixture)
}

fn declaration_name(node: &BlueprintNode) -> Option<&str> {
    node.arg(0)?.as_str()
}

fn flag(node: &BlueprintNode, name: &str) -> bool {
    node.prop(name)
        .is_some_and(|entry| entry.value == PropExpr::Literal(UiValue::Bool(true)))
}
