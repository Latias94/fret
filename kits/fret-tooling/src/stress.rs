//! Deterministic data for stress-testing a linked entry in a fresh preview store.

mod types;
mod values;

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fmt::Write as _,
};

use fret_data::{
    BlueprintError, DataStore, PathOrigin, PathPrivacy, SourceSpan, UiBlueprint, UiValue,
    patch::{CompiledModule, MountedBlueprint},
};
use fret_syntax::{
    SyntaxKind as K,
    ast::{self, AstNode},
};
use serde::Serialize;

use crate::{
    Source,
    project::ProjectCompilation,
    project_docs::{SourceModules, host_name, name, source_span},
};
use types::TypeShape;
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
    states: Vec<StateFixture>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StateFixture {
    owner: Option<SourceSpan>,
    label: String,
    name: String,
    value: UiValue,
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
        let live: Vec<_> = mounted
            .live_nodes()
            .filter_map(|node| Some((node, mounted.source_span(node)?)))
            .collect();
        let mut limits = Vec::new();
        for state in &self.states {
            let paths: HashSet<_> = match state.owner {
                Some(owner) => live
                    .iter()
                    .filter(|(_, span)| {
                        span.file_id == owner.file_id
                            && span.start >= owner.start
                            && span.start.saturating_add(span.len)
                                <= owner.start.saturating_add(owner.len)
                    })
                    .filter_map(|(node, _)| mounted.state_path(Some(*node), &state.name))
                    .collect(),
                None => mounted.state_path(None, &state.name).into_iter().collect(),
            };
            // An inactive component has no state to modify. Module state is always mounted.
            let mut rejected = paths.is_empty() && state.owner.is_none();
            for path in paths {
                if store.origin(path) != Some(PathOrigin::Local)
                    || store.privacy(path) != Some(PathPrivacy::Public)
                {
                    rejected = true;
                    continue;
                }
                let _ = store.set(path, state.value.clone());
                rejected |= store.get(path) != Some(&state.value);
            }
            if rejected {
                limits.push(StressLimit {
                    name: state.label.clone(),
                    reason: "live state did not accept the synthetic value",
                });
            }
        }
        limits
    }
}

/// Builds a caller in the component's own type scope. Required inputs and write
/// routes become synthetic externs, leaving optional inputs to their authored defaults.
pub fn parameter_fixture(blueprint: &UiBlueprint, entry: &str) -> Option<(String, Source)> {
    let modules = SourceModules::new(blueprint);
    let binding = modules.resolve(modules.root(), entry)?;
    let component = ast::Component::cast(binding.node.clone())?;
    let snapshot = blueprint.source_snapshot(binding.file)?;
    let uri = snapshot.uri().map_or("blueprint.fret", |uri| uri.as_str());
    let (caller, text) =
        parameter_caller(&component, std::str::from_utf8(snapshot.bytes()).ok()?, "")?;
    Some((caller, Source::new(uri, text)))
}

/// Recompiles a disposable App with a caller next to the selected declaration.
pub fn project_parameter_fixture(
    project: &ProjectCompilation,
    entry: &str,
) -> Option<(String, ProjectCompilation)> {
    project.bundle.as_ref()?;
    let modules = SourceModules::for_project(project);
    let binding = modules.resolve(modules.root(), entry)?;
    let component = ast::Component::cast(binding.node.clone())?;
    let (entry_path, owner_path) = project.app_source_pair(binding.file)?;
    let entry_source = project.entry_source()?.text();
    let owner_source = project
        .source_file_ids()
        .find_map(|(id, source)| (id == binding.file).then(|| source.text()))?;
    let (caller, source) = parameter_caller(&component, owner_source, entry_source)?;
    let mut overlays = vec![(owner_path, source)];
    if owner_path != entry_path {
        let mut from = entry_path.rsplit_once('/')?.0.split('/').peekable();
        let mut to = owner_path.split('/').peekable();
        while from.peek().is_some() && from.peek() == to.peek() {
            from.next();
            to.next();
        }
        let parent = "../".repeat(from.count());
        let relative = if parent.is_empty() { "./" } else { &parent };
        let import = format!("{relative}{}", to.collect::<Vec<_>>().join("/"));
        overlays.push((
            entry_path,
            format!("{entry_source}\nexport {{ {caller} }} from {import:?}\n"),
        ));
    }
    Some((caller, project.recompile_sources(&overlays)?))
}

