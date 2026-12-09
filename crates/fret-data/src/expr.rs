//! Static dependencies and reusable evaluation for binding expressions.

use crate::{
    i18n::{L10nRequest, Localizer},
    macros::{accessors, data_records},
    value::{PathId, UiValue, ValueKey, ValueKind, ValueSlots},
};
use CompiledExpr::{Direct, Format, Localize, StackOps};
use UiValue::{Bool, F64, I64, Null, Str, U64};
use ops::{ExprOp, ExprOp::*, number};
use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};
use smol_str::SmolStr;
use std::{
    borrow::Cow,
    cell::Cell,
    fmt::{self, Write},
    slice,
    sync::Arc,
};
use thiserror::Error;

mod compiler;
mod finite;
mod ops;
mod path;
pub(crate) mod wire;

pub(crate) use compiler::valid_calc_length;
#[cfg(feature = "source")]
pub(crate) use compiler::valid_track_bound;
pub use compiler::{
    CasePayload, CatalogSignature, EnumCase, ExprOptions, ExprType, LocalizationProfile,
    MatchDomain, PatternCase, PatternSelection, PatternType, TypedPattern,
};
#[cfg(feature = "source")]
pub(crate) use compiler::{
    LinkContext, decode_string, leaf_literal, parse_body, query_path,
    requires_concrete_intrinsic_args, validate_expression_fragment,
};
pub use compiler::{PatternBinding, ProductSelection};
pub(crate) use compiler::{encode_grid_tracks, valid_track_text};
#[cfg(feature = "source")]
pub(crate) use ops::index_key_error;
pub use path::{PathAccess, PathAccessError, VectorChannel, resolve_path_access};

/// Layout calculation programs travel in an aggregate value without exposing
/// their instruction cells to the authored collection type system.
pub(crate) fn value_kind(value: &UiValue) -> ValueKind {
    if fret_core::layout::CalcLengths::has_expression_tag(value) {
        ValueKind::Length
    } else {
        value.into()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelfMetric {
    Width,
    Height,
    ContentWidth,
    ContentHeight,
    AvailableWidth,
    AvailableHeight,
}

impl SelfMetric {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "$self.width" => Some(Self::Width),
            "$self.height" => Some(Self::Height),
            "$self.content-width" => Some(Self::ContentWidth),
            "$self.content-height" => Some(Self::ContentHeight),
            "$self.available-width" | "--available-width" => Some(Self::AvailableWidth),
            "$self.available-height" | "--available-height" => Some(Self::AvailableHeight),
            _ => None,
        }
    }

    fn value(self, metrics: NodeMetrics) -> UiValue {
        let extent = match self {
            Self::AvailableWidth => metrics.available.map(|size| size[0]),
            Self::AvailableHeight => metrics.available.map(|size| size[1]),
            _ => Some(metrics.layout[self as usize]),
        };
        extent.map_or(Null, |extent| F64(f64::from(extent)))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct NodeMetrics {
    pub(crate) layout: [f32; 4],
    pub(crate) available: Option<[f32; 2]>,
}

fn format_operand(ty: ExprType, precision: bool) -> bool {
    !ty.nullable
        && (matches!(ty.kind, ValueKind::I64 | ValueKind::U64 | ValueKind::F64)
            || !precision && ty.kind == ValueKind::Str)
}

impl NodeMetrics {
    pub(crate) const LAYOUT: u8 = (1 << SelfMetric::AvailableWidth as u8) - 1;
    pub(crate) const PLACEMENT: u8 =
        (1 << SelfMetric::AvailableWidth as u8) | (1 << SelfMetric::AvailableHeight as u8);

    pub(crate) fn changes(self, previous: Self) -> u8 {
        let layout = self
            .layout
            .into_iter()
            .zip(previous.layout)
            .enumerate()
            .fold(0, |mask, (index, (next, old))| {
                mask | (u8::from(next != old) << index)
            });
        let axis = |index| {
            self.available.map(|size| size[index]) != previous.available.map(|size| size[index])
        };
        layout
            | (u8::from(axis(0)) << SelfMetric::AvailableWidth as u8)
            | (u8::from(axis(1)) << SelfMetric::AvailableHeight as u8)
    }
}

type ArgNames = SmallVec<[SmolStr; 4]>;
type Ops = SmallVec<[ExprOp; 8]>;

/// Identifies the expansion that issued a lexical reference. Scope ordinals are local to it.
#[derive(Debug, Clone)]
pub(crate) struct NodeRefEpoch(Arc<str>);

impl NodeRefEpoch {
    fn new() -> Self {
        let id = smol_str::format_smolstr!("{}", crate::store::next_id());
        Self(Arc::from(id.as_str()))
    }

    pub(crate) fn target<'a>(&self, value: &'a UiValue) -> Option<(usize, &'a str)> {
        let [Str(epoch), U64(scope), Str(handle)] = value.as_list()? else {
            return None;
        };
        // Only the expansion can issue this marker. An equal wire string has its own allocation.
        if !Arc::ptr_eq(epoch, &self.0) {
            return None;
        }
        Some((usize::try_from(*scope).ok()?, handle.strip_prefix('#')?))
    }
}

fn scoped_node_ref(target: &Arc<[UiValue; 3]>, max_bytes: usize) -> Result<UiValue, EvalError> {
    let [_, _, handle] = target.as_ref();
    if handle.as_str().is_some_and(|text| text.len() > max_bytes) {
        return Err(EvalError::StringLimit);
    }
    let target = Arc::clone(target);
    Ok(UiValue::List(target))
}

#[derive(Clone, Copy)]
pub(crate) enum ActionResult<'a> {
    Name(&'a str),
    Path(PathId),
}

type ActionResults<'a> = SmallVec<[ActionResult<'a>; 2]>;

data_records! {
    /// An expression with resolved paths and bytecode ready for evaluation.
    [Clone, PartialEq] pub enum CompiledExpr {
        /// Reads a single interned path.
        Direct(PathId),
        /// Formats interpolated text from bytecode.
        Format(ExprCode),
        /// Evaluates a stack program.
        StackOps(ExprCode),
        /// Looks up and formats a localized message.
        Localize {
            /// Message identifier in the catalog.
            key: SmolStr,
            /// Optional message attribute.
            attr: Option<SmolStr>,
            /// Named arguments and localization options.
            args: Box<LocalizeArgs>,
            /// Fallback content if localization cannot resolve the message.
            fallback: Option<SmolStr>
        },
    }
    /// Buffers retained across evaluations by the data store.
    [Default] pub struct EvalScratch { text: String, localized: String, stack: SmallVec<[UiValue; 8]>, payloads: SmallVec<[UiValue; 4]>, }
}
/// Localization metadata and the program that supplies its arguments and fallback.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalizeArgs {
    program: Program<ArgNames>,
    domain: Option<SmolStr>,
    context: Option<SmolStr>,
    has_plural: bool,
    inline_count: usize,
    record_args: bool,
    range: Option<(u32, u32)>,
}

/// Static metadata for a translation lookup in a compiled expression.
#[derive(Debug, Clone, Copy)]
pub struct LocalizationCall<'a> {
    /// Message identifier in the catalog.
    pub key: &'a str,
    /// Optional message attribute.
    pub attr: Option<&'a str>,
    /// Explicit catalog domain, when present.
    pub domain: Option<&'a str>,
    /// Argument names in the authored order.
    pub names: &'a [SmolStr],
    /// Whether the call supplies a grammatical context.
    pub has_context: bool,
    /// Whether the call supplies a plural count.
    pub has_plural: bool,
    /// Number of declared inline placeholders.
    pub inline_count: usize,
    /// Absolute UTF-8 byte offsets (start, exclusive end) for a call.
    pub range: Option<(u32, u32)>,
}

impl LocalizeArgs {
    fn split(&self) -> (&[ExprOp], Option<&ExprOp>) {
        let count = if self.record_args {
            1
        } else {
            self.program.names.len()
        } + usize::from(self.has_plural);
        let (args, fallback) = self.program.ops.split_at(count);
        (args, fallback.first())
    }
}
/// Compiled operations and their static store dependencies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExprCode(Program<()>);

