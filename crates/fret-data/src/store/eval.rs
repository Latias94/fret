//! Expression evaluation, checked faults, and derived work.

use super::subscriptions::binding_can_run;
use super::*;

data_records! {
    [PartialEq] pub(crate) struct Computed {
        pub expr: Expr, pub max_string_bytes: usize, pub span: SourceSpan, pub authored: bool,
        pub(super) buffered: Option<BufferedFormat>,
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
/// Cumulative checked evaluation faults recorded by the store.
pub struct EvaluationFaultCounts {
    /// Number of operations with a zero divisor.
    pub zero_divisor: u64,
    /// Number of checked integer overflows.
    pub integer_overflow: u64,
    /// Number of non-finite arithmetic results.
    pub non_finite: u64,
    /// Number of clamp calls with inverted bounds.
    pub inverted_clamp: u64,
    /// Number of animation delays outside their admitted range.
    pub animation_delay_out_of_range: u64,
}

impl EvaluationFaultCounts {
    pub(super) fn record(&mut self, fault: crate::expr::EvalFault) {
        use crate::expr::EvalFault::*;
        let count = match fault {
            ZeroDivisor => &mut self.zero_divisor,
            IntegerOverflow => &mut self.integer_overflow,
            NonFinite => &mut self.non_finite,
            InvertedClamp => &mut self.inverted_clamp,
        };
        *count = count.saturating_add(1);
    }
}

pub(crate) fn eval_issue(
    error: EvalError,
    max_bytes: usize,
    span: SourceSpan,
) -> crate::ValidationIssue {
    match error {
        EvalError::StringLimit => SandboxLimit::StringBytes.issue(max_bytes, span),
        EvalError::Arithmetic(fault) => crate::ValidationIssue {
            kind: crate::ValidationKind::Arithmetic(fault),
            span,
            message: fault.to_string(),
        },
        _ => crate::blueprint::invalid(span, error.to_string()).into(),
    }
}

#[derive(Default)]
pub(super) struct ParkedReaders {
    work: SmallVec<[PathId; 4]>,
    seen: FxHashSet<PathId>,
}

pub(super) type Topology = FxHashMap<PathId, DependentList>;
enum DerivedValue {
    Value(UiValue),
    Formatted,
}

#[derive(Debug)]
pub(crate) enum StagedEvalError {
    HostReadAfterWrite,
    StringLimit(usize),
    NonFinite,
    InexactUnsigned,
    InvalidOperand,
    ListScanLimit,
    Arithmetic(crate::expr::EvalFault),
}

impl Computed {
    accessors! {
        pub(crate) fn new(expr: Expr, limit: Option<usize>, span: SourceSpan) -> Self = Self {
            buffered: BufferedFormat::compile(&expr),
            expr, max_string_bytes: limit.unwrap_or(usize::MAX),
            span: limit.map_or(SourceSpan::default(), |_| span),
            authored: false,
        };
    }
}

impl DataStore {
    /// Aggregate presentation faults without expression values or private source locations.
    pub fn evaluation_faults(&self) -> EvaluationFaultCounts {
        self.evaluation_faults
    }

    pub(crate) fn record_presentation_fault(&mut self, fault: crate::expr::EvalFault) {
        self.evaluation_faults.record(fault);
    }

    pub(crate) fn record_animation_delay_faults(&mut self, count: u64) {
        let faults = &mut self.evaluation_faults.animation_delay_out_of_range;
        *faults = faults.saturating_add(count);
    }

    /// Resolves the reads of an event operation, including queued and staged computed values.
    pub(crate) fn evaluate_staged(
        &mut self,
        expr: &Expr,
        staged: &StagedWrites,
        host_writes: &FxHashSet<PathId>,
        (max_bytes, metrics): (usize, NodeMetrics),
        event_input: (MountToken, &UiTree, SeatId, NodeId),
    ) -> Result<UiValue, StagedEvalError> {
        let mut overlay = staged.0.clone();
        self.overlay_event_input(&mut overlay, event_input);
        let mut seen = FxHashSet::default();
        let mut work: SmallVec<[_; 8]> = expr.dependencies().map(|path| (path, false)).collect();
        let state = &self.state;
        while let Some((path, ready)) = work.pop() {
            let parent = state.projection_parent(path);
            let slot = state
                .interner
                .index(path)
                .and_then(|index| state.paths.get(index));
            let computed = slot.and_then(|slot| slot.computed.as_deref());
            if !ready {
                if !seen.insert(path) {
                    continue;
                }
                if host_writes.contains(&path) {
                    return Err(StagedEvalError::HostReadAfterWrite);
                }
                if let Some(parent) = parent {
                    work.extend([(path, true), (parent, false)]);
                } else if let Some(computed) = computed {
                    work.push((path, true));
                    work.extend(computed.expr.dependencies().map(|dep| (dep, false)));
                }
                continue;
            }

            let value = if let Some(parent) = parent {
                let Some(source) = overlay.get(&parent) else {
                    continue;
                };
                state.project_staged_value(path, source)
            } else if let Some(computed) = computed.filter(|computed| {
                slot.is_some_and(|slot| slot.queued)
                    || computed
                        .expr
                        .dependencies()
                        .any(|dep| overlay.contains_key(&dep))
            }) {
                let limit = max_bytes.min(computed.max_string_bytes);
                let value = state.eval_overlay(
                    &computed.expr,
                    &overlay,
                    &mut self.scratch,
                    (limit, NodeMetrics::default()),
                )?;
                if !value_is_finite(&value) {
                    return Err(StagedEvalError::NonFinite);
                }
                value
            } else {
                continue;
            };
            if !state.value_equals(path, &value) || slot.is_some_and(|slot| slot.fault.is_some()) {
                overlay.insert(path, value);
            }
        }
        state.eval_overlay(expr, &overlay, &mut self.scratch, (max_bytes, metrics))
    }

    pub(crate) fn changes_request_readback(
        &mut self,
        staged: &StagedWrites,
        node: NodeId,
        property: &str,
        scope: (MountToken, &UiTree, SeatId, NodeId),
    ) -> bool {
        if staged.0.is_empty() {
            return false;
        }
        let (mount, tree, _, _) = scope;
        let Some(subscriptions) = self.trees.get(&tree.id()) else {
            return false;
        };
        let Some(links) = subscriptions.nodes.get(node) else {
            return false;
        };
        let Some(binding) = links.bindings.iter().find_map(|&id| {
            let binding = &subscriptions.subs.bindings[id];
            (binding.owner == mount && binding.effect.is_none() && binding.prop == property)
                .then_some(&binding.expr)
        }) else {
            return false;
        };
        if binding
            .dependencies()
            .any(|path| self.state.is_redacted(path))
        {
            return false;
        }
        let limit = links.max_string_bytes.unwrap_or(usize::MAX);
        let (direct, compiled);
        let readback = match binding {
            BindingExpr::Direct(path) => {
                direct = Expr::Direct(*path);
                &direct
            }
            BindingExpr::Expr(expr) => {
                compiled = Arc::clone(expr);
                &compiled
            }
        };
        let hosts = FxHashSet::default();
        let inputs = (limit, self.layout_sample(tree, node));
        let before =
            self.evaluate_staged(readback, &StagedWrites::default(), &hosts, inputs, scope);
        let after = self.evaluate_staged(readback, staged, &hosts, inputs, scope);
        matches!((before, after), (Ok(before), Ok(after)) if !values_equal(&before, &after))
    }

    accessors! {
        /// Validates the proposed graph before changing any values, edges, or queued work.
        /// The last replacement for a path wins. Changed expressions invalidate cached results
        /// along their dependent paths before evaluation resumes.
        pub fn replace_computed(&mut self, replacements: impl IntoIterator<Item = (PathId, Option<Expr>)>) -> Result<(), StoreError> = {
            self.reap_dropped_mounts();
            self.replace_computed_internal(replacements.into_iter().map(|(path, expr)| {
                (path, expr.map(|expr| Computed::new(expr, None, SourceSpan::default())))
            }))
        };
    }
    accessors! {
        pub(crate) fn replace_computed_internal(&mut self, replacements: impl IntoIterator<Item = (PathId, Option<Computed>)>) -> Result<(), StoreError> = {
            let mut changes = FxHashMap::default();
            for (path, replacement) in replacements {
                let slot = self.slot(path).ok_or(StoreError::InvalidPath(path))?;
                if replacement.as_ref().is_some_and(|computed| computed.expr.self_metrics() != 0) {
                    return Err(StoreError::NodeLocalLayout(path));
                }
                if slot.computed.as_deref() == replacement.as_ref() {
                    changes.remove(&path);
                    continue;
                }
                let system = self.resolve_path(path).map_or(slot.origin == Token, is_system_token);
                if slot.origin == Asset || self.state.projections.contains_key(&path) || system {
                    return Err(StoreError::InvalidPath(path));
                }
                if slot.extern_refs.is_some() { return Err(StoreError::Extern(path)); }
                changes.insert(path, replacement);
            }
            if changes.is_empty() { return Ok(()); }

            for dep in changes.values().flatten().flat_map(|computed| computed.expr.dependencies()) {
                self.slot(dep).ok_or(StoreError::InvalidPath(dep))?;
            }

            let expressions: FxHashMap<_, _> = self.state.derived_work.paths().iter().chain(changes.keys())
                .filter_map(|&path| {
                    let expr = changes.get(&path).map_or(self.slot(path)?.computed.as_deref(), Option::as_ref)?;
                    Some((path, expr))
                }).collect();
            let mut dependents = FxHashMap::<_, DependentList>::default();
            let mut graph = FxHashMap::<_, SmallVec<[PathId; 2]>>::default();
            let mut ranks = FxHashMap::default();
            let mut ready = Vec::new();
            for (&path, computed) in &expressions {
                let mut remaining = 0_usize;
                for dep in computed.expr.dependencies() {
                    if self.slot(dep).is_none() { continue; }
                    dependents.entry(dep).or_default().insert(path);
                    let source = self.state.row_source_path(dep);
                    if expressions.contains_key(&source) {
                        graph.entry(source).or_default().push(path);
                        remaining += 1;
                    }
                }
                ranks.insert(path, (1_usize, remaining));
                if remaining == 0 { ready.push(path); }
            }
            let mut visited = 0;
            while let Some(path) = ready.pop() {
                visited += 1;
                let rank = ranks[&path].0 + 1;
                for next in graph.get(&path).into_iter().flatten() {
                    let (target, remaining) = ranks.get_mut(next).expect("computed dependent");
                    *target = (*target).max(rank);
                    *remaining -= 1;
                    if *remaining == 0 { ready.push(*next); }
                }
            }
            if visited != ranks.len() { return Err(StoreError::Cycle); }
            let changed_paths = changes.iter().filter_map(|(&path, replacement)| {
                let old = self.slot(path)?.computed.as_ref().map(|computed| &computed.expr);
                let new = replacement.as_ref().map(|computed| &computed.expr);
                (old != new).then_some(path)
            }).collect();
            let mut order: Vec<_> = ranks.into_iter().map(|(path, (rank, _))| (rank, path)).collect();
            order.sort_unstable();
            let paths: Vec<_> = order.into_iter().map(|(_, path)| path).collect();
            let work = RankedWork::new(paths, |index_in_rank, path| {
                self.touch(path);
                let index = self.state.interner.index(path).expect("live computed path");
                let slot = &mut self.state.paths[index];
                slot.rank_index = index_in_rank as u32;
                if let Some(computed) = changes.remove(&path).flatten() {
                    slot.computed = Some(Arc::new(computed));
                    slot.queued = true;
                }
                slot.queued
            });
            let old = (
                mem::replace(&mut self.state.topology, dependents),
                mem::replace(&mut self.state.derived_work, work),
            );
            if let Some(journal) = &mut self.journal { journal.topology.get_or_insert(old); }
            for path in changes.into_keys() {
                self.reset_source(path);
                let index = self.state.interner.index(path).expect("live computed path");
                let slot = &mut self.state.paths[index];
                slot.computed = None;
                slot.queued = false;
                if let Some(attributions) = &mut self.attributions {
                    attributions.take_pending(path, self.privacy_generation, self.journal.as_mut().map(|journal| &mut journal.attributions));
                }
            }
            // The new graph cannot account for values cached under the old dependencies.
            self.clear_derived_cache(changed_paths);
            Ok(())
        };
    }
}

impl DataStore {
    accessors! {
        pub(crate) fn evaluate(&mut self, expr: &Expr, max_bytes: usize) -> Result<UiValue, EvalError> =
            self.state.eval(expr, &mut self.scratch, None, max_bytes);
        pub(crate) fn evaluate_binding(&mut self, expr: &BindingExpr, max_bytes: usize) -> Result<UiValue, EvalError> =
            self.evaluate_node_binding(expr, (max_bytes, NodeMetrics::default()));
        pub(crate) fn evaluate_node_binding(&mut self, expr: &BindingExpr, inputs: (usize, NodeMetrics)) -> Result<UiValue, EvalError> =
            self.state.eval_binding(expr, &mut self.scratch, None, inputs);
        pub(crate) fn evaluate_derived(&mut self, tree: &mut UiTree) -> usize = {
            self.reap_dropped_mounts();
            if self.batch.is_none() {
                self.release_delivered_projections(tree);
            }
            self.prune_surface_environments(tree);
            self.sync_mount_input(tree);
            self.sync_localizer();
            self.sync_tree_language(tree);
            self.settle_on(None, Some(tree)).expect("reactive settling retains bounded values")
        };
        /// Settles shared derived values and patches pending bindings for this tree.
        pub fn flush(&mut self, tree: &mut UiTree) -> FlushStats = {
            let derived = self.evaluate_derived(tree);
            let (mut stats, mut revealed) = self.flush_bindings(tree, derived, None);
            while revealed {
                let derived = self.evaluate_derived(tree);
                let (caught_up, next) = self.flush_bindings(tree, derived, None);
                stats.accumulate(caught_up);
                revealed = next;
            }
            stats
        };
        pub(crate) fn settle(&mut self, validate: Option<&FxHashSet<PathId>>) -> Checked<usize> = self.settle_on(validate, None);
    }
}

impl DataStore {
    pub(crate) fn settle_on(
        &mut self,
        validate: Option<&FxHashSet<PathId>>,
        tree: Option<&UiTree>,
    ) -> Checked<usize> {
        let mut count = 0;
        let mut next = 0;
        while let Some((bit, path)) = self.state.derived_work.next(next) {
            next = bit + 1;
            if tree.is_some_and(|tree| self.only_parked_readers(tree, path)) {
                continue;
            }
            self.touch(path);
            self.state.derived_work.set(bit, false);
            let index = self.state.interner.index(path).expect("live computed path");
            self.state.paths[index].queued = false;
            let state = &self.state;
            let slot = &state.paths[index];
            let computed = slot.computed.as_ref().expect("queued expression");
            let (span, max_bytes, authored) =
                (computed.span, computed.max_string_bytes, computed.authored);
            let value = if let Some(format) = &computed.buffered
                && slot.can_buffer_format()
            {
                format
                    .write(state.value_slots(), &mut self.formatted, max_bytes)
                    .map(|()| DerivedValue::Formatted)
            } else {
                let previous = state.values.text(index).map(|_| &state.values[index]);
                state
                    .eval(&computed.expr, &mut self.scratch, previous, max_bytes)
                    .map(DerivedValue::Value)
            };
            match value {
                Ok(DerivedValue::Value(ref value))
                    if self.state.paths[index]
                        .local_type
                        .as_ref()
                        .is_some_and(|ty| !ty.accepts(value)) =>
                {
                    if validate.is_some_and(|paths| paths.contains(&path)) {
                        return Err(crate::blueprint::invalid(
                            span,
                            "computed value does not match its linked type",
                        )
                        .into());
                    }
                }
                Ok(DerivedValue::Value(ref value)) if !value_is_finite(value) => {}
                Ok(value) => {
                    let cause = self.take_computed_cause(path);
                    let slot = &mut self.state.paths[index];
                    let cleared = slot.fault.take().is_some() && slot.secret.is_none();
                    slot.initialized = true;
                    let changed = match value {
                        DerivedValue::Value(value) => self.write_from(path, value, cause),
                        DerivedValue::Formatted => self.write_formatted(path, index, cause),
                    };
                    if cleared && !changed {
                        self.value_changed_from(path, None, None, cause);
                    }
                }
                Err(EvalError::Arithmetic(fault)) if authored => {
                    self.set_path_fault(path, Some(fault));
                }
                Err(error) if validate.is_some_and(|paths| paths.contains(&path)) => {
                    return Err(eval_issue(error, max_bytes, span));
                }
                // Reactive host updates keep the last successful result and retry on the next change.
                Err(_) => {}
            }
            count += 1;
        }
        Ok(count)
    }

    fn write_formatted(
        &mut self,
        path: PathId,
        index: usize,
        cause: Option<WriteAttribution>,
    ) -> bool {
        if self.state.values.text(index) == Some(self.formatted.as_str()) {
            return false;
        }
        let old = self
            .trees
            .values()
            .any(|tree| {
                tree.subs
                    .paths
                    .get(&path)
                    .is_some_and(|readers| !readers.selectors.is_empty())
            })
            .then(|| self.state.values.owned(index));
        self.state.values.set_text(index, &self.formatted);
        let slot = &mut self.state.paths[index];
        slot.revision = slot.revision.wrapping_add(1);
        self.value_changed_from(path, old.as_ref(), None, cause);
        true
    }

    /// Sets the recoverable read state independently of the last successful value.
    pub(crate) fn set_path_fault(&mut self, path: PathId, fault: Option<EvalFault>) -> bool {
        let Some(index) = self.state.interner.index(path) else {
            return false;
        };
        let cause = self.take_computed_cause(path);
        if self.state.paths[index].fault == fault {
            return false;
        }
        self.touch(path);
        let slot = &mut self.state.paths[index];
        slot.fault = fault;
        if slot.secret.is_none() {
            self.value_changed_from(path, None, None, cause);
        }
        true
    }

    fn take_computed_cause(&mut self, path: PathId) -> Option<WriteAttribution> {
        self.attributions.as_mut()?.take_pending(
            path,
            self.privacy_generation,
            self.journal
                .as_mut()
                .map(|journal| &mut journal.attributions),
        )
    }

    // Only public changes propagate to projections and readers.
    pub(super) fn path_dependents(&self, path: PathId) -> impl Iterator<Item = PathId> + '_ {
        self.state
            .topology
            .get(&path)
            .into_iter()
            .flat_map(DependentList::iter)
            .chain(
                self.state
                    .channel_readers
                    .get(&path)
                    .into_iter()
                    .flat_map(|channels| channels.values().copied()),
            )
            .chain(
                self.nested_vector_readers
                    .get(&path)
                    .into_iter()
                    .flatten()
                    .copied(),
            )
            .chain(
                self.state
                    .rows
                    .get(&path)
                    .into_iter()
                    .flat_map(|lists| lists.values())
                    .flat_map(|rows| rows.values())
                    .flat_map(|row| row.paths.values().copied()),
            )
    }

    pub(super) fn clear_derived_cache(&mut self, mut pending: SmallVec<[PathId; 8]>) {
        let mut visited = FxHashSet::default();
        while let Some(path) = pending.pop() {
            if !visited.insert(path) {
                continue;
            }
            pending.extend(self.path_dependents(path));
            let Some(index) = self.state.interner.index(path) else {
                continue;
            };
            if self.state.paths[index].computed.is_none() || !self.write(path, Null) {
                continue;
            }
            let slot = &mut self.state.paths[index];
            if !slot.queued {
                slot.queued = true;
                self.state.derived_work.set(slot.rank_index as usize, true);
            }
        }
    }

    pub(super) fn value_changed(
        &mut self,
        path: PathId,
        old: Option<&UiValue>,
        row_index: Option<usize>,
    ) {
        self.value_changed_from(path, old, row_index, None);
    }

    pub(super) fn value_changed_from(
        &mut self,
        path: PathId,
        old: Option<&UiValue>,
        row_index: Option<usize>,
        cause: Option<WriteAttribution>,
    ) {
        let cause = cause.or_else(|| {
            self.attributions.as_ref()?;
            let epoch = self.batch.as_ref().map(|batch| batch.id);
            Some(WriteAttribution::new(
                WriteSource::Runtime,
                path,
                epoch,
                None,
            ))
        });
        let mut pending = mem::take(&mut self.projection_work);
        self.enqueue_value_change(path, old, row_index, cause, &mut pending);
        while let Some((path, value, parent)) = pending.pop() {
            if let Some(Some(old)) = self.replace_value(path, value) {
                self.enqueue_value_change(
                    path,
                    Some(&old),
                    None,
                    cause.map(|cause| cause.through(parent)),
                    &mut pending,
                );
            }
        }
        self.projection_work = pending;
    }

    fn enqueue_value_change(
        &mut self,
        path: PathId,
        old: Option<&UiValue>,
        row_index: Option<usize>,
        cause: Option<WriteAttribution>,
        pending: &mut ProjectionUpdates,
    ) {
        self.value_revision = self.value_revision.wrapping_add(1);
        self.bundle_changes.changed(path);
        if self.journal.is_none() {
            self.notify(path, old, row_index.is_none());
        }
        let state = &mut self.state;
        let mut attributions = self.attributions.as_mut().zip(cause);
        if let Some((attributions, cause)) = &mut attributions {
            cause.revision =
                state.paths[state.interner.index(path).expect("changed path")].revision;
            attributions.record(
                path,
                (self.privacy_generation, *cause),
                self.journal
                    .as_mut()
                    .map(|journal| &mut journal.attributions),
            );
        }
        for next in state
            .topology
            .get(&path)
            .into_iter()
            .flat_map(DependentList::iter)
        {
            let idx = state.interner.index(next).expect("live computed reader");
            if let Some((attributions, cause)) = &mut attributions {
                attributions.queue(
                    next,
                    (self.privacy_generation, cause.through(path)),
                    self.journal
                        .as_mut()
                        .map(|journal| &mut journal.attributions),
                );
            }
            if !state.paths[idx].queued {
                if let Some(journal) = &mut self.journal {
                    journal.save(state, next);
                }
                let slot = &mut state.paths[idx];
                slot.queued = true;
                state.derived_work.set(slot.rank_index as usize, true);
            }
        }
        pending.extend(
            self.state
                .projected_values(path, row_index)
                .into_iter()
                .map(|(id, value)| (id, value, path)),
        );
        if let Some(readers) = self.state.channel_readers.get(&path) {
            let value = value_at(self.state.value_slots(), path);
            pending.extend(
                readers
                    .iter()
                    .map(|(&(channel, _), &id)| (id, channel.project(value).unwrap_or(Null), path)),
            );
        }
        if let Some(readers) = self.nested_vector_readers.get(&path) {
            let value = value_at(self.state.value_slots(), path);
            pending.extend(readers.iter().map(|&id| {
                let value = self.value_lenses[&id]
                    .vector_input(value)
                    .and_then(|(vector, channel)| channel.project(vector))
                    .unwrap_or(Null);
                (id, value, path)
            }));
        }
    }
}

impl StoreState {
    pub(super) fn value_equals(&self, path: PathId, value: &UiValue) -> bool {
        match self.interner.index(path) {
            Some(index) => self.value_equals_at(index, value),
            None => *value == Null,
        }
    }

    pub(super) fn value_equals_at(&self, index: usize, value: &UiValue) -> bool {
        self.values.equals(index, value, |left, right| {
            self.paths[index].values_equal(left, right)
        })
    }

    pub(super) fn is_redacted(&self, path: PathId) -> bool {
        let mut pending = SmallVec::<[PathId; 8]>::from_slice(&[path]);
        let mut visited = FxHashSet::default();
        while let Some(path) = pending.pop() {
            let Some(index) = self.interner.index(path) else {
                return true;
            };
            if self.paths[index].secret.is_some() {
                return true;
            }
            let mut deps = self.privacy_dependencies(path).peekable();
            if deps.peek().is_some() && visited.insert(path) {
                pending.extend(deps);
            }
        }
        false
    }

    pub(super) fn privacy_dependencies(&self, path: PathId) -> impl Iterator<Item = PathId> + '_ {
        let slot = self.interner.index(path).map(|index| &self.paths[index]);
        slot.and_then(|slot| slot.computed.as_deref())
            .into_iter()
            .flat_map(|computed| computed.expr.dependencies())
            .chain(
                slot.and_then(|slot| slot.state_default.as_deref())
                    .into_iter()
                    .flat_map(|expr| expr.dependencies()),
            )
            .chain(self.projection_parent(path))
    }

    fn eval_overlay(
        &self,
        expr: &Expr,
        overlay: &FxHashMap<PathId, UiValue>,
        scratch: &mut EvalScratch,
        (max_bytes, metrics): (usize, NodeMetrics),
    ) -> Result<UiValue, StagedEvalError> {
        expr.evaluate_with_metrics(
            self.value_slots().with_staged(overlay),
            self.localizer.as_deref(),
            scratch,
            None,
            (max_bytes, metrics),
        )
        .map_err(|error| match error {
            EvalError::StringLimit => StagedEvalError::StringLimit(max_bytes),
            EvalError::InexactUnsigned => StagedEvalError::InexactUnsigned,
            EvalError::InvalidOperand => StagedEvalError::InvalidOperand,
            EvalError::ListScanLimit => StagedEvalError::ListScanLimit,
            EvalError::Arithmetic(fault) => StagedEvalError::Arithmetic(fault),
        })
    }

    accessors! {
        pub(super) fn value_slots(&self) -> ValueSlots<'_> = ValueSlots::interned(&self.interner, &self.values, &self.paths);
        fn eval(&self, expr: &Expr, scratch: &mut EvalScratch, previous: Option<&UiValue>, max_bytes: usize) -> Result<UiValue, EvalError> =
            match expr {
                Expr::Direct(path) => {
                    let value = self.value_slots().read_owned(*path)?;
                    if value.as_str().is_some_and(|text| text.len() > max_bytes) { return Err(EvalError::StringLimit); }
                    Ok(value)
                }
                _ => expr.evaluate_limited(self.value_slots(), self.localizer.as_deref(), scratch, previous, max_bytes),
            };
        pub(super) fn eval_binding(&self, expr: &BindingExpr, scratch: &mut EvalScratch, previous: Option<&UiValue>, (max_bytes, metrics): (usize, NodeMetrics)) -> Result<UiValue, EvalError> = match expr {
            BindingExpr::Direct(path) => {
                let value = self.value_slots().read_owned(*path)?;
                if !value.strings_fit(max_bytes) { return Err(EvalError::StringLimit); }
                Ok(value)
            }
            BindingExpr::Expr(expr) => expr.evaluate_with_metrics(self.value_slots(), self.localizer.as_deref(), scratch, previous, (max_bytes, metrics)),
        };
    }
}