fn parameter_caller(
    component: &ast::Component,
    text: &str,
    entry_text: &str,
) -> Option<(String, String)> {
    if component.type_params().is_some() {
        return None;
    }
    let (caller, prefix) = (0..)
        .map(|index| {
            (
                format!("FretStressFixture{index}"),
                format!("fret_stress_fixture{index}"),
            )
        })
        .find(|(caller, prefix)| {
            [text, entry_text]
                .iter()
                .all(|source| !source.contains(caller) && !source.contains(prefix))
        })?;
    let mut text = text.to_owned();
    let mut actuals = Vec::new();
    for param in component.parameters()?.parameters().filter(required_input) {
        let key = param.name().map(name)?;
        let ty = param.type_expr()?;
        let ty = ty.syntax().text().trim();
        let writable = param.mode() == ast::ParamMode::RequiredInout;
        let direction = if writable { "" } else { "readonly " };
        let inlet = format!("{prefix}_{key}");
        writeln!(
            text,
            "\nextern {direction}{inlet}: {ty} = \"{prefix}.{key}\""
        )
        .ok()?;
        let operator = if writable { " <=> " } else { ": " };
        actuals.push(format!("{key}{operator}{inlet}"));
    }
    if actuals.is_empty() {
        return None;
    }
    let callee = component.name().map(name)?;
    writeln!(
        text,
        "\nexport component {caller}() {{ {callee}({}) }}",
        actuals.join(", ")
    )
    .ok()?;
    Some((caller, text))
}

fn required_input(param: &ast::Param) -> bool {
    param.mode() == ast::ParamMode::RequiredInout
        || (param.mode() == ast::ParamMode::Input && param.default_value().is_none())
}

/// Synthesizes deterministic input for the selected component and the verified host bus.
pub fn synthesize(
    compiled: &CompiledModule,
    entry: &str,
    variant: StressVariant,
) -> Result<StressFixture, BlueprintError> {
    synthesize_modules(
        compiled,
        &SourceModules::new(compiled.documents()),
        entry,
        variant,
    )
}

/// Resolves types and declarations through the project's package facades.
pub fn synthesize_project(
    compiled: &CompiledModule,
    project: &ProjectCompilation,
    entry: &str,
    variant: StressVariant,
) -> Result<StressFixture, BlueprintError> {
    synthesize_modules(
        compiled,
        &SourceModules::for_project(project),
        entry,
        variant,
    )
}

