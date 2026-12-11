//! Evaluates cold-verified flat expression DAGs against borrowed runtime values.

mod scalar;
mod stored;
mod text;
mod value;

use fret_core::{UiTree, layout::ViewportMetrics, value::UiValue};
use fret_loader::*;

use super::bundle::{ConstantValue, Dag, FretBundle};
use scalar::{arithmetic, clamp, color, gradient, size};
use text::{Piece, format_part, localize, rich_span, rich_text};
use value::{Collection, Payload, Read, Scope, Type, base, is_nullable};

pub(super) use scalar::{
    GradientKind, GradientValue, LengthUnit, LengthValue, SizeAtom, SizeValue, TrackBreadth,
    TrackValue,
};
pub(super) use text::{LocaleRequest, Localized, ResolveText, Scratch, Text, TextScratch};
pub(super) use value::{Input, InputValue, RichSpan, ValueRef};

const OP_BYTES: usize = 8;
// Every localized text run and inline placement retains one piece for this evaluation.
const MAX_LOCALIZED_PIECES: usize = MAX_DAG_LEN;
type Register = u8;
type VmResult<T> = Result<T, VmFault>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum VmFault {
    #[error("invalid verified expression")]
    InvalidDag,
    #[error("expression input is unavailable")]
    MissingInput,
    #[error("expression value has an incompatible type")]
    Type,
    #[error("expression projection is out of bounds or uninitialized")]
    Bounds,
    #[error("expression arithmetic exceeds its domain")]
    Arithmetic,
    #[error("division or remainder by zero")]
    ZeroDivisor,
    #[error("expression scratch capacity is exhausted")]
    Scratch,
    #[error("expression exceeds the active sandbox budget")]
    Budget,
    #[error("expression localization failed")]
    Localization,
}

/// A load coordinate and its exact verified type. Coordinates are bundle-local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Source {
    pub(super) dag_id: u32,
    pub(super) kind: DagOwnerKind,
    pub(super) owner: u16,
    pub(super) opcode: u8,
    pub(super) a: u16,
    pub(super) b: u16,
    pub(super) ty: u16,
}

/// Supplies runtime values in the verified DAG's lexical scope.
/// The adapter must honor the source's privacy and return its actual ABI type.
pub(super) trait VmInputs {
    fn load(&self, source: Source) -> Option<InputValue<'_>>;

    /// Resolves a runtime record's compiler-declared field order.
    fn record_field<'a>(
        &self,
        _ty: u16,
        _value: &'a UiValue,
        _ordinal: usize,
    ) -> Option<&'a UiValue> {
        None
    }

    /// Supplies viewport metrics for cross-unit length comparisons.
    fn viewport(&self) -> Option<ViewportMetrics> {
        None
    }

    fn density(&self) -> f32 {
        1.0
    }

    fn sandbox_limits(&self) -> Option<&crate::SandboxLimits> {
        None
    }

    /// Reflects the active mount's HDR grant for Mod colors and built-in tokens.
    fn allow_mod_hdr_headroom(&self) -> bool {
        false
    }

    /// Formats a catalog group into the frame's scratch storage.
    fn localize(
        &self,
        _request: LocaleRequest<'_>,
        _scratch: &mut TextScratch<'_, '_>,
    ) -> Option<Localized> {
        None
    }
}

pub(super) fn vector_width(bundle: &FretBundle, ty: u16) -> Option<usize> {
    let count = bundle.child_count(ty)?;
    (bundle.nominal_kind(ty) == Some(NominalTypeKind::Struct)
        && (2..=4).contains(&count)
        && (0..count).all(|index| bundle.child_type(ty, index) == Some(TY_NUMBER_ID)))
    .then_some(usize::from(count))
}