#[derive(Debug, Default, Clone, PartialEq)]
struct Program<A> {
    ops: Ops,
    deps: SmallVec<[PathId; 4]>,
    names: A,
    metrics: u8,
}

/// A lexical frame. Arguments are evaluated by the caller before the frame opens.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExpressionScope {
    keep: Arc<[bool]>,
    bindings: Vec<(bool, CompiledExpr)>,
    tail: CompiledExpr,
    result: Option<ExprType>,
    deps: SmallVec<[PathId; 4]>,
    metrics: u8,
    /// Pure calls share their body, so charge its expanded cost without traversing the DAG.
    pure_cost: Option<usize>,
}

impl ExpressionScope {
    fn new(
        keep: Arc<[bool]>,
        bindings: Vec<(bool, CompiledExpr)>,
        tail: CompiledExpr,
        result: Option<ExprType>,
        pure: bool,
    ) -> Self {
        let mut scope = Self {
            keep,
            bindings,
            tail,
            result,
            deps: SmallVec::new(),
            metrics: 0,
            pure_cost: None,
        };
        for expr in scope
            .bindings
            .iter()
            .map(|(_, expr)| expr)
            .chain([&scope.tail])
        {
            for path in expr.dependencies() {
                if !scope.deps.contains(&path) {
                    scope.deps.push(path);
                }
            }
            scope.metrics |= expr.self_metrics();
        }
        if pure {
            scope.pure_cost = Some(scope.expressions().fold(1usize, |cost, expr| {
                cost.saturating_add(expr.op_count(&mut |_| 1))
            }));
        }
        scope
    }

    fn expressions(&self) -> impl Iterator<Item = &CompiledExpr> {
        self.bindings
            .iter()
            .map(|(_, expr)| expr)
            .chain([&self.tail])
    }

    fn expressions_mut(&mut self) -> impl Iterator<Item = &mut CompiledExpr> {
        self.bindings
            .iter_mut()
            .map(|(_, expr)| expr)
            .chain([&mut self.tail])
    }

