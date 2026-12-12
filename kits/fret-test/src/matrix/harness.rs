//! Mount fixtures and drive audited surface frames with injected time and assets.

use std::{cell::Cell, collections::BTreeSet, path::Path, sync::Arc};

use accesskit_consumer::{NodeRef, Tree};
use fret_a11y::{
    ActionResult,
    accesskit::{Action, ActionData, ActionRequest, TreeId},
};
use fret_base::{CONTROL_TAGS, PartId, RowKey};
use fret_core::{
    ChangeSource, InputEvent, InputResponse, NodeId, SeatId, WakeDemand, layout::ViewportMetrics,
    semantics::SemanticsActions,
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiBlueprint,
    asset::{
        AssetBytes, AssetProvider, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots,
        load_blueprint,
    },
    i18n::document_direction,
    patch::{CompiledModule, EnvironmentScope, MountOptions},
};
use fret_tooling::project::{EmbeddedPackages, ProjectFiles, compile_project};

use super::{
    Locator, Modality, OracleMask, Perturbation, SkinFixture, StepError, StepOracles,
    accesskit::LiveAccessKit,
    oracles::{Transactions, audit_focus, audit_topology, wake_demand},
};
use crate::{Finder, FretTester, Output, TestError};

/// Source bytes and package registrations for a fixture's in-memory asset provider.
#[derive(Clone, Copy, Debug)]
pub struct MemoryFixtureAssets<'a> {
    files: &'a [(&'a str, &'a str)],
    packages: Option<&'a EmbeddedPackages>,
}

impl<'a> MemoryFixtureAssets<'a> {
    pub const fn new(files: &'a [(&'a str, &'a str)]) -> Self {
        Self {
            files,
            packages: None,
        }
    }

    /// Supplies dependencies for a fixture with its own `fret.toml`. Fixture files at
    /// canonical package URIs override those dependency assets for this fixture only.
    #[must_use]
    pub const fn with_packages(mut self, packages: &'a EmbeddedPackages) -> Self {
        self.packages = Some(packages);
        self
    }

    pub fn load(self, entry: &str) -> Result<UiBlueprint, StepError> {
        self.load_revision(entry, &[])
    }

    fn load_revision(
        self,
        entry: &str,
        replacements: &[(&str, &str)],
    ) -> Result<UiBlueprint, StepError> {
        if let Some(packages) = self.packages {
            return self.load_project(packages, entry, replacements);
        }
        let mut assets = MemoryAssetProvider::new(PackageRoots::new());
        for (uri, source) in self.files {
            assets
                .insert(uri, AssetBytes::Shared(source.as_bytes().into()))
                .map_err(|error| StepError::contract(error.to_string()))?;
        }
        let mut changed = false;
        for (uri, source) in replacements {
            let previous = assets.revision(uri);
            let revision = assets
                .insert(uri, AssetBytes::Shared(source.as_bytes().into()))
                .map_err(|error| StepError::contract(error.to_string()))?;
            changed |= previous != Some(revision);
        }
        if !replacements.is_empty() && !changed {
            return Err(StepError::contract(
                "reload source matches the original fixture",
            ));
        }
        let uri = AssetUri::new(entry).map_err(|error| StepError::contract(error.to_string()))?;
        match load_blueprint(&mut assets, &uri)
            .map_err(|error| StepError::contract(format!("load {entry}: {error}")))?
        {
            LoadOutcome::Ready(blueprint) => Ok(blueprint),
            LoadOutcome::Pending { uris, .. } => Err(StepError::contract(format!(
                "load {entry} is waiting for {uris:?}"
            ))),
        }
    }