fn synthesize_modules(
    compiled: &CompiledModule,
    modules: &SourceModules,
    entry: &str,
    variant: StressVariant,
) -> Result<StressFixture, BlueprintError> {
    let components = modules.reachable_components(entry);
    let Some((_, root)) = components.first() else {
        return Err(BlueprintError::new(
            SourceSpan::default(),
            format!("unknown component `{entry}`"),
        ));
    };
    let public_types: BTreeMap<_, _> = compiled
        .public_bundle_externs()?
        .into_iter()
        .map(|(path, _, id)| (path, id))
        .collect();
    let mut fixture = StressFixture::default();
    let mut synth = Synthesizer::new(variant, components.iter().map(|(_, component)| component));
    if root.type_params().is_some() {
        synth.limit(
            entry,
            "generic entry needs an authored caller with concrete types",
        );
    }
    for parameter in root
        .parameters()
        .iter()
        .flat_map(|params| params.parameters())
        .filter(required_input)
    {
        if let Some(symbol) = parameter.name().map(name) {
            synth.limit(
                &format!("{entry}::{symbol}"),
                "entry parameter needs an authored caller",
            );
        }
    }

    let mut module_states = BTreeMap::<String, Vec<_>>::new();
    for file in modules.files() {
        for item in modules.local_declarations(file) {
            let node = item.syntax();
            if let Some(external) = ast::Extern::cast(node.clone()) {
                let Some(symbol) = external.name().map(name) else {
                    continue;
                };
                let Some(ty) = external.type_expr() else {
                    continue;
                };
                let host = host_name(external.host_name(), &symbol);
                let mut shape = TypeShape::from_source(modules, file, ty);
                let secret = if let Some(&id) = public_types.get(host.as_str()) {
                    shape.link_public(compiled, id);
                    false
                } else if external.is_secret() || shape.contains_secret() {
                    true
                } else {
                    synth.limit(&host, "extern has no public ABI shape");
                    continue;
                };
                if let Some(value) = synth.declaration(&shape, &host, &symbol, secret, false) {
                    if secret {
                        fixture.secrets.insert(host.clone());
                    }
                    fixture.host_data.insert(host, value);
                }
            } else if let Some(state) = ast::State::cast(node.clone())
                && let Some(symbol) = state.name().map(name)
            {
                module_states.entry(symbol).or_default().push((file, state));
            }
        }
    }

    let mut used_globals = BTreeSet::new();
    let root_locals: BTreeSet<_> = root
        .items()
        .filter_map(|item| ast::State::cast(item.syntax().clone()))
        .filter_map(|state| state.name().map(name))
        .collect();
    for (file, component) in &components {
        let Some(owner) = component.name().map(name) else {
            continue;
        };
        let span = source_span(*file, component.syntax());
        let local_states: BTreeMap<_, _> = component
            .items()
            .filter_map(|item| ast::State::cast(item.syntax().clone()))
            .filter_map(|state| Some((name(state.name()?), state)))
            .collect();
        let reads: BTreeSet<_> = component
            .syntax()
            .descendants()
            .filter_map(ast::NameExpr::cast)
            .filter_map(|expr| expr.name().map(name))
            .collect();
        for symbol in reads {
            if let Some(state) = local_states.get(&symbol) {
                let label = format!("{owner}::{symbol}");
                if let Some(value) =
                    sample_state(modules, &mut synth, *file, state, &label, &symbol)
                {
                    fixture.states.push(StateFixture {
                        owner: Some(span),
                        label,
                        name: symbol,
                        value,
                    });
                }
            } else if modules
                .resolve(*file, &symbol)
                .is_some_and(|binding| binding.node.kind() == K::State)
            {
                used_globals.insert(symbol);
            }
        }
    }
    for symbol in used_globals {
        let Some(declarations) = module_states.get(&symbol) else {
            continue;
        };
        let [(file, state)] = declarations.as_slice() else {
            synth.limit(
                &symbol,
                "module state name is ambiguous in the runtime scope",
            );
            continue;
        };
        if root_locals.contains(&symbol) {
            synth.limit(&symbol, "entry state shadows the module state name");
            continue;
        }
        if let Some(value) = sample_state(modules, &mut synth, *file, state, &symbol, &symbol) {
            fixture.states.push(StateFixture {
                owner: None,
                label: symbol.clone(),
                name: symbol,
                value,
            });
        }
    }
    fixture.limits = synth.into_limits();
    Ok(fixture)
}

fn sample_state(
    modules: &SourceModules,
    synth: &mut Synthesizer,
    file: u32,
    state: &ast::State,
    label: &str,
    symbol: &str,
) -> Option<UiValue> {
    let shape = TypeShape::from_source(modules, file, state.type_expr()?);
    if shape.contains_secret() || !shape.is_state_input() {
        return None;
    }
    synth.declaration(&shape, label, symbol, false, true)
}