pub(super) fn accepts_ui<'a>(
    bundle: &'a FretBundle,
    inputs: &'a dyn VmInputs,
    ty: u16,
    value: &'a UiValue,
) -> bool {
    fn check<'a>(
        scope: Scope<'a>,
        ty: Type,
        value: &'a UiValue,
        budget: &mut usize,
        depth: usize,
    ) -> Option<()> {
        *budget = budget.checked_sub(1)?;
        if depth >= 96 {
            return None;
        }
        match scope.ui(ty, value).ok()? {
            Payload::Collection(Collection::Ui(UiValue::List(fields))) => {
                if scope.is_kind(ty.inner, NominalTypeKind::List) {
                    let item = scope.child(ty.inner, 0).ok()?;
                    for field in fields.iter() {
                        check(scope, item, field, budget, depth + 1)?;
                    }
                } else {
                    for (ordinal, field) in fields.iter().enumerate() {
                        let ty = scope.child(ty.inner, u16::try_from(ordinal).ok()?).ok()?;
                        check(scope, ty, field, budget, depth + 1)?;
                    }
                }
            }
            Payload::Collection(Collection::Ui(UiValue::Object(fields))) => {
                if fields.len() != scope.count(ty.inner).ok()? {
                    return None;
                }
                for ordinal in 0..fields.len() {
                    let child = scope.child(ty.inner, u16::try_from(ordinal).ok()?).ok()?;
                    let field = inputs_field(scope, ty.inner, value, ordinal)?;
                    check(scope, child, field, budget, depth + 1)?;
                }
            }
            Payload::Enum {
                variant,
                payload: value::EnumPayload::Ui(payload),
            } => {
                check(
                    scope,
                    scope.variant(ty.inner, variant).ok()??,
                    payload,
                    budget,
                    depth + 1,
                )?;
            }
            _ => (),
        }
        Some(())
    }

    fn inputs_field<'a>(
        scope: Scope<'a>,
        ty: u16,
        value: &'a UiValue,
        ordinal: usize,
    ) -> Option<&'a UiValue> {
        scope.inputs.record_field(ty, value, ordinal)
    }

    let scope = Scope {
        bundle,
        inputs,
        is_mod: false,
        mod_hdr: false,
    };
    scope
        .ty(ty)
        .ok()
        .is_some_and(|ty| check(scope, ty, value, &mut 1_000_000, 0).is_some())
}

/// Borrowed register view exposed only while evaluating a DAG at the leaf frame.
/// Keeping register arrays off caller frames prevents debug stack blowups.
pub(super) struct EvalView<'r, 'a> {
    read: Read<'r, 'a>,
    root: ValSlot<'a>,
}

impl<'a> EvalView<'_, 'a> {
    pub(super) fn value(&self) -> ValueRef<'_> {
        ValueRef::new(self.read, self.root)
    }

    pub(super) fn register_value(&self, register: u16) -> Option<ValueRef<'_>> {
        let register = Register::try_from(register).ok()?;
        let slot = self.read.reg(register).ok()?;
        (slot.ty.taint == TAINT_PUBLIC).then(|| ValueRef::new(self.read, slot))
    }
}

/// Owns the register storage for unit tests that inspect results directly.
#[cfg(all(test, feature = "source"))]
pub(super) struct Evaluation<'a> {
    scope: Scope<'a>,
    slots: [ValSlot<'a>; MAX_DAG_LEN],
    pieces: [Piece; MAX_LOCALIZED_PIECES],
    root: ValSlot<'a>,
}

#[cfg(all(test, feature = "source"))]
impl<'a> Evaluation<'a> {
    pub(super) fn value(&self) -> ValueRef<'_> {
        ValueRef::new(self.read(), self.root)
    }

    fn read(&self) -> Read<'_, 'a> {
        Read {
            scope: self.scope,
            slots: &self.slots,
            pieces: &self.pieces,
        }
    }
}

#[cfg(all(test, feature = "source"))]
impl core::fmt::Debug for Evaluation<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Evaluation")
            .field("value", &self.value())
            .finish()
    }
}

#[derive(Clone, Copy)]
struct ValSlot<'a> {
    ty: Type,
    value: VmResult<Payload<'a>>,
}

impl<'a> ValSlot<'a> {
    const UNWRITTEN: Self = Self {
        ty: Type::UNWRITTEN,
        value: Err(VmFault::Bounds),
    };

    fn new(ty: Type, value: Payload<'a>) -> Self {
        Self {
            ty,
            value: Ok(value),
        }
    }

    fn get(self) -> VmResult<Payload<'a>> {
        self.value
    }

    fn public_bool(self) -> VmResult<bool> {
        if self.ty.id != TY_BOOL_ID || self.ty.taint != TAINT_PUBLIC {
            return Err(VmFault::Type);
        }
        let Payload::Bool(value) = self.get()? else {
            return Err(VmFault::Type);
        };
        Ok(value)
    }
}

#[derive(Clone, Copy)]
struct Op {
    code: u8,
    flags: u8,
    operands: [u16; 3],
}