    fn substitute(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> Self {
        Self::new(
            Arc::clone(&self.keep),
            self.bindings
                .iter()
                .map(|(keep, expr)| (*keep, expr.substitute(map)))
                .collect(),
            self.tail.substitute(map),
            self.result,
            false,
        )
    }
}

impl<A> Program<A> {
    accessors! {
        fn pack(ops: Ops, names: A, locale: bool) -> Self = {
            let include_locale = locale && !ops.is_empty();
            let mut deps = SmallVec::from_iter(include_locale.then_some(PathId::LOCALE_REV));
            for &path in ops.iter().flat_map(ExprOp::paths) {
                deps.extend((!deps.contains(&path)).then_some(path));
            }
            let metrics = ops.iter().fold(0, |mask, op| mask | match op {
                Metric(metric) => 1 << (*metric as u8),
                Nested(expr) => expr.self_metrics(),
                Match(table) => table.program.metrics,
                Scope(scope, _) => scope.metrics,
                _ => 0,
            });
            Self { ops, deps, names, metrics }
        };
        fn operands(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> Ops =
            Ops::from_iter(self.ops.iter().map(|op| match op {
                Path(path) => map(*path).into_operand(),
                Nested(expr) => expr.substitute(map).into_operand(),
                Match(table) => Match(Arc::new(table.substitute(map))),
                Scope(scope, limits) if !scope.deps.is_empty() => Scope(Arc::new(scope.substitute(map)), *limits),
                op => op.clone(),
            }));
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("expression at byte {offset}: {message}")]
/// An error while compiling an expression fragment.
pub struct ExprError {
    /// Byte offset within the fragment.
    pub offset: usize,
    /// Description of the invalid expression.
    pub message: &'static str,
}

type Parsed<T> = Result<T, ExprError>;
type Syntax<T> = Result<T, &'static str>;

#[cfg(not(feature = "source"))]
const SOURCE_REQUIRED: ExprError = ExprError {
    offset: 0,
    message: "Fret source compilation requires the `source` feature",
};

#[cfg(not(feature = "source"))]
pub(crate) fn validate_expression_fragment(_: &str, _: crate::ParseLimits) -> Parsed<()> {
    Err(SOURCE_REQUIRED)
}

#[cfg(not(feature = "source"))]
impl CompiledExpr {
    pub(crate) fn compile_expr_with_access(
        _: &str,
        _: impl FnMut(&str) -> Result<PathAccess<PathId>, PathAccessError>,
    ) -> Parsed<Self> {
        Err(SOURCE_REQUIRED)
    }
}

impl CompiledExpr {
    accessors! {
        /// Creates an expression with a constant value and no dependencies.
        pub fn literal(value: UiValue) -> Self = Self::stack(smallvec![Literal(value)]);
        pub(crate) fn constant(&self) -> Option<&UiValue> = {
            let StackOps(code) = self else { return None };
            let [Literal(value)] = code.0.ops.as_slice() else { return None };
            Some(value)
        };
        pub(crate) fn direct_path(&self) -> Option<PathId> = match self {
            Direct(path) => Some(*path),
            _ => None,
        };
        pub(crate) fn project(&self, fields: &str) -> Self =
            Self::stack(smallvec![self.clone().into_operand(), Field(fields.into())]);
        fn paths(&self) -> &[PathId] = match self {
            Direct(path) => slice::from_ref(path),
            Format(code) | StackOps(code) => &code.0.deps,
            Localize { args, .. } if !args.program.deps.is_empty() => &args.program.deps,
            Localize { .. } => &[PathId::LOCALE_REV],
        };
        fn into_operand(self) -> ExprOp = match self {
            Direct(path) => Path(path),
            StackOps(mut code) if matches!(code.0.ops.as_slice(), [Literal(_) | Path(_) | Metric(_) | MatchPayload(..) | NodeRef(..) | ScopedNodeRef(_)]) => code.0.ops.remove(0),
            _ => Nested(Arc::new(self)),
        };
        pub(crate) fn length_or(primary: &Arc<Self>, fallback: Option<Arc<Self>>, seed: &UiValue, clear: bool) -> Arc<Self> =
            Arc::new(Self::stack(smallvec![Nested(primary.clone()), fallback.map_or_else(|| Literal(seed.clone()), Nested), LengthOr(clear)]));
        fn stack(mut ops: Ops) -> Self = {
            if matches!(ops.as_slice(), [Nested(_)]) && let Some(Nested(expr)) = ops.pop() {
                return Arc::unwrap_or_clone(expr);
            }
            match ops.as_slice() {
                [Path(path)] => Direct(*path),
                [Literal(value), op @ Field(_)] => Self::literal(op.evaluate(slice::from_ref(value))),
                _ => StackOps(ExprCode(Program::pack(ops, (), false))),
            }
        };
        /// Compiles a source expression with a whole-path resolver.
        /// Use [`Self::compile_expr_with_access`] to resolve declared vector channels.
        #[cfg(feature = "source")]
        pub fn compile_expr(source: &str, mut resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> =
            Self::compile_expr_with_access(source, |path| PathAccess::resolve(path, |_| None).map(|access| access.map_base(&mut resolve)));
        /// Compiles a format string or interpolation fragment using a whole-path resolver.
        #[cfg(feature = "source")]
        pub fn compile_template(source: &str, mut resolve: impl FnMut(&str) -> PathId) -> Parsed<Self> =
            Self::compile_template_with_access(source, |path| PathAccess::resolve(path, |_| None).map(|access| access.map_base(&mut resolve)));
        /// Lists each static path once, including the locale revision for translations.
        pub fn dependencies(&self) -> impl Iterator<Item = PathId> + '_ = self.paths().iter().copied();
        pub(crate) fn self_metrics(&self) -> u8 = match self {
            Direct(_) => 0,
            Format(code) | StackOps(code) => code.0.metrics,
            Localize { args, .. } => args.program.metrics,
        };
        /// Evaluates against dense path slots. Missing paths and invalid operations yield `Null`.
        pub fn evaluate(&self, values: &[UiValue], localizer: Option<&dyn Localizer>, scratch: &mut EvalScratch,
            previous: Option<&UiValue>) -> UiValue = self.evaluate_limited(ValueSlots::dense(values), localizer, scratch, previous, usize::MAX).unwrap_or(Null);
    }

    pub(crate) fn record(fields: Vec<(SmolStr, Self)>) -> Self {
        let (names, mut ops): (Vec<_>, Ops) = fields
            .into_iter()
            .map(|(name, expr)| (name, expr.into_operand()))
            .unzip();
        ops.push(IntrinsicCall(compiler::Intrinsic::Record(names.into())));
        Self::stack(ops)
    }

    pub(crate) fn grid_tracks(self) -> Self {
        Self::stack(smallvec![
            self.into_operand(),
            IntrinsicCall(compiler::Intrinsic::GridTracks),
        ])
    }

    #[cfg(feature = "source")]
    pub(crate) fn check_expanded_budget(&self, limit: usize) -> bool {
        self.op_count(&mut |_| 1) <= limit
    }

    pub(crate) fn uses_structured_rich_text(&self) -> bool {
        let ops = match self {
            Direct(_) => return false,
            StackOps(code) | Format(code) => &code.0.ops,
            Localize { args, .. } => &args.program.ops,
        };
        ops.iter().any(|op| match op {
            RichSpans => true,
            Nested(expr) => expr.uses_structured_rich_text(),
            Scope(scope, _) => scope.expressions().any(Self::uses_structured_rich_text),
            Match(table) => table.branches().any(Self::uses_structured_rich_text),
            _ => false,
        })
    }

    /// Evaluates the expression and reports failed checked numeric conversions.
    pub fn try_evaluate(
        &self,
        values: &[UiValue],
        localizer: Option<&dyn Localizer>,
        scratch: &mut EvalScratch,
    ) -> Result<UiValue, EvalError> {
        self.evaluate_limited(
            ValueSlots::dense(values),
            localizer,
            scratch,
            None,
            usize::MAX,
        )
        .map_err(|error| match error {
            EvalError::Arithmetic(_) => EvalError::InvalidOperand,
            error => error,
        })
    }

    /// Evaluates a expression while preserving nulls and domain faults.
    /// Resource limits and invalid runtime operands remain errors outside recovery.
    pub fn evaluate_outcome(
        &self,
        values: &[UiValue],
        localizer: Option<&dyn Localizer>,
        scratch: &mut EvalScratch,
    ) -> Result<EvalOutcome, EvalError> {
        match self.evaluate_limited(
            ValueSlots::dense(values),
            localizer,
            scratch,
            None,
            usize::MAX,
        ) {
            Ok(Null) => Ok(EvalOutcome::Null),
            Ok(value) => Ok(EvalOutcome::Value(value)),
            Err(EvalError::Arithmetic(fault)) => Ok(EvalOutcome::Fault(fault)),
            Err(error) => Err(error),
        }
    }

    /// Creates an expression for an already-resolved path.
    pub fn from_path_access(access: PathAccess<PathId>) -> Self {
        match access.channel {
            Some(channel) => Self::stack(smallvec![Path(access.base), Channel(channel)]),
            None => Direct(access.base),
        }
    }

    pub(crate) fn read_only(self) -> Self {
        if self.path_access().is_some() {
            StackOps(ExprCode(Program::pack(
                smallvec![Nested(Arc::new(self))],
                (),
                false,
            )))
        } else {
            self
        }
    }

    pub(crate) fn lexical_node_ref(scope: usize, handle: &str) -> Self {
        let text = smol_str::format_smolstr!("#{handle}");
        Self::stack(smallvec![NodeRef(scope, Arc::from(text.as_str()))])
    }

    /// Materialize lexical targets for semantic relations. Other consumers still read `#handle`.
    pub(crate) fn scope_node_refs(&mut self, epoch: &mut Option<NodeRefEpoch>) {
        if let StackOps(code) = self {
            for op in &mut code.0.ops {
                match op {
                    NodeRef(scope, handle) => {
                        let epoch = epoch.get_or_insert_with(NodeRefEpoch::new);
                        *op = ScopedNodeRef(Arc::new([
                            Str(Arc::clone(&epoch.0)),
                            U64(*scope as u64),
                            Str(Arc::clone(handle)),
                        ]));
                    }
                    Nested(expr) => Arc::make_mut(expr).scope_node_refs(epoch),
                    Match(table) => {
                        for op in &mut Arc::make_mut(table).program.ops {
                            if let Nested(expr) = op {
                                Arc::make_mut(expr).scope_node_refs(epoch);
                            }
                        }
                    }
                    Scope(scope, _) if !scope.deps.is_empty() => {
                        for expr in Arc::make_mut(scope).expressions_mut() {
                            expr.scope_node_refs(epoch);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Returns the access encoded by a single path or resolved vector component.
    pub fn path_access(&self) -> Option<PathAccess<PathId>> {
        match self {
            Direct(base) => Some(PathAccess::whole(*base)),
            StackOps(code) => match code.0.ops.as_slice() {
                [Path(base), Coerce(ValueKind::F64)] => Some(PathAccess::whole(*base)),
                [Path(base), Channel(channel)]
                | [Path(base), Channel(channel), Coerce(ValueKind::F64)] => Some(PathAccess {
                    base: *base,
                    channel: Some(*channel),
                }),
                _ => None,
            },
            _ => None,
        }
    }

    /// Lists static path reads, including accesses inside interpolations and
    /// localization operands. Dynamic indexing reads the base path. An access
    /// may appear more than once if the expression reads it repeatedly.
    pub fn path_accesses(&self) -> impl Iterator<Item = PathAccess<PathId>> + use<> {
        let mut accesses = SmallVec::<[_; 4]>::new();
        self.collect_path_accesses(&mut accesses);
        accesses.into_iter()
    }

    fn collect_path_accesses(&self, accesses: &mut SmallVec<[PathAccess<PathId>; 4]>) {
        let ops = match self {
            Direct(path) => {
                accesses.push(PathAccess::whole(*path));
                return;
            }
            Format(code) | StackOps(code) => &code.0.ops,
            Localize { args, .. } => {
                accesses.push(PathAccess::whole(PathId::LOCALE_REV));
                &args.program.ops
            }
        };
        for (index, op) in ops.iter().enumerate() {
            match op {
                Path(base) => accesses.push(PathAccess {
                    base: *base,
                    channel: match ops.get(index + 1) {
                        Some(Channel(channel)) => Some(*channel),
                        _ => None,
                    },
                }),
                Nested(expr) => expr.collect_path_accesses(accesses),
                Match(table) => table
                    .branches()
                    .for_each(|expr| expr.collect_path_accesses(accesses)),
                Scope(scope, _) if !scope.deps.is_empty() => scope
                    .expressions()
                    .for_each(|expr| expr.collect_path_accesses(accesses)),
                _ => {}
            }
        }
    }

    /// Visits every translation lookup, including conditional branches, arguments, and fallbacks.
    pub fn visit_localizations<'a>(&'a self, mut visit: impl FnMut(LocalizationCall<'a>)) {
        self.walk_localizations(&mut visit);
    }

    fn walk_localizations<'a>(&'a self, visit: &mut impl FnMut(LocalizationCall<'a>)) {
        let ops = match self {
            Direct(_) => return,
            Format(code) | StackOps(code) => &code.0.ops,
            Localize {
                key, attr, args, ..
            } => {
                visit(LocalizationCall {
                    key,
                    attr: attr.as_deref(),
                    domain: args.domain.as_deref(),
                    names: &args.program.names,
                    has_context: args.context.is_some(),
                    has_plural: args.has_plural,
                    inline_count: args.inline_count,
                    range: args.range,
                });
                &args.program.ops
            }
        };
        for op in ops {
            match op {
                Nested(expr) => expr.walk_localizations(visit),
                Match(table) => table
                    .branches()
                    .for_each(|expr| expr.walk_localizations(visit)),
                Scope(scope, _) if scope.deps.contains(&PathId::LOCALE_REV) => scope
                    .expressions()
                    .for_each(|expr| expr.walk_localizations(visit)),
                _ => {}
            }
        }
    }

    /// Lists string literals and whole paths that can supply the expression result.
    /// Branch conditions and operands consumed by other operations are discarded.
    pub(crate) fn action_results(&self) -> ActionResults<'_> {
        self.action_results_in(&mut Vec::new())
    }

    fn action_results_in<'a>(&'a self, locals: &mut Vec<ActionResults<'a>>) -> ActionResults<'a> {
        let ops = match self {
            Direct(path) => return smallvec![ActionResult::Path(*path)],
            StackOps(code) => &code.0.ops,
            Format(_) | Localize { .. } => return SmallVec::new(),
        };
        let mut stack = SmallVec::<[ActionResults<'_>; 8]>::new();
        let mut joins = FxHashMap::<usize, ActionResults<'_>>::default();
        for (cursor, op) in ops.iter().enumerate() {
            if let Some(results) = joins.remove(&cursor) {
                stack.last_mut().expect("branch result").extend(results);
            }
            let result = match op {
                Path(path) => smallvec![ActionResult::Path(*path)],
                Metric(_) => SmallVec::new(),
                MatchPayload(depth, _) => {
                    locals.iter().rev().nth(*depth).cloned().unwrap_or_default()
                }
                Try(_) => continue,
                Literal(Str(name)) | NodeRef(_, name) => smallvec![ActionResult::Name(name)],
                Literal(_) | ScopedNodeRef(_) => SmallVec::new(),
                Nested(expr) => expr.action_results_in(locals),
                Match(table) => {
                    let start = stack.len().saturating_sub(table.arity);
                    let inputs = stack.drain(start..).collect::<SmallVec<[_; 8]>>();
                    let base = locals.len();
                    let mut results = ActionResults::new();
                    for (pattern, branch) in table.program.names.iter().zip(table.branches()) {
                        for slot in 0..pattern.bindings().len() {
                            locals.push(
                                pattern
                                    .direct_captures(slot)
                                    .filter_map(|column| inputs.get(column))
                                    .flatten()
                                    .copied()
                                    .collect(),
                            );
                        }
                        results.extend(branch.action_results_in(locals));
                        locals.truncate(base);
                    }
                    results
                }
                Scope(scope, _) => {
                    let start = stack.len().saturating_sub(scope.keep.len());
                    let base = locals.len();
                    locals.extend(
                        stack
                            .drain(start..)
                            .zip(scope.keep.iter())
                            .filter_map(|(result, keep)| keep.then_some(result)),
                    );
                    for (keep, expr) in &scope.bindings {
                        if *keep {
                            let result = expr.action_results_in(locals);
                            locals.push(result);
                        }
                    }
                    let result = scope.tail.action_results_in(locals);
                    locals.truncate(base);
                    result
                }
                JumpIfFalse(_) => {
                    stack.pop();
                    continue;
                }
                Jump(target) | JumpIfNotNull(target) => {
                    // Both paths share the stack prefix. Save the result that jumps
                    // ahead, then continue through the alternative at the same depth.
                    let results = stack.pop().expect("branch result");
                    if !results.is_empty() {
                        joins.entry(*target).or_default().extend(results);
                    }
                    continue;
                }
                op => {
                    stack.truncate(stack.len() - op.arity());
                    SmallVec::new()
                }
            };
            stack.push(result);
        }
        let mut results = stack.pop().unwrap_or_default();
        results.extend(joins.remove(&ops.len()).into_iter().flatten());
        results
    }

    /// Localizes a literal key with no attributes or arguments.
    pub fn localize_literal(key: impl Into<SmolStr>) -> Self {
        Localize {
            key: key.into(),
            attr: None,
            args: Default::default(),
            fallback: None,
        }
    }

    /// Reports a statically known result kind, when available. An operation with
    /// a known kind can still evaluate to `Null` for missing or invalid operands.
    pub fn static_kind(
        &self,
        mut declared_kind: impl FnMut(PathId) -> Option<ValueKind>,
    ) -> Option<ValueKind> {
        self.infer_type(
            &mut |path| declared_kind(path).map(ExprType::from_kind),
            false,
        )
        .map(|ty| ty.kind)
    }

    pub(crate) fn infer_type(
        &self,
        declared_type: &mut impl FnMut(PathId) -> Option<ExprType>,
        strict: bool,
    ) -> Option<ExprType> {
        self.infer_type_in(declared_type, strict, &[])
    }

    pub(super) fn infer_type_in(
        &self,
        declared_type: &mut impl FnMut(PathId) -> Option<ExprType>,
        strict: bool,
        locals: &[Option<ExprType>],
    ) -> Option<ExprType> {
        let local = |depth: usize| locals.iter().rev().nth(depth).copied().flatten();
        let ops = match self {
            Direct(path) => return declared_type(*path),
            Format(code) => {
                if strict {
                    let mut segments = code.0.ops.iter();
                    while let Some(op) = segments.next() {
                        let (op, precision) = match op {
                            FormatPrecision(precision) if *precision <= 18 => {
                                (segments.next()?, true)
                            }
                            FormatPrecision(_) => return None,
                            op => (op, false),
                        };
                        let operand = match op {
                            Path(path) => declared_type(*path),
                            Literal(value) => Some(ExprType::from_value(value)),
                            NodeRef(..) => Some(ExprType::from_kind(ValueKind::Str)),
                            MatchPayload(depth, ty) => local(*depth).or(*ty),
                            Nested(expr) => expr.infer_type_in(declared_type, true, locals),
                            _ => None,
                        }?;
                        if !format_operand(operand, precision) {
                            return None;
                        }
                    }
                }
                return Some(ExprType::from_kind(ValueKind::Str));
            }
            Localize { .. } => return Some(ExprType::from_kind(ValueKind::Str)),
            StackOps(code) => &code.0.ops,
        };
        let mut stack = SmallVec::<[Option<ExprType>; 8]>::new();
        let mut joins = FxHashMap::<usize, Option<ExprType>>::default();
        let join = |left: Option<ExprType>, right: Option<ExprType>| {
            let (left, right) = (left?, right?);
            if strict {
                left.unify(right)
            } else {
                (left.kind == right.kind).then_some(left)
            }
        };
        for (cursor, op) in ops.iter().enumerate() {
            if let Some(other) = joins.remove(&cursor) {
                let kind = stack.last_mut()?;
                *kind = join(*kind, other);
            }
            let kind = match op {
                Path(path) => declared_type(*path),
                MatchPayload(depth, ty) => local(*depth).or(*ty),
                Try(_) => continue,
                Metric(metric) => Some(ExprType::new(
                    ValueKind::F64,
                    matches!(
                        metric,
                        SelfMetric::AvailableWidth | SelfMetric::AvailableHeight
                    ),
                )),
                Literal(value) => Some(ExprType::from_value(value)),
                NodeRef(..) => Some(ExprType::from_kind(ValueKind::Str)),
                ScopedNodeRef(_) => Some(ExprType::from_kind(ValueKind::List)),
                Nested(expr) => expr.infer_type_in(declared_type, strict, locals),
                Match(table) => {
                    let start = stack.len().checked_sub(table.arity)?;
                    let ty = table.result_type(declared_type, strict, &stack[start..], locals);
                    stack.truncate(start);
                    ty
                }
                Scope(scope, _) => {
                    let start = stack.len().checked_sub(scope.keep.len())?;
                    let mut inner = SmallVec::<[Option<ExprType>; 8]>::from_slice(locals);
                    inner.extend(
                        stack
                            .drain(start..)
                            .zip(scope.keep.iter())
                            .filter_map(|(ty, keep)| keep.then_some(ty)),
                    );
                    scope.result.or_else(|| {
                        for (keep, value) in &scope.bindings {
                            let ty = value.infer_type_in(declared_type, strict, &inner);
                            if *keep {
                                inner.push(ty);
                            }
                        }
                        scope.tail.infer_type_in(declared_type, strict, &inner)
                    })
                }
                JumpIfFalse(_) => {
                    stack.pop()?;
                    continue;
                }
                Jump(target) | JumpIfNotNull(target) => {
                    // Both branches have the same stack prefix and supply one result.
                    let mut kind = stack.pop()?;
                    if matches!(op, JumpIfNotNull(_)) {
                        if kind.is_some_and(|ty| ty.kind == ValueKind::Null) {
                            continue;
                        }
                        if strict && let Some(ty) = &mut kind {
                            ty.nullable = false;
                        }
                    }
                    joins
                        .entry(*target)
                        .and_modify(|other| *other = join(*other, kind))
                        .or_insert(kind);
                    continue;
                }
                op => {
                    let start = stack.len().checked_sub(op.arity())?;
                    let operands = &stack[start..];
                    let kinds: SmallVec<[_; 8]> =
                        operands.iter().map(|ty| ty.map(|ty| ty.kind)).collect();
                    let kind = if strict
                        && matches!(
                            op,
                            IntrinsicCall(compiler::Intrinsic::FilterContains { .. })
                        ) {
                        operands[0].map(|input| match input.kind {
                            ValueKind::Null => input,
                            _ => ExprType::new(ValueKind::List, input.nullable),
                        })
                    } else {
                        op.result_kind(&kinds).map(|kind| {
                            let nullable = matches!(op, Channel(_) | Coerce(_))
                                && operands[0]
                                    .is_some_and(|ty| ty.nullable || ty.kind == ValueKind::Null);
                            #[cfg(feature = "source")]
                            let nullable = nullable || matches!(op, Index);
                            ExprType::new(kind, strict && nullable)
                        })
                    };
                    stack.truncate(start);
                    kind
                }
            };
            stack.push(kind);
        }
        let kind = stack.pop()?;
        joins
            .remove(&ops.len())
            .map_or(kind, |other| join(kind, other))
    }

    pub(crate) fn coalesce(primary: Self, fallback: Self) -> Self {
        Self::stack(smallvec![
            primary.into_operand(),
            JumpIfNotNull(3),
            fallback.into_operand()
        ])
    }

    pub(crate) fn select(condition: Self, yes: Self, no: Self) -> Self {
        Self::stack(smallvec![
            condition.into_operand(),
            JumpIfFalse(4),
            yes.into_operand(),
            Jump(5),
            no.into_operand()
        ])
    }

    /// Bounds literal results of a conditional independently of its condition.
    pub(crate) fn max_literal_result(
        &self,
        measure: &dyn Fn(&UiValue) -> Option<f32>,
    ) -> Option<f32> {
        let StackOps(code) = self else { return None };
        fn bound(ops: &[ExprOp], measure: &dyn Fn(&UiValue) -> Option<f32>) -> Option<f32> {
            match ops {
                [Literal(value)] => measure(value),
                [Nested(expression)] => expression.max_literal_result(measure),
                [_, JumpIfFalse(4), yes, Jump(5), no] => Some(
                    bound(slice::from_ref(yes), measure)?.max(bound(slice::from_ref(no), measure)?),
                ),
                [operands @ .., op @ Coerce(_)] => bound(operands, &|value| {
                    measure(&op.evaluate(slice::from_ref(value)))
                }),
                _ => None,
            }
        }
        bound(&code.0.ops, measure)
    }

    pub(crate) fn is_present(&self) -> Self {
        Self::stack(smallvec![self.clone().into_operand(), Literal(Null), Ne])
    }

    pub(crate) fn coalesce_spine(&self) -> impl Iterator<Item = (Self, Option<Self>)> {
        let mut next = Some(self.clone());
        std::iter::from_fn(move || {
            let expression = next.take()?;
            if let Some((head, tail)) = expression.coalesce_parts() {
                next = Some(tail);
                // The whole suffix is still the read expression if this head is supplied.
                Some((head, Some(expression)))
            } else {
                Some((expression, None))
            }
        })
    }

    fn coalesce_parts(&self) -> Option<(Self, Self)> {
        let StackOps(code) = self else { return None };
        let [primary, JumpIfNotNull(3), fallback] = code.0.ops.as_slice() else {
            return None;
        };
        Some((
            Self::stack(smallvec![primary.clone()]),
            Self::stack(smallvec![fallback.clone()]),
        ))
    }

    pub(crate) fn class_list(expressions: SmallVec<[Self; 4]>) -> Self {
        if expressions.iter().all(|expr| expr.constant().is_some()) {
            return Self::literal(ops::class_list(
                expressions.iter().filter_map(Self::constant),
            ));
        }
        let mut ops: Ops = expressions.into_iter().map(Self::into_operand).collect();
        ops.push(ClassList(ops.len()));
        Self::stack(ops)
    }

    pub(crate) fn coerce_property(self, conversion: crate::schema::PropertyCoercion) -> Self {
        Self::stack(smallvec![self.into_operand(), PropertyCoerce(conversion)])
    }

    pub(crate) fn coerce(mut self, kind: ValueKind) -> Self {
        if !matches!(kind, ValueKind::Color | ValueKind::Length | ValueKind::F64) {
            return self;
        }
        if kind == ValueKind::F64
            && let Some(value) = self.constant()
        {
            return match value {
                I64(value) => Self::literal(F64(*value as f64)),
                _ => self,
            };
        }
        if let StackOps(code) = &mut self {
            if !matches!(code.0.ops.last(), Some(Coerce(last)) if *last == kind) {
                code.0.ops.push(Coerce(kind));
            }
            return self;
        }
        Self::stack(smallvec![self.into_operand(), Coerce(kind)])
    }

    pub(crate) fn source_path(&self) -> Option<PathId> {
        match self {
            Direct(path) => Some(*path),
            StackOps(code) => match code.0.ops.as_slice() {
                [Path(path), Coerce(_)] => Some(*path),
                _ => None,
            },
            _ => None,
        }
    }

    /// Sets the node-level fallback for translations anywhere in the expression.
    pub fn set_fallback(&mut self, fallback: Option<&str>) {
        let ops = match self {
            Direct(_) => return,
            Format(code) | StackOps(code) => &mut code.0.ops,
            Localize {
                args,
                fallback: text,
                ..
            } => {
                *text = fallback.map(SmolStr::new);
                &mut args.program.ops
            }
        };
        for op in ops {
            match op {
                Nested(expr) if expr.paths().contains(&PathId::LOCALE_REV) => {
                    Arc::make_mut(expr).set_fallback(fallback);
                }
                Match(table) if table.program.deps.contains(&PathId::LOCALE_REV) => {
                    for op in &mut Arc::make_mut(table).program.ops {
                        if let Nested(expr) = op {
                            Arc::make_mut(expr).set_fallback(fallback);
                        }
                    }
                }
                Scope(scope, _) if scope.deps.contains(&PathId::LOCALE_REV) => {
                    for expr in Arc::make_mut(scope).expressions_mut() {
                        expr.set_fallback(fallback);
                    }
                }
                _ => {}
            }
        }
    }
    pub(crate) fn op_count(&self, path_cost: &mut impl FnMut(PathId) -> usize) -> usize {
        let (ops, base) = match self {
            Direct(path) => return path_cost(*path),
            Format(code) => (&code.0.ops, 1usize),
            StackOps(code) => (&code.0.ops, 0usize),
            Localize { args, .. } => (&args.program.ops, 1),
        };
        ops.iter().fold(base, |sum, op| {
            sum.saturating_add(match op {
                Path(path) => path_cost(*path),
                Nested(expr) => 1usize.saturating_add(expr.op_count(path_cost)),
                Match(table) => table
                    .branches()
                    .fold(table.comparison_count().saturating_add(1), |cost, expr| {
                        cost.saturating_add(expr.op_count(path_cost))
                    }),
                Scope(scope, _) => scope.pure_cost.unwrap_or_else(|| {
                    scope.expressions().fold(1usize, |cost, expr| {
                        cost.saturating_add(expr.op_count(path_cost))
                    })
                }),
                _ => 1,
            })
        })
    }
    pub(crate) fn substitute(&self, map: &mut impl FnMut(PathId) -> CompiledExpr) -> CompiledExpr {
        match self {
            Direct(path) => map(*path),
            Format(code) => Format(ExprCode(Program::pack(code.0.operands(map), (), false))),
            StackOps(code) => Self::stack(code.0.operands(map)),
            Localize {
                key,
                attr,
                args,
                fallback,
            } => Localize {
                key: key.clone(),
                attr: attr.clone(),
                args: Box::new(LocalizeArgs {
                    program: Program::pack(
                        args.program.operands(map),
                        args.program.names.clone(),
                        true,
                    ),
                    domain: args.domain.clone(),
                    context: args.context.clone(),
                    has_plural: args.has_plural,
                    inline_count: args.inline_count,
                    record_args: args.record_args,
                    range: args.range,
                }),
                fallback: fallback.clone(),
            },
        }
    }
    pub(crate) fn selector(&self) -> Option<(PathId, ValueKey)> {
        let StackOps(code) = self else { return None };
        let mut ops = code.0.ops.as_slice();
        while let [rest @ .., Coerce(_)] = ops {
            ops = rest;
        }
        match ops {
            [Nested(expr), fallback, LengthOr(_)] => {
                let (path, value) = expr.selector()?;
                (!fallback.reads(path)).then_some((path, value))
            }
            [Nested(expr), JumpIfFalse(4), yes, Jump(5), no] => {
                let (path, value) = expr.selector()?;
                (!yes.reads(path) && !no.reads(path)).then_some((path, value))
            }
            [Path(id), Literal(value), op, tail @ ..]
            | [Literal(value), Path(id), op, tail @ ..]
                if is_equality(op) && (tail.is_empty() || selects(ops, *id)) =>
            {
                Some((*id, ValueKey::selector_key(value).ok()?))
            }
            _ => None,
        }
    }
    accessors! {
        pub(crate) fn evaluate_limited(&self, values: ValueSlots<'_>, localizer: Option<&dyn Localizer>,
            scratch: &mut EvalScratch, previous: Option<&UiValue>, max_bytes: usize) -> Result<UiValue, EvalError> =
            self.evaluate_with_metrics(values, localizer, scratch, previous, (max_bytes, NodeMetrics::default()));
        pub(crate) fn evaluate_with_metrics(&self, values: ValueSlots<'_>, localizer: Option<&dyn Localizer>,
            scratch: &mut EvalScratch, previous: Option<&UiValue>, (max_bytes, metrics): (usize, NodeMetrics)) -> Result<UiValue, EvalError> = {
            let value = scratch.eval(self, &EvalInputs { values, localizer, previous, max_bytes, metrics, scan: Cell::default(), scan_limit: Cell::new(ScanCost::UNLIMITED) }, None);
            if value.is_err() { scratch.text.clear(); scratch.stack.clear(); scratch.payloads.clear(); }
            let value = value?;
            if value.as_str().is_some_and(|text| text.len() > max_bytes) { return Err(EvalError::StringLimit); }
            Ok(value)
        };
    }
}

fn is_equality(op: &ExprOp) -> bool {
    matches!(
        op,
        Eq | Ne | IntrinsicCall(compiler::Intrinsic::Checked(Eq | Ne))
    )
}

fn selects(ops: &[ExprOp], path: PathId) -> bool {
    let Some(JumpIfFalse(otherwise)) = ops.get(3) else {
        return false;
    };
    if *otherwise <= 5 || *otherwise >= ops.len() {
        return false;
    }
    let jump = otherwise - 1;
    matches!(ops[jump], Jump(end) if end == ops.len())
        && !ops[4..jump]
            .iter()
            .chain(&ops[*otherwise..])
            .any(|op| op.reads(path))
}
struct EvalInputs<'a> {
    values: ValueSlots<'a>,
    localizer: Option<&'a dyn Localizer>,
    previous: Option<&'a UiValue>,
    max_bytes: usize,
    metrics: NodeMetrics,
    scan: Cell<ScanCost>,
    scan_limit: Cell<ScanCost>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ScanCost {
    items: usize,
    bytes: usize,
}

impl ScanCost {
    const UNLIMITED: Self = Self {
        items: usize::MAX,
        bytes: usize::MAX,
    };

    fn tightened(self, limits: Self) -> Self {
        Self {
            items: self.items.min(limits.items),
            bytes: self.bytes.min(limits.bytes),
        }
    }

    fn charge(&self, items: usize, bytes: usize, limits: Self) -> Result<Self, EvalError> {
        let items = self
            .items
            .checked_add(items)
            .filter(|&count| count <= limits.items)
            .ok_or(EvalError::ListScanLimit)?;
        let bytes = self
            .bytes
            .checked_add(bytes)
            .filter(|&count| count <= limits.bytes)
            .ok_or(EvalError::StringLimit)?;
        Ok(Self { items, bytes })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
/// An expression failed within one of the evaluator's checked domains.
#[non_exhaustive]
pub enum EvalError {
    #[error("{0}")]
    /// An arithmetic operation failed.
    Arithmetic(EvalFault),
    #[error("expression exceeded the string byte limit")]
    /// Formatted output exceeded the string budget.
    StringLimit,
    #[error("unsigned operand cannot be represented exactly as binary64")]
    /// An unsigned operand cannot be represented exactly for this operation.
    InexactUnsigned,
    #[error("invalid dynamic operand in expression")]
    /// The operand kind or domain is invalid for the operation.
    InvalidOperand,
    #[error("expression exceeded the list scan limit")]
    /// The list operation exhausted its scan budget.
    ListScanLimit,
}

#[derive(Debug, Clone, PartialEq)]
/// The result of evaluating an expression with its arithmetic status.
pub enum EvalOutcome {
    /// A non-null result.
    Value(UiValue),
    /// A successful null result.
    Null,
    /// An arithmetic operation failed.
    Fault(EvalFault),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
/// A failed arithmetic operation exposed to runtime diagnostics.
#[non_exhaustive]
pub enum EvalFault {
    #[error("division or remainder by zero")]
    /// Division or remainder used a zero divisor.
    ZeroDivisor,
    #[error("integer arithmetic overflow")]
    /// Checked integer arithmetic overflowed.
    IntegerOverflow,
    #[error("nonfinite arithmetic result")]
    /// Floating-point arithmetic produced a non-finite value.
    NonFinite,
    #[error("inverted clamp bounds")]
    /// The lower clamp bound exceeded the upper bound.
    InvertedClamp,
}

impl From<fmt::Error> for EvalError {
    fn from(_: fmt::Error) -> Self {
        Self::StringLimit
    }
}
struct BoundedText<'a> {
    text: &'a mut String,
    end: usize,
}

fn write_format_segment(
    out: &mut impl Write,
    value: &UiValue,
    precision: Option<usize>,
) -> Result<(), EvalError> {
    match (value, precision) {
        (I64(value), Some(precision)) if precision != 0 => {
            write!(out, "{value}.{:0>precision$}", "")
        }
        (I64(value), _) => write!(out, "{value}"),
        (U64(value), Some(precision)) if precision != 0 => {
            write!(out, "{value}.{:0>precision$}", "")
        }
        (U64(value), _) => write!(out, "{value}"),
        (F64(value), Some(precision)) if value.is_finite() => {
            write!(out, "{value:.precision$}")
        }
        (F64(value), None) if value.is_finite() => write!(out, "{value}"),
        (Str(value), None) => out.write_str(value),
        _ => return Err(EvalError::InvalidOperand),
    }?;
    Ok(())
}

pub(crate) fn format_segment(value: &UiValue, precision: Option<usize>) -> Option<String> {
    let mut result = String::new();
    write_format_segment(&mut result, value, precision).ok()?;
    Some(result)
}

pub(crate) fn values_equal(left: &UiValue, right: &UiValue) -> bool {
    Eq.evaluate(&[left.clone(), right.clone()]) == Bool(true)
}

pub(crate) fn numeric_order(left: &UiValue, right: &UiValue) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let args = [left.clone(), right.clone()];
    match (Lt.evaluate(&args), Gt.evaluate(&args)) {
        (Bool(true), _) => Some(Ordering::Less),
        (_, Bool(true)) => Some(Ordering::Greater),
        (Bool(false), Bool(false)) if values_equal(left, right) => Some(Ordering::Equal),
        _ => None,
    }
}
impl Write for BoundedText<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if text.len() > self.end.saturating_sub(self.text.len()) {
            return Err(fmt::Error);
        }
        self.text.push_str(text);
        Ok(())
    }
}

impl EvalScratch {
    fn eval(
        &mut self,
        expr: &CompiledExpr,
        inputs: &EvalInputs<'_>,
        append_end: Option<usize>,
    ) -> Result<UiValue, EvalError> {
        let text_base = self.text.len();
        let end = append_end.unwrap_or(text_base.saturating_add(inputs.max_bytes));
        match expr {
            Direct(path) => return Ok(inputs.values.read(*path)?.clone()),
            StackOps(code) => {
                let stack_base = self.stack.len();
                self.run(&code.0.ops, inputs)?;
                return Ok(self.stack.drain(stack_base..).next().unwrap_or(Null));
            }
            Format(code) => self.write_segments(&code.0.ops, inputs, end)?,
            Localize {
                key,
                attr,
                args,
                fallback,
            } => {
                let (operands, explicit) = args.split();
                if let Some(host) = inputs.localizer {
                    let stack_base = self.stack.len();
                    self.run(operands, inputs)?;
                    let evaluated = &self.stack[stack_base..];
                    let record_values: SmallVec<[UiValue; 4]>;
                    let (values, extra) = if args.record_args {
                        let (record, extra) =
                            evaluated.split_first().ok_or(EvalError::InvalidOperand)?;
                        let record = record.as_object().ok_or(EvalError::InvalidOperand)?;
                        record_values = args
                            .program
                            .names
                            .iter()
                            .map(|name| record.get(name).cloned().ok_or(EvalError::InvalidOperand))
                            .collect::<Result<_, _>>()?;
                        (record_values.as_slice(), extra)
                    } else {
                        evaluated.split_at(args.program.names.len())
                    };
                    if values.iter().any(|value| {
                        value
                            .as_str()
                            .is_some_and(|text| text.len() > inputs.max_bytes)
                    }) {
                        return Err(EvalError::StringLimit);
                    }
                    self.localized.clear();
                    let scalar_count = args.program.names.len() - args.inline_count;
                    let request = L10nRequest {
                        key,
                        attr: attr.as_deref(),
                        domain: args.domain.as_deref(),
                        context: args.context.as_deref(),
                        plural: extra.first(),
                        names: &args.program.names[..scalar_count],
                        values: &values[..scalar_count],
                    };
                    if args.inline_count != 0 {
                        let names = &args.program.names[scalar_count..];
                        let mut parts = Vec::new();
                        let rich = if host.format_inline(&request, names, &mut parts) {
                            crate::patch::rich_text::localized(
                                host,
                                names,
                                &values[scalar_count..],
                                parts,
                                inputs.max_bytes,
                            )?
                        } else {
                            None
                        };
                        self.stack.truncate(stack_base);
                        if let Some(rich) = rich {
                            return Ok(rich);
                        }
                    } else {
                        let translated = request.plural.is_none_or(|value| number(value).is_some())
                            && host.format(&request, &mut self.localized);
                        self.stack.truncate(stack_base);
                        let result = translated.then(|| {
                            BoundedText {
                                text: &mut self.text,
                                end,
                            }
                            .write_str(&self.localized)
                        });
                        if self.localized.len() > inputs.max_bytes {
                            self.localized = String::new();
                        }
                        if let Some(result) = result {
                            result?;
                            return Ok(self.finish_text(text_base, append_end, inputs.previous));
                        }
                    }
                }
                let value = explicit
                    .map(|op| self.operand(op, inputs, None))
                    .transpose()?;
                let text = value
                    .as_deref()
                    .and_then(UiValue::as_str)
                    .or(fallback.as_deref())
                    .unwrap_or(key);
                BoundedText {
                    text: &mut self.text,
                    end,
                }
                .write_str(text)?;
            }
        }
        Ok(self.finish_text(text_base, append_end, inputs.previous))
    }

    fn finish_text(
        &mut self,
        base: usize,
        append_end: Option<usize>,
        previous: Option<&UiValue>,
    ) -> UiValue {
        // Nested text can flow straight into the caller's output.
        if append_end.is_some() {
            return Null;
        }
        let text = &self.text[base..];
        let value = match previous {
            Some(Str(previous)) if previous.as_ref() == text => Arc::clone(previous),
            _ => Arc::from(text),
        };
        self.text.truncate(base);
        Str(value)
    }

    fn operand<'source>(
        &mut self,
        op: &'source ExprOp,
        inputs: &EvalInputs<'source>,
        append_end: Option<usize>,
    ) -> Result<Cow<'source, UiValue>, EvalError> {
        Ok(match op {
            Path(path) => Cow::Borrowed(inputs.values.read(*path)?),
            Metric(metric) => Cow::Owned(metric.value(inputs.metrics)),
            Literal(value) => Cow::Borrowed(value),
            NodeRef(_, handle) => Cow::Owned(Str(Arc::clone(handle))),
            ScopedNodeRef(target) => Cow::Owned(scoped_node_ref(target, inputs.max_bytes)?),
            Nested(expr) => Cow::Owned(self.eval(expr, inputs, append_end)?),
            MatchPayload(depth, _) => Cow::Owned(self.payload(*depth)?),
            _ => return Err(EvalError::StringLimit),
        })
    }

    fn write_segments(
        &mut self,
        ops: &[ExprOp],
        inputs: &EvalInputs<'_>,
        end: usize,
    ) -> Result<(), EvalError> {
        let mut segments = ops.iter();
        while let Some(segment) = segments.next() {
            let (op, precision) = match segment {
                FormatPrecision(precision) => (
                    segments.next().ok_or(fmt::Error)?,
                    Some(usize::from(*precision)),
                ),
                op => (op, None),
            };
            // Nested text programs append directly to this buffer and return a null sentinel.
            if precision.is_none()
                && let Nested(expr) = op
                && matches!(expr.as_ref(), Format(_) | Localize { .. })
            {
                self.eval(expr, inputs, Some(end))?;
                continue;
            }
            let value = self.operand(op, inputs, None)?;
            let mut out = BoundedText {
                text: &mut self.text,
                end,
            };
            write_format_segment(&mut out, &value, precision)?;
        }
        Ok(())
    }

    fn payload(&self, depth: usize) -> Result<UiValue, EvalError> {
        self.payloads
            .iter()
            .rev()
            .nth(depth)
            .cloned()
            .ok_or(EvalError::InvalidOperand)
    }

    fn scope(
        &mut self,
        scope: &ExpressionScope,
        inputs: &EvalInputs<'_>,
        limits: ScanCost,
    ) -> Result<UiValue, EvalError> {
        let base = self.payloads.len();
        let start = self
            .stack
            .len()
            .checked_sub(scope.keep.len())
            .ok_or(EvalError::InvalidOperand)?;
        for (value, keep) in self.stack.drain(start..).zip(scope.keep.iter()) {
            if *keep {
                self.payloads.push(value);
            }
        }
        let before = inputs.scan_limit.get();
        inputs.scan_limit.set(before.tightened(limits));
        let result = (|| {
            for (keep, expr) in &scope.bindings {
                let value = self.eval(expr, inputs, None)?;
                if *keep {
                    self.payloads.push(value);
                }
            }
            self.eval(&scope.tail, inputs, None)
        })();
        inputs.scan_limit.set(before);
        self.payloads.truncate(base);
        result
    }

    fn run(&mut self, ops: &[ExprOp], inputs: &EvalInputs<'_>) -> Result<(), EvalError> {
        let mut cursor = 0;
        while let Some(op) = ops.get(cursor) {
            cursor += 1;
            let value = match op {
                JumpIfFalse(target) => {
                    match self.stack.pop() {
                        Some(Bool(false)) => cursor = *target,
                        Some(Bool(true)) => {}
                        _ => return Err(EvalError::InvalidOperand),
                    }
                    continue;
                }
                JumpIfNotNull(target) => {
                    if matches!(self.stack.last(), Some(Null)) {
                        self.stack.pop();
                    } else {
                        cursor = *target;
                    }
                    continue;
                }
                Jump(target) => {
                    cursor = *target;
                    continue;
                }
                Try(target) => {
                    let stack_base = self.stack.len();
                    let text_base = self.text.len();
                    let payload_base = self.payloads.len();
                    let primary = ops.get(cursor).ok_or(EvalError::InvalidOperand)?;
                    match self.operand(primary, inputs, None) {
                        Ok(value) => {
                            cursor += 1;
                            value.into_owned()
                        }
                        Err(EvalError::Arithmetic(_)) => {
                            self.stack.truncate(stack_base);
                            self.text.truncate(text_base);
                            self.payloads.truncate(payload_base);
                            cursor = *target;
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
                MatchPayload(depth, _) => self.payload(*depth)?,
                Path(path) => inputs.values.read(*path)?.clone(),
                Metric(metric) => metric.value(inputs.metrics),
                Literal(value) => value.clone(),
                NodeRef(_, handle) => Str(Arc::clone(handle)),
                ScopedNodeRef(target) => scoped_node_ref(target, inputs.max_bytes)?,
                Nested(expr) => self.eval(expr, inputs, None)?,
                Match(table) => {
                    let start = self
                        .stack
                        .len()
                        .checked_sub(table.arity)
                        .ok_or(EvalError::InvalidOperand)?;
                    let base = self.payloads.len();
                    let branch = {
                        let (branch, selection) = table.select(&self.stack[start..])?;
                        self.payloads.extend(selection.values.into_iter().cloned());
                        branch
                    };
                    self.stack.truncate(start);
                    let result = self.eval(branch, inputs, None);
                    self.payloads.truncate(base);
                    result?
                }
                Scope(scope, limits) => self.scope(scope, inputs, *limits)?,
                ListSpread(items) => {
                    let start = self.stack.len() - items.len();
                    let mut result = Vec::new();
                    for (value, spread) in self.stack.drain(start..).zip(items.iter()) {
                        if *spread {
                            if value_kind(&value) == ValueKind::Length {
                                return Err(EvalError::InvalidOperand);
                            }
                            let values = value.as_list().ok_or(EvalError::InvalidOperand)?;
                            if result.len().saturating_add(values.len())
                                > compiler::MAX_COLLECTION_ITEMS
                            {
                                return Err(EvalError::InvalidOperand);
                            }
                            result.extend_from_slice(values);
                        } else {
                            if result.len() == compiler::MAX_COLLECTION_ITEMS {
                                return Err(EvalError::InvalidOperand);
                            }
                            result.push(value);
                        }
                    }
                    UiValue::List(result.into())
                }
                RecordSpread(fields) => {
                    let start = self.stack.len() - fields.len();
                    let mut result = std::collections::BTreeMap::new();
                    for (value, name) in self.stack.drain(start..).zip(fields.iter()) {
                        if let Some(name) = name {
                            result.insert(name.clone(), value);
                        } else {
                            let fields = value.as_object().ok_or(EvalError::InvalidOperand)?;
                            for (key, value) in fields {
                                result.insert(key.clone(), value.clone());
                                if result.len() > compiler::MAX_COLLECTION_ITEMS {
                                    return Err(EvalError::InvalidOperand);
                                }
                            }
                        }
                        if result.len() > compiler::MAX_COLLECTION_ITEMS {
                            return Err(EvalError::InvalidOperand);
                        }
                    }
                    UiValue::Object(Arc::new(result))
                }
                RichSpans => {
                    let value = self.stack.pop().ok_or(EvalError::InvalidOperand)?;
                    let values = value.as_list().ok_or(EvalError::InvalidOperand)?;
                    crate::patch::rich_text::structured(inputs.localizer, values, inputs.max_bytes)?
                        .ok_or(EvalError::InvalidOperand)?
                }
                RequireBool => match self.stack.pop() {
                    Some(value @ Bool(_)) => value,
                    _ => return Err(EvalError::InvalidOperand),
                },
                IntrinsicCall(call) => {
                    let start = self.stack.len() - call.arity();
                    let value = call.evaluate(
                        &self.stack[start..],
                        inputs.max_bytes,
                        &inputs.scan,
                        inputs.scan_limit.get(),
                    )?;
                    self.stack.truncate(start);
                    value
                }
                op => {
                    let start = self.stack.len() - op.arity();
                    if op.inexact_unsigned_operand(&self.stack[start..]) {
                        return Err(EvalError::InexactUnsigned);
                    }
                    let value = op.evaluate(&self.stack[start..]);
                    self.stack.truncate(start);
                    value
                }
            };
            self.stack.push(value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::layout::Length;
    use fret_render::Color;

    #[test]
    fn coerces_dynamic_color_and_length_and_keeps_null_for_reset() {
        let path = PathId(1);
        let mut scratch = EvalScratch::default();
        let length = Direct(path).coerce(ValueKind::Length);
        let color = Direct(path).coerce(ValueKind::Color);
        assert!(length.dependencies().eq([path]));
        assert!(color.dependencies().eq([path]));
        for (expr, value, expected) in [
            (&length, F64(6.0), UiValue::Length(Length::Px(6.0))),
            (
                &length,
                Str("12%".into()),
                UiValue::Length(Length::Percent(12.0)),
            ),
            (&color, Str("#ffffff".into()), UiValue::Color(Color::WHITE)),
            (&length, Null, Null),
            (&color, Null, Null),
        ] {
            assert_eq!(
                expr.evaluate(&[Null, value], None, &mut scratch, None),
                expected
            );
        }
    }

    #[test]
    fn retains_selector_after_result_coercion_unless_a_branch_reads_its_path() {
        let path = PathId(1);
        let expr = CompiledExpr::compile_expr("1 == selected ? #ffffff : #000000", |_| path)
            .unwrap()
            .coerce(ValueKind::Color);
        assert_eq!(expr.selector(), Some((path, ValueKey::I64(1))));
        let mut scratch = EvalScratch::default();
        assert_eq!(
            expr.evaluate(&[Null, I64(1)], None, &mut scratch, None),
            UiValue::Color(Color::WHITE)
        );
        assert_eq!(
            expr.evaluate(&[Null, I64(2)], None, &mut scratch, None),
            UiValue::Color(Color::BLACK)
        );
        let expr =
            CompiledExpr::compile_expr("selected == 1 ? 0 : selected + 1", |_| path).unwrap();
        assert!(expr.selector().is_none());
    }

    #[test]
    fn coalesces_lexical_paths_and_keeps_both_dependencies() {
        let expr = CompiledExpr::coalesce(Direct(PathId(1)), Direct(PathId(2)));
        let mut scratch = EvalScratch::default();
        assert!(expr.dependencies().eq([PathId(1), PathId(2)]));
        assert_eq!(
            expr.evaluate(&[Null, Null, I64(4)], None, &mut scratch, None),
            I64(4)
        );
        assert_eq!(
            expr.evaluate(&[Null, I64(0), I64(4)], None, &mut scratch, None),
            I64(0)
        );
    }
}