impl DataStore {
    fn only_parked_readers(&mut self, tree: &UiTree, path: PathId) -> bool {
        if self
            .slot(path)
            .and_then(|slot| slot.computed.as_ref())
            .is_none_or(|computed| !computed.authored)
        {
            return false;
        }
        let ParkedReaders { work, seen } = &mut self.parked_readers;
        work.clear();
        work.push(path);
        seen.clear();
        let mut parked = false;
        while let Some(path) = work.pop() {
            if !seen.insert(path) {
                continue;
            }
            if self.watches.contains_key(&path) || self.row_watches.contains_key(&path) {
                return false;
            }
            for (&tree_id, partition) in &self.trees {
                let Some(readers) = partition.subs.paths.get(&path) else {
                    continue;
                };
                if tree_id != tree.id() {
                    return false;
                }
                for &(id, _) in readers
                    .direct
                    .iter()
                    .chain(readers.selectors.values().flatten())
                {
                    let binding = &partition.subs.bindings[id];
                    if tree.kind(binding.node).is_none() {
                        continue;
                    }
                    if binding_can_run(tree, binding, &self.mounts) {
                        return false;
                    }
                    parked = true;
                }
            }
            for reader in self
                .state
                .topology
                .get(&path)
                .into_iter()
                .flat_map(DependentList::iter)
            {
                if self
                    .state
                    .interner
                    .index(reader)
                    .and_then(|index| self.state.paths[index].computed.as_ref())
                    .is_some_and(|computed| !computed.authored)
                {
                    return false;
                }
                work.push(reader);
            }
        }
        parked
    }
}