impl Op {
    fn at(ops: &[u8], index: usize) -> VmResult<Self> {
        let reader = SafeBytes(ops);
        let offset = index * OP_BYTES;
        let [code, flags, a0, a1, b0, b1, c0, c1] =
            reader.slice(offset, OP_BYTES).ok_or(VmFault::InvalidDag)?
        else {
            return Err(VmFault::InvalidDag);
        };
        Ok(Self {
            code: *code,
            flags: *flags,
            operands: [
                u16::from_le_bytes([*a0, *a1]),
                u16::from_le_bytes([*b0, *b1]),
                u16::from_le_bytes([*c0, *c1]),
            ],
        })
    }

    fn regs(self) -> u8 {
        self.flags & 7
    }

    fn check_result(self, ty: Type, scope: Scope<'_>) -> VmResult<()> {
        let coarse = builtin_coarse_ty(base(ty.inner)).or_else(|| {
            match scope.bundle.nominal_kind(ty.inner)? {
                NominalTypeKind::Enum => Some(11),
                NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List => {
                    Some(14)
                }
                NominalTypeKind::SecretWrap => None,
            }
        });
        if coarse != Some((self.flags >> 3) & 15)
            || is_nullable(ty.id) != (self.flags & 0x80 != 0)
            || (scope.is_mod && ty.taint != TAINT_PUBLIC)
        {
            return Err(VmFault::InvalidDag);
        }
        Ok(())
    }

    fn permit(self, kind: DagOwnerKind) -> bool {
        let max = match kind {
            DagOwnerKind::AppComponent => OP_FORMAT,
            DagOwnerKind::AppSkin | DagOwnerKind::ModSkin => OP_LOAD_PARAM,
            DagOwnerKind::ModOverride => OP_VARIANT_PAYLOAD_GET,
        };
        (OP_CONST_SCALAR..=max).contains(&self.code)
    }
}

#[derive(Clone, Copy, Default)]
struct Live([u64; 4]);

impl Live {
    fn contains(self, index: u8) -> bool {
        let index = usize::from(index);
        self.0
            .get(index >> 6)
            .is_some_and(|w| w & (1 << (index & 63)) != 0)
    }

    fn insert(&mut self, index: usize) {
        if let Some(word) = self.0.get_mut(index >> 6) {
            *word |= 1 << (index & 63);
        }
    }
}

#[derive(Clone, Copy)]
struct Branch {
    index: usize,
    else_start: usize,
    merge: usize,
    taken: VmResult<bool>,
    live: Live,
}

#[cfg(all(test, feature = "source"))]
pub(super) fn evaluate<'a>(
    bundle: &'a FretBundle,
    dag_id: u32,
    inputs: &'a impl VmInputs,
    tree: &mut UiTree,
) -> VmResult<Evaluation<'a>> {
    let dag = bundle.dag(dag_id).ok_or(VmFault::InvalidDag)?;
    let is_mod = matches!(dag.kind, DagOwnerKind::ModOverride | DagOwnerKind::ModSkin);
    let scope = Scope {
        bundle,
        inputs,
        is_mod,
        mod_hdr: is_mod && inputs.allow_mod_hdr_headroom(),
    };
    let mut eval = Evaluation {
        scope,
        slots: [ValSlot::UNWRITTEN; MAX_DAG_LEN],
        pieces: [Piece::EMPTY; MAX_LOCALIZED_PIECES],
        root: ValSlot::UNWRITTEN,
    };
    let root = run_buffers(
        scope,
        dag_id,
        dag,
        &mut Scratch::Live(tree),
        &mut eval.slots,
        &mut eval.pieces,
    )?;
    eval.root = root;
    Ok(eval)
}

#[inline(never)]
pub(super) fn evaluate_with<'a, R>(
    bundle: &'a FretBundle,
    dag_id: u32,
    inputs: &'a impl VmInputs,
    tree: &mut UiTree,
    map: impl FnOnce(EvalView<'_, 'a>, &mut UiTree) -> R,
) -> VmResult<R> {
    evaluate_in_with(
        bundle,
        dag_id,
        inputs,
        &mut Scratch::Live(tree),
        |view, scratch| {
            let tree = scratch
                .live()
                .expect("live scratch passed to evaluate_with");
            map(view, tree)
        },
    )
}