    fn load_project(
        self,
        packages: &EmbeddedPackages,
        entry: &str,
        replacements: &[(&str, &str)],
    ) -> Result<UiBlueprint, StepError> {
        let root = Path::new("fixture");
        let changed = Cell::new(false);
        let files = ProjectFiles::new(
            |path: &Path| {
                let name = if let Some(uri) = packages.uri(path) {
                    uri.as_str()
                } else {
                    path.strip_prefix(root).ok()?.to_str()?
                };
                let original = self
                    .files
                    .iter()
                    .find(|(file, _)| *file == name)
                    .map(|(_, source)| source.as_bytes().to_vec())
                    .or_else(|| packages.read(path));
                if let Some((_, source)) = replacements.iter().find(|(file, _)| *file == name) {
                    changed.set(changed.get() || original.as_deref() != Some(source.as_bytes()));
                    Some(source.as_bytes().to_vec())
                } else {
                    original
                }
            },
            |path: &Path| {
                let children = packages.list(path).cloned();
                let names = path
                    .strip_prefix(root)
                    .ok()
                    .into_iter()
                    .flat_map(|directory| {
                        self.files
                            .iter()
                            .chain(replacements)
                            .map(|(name, _)| Path::new(name))
                            .filter_map(move |name| {
                                let relative = name.strip_prefix(directory).ok()?;
                                Some(relative.iter().next()?.to_str()?.to_owned())
                            })
                    });
                Some(
                    children
                        .chain(names)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                )
            },
            |_| false,
        );
        let project = compile_project(&files, root, |path| {
            packages
                .uri(path)
                .map_or_else(|| path.display().to_string(), ToString::to_string)
        })
        .ok_or_else(|| StepError::contract(format!("load {entry}: missing fixture manifest")))?;
        if !replacements.is_empty() && !changed.get() {
            return Err(StepError::contract(
                "reload source matches the original fixture",
            ));
        }
        if let Some(source) = project.entry_source()
            && Path::new(source.uri())
                .components()
                .ne(root.join(entry).components())
        {
            return Err(StepError::contract(format!(
                "load {entry}: manifest entry is {}",
                source.uri()
            )));
        }
        project
            .blueprint()
            .map_err(|error| StepError::contract(error.to_string()))?
            .ok_or_else(|| StepError::contract(format!("load {entry}: {:?}", project.diagnostics)))
    }
}

/// A mounted cell with independent time, action history, and AccessKit state.
#[derive(Debug)]
pub struct MatrixSession<'a> {
    ui: FretTester,
    fixture: SkinFixture<'a>,
    modality: Modality,
    perturbation: Perturbation,
    oracles: StepOracles,
    accesskit: Option<LiveAccessKit>,
    transactions: Option<Transactions>,
    output: Output,
    step_index: usize,
    step_name: String,
    perturbed: bool,
}

impl<'a> MatrixSession<'a> {
    pub fn mount(
        fixture: SkinFixture<'a>,
        modality: Modality,
        perturbation: Perturbation,
        oracles: StepOracles,
    ) -> Result<Self, StepError> {
        Self::mount_cell(fixture, modality, perturbation, oracles, &mut None)
    }

    pub(super) fn mount_cell(
        fixture: SkinFixture<'a>,
        modality: Modality,
        perturbation: Perturbation,
        oracles: StepOracles,
        compiled: &mut Option<Arc<CompiledModule>>,
    ) -> Result<Self, StepError> {
        if oracles.frame_step.is_zero() || oracles.frame_budget == 0 {
            return Err(TestError::Clock.into());
        }
        if let Modality::MultiSeat { primary, secondary } = modality
            && primary == secondary
        {
            return Err(StepError::contract(
                "multi-seat input requires two distinct seats",
            ));
        }
        let module = match compiled {
            Some(module) => Arc::clone(module),
            None => {
                let blueprint = fixture.assets.load(fixture.entry)?;
                let custom_tags;
                let tags = if fixture.custom_tags.is_empty() {
                    CONTROL_TAGS
                } else {
                    custom_tags = [CONTROL_TAGS, fixture.custom_tags].concat();
                    &custom_tags
                };
                let module = blueprint.compile(tags).map_err(TestError::from)?;
                Arc::clone(compiled.insert(module))
            }
        };
        let mut store = (fixture.store)();
        let environment = initial_environment(&mut store, fixture.size, perturbation);
        let mut ui = FretTester::mount_compiled(
            module,
            fixture.template,
            fixture.size,
            store,
            MountOptions {
                environment: EnvironmentScope::Initial(environment),
                presentation_seat: modality.seat(),
                ..MountOptions::default()
            },
        )?;
        ui.set_viewport(environment.viewport);
        if let Some(reduced) = environment.reduced_motion {
            ui.tree.set_reduced_motion(reduced);
        }
        let mut session = Self {
            ui,
            fixture,
            modality,
            perturbation,
            oracles,
            accesskit: (oracles.mask.contains(OracleMask::ACCESS_KIT)
                || modality == Modality::AccessKit)
                .then(LiveAccessKit::new),
            transactions: oracles
                .mask
                .contains(OracleMask::TRANSACTIONS)
                .then(Transactions::default),
            output: Output::default(),
            step_index: 0,
            step_name: "mount".into(),
            perturbed: false,
        };
        session.present()?;
        Ok(session)
    }