#[inline(never)]
pub(super) fn evaluate_in_with<'a, R>(
    bundle: &'a FretBundle,
    dag_id: u32,
    inputs: &'a impl VmInputs,
    tree: &mut Scratch<'_>,
    map: impl FnOnce(EvalView<'_, 'a>, &mut Scratch<'_>) -> R,
) -> VmResult<R> {
    let dag = bundle.dag(dag_id).ok_or(VmFault::InvalidDag)?;
    let count = dag.ops.len() / OP_BYTES;
    if count == 0 || count > MAX_DAG_LEN || dag.ops.len() != count * OP_BYTES {
        return Err(VmFault::InvalidDag);
    }
    let is_mod = matches!(dag.kind, DagOwnerKind::ModOverride | DagOwnerKind::ModSkin);
    let scope = Scope {
        bundle,
        inputs,
        is_mod,
        mod_hdr: is_mod && inputs.allow_mod_hdr_headroom(),
    };
    let has_i18n = dag
        .ops
        .as_chunks::<OP_BYTES>()
        .0
        .iter()
        .any(|op| op[0] == OP_LOAD_I18N);
    if !has_i18n && count <= 16 {
        run_sized::<16, 0, R>(scope, dag_id, dag, tree, map)
    } else if !has_i18n && count <= 64 {
        run_sized::<64, 0, R>(scope, dag_id, dag, tree, map)
    } else {
        run_sized::<MAX_DAG_LEN, MAX_LOCALIZED_PIECES, R>(scope, dag_id, dag, tree, map)
    }
}

#[inline(never)]
fn run_sized<'a, const N_SLOTS: usize, const N_PIECES: usize, R>(
    scope: Scope<'a>,
    dag_id: u32,
    dag: Dag<'_>,
    tree: &mut Scratch<'_>,
    map: impl FnOnce(EvalView<'_, 'a>, &mut Scratch<'_>) -> R,
) -> VmResult<R> {
    let mut slots = [ValSlot::UNWRITTEN; N_SLOTS];
    let mut pieces = [Piece::EMPTY; N_PIECES];
    let root = run_buffers(scope, dag_id, dag, tree, &mut slots, &mut pieces)?;
    let read = Read {
        scope,
        slots: &slots,
        pieces: &pieces,
    };
    Ok(map(EvalView { read, root }, tree))
}

#[inline(never)]
fn run_buffers<'a>(
    scope: Scope<'a>,
    dag_id: u32,
    dag: Dag<'_>,
    tree: &mut Scratch<'_>,
    slots: &mut [ValSlot<'a>],
    pieces: &mut [Piece],
) -> VmResult<ValSlot<'a>> {
    let count = dag.ops.len() / OP_BYTES;
    if count == 0
        || count > slots.len()
        || count > MAX_DAG_LEN
        || dag.ops.len() != count * OP_BYTES
        || dag.reg_types.len() != count
        || scope.bundle.taint(dag.result_ty) != Some(dag.taint)
        || (dag.kind != DagOwnerKind::AppComponent && dag.taint != TAINT_PUBLIC)
    {
        return Err(VmFault::InvalidDag);
    }
    let mut piece_count = 0;
    let mut live = Live::default();
    let mut branches = [None::<Branch>; MAX_BRANCH_DEPTH];
    let mut depth = 0usize;
    let mut pc = 0usize;
    let limits = scope.inputs.sandbox_limits();
    while pc < count {
        let branch = depth
            .checked_sub(1)
            .and_then(|top| branches.get(top).copied().flatten());
        if let Some(frame) = branch
            && pc == frame.else_start
            && frame.taken == Ok(true)
        {
            pc = frame.merge;
        }
        let op = Op::at(dag.ops, pc)?;
        if !op.permit(dag.kind)
            || (op.code == OP_PHI_MERGE) != branch.is_some_and(|frame| pc == frame.merge)
        {
            return Err(VmFault::InvalidDag);
        }
        let ty = scope.ty(*dag.reg_types.get(pc).ok_or(VmFault::InvalidDag)?)?;
        op.check_result(ty, scope)?;
        let [a, b, c] = op.operands;
        let read = Read {
            scope,
            slots,
            pieces: &[],
        };
        let reg = |index| -> VmResult<(Register, ValSlot<'a>)> {
            let index = Register::try_from(index).map_err(|_| VmFault::InvalidDag)?;
            if usize::from(index) >= pc || !live.contains(index) {
                return Err(VmFault::InvalidDag);
            }
            Ok((index, read.reg(index)?))
        };
        let value = match op.code {
            OP_BRANCH_FALSE => {
                if op.flags != 1 || b == 0 || c == 0 {
                    return Err(VmFault::InvalidDag);
                }
                let else_start = pc + 1 + usize::from(b);
                let merge = else_start + usize::from(c);
                let limit = branch.map_or(count, |frame| {
                    if pc < frame.else_start {
                        frame.else_start
                    } else {
                        frame.merge
                    }
                });
                if merge >= limit || Op::at(dag.ops, merge)?.code != OP_PHI_MERGE {
                    return Err(VmFault::InvalidDag);
                }
                let taken = reg(a)?.1.public_bool();
                *branches.get_mut(depth).ok_or(VmFault::InvalidDag)? = Some(Branch {
                    index: pc,
                    else_start,
                    merge,
                    taken,
                    live,
                });
                depth += 1;
                pc = match taken {
                    Ok(true) => pc + 1,
                    Ok(false) => else_start,
                    Err(_) => merge,
                };
                continue;
            }
            OP_PHI_MERGE => {
                let frame = branch.ok_or(VmFault::InvalidDag)?;
                if op.regs() != 3 || usize::from(c) != frame.index {
                    return Err(VmFault::InvalidDag);
                }
                let arm_ty = |index: u16, arm: core::ops::Range<usize>| {
                    let index = usize::from(index);
                    if !(frame.live.contains(u8::try_from(index).ok()?) || arm.contains(&index)) {
                        return None;
                    }
                    dag.reg_types.get(index).copied()
                };
                let yes =
                    arm_ty(a, (frame.index + 1)..frame.else_start).ok_or(VmFault::InvalidDag)?;
                let no = arm_ty(b, frame.else_start..frame.merge).ok_or(VmFault::InvalidDag)?;
                if merge_branch_types(yes, no) != Some(ty.id) {
                    return Err(VmFault::Type);
                }
                let value = match frame.taken {
                    Ok(taken) => reg(if taken { a } else { b })?.1.get(),
                    Err(error) => Err(error),
                };
                depth -= 1;
                live = frame.live;
                value
            }
            _ => {
                let mut registers = [None; 3];
                for (index, (arg, slot)) in op.operands.into_iter().zip(&mut registers).enumerate()
                {
                    if op.regs() & (1 << index) != 0 {
                        *slot = Some(reg(arg)?);
                    }
                }
                let source = Source {
                    dag_id,
                    kind: dag.kind,
                    owner: dag.owner,
                    opcode: op.code,
                    a,
                    b,
                    ty: ty.id,
                };
                let (previous, available) = pieces.split_at_mut(piece_count);
                let read = Read {
                    pieces: previous,
                    ..read
                };
                let operands = Operands {
                    op,
                    registers,
                    out: ty,
                    read,
                };
                if op.code == OP_LOAD_I18N {
                    localize(
                        operands,
                        Source { b: 0, ..source },
                        tree,
                        available,
                        &mut piece_count,
                    )
                } else {
                    execute(operands, source, dag.const_base, tree)
                }
            }
        };
        let mut slot = ValSlot { ty, value };
        if let Some(limits) = limits {
            let over_budget = match value {
                Ok(Payload::Text(text)) => text.len() > limits.max_string_bytes,
                Ok(Payload::Collection(_)) if scope.is_kind(ty.inner, NominalTypeKind::List) => {
                    Read {
                        scope,
                        slots,
                        pieces,
                    }
                    .collection_len(slot)
                    .is_err()
                }
                _ => false,
            };
            if over_budget {
                slot.value = Err(VmFault::Budget);
            }
        }
        *slots.get_mut(pc).ok_or(VmFault::InvalidDag)? = slot;
        live.insert(pc);
        pc += 1;
    }
    let last = u8::try_from(count - 1).map_err(|_| VmFault::InvalidDag)?;
    if depth != 0 || !live.contains(last) {
        return Err(VmFault::InvalidDag);
    }
    let root = Read {
        scope,
        slots,
        pieces,
    }
    .reg(last)?;
    if root.ty.id != dag.result_ty || root.ty.taint != dag.taint {
        return Err(VmFault::InvalidDag);
    }
    root.get()?;
    Ok(root)
}

#[derive(Clone, Copy)]
struct Operands<'r, 'a> {
    op: Op,
    registers: [Option<(Register, ValSlot<'a>)>; 3],
    out: Type,
    read: Read<'r, 'a>,
}

impl<'a> Operands<'_, 'a> {
    fn arg(self, position: usize) -> VmResult<ValSlot<'a>> {
        Ok(self.register(position)?.1)
    }

    fn register(self, position: usize) -> VmResult<(Register, ValSlot<'a>)> {
        self.registers
            .get(position)
            .copied()
            .flatten()
            .ok_or(VmFault::InvalidDag)
    }