    pub fn tester(&self) -> &FretTester {
        &self.ui
    }

    pub fn modality(&self) -> Modality {
        self.modality
    }

    pub fn perturbation(&self) -> Perturbation {
        self.perturbation
    }

    pub fn step_index(&self) -> usize {
        self.step_index
    }

    pub fn step_name(&self) -> &str {
        &self.step_name
    }

    /// Cumulative output in publication order, including output produced during follow-up frames.
    pub fn output(&self) -> &Output {
        &self.output
    }

    /// The persistent native consumer for this cell, when enabled by the oracle or modality.
    pub fn accesskit(&self) -> Option<&Tree> {
        self.accesskit.as_ref()?.consumer()
    }

    pub fn accesskit_node(&self, node: NodeId) -> Option<NodeRef<'_>> {
        self.accesskit.as_ref()?.node(node)
    }

    pub fn has_locator(&self, endpoint: &str) -> bool {
        self.fixture
            .locators
            .iter()
            .any(|(name, _)| *name == endpoint)
    }

    /// Finds an endpoint if present in the current skin. Ambiguous and unknown locators fail.
    pub fn find(&self, endpoint: &str) -> Result<Option<NodeId>, StepError> {
        let locator = self
            .fixture
            .locators
            .iter()
            .find_map(|&(name, locator)| (name == endpoint).then_some(locator))
            .ok_or_else(|| {
                StepError::contract(format!("fixture has no locator for {endpoint:?}"))
            })?;
        let finder = match locator {
            Locator::TestId(id) => Finder::TestId(id),
            Locator::Key(key) => Finder::Key(key),
            Locator::Part { owner_key, part } => {
                return Ok(self
                    .control_state(owner_key)?
                    .and_then(|control| control.part(PartId(part))));
            }
            Locator::ItemPart {
                owner_key,
                part,
                item_key,
            } => {
                let Some(control) = self.control_state(owner_key)? else {
                    return Ok(None);
                };
                let key = RowKey::from_focus_key(item_key)
                    .ok_or_else(|| StepError::contract(format!("invalid item key {item_key:?}")))?;
                let value = key.to_value();
                let mount = self.ui.mounted();
                return Ok(control.parts().iter().find_map(|binding| {
                    let node = binding.node;
                    if binding.owner.part != PartId(part) {
                        return None;
                    }
                    let matches_key = if let Some(text) = key.as_str() {
                        control.part_key(node) == Some(text)
                    } else {
                        mount
                            .and_then(|mount| {
                                mount
                                    .active_prop(&self.ui.store, node, "item_key")
                                    .or_else(|| mount.active_prop(&self.ui.store, node, "key"))
                            })
                            .as_ref()
                            == Some(&value)
                    };
                    matches_key.then_some(node)
                }));
            }
            Locator::NthPart {
                owner_key,
                part,
                index,
            } => {
                let Some(control) = self.control_state(owner_key)? else {
                    return Ok(None);
                };
                return Ok(control
                    .parts()
                    .iter()
                    .filter(|binding| binding.owner.part == PartId(part))
                    .nth(index)
                    .map(|binding| binding.node));
            }
            Locator::TreeRow { owner_key, row_key } => {
                let Some(owner) = self.control_owner(owner_key)? else {
                    return Ok(None);
                };
                let Some(control) = self.ui.base.control(owner) else {
                    return Ok(None);
                };
                return Ok(self
                    .ui
                    .base
                    .tree_view(control)
                    .and_then(|view| view.row_node(row_key)));
            }
            Locator::Control(owner_key) => {
                return self.control_owner(owner_key);
            }
        };
        self.find_unique(&finder)
    }

    pub fn node(&self, endpoint: &str) -> Result<NodeId, StepError> {
        self.find(endpoint)?.ok_or_else(|| {
            StepError::contract(format!("{endpoint:?} is absent from the current surface"))
        })
    }

    fn control_owner(&self, owner_key: &str) -> Result<Option<NodeId>, StepError> {
        if let Some(node) = self.find_unique(&Finder::Key(owner_key))? {
            return Ok(Some(node));
        }
        if let Some(node) = self.find_unique(&Finder::TestId(owner_key))? {
            return Ok(Some(node));
        }
        let matches: Vec<_> = self
            .ui
            .tree
            .node_ids()
            .filter(|&node| {
                self.ui
                    .base
                    .control(node)
                    .and_then(|id| self.ui.base.state(id))
                    .is_some_and(|state| state.spec().tag == owner_key)
            })
            .collect();
        match matches.as_slice() {
            [] => Ok(None),
            [node] => Ok(Some(*node)),
            _ => Err(StepError::contract(format!(
                "control tag {owner_key:?} matched {} nodes",
                matches.len()
            ))),
        }
    }

    fn control_state(
        &self,
        owner_key: &str,
    ) -> Result<Option<&fret_base::ControlState>, StepError> {
        Ok(self
            .control_owner(owner_key)?
            .and_then(|owner| self.ui.base.control(owner))
            .and_then(|control| self.ui.base.state(control)))
    }

    fn find_unique(&self, finder: &Finder<'_>) -> Result<Option<NodeId>, StepError> {
        let matches = finder.find(&self.ui.snapshot());
        match matches.as_slice() {
            [] => Ok(None),
            [node] => Ok(Some(*node)),
            _ => Err(StepError::contract(format!(
                "{finder:?} matched {} nodes",
                matches.len()
            ))),
        }
    }

    /// Applies one interaction and runs the enabled oracles after each resulting frame.
    pub fn step_and_audit<T>(
        &mut self,
        name: &str,
        interact: impl FnOnce(&mut FretTester) -> Result<T, StepError>,
    ) -> Result<T, StepError> {
        self.step(name, |session| interact(&mut session.ui))
    }

    pub fn dispatch(&mut self, name: &str, event: InputEvent) -> Result<InputResponse, StepError> {
        self.step_and_audit(name, |ui| Ok(ui.dispatch(event)))
    }

    /// Routes a native action through the current AccessKit publication and FretTester.
    pub fn accesskit_action(
        &mut self,
        name: &str,
        target: NodeId,
        action: Action,
        data: Option<ActionData>,
    ) -> Result<(), StepError> {
        require(
            self.route_accesskit_action(name, target, action, data)?,
            || format!("controller did not handle AccessKit {action:?} on {target:?}"),
        )
    }

    /// A routed widget action can reject an edit while publishing feedback, as on invalid submit.
    pub(in crate::matrix) fn route_accesskit_action(
        &mut self,
        name: &str,
        target: NodeId,
        action: Action,
        data: Option<ActionData>,
    ) -> Result<bool, StepError> {
        self.step(name, |session| {
            let accesskit = session
                .accesskit
                .as_ref()
                .ok_or_else(|| StepError::contract("AccessKit is disabled"))?;
            let target_node = accesskit.address(target).ok_or_else(|| {
                StepError::contract(format!(
                    "{target:?} has no live AccessKit address for {action:?}"
                ))
            })?;
            let writes_text =
                action == Action::SetValue && matches!(&data, Some(ActionData::Value(_)));
            let result = accesskit.action(
                &mut session.ui.tree,
                ActionRequest {
                    action,
                    target_tree: TreeId::ROOT,
                    target_node,
                    data,
                },
            );
            let editor = match result {
                ActionResult::TextEdited(editor) => Some(editor),
                ActionResult::Handled if writes_text => Some(target),
                ActionResult::Widget(request)
                    if writes_text && request.action == SemanticsActions::EDIT_TEXT =>
                {
                    Some(request.target)
                }
                _ => None,
            };
            if let Some(editor) = editor {
                let ui = &mut session.ui;
                let root = ui.root();
                ui.base.notify_text_edited(
                    &mut ui.tree,
                    &mut ui.store,
                    root,
                    editor,
                    ChangeSource::Programmatic,
                );
            }
            match result {
                ActionResult::Widget(request) => Ok(session.ui.run_semantic_action(request)),
                ActionResult::Handled | ActionResult::TextEdited(_) => Ok(true),
                other => Err(StepError::contract(format!(
                    "AccessKit {action:?} on {target:?} returned {other:?}"
                ))),
            }
        })
    }

    /// Applies the selected disruption at a suite-defined point in the interaction.
    /// Both the loss and restoration of window focus are presented and audited.
    pub fn interrupt(&mut self) -> Result<(), StepError> {
        match self.perturbation {
            Perturbation::WindowBlur => {
                self.dispatch("blur window", InputEvent::WindowFocus(false))?;
                require(!self.ui.tree.window_has_focus(self.ui.root()), || {
                    "window retained focus after blur".into()
                })?;
                self.dispatch("restore window focus", InputEvent::WindowFocus(true))?;
                require(self.ui.tree.window_has_focus(self.ui.root()), || {
                    "window did not regain focus".into()
                })?;
            }
            Perturbation::MidGestureHotReload => {
                let fixture = self.fixture;
                self.step_and_audit("reload fixture", |ui| {
                    require(!fixture.reload.is_empty(), || {
                        "fixture needs a reload source revision".into()
                    })?;
                    ui.reload(
                        fixture
                            .assets
                            .load_revision(fixture.entry, fixture.reload)?,
                    )?;
                    Ok(())
                })?;
            }
            _ => return Ok(()),
        }
        self.perturbed = true;
        Ok(())
    }

    /// Completes the contract and checks that it reached its disruption and closed its edits.
    pub fn finish(&self) -> Result<(), StepError> {
        if self.perturbation.needs_checkpoint() && !self.perturbed {
            return Err(StepError::contract(
                "contract never reached its perturbation checkpoint",
            ));
        }
        if let Some(transactions) = &self.transactions {
            transactions.finish()?;
        }
        Ok(())
    }

    fn step<T>(
        &mut self,
        name: &str,
        interact: impl FnOnce(&mut Self) -> Result<T, StepError>,
    ) -> Result<T, StepError> {
        self.step_index += 1;
        self.step_name.clear();
        self.step_name.push_str(name);
        let result = interact(self)?;
        self.collect_output()?;
        self.present()?;
        Ok(result)
    }

    fn present(&mut self) -> Result<(), StepError> {
        let settle = self.oracles.mask.contains(OracleMask::QUIESCENCE);
        let frame_budget = if settle { self.oracles.frame_budget } else { 1 };
        let mut demand = WakeDemand::Parked;
        for _ in 0..frame_budget {
            // Admit work already scheduled for this surface, leaving new requests queued.
            self.ui.tree.admit_anim_frame_requests(self.ui.root());
            self.ui.pump(self.oracles.frame_step)?;
            self.collect_output()?;
            self.audit_frame()?;
            if !settle {
                return Ok(());
            }
            demand = wake_demand(&self.ui);
            if demand == WakeDemand::Parked && !self.ui.needs_paint() {
                return Ok(());
            }
        }
        let now = self.ui.tree.frame_monotonic_ns();
        let snapshot = self.ui.tree.surface_wake_snapshot(self.ui.root(), now);
        Err(StepError::oracle(
            "quiescence",
            format!(
                "did not settle within {frame_budget} frames (wake={demand:?}, needs_paint={}); {snapshot:?}",
                self.ui.needs_paint()
            ),
        ))
    }

    fn collect_output(&mut self) -> Result<(), StepError> {
        let Output {
            actions,
            cues,
            confirmations,
        } = self.ui.take_output();
        if let Some(transactions) = &mut self.transactions {
            transactions.observe(&self.ui, &actions)?;
        }
        self.output.actions.extend(actions);
        self.output.cues.extend(cues);
        self.output.confirmations.extend(confirmations);
        Ok(())
    }

    fn audit_frame(&mut self) -> Result<(), StepError> {
        if self.oracles.mask.contains(OracleMask::RETAINED_TOPOLOGY) {
            audit_topology(&self.ui)?;
        }
        if self.oracles.mask.contains(OracleMask::FOCUS_SCOPE) {
            audit_focus(&self.ui)?;
        }
        if let Some(accesskit) = &mut self.accesskit {
            accesskit.publish(
                &mut self.ui,
                self.oracles.mask.contains(OracleMask::ACCESS_KIT),
            )?;
        }
        Ok(())
    }
}

fn initial_environment(
    store: &mut DataStore,
    size: (f32, f32),
    perturbation: Perturbation,
) -> SurfaceEnvironment {
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), 1.0, 1.0);
    match perturbation {
        Perturbation::Rtl => {
            let locale = Some("ar");
            store.set_system_locale(locale, document_direction(locale));
        }
        Perturbation::HighContrast => environment.high_contrast = true,
        Perturbation::ReducedMotion => environment.reduced_motion = Some(true),
        Perturbation::TextScale2x => environment = environment.with_font_scale(2.0),
        _ => {}
    }
    environment
}

pub(super) fn require(condition: bool, message: impl FnOnce() -> String) -> Result<(), StepError> {
    if condition {
        Ok(())
    } else {
        Err(StepError::contract(message()))
    }
}

pub(super) fn focused(session: &MatrixSession<'_>, seat: SeatId) -> Option<NodeId> {
    session.tester().tree.focused_for_seat(seat)
}