    fn optional(self, position: usize) -> Option<(Register, ValSlot<'a>)> {
        self.registers.get(position).copied().flatten()
    }

    fn shape(self, regs: u8, zero: u8) -> VmResult<()> {
        if self.op.regs() != regs
            || self
                .op
                .operands
                .iter()
                .enumerate()
                .any(|(index, &n)| zero & (1 << index) != 0 && n != 0)
        {
            return Err(VmFault::InvalidDag);
        }
        Ok(())
    }

    fn exact(self, ty: u16) -> VmResult<()> {
        (self.out.id == ty).then_some(()).ok_or(VmFault::Type)
    }

    fn joined(self) -> u8 {
        self.registers
            .into_iter()
            .flatten()
            .fold(TAINT_PUBLIC, |taint, (_, slot)| {
                join_taint(taint, slot.ty.taint)
            })
    }

    fn lifted(self, inner: u16, taint: u8) -> VmResult<()> {
        if taint == TAINT_PUBLIC {
            return self.exact(inner);
        }
        if is_nullable(self.out.id)
            || self.out.taint != TAINT_OUTER_SECRET
            || self.out.inner != inner
        {
            return Err(VmFault::Type);
        }
        Ok(())
    }

    fn scalar_flow(self) -> VmResult<()> {
        let taint = self.joined();
        if taint == TAINT_CONTAINS_SECRET
            || self.out.taint != taint
            || self.out.any_nullable()
            || self
                .registers
                .into_iter()
                .flatten()
                .any(|(_, slot)| slot.ty.any_nullable())
        {
            return Err(VmFault::Type);
        }
        Ok(())
    }
}

fn execute<'a>(
    x: Operands<'_, 'a>,
    source: Source,
    const_base: u32,
    tree: &mut Scratch<'_>,
) -> VmResult<Payload<'a>> {
    let [a, b, c] = x.op.operands;
    let scope = x.read.scope;
    match x.op.code {
        OP_CONST_SCALAR | OP_CONST_COLOR => {
            x.shape(0, 6)?;
            let id = const_base
                .checked_add(u32::from(a))
                .ok_or(VmFault::InvalidDag)?;
            let constant = scope.bundle.constant(id).ok_or(VmFault::InvalidDag)?;
            x.exact(constant.ty)?;
            if x.out.taint != TAINT_PUBLIC {
                return Err(VmFault::Type);
            }
            let value = match (x.op.code, constant.value) {
                (OP_CONST_SCALAR, ConstantValue::Bits(bits)) => Input::Bits(bits),
                (OP_CONST_SCALAR, ConstantValue::String(text)) => Input::TextRef(text),
                (OP_CONST_COLOR, ConstantValue::Color(bits)) => {
                    x.exact(TY_COLOR_ID)?;
                    Input::PremultipliedColor(bits.map(f32::from_bits))
                }
                _ => return Err(VmFault::Type),
            };
            if matches!(value, Input::Bits(_)) && scope.is_kind(x.out.inner, NominalTypeKind::Enum)
            {
                return Err(VmFault::Type);
            }
            scope.input(x.out, value, tree)
        }
        OP_LOAD_TOKEN | OP_LOAD_PSEUDO_STATE | OP_LOAD_PARAM | OP_LOAD_EXTERN | OP_LOAD_STATE
        | OP_LOAD_CONTEXT | OP_LOAD_CONTAINER | OP_IS_PROVIDED => load(x, source, tree),
        OP_PURE_ARITH => arithmetic(x, tree),
        OP_PURE_CLAMP => clamp(x),
        OP_PURE_COLOR_OP => color(x),
        OP_BUILD_GRADIENT => gradient(x),
        OP_CONSTRUCT_SIZE => size(x, c),
        OP_SELECT => {
            x.shape(7, 0)?;
            let yes = x.arg(0)?;
            let no = x.arg(1)?;
            x.exact(merge_branch_types(yes.ty.id, no.ty.id).ok_or(VmFault::Type)?)?;
            if x.arg(2)?.public_bool()? {
                yes.get()
            } else {
                no.get()
            }
        }
        OP_EQ_NE_CMP => {
            x.shape(3, 0)?;
            let (left, right) = (x.arg(0)?, x.arg(1)?);
            if c > 1
                || left.ty.id == TY_NULL_LITERAL
                || right.ty.id == TY_NULL_LITERAL
                || base(left.ty.inner) != base(right.ty.inner)
            {
                return Err(VmFault::Type);
            }
            x.lifted(TY_BOOL_ID, x.joined())?;
            Ok(Payload::Bool(
                value::equal(x.read, tree, left, right)? != (c == 1),
            ))
        }
        OP_IS_NULL => {
            x.shape(1, 6)?;
            x.exact(TY_BOOL_ID)?;
            Ok(Payload::Bool(ValueRef::new(x.read, x.arg(0)?).is_null()?))
        }
        OP_UNWRAP_OPT => {
            x.shape(1, 6)?;
            let value = x.arg(0)?;
            if !is_nullable(value.ty.id)
                || value.ty.taint == TAINT_OUTER_SECRET
                || value.ty.id == TY_NULL_LITERAL
            {
                return Err(VmFault::Type);
            }
            x.exact(base(value.ty.id))?;
            match value.get()? {
                Payload::Null => Err(VmFault::Bounds),
                payload => Ok(payload),
            }
        }
        OP_FIELD_OR_TUPLE_GET => field(x, b, c),
        OP_MAKE_COMPOSITE => make_composite(x),
        OP_LIST_LEN => {
            x.shape(1, 6)?;
            let list = x.arg(0)?;
            if list.ty.any_nullable() || !scope.is_kind(list.ty.inner, NominalTypeKind::List) {
                return Err(VmFault::Type);
            }
            x.lifted(
                TY_INT_ID,
                if list.ty.taint == TAINT_OUTER_SECRET {
                    TAINT_OUTER_SECRET
                } else {
                    TAINT_PUBLIC
                },
            )?;
            let len =
                i64::try_from(x.read.collection_len(list)?).map_err(|_| VmFault::Arithmetic)?;
            Ok(Payload::Int(len))
        }
        OP_IS_VARIANT | OP_VARIANT_PAYLOAD_GET => {
            x.shape(1, if x.op.code == OP_IS_VARIANT { 4 } else { 0 })?;
            let en = x.arg(0)?;
            if is_nullable(en.ty.id) || en.ty.taint == TAINT_OUTER_SECRET {
                return Err(VmFault::Type);
            }
            scope.variant(en.ty.id, b)?;
            let actual = x.read.discriminant(en)?;
            if x.op.code == OP_IS_VARIANT {
                x.exact(TY_BOOL_ID)?;
                return Ok(Payload::Bool(actual == b));
            }
            if actual != b {
                return Err(VmFault::Bounds);
            }
            let payload = x.read.variant(en)?.1.ok_or(VmFault::Bounds)?;
            let result = if c == 0 {
                payload
            } else {
                if is_nullable(payload.ty.id) || !scope.is_record(payload.ty.id) {
                    return Err(VmFault::Type);
                }
                x.read.field(payload, usize::from(c - 1))?
            };
            x.exact(result.ty.id)?;
            result.get()
        }
        OP_INDEX_LIST => {
            x.shape(3, 4)?;
            let (list, index) = (x.arg(0)?, x.arg(1)?);
            if is_nullable(list.ty.id)
                || list.ty.taint == TAINT_OUTER_SECRET
                || !scope.is_kind(list.ty.id, NominalTypeKind::List)
                || !matches!(index.ty.id, TY_INT_ID | TY_U64_ID)
            {
                return Err(VmFault::Type);
            }
            let index = match index.get()? {
                Payload::Int(n) => usize::try_from(n),
                Payload::Uint(n) => usize::try_from(n),
                _ => return Err(VmFault::Type),
            }
            .map_err(|_| VmFault::Bounds)?;
            let element = x.read.field(list, index)?;
            x.exact(element.ty.id)?;
            element.get()
        }
        OP_RICH_SPAN => rich_span(x),
        OP_BUILD_RICH_TEXT => rich_text(x),
        OP_WRAP_SECRET => {
            x.shape(1, 4)?;
            x.exact(b)?;
            let value = x.arg(0)?;
            if value.ty.id == TY_NULL_LITERAL
                || value.ty.taint == TAINT_OUTER_SECRET
                || x.out.taint != TAINT_OUTER_SECRET
                || x.out.inner != value.ty.flatten()
            {
                return Err(VmFault::Type);
            }
            Ok(value.get()?.lift_null())
        }
        OP_FORMAT => format_part(x, tree),
        _ => Err(VmFault::InvalidDag),
    }
}

fn load<'a>(x: Operands<'_, 'a>, source: Source, tree: &impl ResolveText) -> VmResult<Payload<'a>> {
    let token = source.opcode == OP_LOAD_TOKEN;
    x.shape(
        0,
        if token || source.opcode == OP_IS_PROVIDED {
            4
        } else {
            6
        },
    )?;
    if source.opcode == OP_LOAD_PSEUDO_STATE || source.opcode == OP_IS_PROVIDED {
        x.exact(TY_BOOL_ID)?;
    }
    let scope = x.read.scope;
    if (source.opcode == OP_LOAD_PSEUDO_STATE && source.a > 0x7fff)
        || (token
            && scope.is_mod
            && (source.a == 0 || (source.a == 1 && (!scope.mod_hdr || source.b > 1))))
    {
        return Err(VmFault::InvalidDag);
    }
    let input = scope.inputs.load(source).ok_or(VmFault::MissingInput)?;
    if input.ty != x.out.id {
        return Err(VmFault::Type);
    }
    scope.input(x.out, input.value, tree)
}

fn field<'a>(x: Operands<'_, 'a>, ordinal: u16, target: u16) -> VmResult<Payload<'a>> {
    x.shape(1, 0)?;
    let obj = x.arg(0)?;
    let scope = x.read.scope;
    if is_nullable(obj.ty.id) || !scope.is_record(obj.ty.inner) {
        return Err(VmFault::Type);
    }
    let raw = scope.child(obj.ty.inner, ordinal)?;
    if obj.ty.taint == TAINT_OUTER_SECRET {
        let lifted = raw.flatten() | (obj.ty.inner & NULLABLE_TYPE_BIT);
        x.exact(target)?;
        x.lifted(lifted, TAINT_OUTER_SECRET)?;
        if matches!(obj.get()?, Payload::SecretNull) {
            return Ok(Payload::SecretNull);
        }
        Ok(x.read.field(obj, usize::from(ordinal))?.get()?.lift_null())
    } else {
        if target != 0 {
            return Err(VmFault::InvalidDag);
        }
        x.exact(raw.id)?;
        x.read.field(obj, usize::from(ordinal))?.get()
    }
}

fn make_composite<'a>(x: Operands<'_, 'a>) -> VmResult<Payload<'a>> {
    let [a, b, c] = x.op.operands;
    let ty = x.out;
    let scope = x.read.scope;
    if is_nullable(ty.id)
        || ty.taint == TAINT_OUTER_SECRET
        || (ty.taint == TAINT_PUBLIC && x.joined() != TAINT_PUBLIC)
    {
        return Err(VmFault::Type);
    }
    if x.op.regs() & 1 == 0 {
        x.exact(a)?;
    }
    if scope.is_kind(ty.id, NominalTypeKind::Enum) {
        let (variant, payload) = match x.op.regs() {
            0 if c == 0 => (b, None),
            2 => (c, Some(x.register(1)?)),
            _ => return Err(VmFault::Type),
        };
        let entry = scope.variant(ty.id, variant)?;
        return match (entry, payload) {
            (None, None) => Ok(Payload::Enum {
                variant,
                payload: value::EnumPayload::Unit,
            }),
            (Some(expected), Some((reg, value)))
                if type_assignable_to_slot(value.ty.id, expected.id) =>
            {
                Ok(Payload::Enum {
                    variant,
                    payload: value::EnumPayload::Register(reg),
                })
            }
            _ => Err(VmFault::Type),
        };
    }
    if !scope.is_collection(ty.id) {
        return Err(VmFault::Type);
    }
    let written = |ordinal, position| {
        let (reg, value) = x.register(position)?;
        let expected = scope.child(ty.id, ordinal)?;
        if !type_assignable_to_slot(value.ty.id, expected.id) {
            return Err(VmFault::Type);
        }
        Ok((ordinal, reg))
    };
    let (previous, fields, len) = match x.op.regs() {
        0 if b == 0 && c == 0 => (None, [None; 2], 0),
        2 => (None, [Some(written(c, 1)?), None], usize::from(c) + 1),
        6 => (None, [Some(written(0, 1)?), Some(written(1, 2)?)], 2),
        3 => {
            let (reg, prior) = x.register(0)?;
            x.exact(prior.ty.id)?;
            let previous_len = x.read.collection_len(prior)?;
            (
                Some(reg),
                [Some(written(c, 1)?), None],
                previous_len.max(usize::from(c) + 1),
            )
        }
        _ => return Err(VmFault::InvalidDag),
    };
    // Preserve the previous register as a snapshot. An absent slot remains a fault.
    Ok(Payload::Collection(Collection::Written {
        previous,
        fields,
        len,
    }))
}

#[cfg(all(test, feature = "source"))]
mod tests;
