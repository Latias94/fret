//! Lowering and verification for the ABI v1 flat expression section.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::{BTreeMap, BTreeSet};

use fret_loader::*;

use crate::typecheck::types::EncodedTypes;

const INVALID: LoadError = LoadError::InvalidExprDagTopology;
const CAPACITY: LoadError = LoadError::QuotaExceededFailClosed;
const HEADER_LEN: usize = 16;
const DESC_LEN: usize = 16;
const OP_LEN: usize = 8;

// The loader delegates the scalar mode table to its inference callback. The
// checker uses these same modes when constructing the typed expression IR.
pub(crate) const ARITH_ADD: u16 = 0;
pub(crate) const ARITH_SUB: u16 = 1;
pub(crate) const ARITH_MUL: u16 = 2;
pub(crate) const ARITH_DIV: u16 = 3;
pub(crate) const ARITH_REM: u16 = 4;
pub(crate) const ARITH_NEG: u16 = 5;
pub(crate) const ARITH_NOT: u16 = 6;
pub(crate) const ARITH_LT: u16 = 7;
pub(crate) const ARITH_LE: u16 = 8;
pub(crate) const ARITH_GT: u16 = 9;
pub(crate) const ARITH_GE: u16 = 10;
pub(crate) const ARITH_AND: u16 = 11;
pub(crate) const ARITH_OR: u16 = 12;
pub(crate) const ARITH_RATIO: u16 = 13;
pub(crate) const ARITH_MIN: u16 = 14;
pub(crate) const ARITH_MAX: u16 = 15;
pub(crate) const ARITH_ABS: u16 = 16;
pub(crate) const ARITH_ROUND: u16 = 17;
pub(crate) const ARITH_FLOOR: u16 = 18;
pub(crate) const ARITH_CEIL: u16 = 19;
pub(crate) const ARITH_SIN: u16 = 20;
pub(crate) const ARITH_COS: u16 = 21;
pub(crate) const ARITH_ATAN2: u16 = 22;
pub(crate) const ARITH_NUMBER: u16 = 23;
pub(crate) const ARITH_PCT: u16 = 24;
pub(crate) const ARITH_CONCAT: u16 = 25;
pub(crate) const ARITH_LENGTH_TO_SIZE: u16 = 26;
pub(crate) const ARITH_LENGTH_TO_TRACK: u16 = 27;
pub(crate) const ARITH_LERP: u16 = 28;
pub(crate) const ARITH_INVERSE_LERP: u16 = 29;
pub(crate) const ARITH_REMAP: u16 = 30;

pub(crate) const COLOR_WITH_ALPHA: u16 = 1;
pub(crate) const COLOR_LINEAR_RGBA: u16 = 2;
pub(crate) const COLOR_SRGBA: u16 = 3;
pub(crate) const COLOR_MIX: u16 = 4;
pub(crate) const COLOR_OKLCH: u16 = 5;
pub(crate) const GRADIENT_LINEAR: u16 = 0;
pub(crate) const GRADIENT_RADIAL: u16 = 1;
pub(crate) const GRADIENT_CONIC: u16 = 2;
pub(crate) const SIZE_FR: u16 = 0;
pub(crate) const SIZE_FLEX_FIT: u16 = 1;
pub(crate) const SIZE_MINMAX: u16 = 2;
pub(crate) const SIZE_FIT_CONTENT: u16 = 3;
pub(crate) const SIZE_TRACK_FR: u16 = 4;
pub(crate) const SIZE_FROM_LENGTH: u16 = 5;
pub(crate) const SIZE_REPEAT: u16 = 6;
// Pure-opcode owners reuse the sizing modes as a separate arithmetic range.
pub(crate) const ARITH_SIZE_MODE_BASE: u16 = 32;
const ARITH_SIZE_MODE_END: u16 = ARITH_SIZE_MODE_BASE + SIZE_REPEAT;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Expr {
    pub(crate) ty: u16,
    pub(crate) kind: ExprKind,
}

impl Expr {
    pub(crate) fn size_clamp(&self) -> Option<&[Expr; 3]> {
        if self.ty == TY_SIZE_SPEC_ID
            && let ExprKind::Apply {
                opcode: OP_CONSTRUCT_SIZE | OP_PURE_CLAMP,
                args,
                ..
            } = &self.kind
        {
            return args.as_slice().try_into().ok();
        }
        None
    }

    pub(crate) fn preorder(&self) -> impl Iterator<Item = &Self> {
        use ExprKind::*;

        let mut pending = vec![self];
        std::iter::from_fn(move || {
            let expr = pending.pop()?;
            match &expr.kind {
                Unary { value, .. }
                | Field {
                    receiver: value, ..
                }
                | VariantPayload { value, .. }
                | Wrap(value)
                | RichList(value) => pending.push(value),
                Binary { left, right, .. }
                | Coalesce { left, right }
                | Index {
                    receiver: left,
                    index: right,
                    ..
                } => {
                    pending.extend([right.as_ref(), left.as_ref()]);
                }
                Branch { condition, yes, no } => {
                    pending.extend([no.as_ref(), yes.as_ref(), condition.as_ref()]);
                }
                Composite { slots } => pending.extend(slots.iter().rev().map(|(_, expr)| expr)),
                Enum { payload, .. } => pending.extend(payload.as_deref()),
                Format(parts) => pending.extend(parts.iter().rev().map(|(expr, _)| expr)),
                Apply { args, .. } | Rich(args) => pending.extend(args.iter().rev()),
                Constant(_) | Load { .. } => {}
            }
            Some(expr)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExprKind {
    Constant(Constant),
    Load {
        opcode: u8,
        a: u16,
        b: u16,
    },
    Unary {
        opcode: u8,
        mode: u16,
        value: Box<Expr>,
    },
    Binary {
        opcode: u8,
        mode: u16,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Apply {
        opcode: u8,
        // Scalar modes occupy arg_c unless that operand is a register. I18n
        // uses arg_a for the key, supplied here or as a leading integer literal.
        mode: u16,
        args: Vec<Expr>,
    },
    Field {
        receiver: Box<Expr>,
        index: u16,
        optional: bool,
    },
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
        optional: bool,
    },
    Coalesce {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Branch {
        condition: Box<Expr>,
        yes: Box<Expr>,
        no: Box<Expr>,
    },
    Composite {
        slots: Vec<(u16, Expr)>,
    },
    Enum {
        variant: u16,
        payload: Option<Box<Expr>>,
    },
    VariantPayload {
        value: Box<Expr>,
        variant: u16,
        /// Zero reads the whole payload. Positive indices select packed fields, starting at one.
        index: u16,
    },
    Format(Vec<(Expr, Option<u8>)>),
    Rich(Vec<Expr>),
    RichList(Box<Expr>),
    Wrap(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Constant {
    Bits(u64),
    String(String),
    Color([u32; 4]),
}

#[derive(Debug, Clone)]
pub(crate) struct Dag {
    pub(crate) owner: DagOwnerKind,
    pub(crate) owner_id: u16,
    pub(crate) root: Expr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EncodedConstant {
    pub(crate) ty: u16,
    pub(crate) value: Constant,
}

/// Exact source type keyed by the opcode and the two source operands in a DAG's scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EncodedSource {
    pub(crate) opcode: u8,
    pub(crate) a: u16,
    pub(crate) b: u16,
    pub(crate) ty: u16,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct EncodedDags {
    pub(crate) bytes: Vec<u8>,
    pub(crate) constants: Vec<EncodedConstant>,
    /// Source records in descriptor order, each sorted by `(opcode, a, b)`.
    pub(crate) sources: Vec<Vec<EncodedSource>>,
}

pub(crate) fn encode(
    dags: &[Dag],
    types: &EncodedTypes,
    role: BundleRole,
    allow_mod_hdr_headroom: bool,
) -> Result<EncodedDags, LoadError> {
    let mut output = EncodedDags::default();
    if dags.is_empty() {
        return Ok(output);
    }

    let count = u32::try_from(dags.len()).map_err(|_| CAPACITY)?;
    let mut encoded = Vec::new();
    encoded
        .try_reserve_exact(dags.len())
        .map_err(|_| CAPACITY)?;
    let mut total_ops = 0u32;
    for dag in dags {
        let mut builder = Builder::new(types, dag.owner);
        let result = builder.lower(&dag.root, 0)?;
        let op_len = u16::try_from(builder.ops.len()).map_err(|_| CAPACITY)?;
        let op_offset = total_ops;
        total_ops = total_ops.checked_add(u32::from(op_len)).ok_or(CAPACITY)?;
        let const_base = u32::try_from(output.constants.len()).map_err(|_| CAPACITY)?;
        const_base
            .checked_add(u32::try_from(builder.constants.len()).map_err(|_| CAPACITY)?)
            .ok_or(CAPACITY)?;

        output.constants.extend(builder.constants);
        output.sources.push(
            builder
                .sources
                .into_iter()
                .map(|((opcode, a, b), ty)| EncodedSource { opcode, a, b, ty })
                .collect(),
        );
        encoded.push((dag, result.ty, op_offset, op_len, const_base, builder.ops));
    }

    let byte_len = dags
        .len()
        .checked_mul(DESC_LEN)
        .and_then(|dir| dir.checked_add(HEADER_LEN))
        .and_then(|prefix| prefix.checked_add((total_ops as usize).checked_mul(OP_LEN)?))
        .ok_or(CAPACITY)?;
    u32::try_from(byte_len).map_err(|_| CAPACITY)?;
    let bytes = &mut output.bytes;
    bytes.try_reserve_exact(byte_len).map_err(|_| CAPACITY)?;
    bytes.extend_from_slice(&count.to_le_bytes());
    bytes.extend_from_slice(&total_ops.to_le_bytes());
    bytes.extend_from_slice(&[0; 8]);
    for (dag, ty, op_offset, op_len, const_base, _) in &encoded {
        bytes.extend_from_slice(&op_offset.to_le_bytes());
        bytes.extend_from_slice(&op_len.to_le_bytes());
        bytes.extend_from_slice(&ty.to_le_bytes());
        bytes.push(types.taint(*ty).ok_or(INVALID)?);
        bytes.push(dag.owner as u8);
        bytes.extend_from_slice(&dag.owner_id.to_le_bytes());
        bytes.extend_from_slice(&const_base.to_le_bytes());
    }
    for (_, _, _, _, _, ops) in encoded {
        for op in ops {
            bytes.extend_from_slice(&[op.opcode, op.flags]);
            for arg in op.args {
                bytes.extend_from_slice(&arg.to_le_bytes());
            }
        }
    }
    verify(&output, types, role, allow_mod_hdr_headroom)?;
    Ok(output)
}

#[derive(Debug, Clone, Copy)]
struct Op {
    opcode: u8,
    flags: u8,
    args: [u16; 3],
}

#[derive(Debug, Clone, Copy)]
struct Register {
    index: u16,
    ty: u16,
}

#[derive(Debug, Clone, Copy)]
enum Operand {
    Register(Register),
    Immediate(u16),
}

use Operand::{Immediate as Imm, Register as Reg};

impl Operand {
    fn raw(self) -> u16 {
        match self {
            Self::Register(reg) => reg.index,
            Self::Immediate(n) => n,
        }
    }

    fn reg_flag(self) -> u8 {
        u8::from(matches!(self, Self::Register(_)))
    }
}

const ZERO: Operand = Imm(0);

#[derive(Debug)]
struct Builder<'a> {
    types: &'a EncodedTypes,
    owner: DagOwnerKind,
    ops: Vec<Op>,
    constants: Vec<EncodedConstant>,
    sources: BTreeMap<(u8, u16, u16), u16>,
}

impl<'a> Builder<'a> {
    fn new(types: &'a EncodedTypes, owner: DagOwnerKind) -> Self {
        Self {
            types,
            owner,
            ops: Vec::new(),
            constants: Vec::new(),
            sources: BTreeMap::new(),
        }
    }

    fn ty(&self, expr: &Expr) -> Result<u16, LoadError> {
        self.types.id(expr.ty).ok_or(INVALID)
    }

    fn emit(
        &mut self,
        opcode: u8,
        ty: u16,
        [a, b, c]: [Operand; 3],
    ) -> Result<Register, LoadError> {
        if self.ops.len() >= MAX_DAG_LEN {
            return Err(INVALID);
        }
        let coarse = self.types.coarse(ty).filter(|&v| v <= 15).ok_or(INVALID)?;
        let flags = a.reg_flag()
            | (b.reg_flag() << 1)
            | (c.reg_flag() << 2)
            | (coarse << 3)
            | (u8::from(is_nullable(ty)) << 7);
        let index = u16::try_from(self.ops.len()).map_err(|_| INVALID)?;
        self.ops.push(Op {
            opcode,
            flags,
            args: [a.raw(), b.raw(), c.raw()],
        });
        Ok(Register { index, ty })
    }

    fn lower(&mut self, expr: &Expr, depth: usize) -> Result<Register, LoadError> {
        if depth >= MAX_DAG_LEN {
            return Err(INVALID);
        }
        let ty = self.ty(expr)?;
        let depth = depth + 1;
        match &expr.kind {
            ExprKind::Constant(value) => self.constant(ty, value),
            ExprKind::Load { opcode, a, b } => self.load(*opcode, *a, *b, ty),
            ExprKind::Unary {
                opcode,
                mode,
                value,
            } => {
                let value = self.lower(value, depth)?;
                self.apply(*opcode, *mode, &[value], ty)
            }
            ExprKind::Binary {
                opcode,
                mode,
                left,
                right,
            } => self.binary(*opcode, *mode, left, right, ty, depth),
            ExprKind::Apply { opcode, mode, args } => {
                let (mode, args) = if *opcode == OP_LOAD_I18N {
                    match args.as_slice() {
                        [
                            Expr {
                                ty: TY_INT_ID | TY_U64_ID,
                                kind: ExprKind::Constant(Constant::Bits(key)),
                            },
                            tail @ ..,
                        ] => (u16::try_from(*key).map_err(|_| INVALID)?, tail),
                        args => (*mode, args),
                    }
                } else {
                    (*mode, args.as_slice())
                };
                if args.len() > 3 {
                    return Err(INVALID);
                }
                let args = args
                    .iter()
                    .map(|arg| self.lower(arg, depth))
                    .collect::<Result<Vec<_>, _>>()?;
                self.apply(*opcode, mode, &args, ty)
            }
            ExprKind::Field {
                receiver,
                index,
                optional,
            } => {
                let optional = *optional || continues_optional_chain(receiver);
                let receiver = self.lower(receiver, depth)?;
                self.field(receiver, *index, optional, ty)
            }
            ExprKind::Index {
                receiver,
                index,
                optional,
            } => {
                let optional = *optional || continues_optional_chain(receiver);
                let receiver = self.lower(receiver, depth)?;
                self.index(receiver, index, optional, ty, depth)
            }
            ExprKind::Coalesce { left, right } => self.coalesce(left, right, ty, depth),
            ExprKind::Branch { condition, yes, no } => {
                let condition = self.lower(condition, depth)?;
                self.branch(
                    condition,
                    [self.ty(yes)?, self.ty(no)?],
                    ty,
                    |builder| builder.lower(yes, depth),
                    |builder| builder.lower(no, depth),
                )
            }
            ExprKind::Composite { slots } => self.composite(ty, slots, depth),
            ExprKind::Enum { variant, payload } => {
                self.enum_value(ty, *variant, payload.as_deref(), depth)
            }
            ExprKind::VariantPayload {
                value,
                variant,
                index,
            } => {
                let value = self.lower(value, depth)?;
                if child_type(
                    self.types,
                    OP_VARIANT_PAYLOAD_GET,
                    value.ty,
                    *variant,
                    *index,
                ) != Some(ty)
                {
                    return Err(INVALID);
                }
                self.emit(
                    OP_VARIANT_PAYLOAD_GET,
                    ty,
                    [Reg(value), Imm(*variant), Imm(*index)],
                )
            }
            ExprKind::Format(parts) => self.format(parts, ty, depth),
            ExprKind::Rich(spans) => self.rich(spans, ty, depth),
            ExprKind::RichList(list) => {
                let list = self.lower(list, depth)?;
                self.apply(OP_BUILD_RICH_TEXT, 0, &[list], ty)
            }
            ExprKind::Wrap(value) => {
                let value = self.lower(value, depth)?;
                self.emit(OP_WRAP_SECRET, ty, [Reg(value), Imm(ty), ZERO])
            }
        }
    }

    fn constant(&mut self, ty: u16, value: &Constant) -> Result<Register, LoadError> {
        let encoded = EncodedConstant {
            ty,
            value: value.clone(),
        };
        let opcode = match value {
            Constant::Color(_) => OP_CONST_COLOR,
            _ => OP_CONST_SCALAR,
        };
        constant_ty(&encoded, opcode).ok_or(INVALID)?;
        let index = u16::try_from(self.constants.len()).map_err(|_| CAPACITY)?;
        self.constants.push(encoded);
        self.emit(opcode, ty, [Imm(index), ZERO, ZERO])
    }

    fn record_source(&mut self, opcode: u8, a: u16, b: u16, ty: u16) -> Result<(), LoadError> {
        if self
            .sources
            .insert((opcode, a, b), ty)
            .is_some_and(|previous| previous != ty)
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn load(&mut self, opcode: u8, a: u16, b: u16, ty: u16) -> Result<Register, LoadError> {
        match opcode {
            OP_LOAD_PSEUDO_STATE if ty == TY_BOOL_ID && b == 0 => {}
            OP_LOAD_TOKEN | OP_IS_PROVIDED => self.record_source(opcode, a, b, ty)?,
            OP_LOAD_PARAM | OP_LOAD_EXTERN | OP_LOAD_STATE | OP_LOAD_CONTEXT
            | OP_LOAD_CONTAINER | OP_LOAD_I18N
                if b == 0 =>
            {
                self.record_source(opcode, a, b, ty)?
            }
            _ => return Err(INVALID),
        }
        self.emit(opcode, ty, [Imm(a), Imm(b), ZERO])
    }

    fn apply(
        &mut self,
        opcode: u8,
        mode: u16,
        args: &[Register],
        ty: u16,
    ) -> Result<Register, LoadError> {
        let (opcode, mode) = if opcode == OP_CONSTRUCT_SIZE
            && self.owner != DagOwnerKind::AppComponent
        {
            match args {
                [_, _, _] if mode == 0 && ty == TY_SIZE_SPEC_ID => (OP_PURE_CLAMP, 0),
                [_] | [_, _] if mode <= SIZE_REPEAT => (OP_PURE_ARITH, ARITH_SIZE_MODE_BASE + mode),
                _ => return Err(INVALID),
            }
        } else {
            (opcode, mode)
        };
        let operands = match (opcode, args) {
            (OP_IS_NULL | OP_UNWRAP_OPT | OP_LIST_LEN, [a]) if mode == 0 => [Reg(*a), ZERO, ZERO],
            (OP_FIELD_OR_TUPLE_GET, [a]) => return self.field(*a, mode, false, ty),
            (OP_IS_VARIANT | OP_VARIANT_PAYLOAD_GET, [a]) => [Reg(*a), Imm(mode), ZERO],
            (OP_WRAP_SECRET, [a]) if mode == 0 => [Reg(*a), Imm(ty), ZERO],
            (OP_EQ_NE_CMP, [a, b]) => [Reg(*a), Reg(*b), Imm(mode)],
            (OP_INDEX_LIST, [a, b]) if mode == 0 => {
                let elem = child_type(self.types, opcode, a.ty, 0, 0).ok_or(INVALID)?;
                let value = self.emit(opcode, elem, [Reg(*a), Reg(*b), ZERO])?;
                return self.convert(value, ty);
            }
            (OP_SELECT, [yes, no, condition]) if mode == 0 => {
                [Reg(*yes), Reg(*no), Reg(*condition)]
            }
            (OP_BUILD_RICH_TEXT, [a]) if mode == 0 => [Reg(*a), ZERO, ZERO],
            (OP_RICH_SPAN, [a]) if mode == 0 => [Reg(*a), ZERO, ZERO],
            (OP_RICH_SPAN, [a, b]) if mode == 0 => [Reg(*a), Reg(*b), ZERO],
            (OP_RICH_SPAN, [a, b, c]) if mode == 0 => [Reg(*a), Reg(*b), Reg(*c)],
            (OP_LOAD_I18N, args @ ([] | [_] | [_, _])) => {
                self.record_source(opcode, mode, 0, ty)?;
                let arg = |index| args.get(index).copied().map_or(ZERO, Reg);
                [Imm(mode), arg(0), arg(1)]
            }
            (
                OP_PURE_ARITH | OP_PURE_CLAMP | OP_PURE_COLOR_OP | OP_BUILD_GRADIENT
                | OP_CONSTRUCT_SIZE,
                [a],
            ) => [Reg(*a), ZERO, Imm(mode)],
            (
                OP_PURE_ARITH | OP_PURE_CLAMP | OP_PURE_COLOR_OP | OP_BUILD_GRADIENT
                | OP_CONSTRUCT_SIZE,
                [a, b],
            ) => [Reg(*a), Reg(*b), Imm(mode)],
            (OP_PURE_CLAMP | OP_CONSTRUCT_SIZE, [a, b, c]) if mode == 0 => {
                [Reg(*a), Reg(*b), Reg(*c)]
            }
            (OP_PURE_COLOR_OP, [a, b, c]) if matches!(mode, COLOR_MIX | COLOR_OKLCH | 0) => {
                let first = self.types.secret_inner(a.ty).unwrap_or(a.ty);
                if (mode == COLOR_MIX && first != TY_COLOR_ID)
                    || (mode == COLOR_OKLCH && first == TY_COLOR_ID)
                {
                    return Err(INVALID);
                }
                [Reg(*a), Reg(*b), Reg(*c)]
            }
            (OP_BUILD_GRADIENT, [a, b, c]) if matches!(mode, GRADIENT_CONIC | 0) => {
                [Reg(*a), Reg(*b), Reg(*c)]
            }
            _ => return Err(INVALID),
        };
        let operand_types = operands.map(|operand| match operand {
            Reg(register) => Some(register.ty),
            Imm(_) => None,
        });
        let [a, b, c] = operands.map(Operand::raw);
        let inferred = match opcode {
            OP_IS_NULL | OP_IS_VARIANT => Some(TY_BOOL_ID),
            OP_UNWRAP_OPT => operand_types.first().copied().flatten().map(base),
            OP_LIST_LEN | OP_VARIANT_PAYLOAD_GET => operand_types
                .first()
                .copied()
                .flatten()
                .and_then(|id| child_type(self.types, opcode, id, b, c)),
            OP_SELECT => match operand_types {
                [Some(yes), Some(no), Some(TY_BOOL_ID)] => merge_branch_types(yes, no),
                _ => None,
            },
            OP_WRAP_SECRET | OP_LOAD_I18N => Some(ty),
            _ => operator_type(self.types, opcode, operand_types, [a, b, c]),
        };
        if inferred != Some(ty) {
            return Err(INVALID);
        }
        self.emit(opcode, ty, operands)
    }

    fn binary(
        &mut self,
        opcode: u8,
        mode: u16,
        left: &Expr,
        right: &Expr,
        ty: u16,
        depth: usize,
    ) -> Result<Register, LoadError> {
        if opcode == OP_PURE_ARITH && matches!(mode, ARITH_AND | ARITH_OR) {
            let condition = self.lower(left, depth)?;
            let right_ty = self.ty(right)?;
            if right_ty != TY_BOOL_ID || ty != TY_BOOL_ID {
                return Err(INVALID);
            }
            return match mode {
                ARITH_AND => self.branch(
                    condition,
                    [right_ty, TY_BOOL_ID],
                    ty,
                    |builder| builder.lower(right, depth),
                    |builder| builder.constant(TY_BOOL_ID, &Constant::Bits(0)),
                ),
                _ => self.branch(
                    condition,
                    [TY_BOOL_ID, right_ty],
                    ty,
                    |builder| builder.constant(TY_BOOL_ID, &Constant::Bits(1)),
                    |builder| builder.lower(right, depth),
                ),
            };
        }
        if opcode == OP_EQ_NE_CMP && (left.ty == TY_NULL_LITERAL || right.ty == TY_NULL_LITERAL) {
            if mode > 1 || ty != TY_BOOL_ID {
                return Err(INVALID);
            }
            let value = if left.ty == TY_NULL_LITERAL {
                right
            } else {
                left
            };
            let value_ty = self.ty(value)?;
            if self.types.taint(value_ty) == Some(TAINT_OUTER_SECRET) {
                return Err(INVALID);
            }
            if value_ty == TY_NULL_LITERAL || !is_nullable(value_ty) {
                return self.constant(
                    TY_BOOL_ID,
                    &Constant::Bits(u64::from((mode == 0) == (value_ty == TY_NULL_LITERAL))),
                );
            }
            let value = self.lower(value, depth)?;
            let is_null = self.emit(OP_IS_NULL, TY_BOOL_ID, [Reg(value), ZERO, ZERO])?;
            return if mode == 0 {
                Ok(is_null)
            } else {
                self.apply(OP_PURE_ARITH, ARITH_NOT, &[is_null], ty)
            };
        }
        let left = self.lower(left, depth)?;
        let right = self.lower(right, depth)?;
        self.apply(opcode, mode, &[left, right], ty)
    }

    fn branch(
        &mut self,
        condition: Register,
        [yes_ty, no_ty]: [u16; 2],
        ty: u16,
        yes: impl FnOnce(&mut Self) -> Result<Register, LoadError>,
        no: impl FnOnce(&mut Self) -> Result<Register, LoadError>,
    ) -> Result<Register, LoadError> {
        if condition.ty != TY_BOOL_ID {
            return Err(INVALID);
        }
        // Prefer joining the original types. In particular, a literal Null can
        // join a present value before the nullable register is lifted to Secret.
        let arm_ty = merge_branch_types(yes_ty, no_ty).unwrap_or(ty);
        let branch = self.emit(OP_BRANCH_FALSE, TY_BOOL_ID, [Reg(condition), ZERO, ZERO])?;
        let then_start = self.ops.len();
        let yes = yes(self)?;
        let mut yes = self.for_slot(yes, arm_ty)?;
        if self.ops.len() == then_start {
            yes = self.emit(OP_SELECT, yes.ty, [Reg(yes), Reg(yes), Reg(condition)])?;
        }
        let else_start = self.ops.len();
        let no = no(self)?;
        let mut no = self.for_slot(no, arm_ty)?;
        if self.ops.len() == else_start {
            no = self.emit(OP_SELECT, no.ty, [Reg(no), Reg(no), Reg(condition)])?;
        }
        let merged = merge_branch_types(yes.ty, no.ty).ok_or(INVALID)?;
        let then_len = u16::try_from(else_start - then_start).map_err(|_| INVALID)?;
        let else_len = u16::try_from(self.ops.len() - else_start).map_err(|_| INVALID)?;
        let marker = self.ops.get_mut(usize::from(branch.index)).ok_or(INVALID)?;
        marker.args = [condition.index, then_len, else_len];
        let result = self.emit(OP_PHI_MERGE, merged, [Reg(yes), Reg(no), Imm(branch.index)])?;
        self.convert(result, ty)
    }

    fn for_slot(&mut self, value: Register, ty: u16) -> Result<Register, LoadError> {
        if type_assignable_to_slot(value.ty, ty) {
            Ok(value)
        } else {
            self.convert(value, ty)
        }
    }

    fn convert(&mut self, mut value: Register, ty: u16) -> Result<Register, LoadError> {
        if value.ty == ty {
            return Ok(value);
        }
        if let Some(inner) = self.types.secret_inner(ty) {
            // The target of OP_WRAP_SECRET is always non-nullable. Its inner
            // type may itself be nullable, including a lifted outer optional.
            if value.ty != base(ty) {
                let value_inner = flattened_inner(self.types, value.ty);
                if value_inner != inner || self.types.taint(value.ty) == Some(TAINT_OUTER_SECRET) {
                    if nullable(value_inner) != inner || is_nullable(value.ty) {
                        return Err(INVALID);
                    }
                    value = self.widen(value, nullable(value.ty))?;
                }
                value = self.emit(OP_WRAP_SECRET, base(ty), [Reg(value), Imm(base(ty)), ZERO])?;
            }
        }
        self.widen(value, ty)
    }

    fn widen(&mut self, value: Register, ty: u16) -> Result<Register, LoadError> {
        if value.ty == ty {
            return Ok(value);
        }
        if is_nullable(value.ty) || nullable(value.ty) != ty {
            return Err(INVALID);
        }
        // SELECT computes the exact nullable join while preserving the value.
        let condition = self.constant(TY_BOOL_ID, &Constant::Bits(1))?;
        let null = self.null()?;
        self.emit(OP_SELECT, ty, [Reg(value), Reg(null), Reg(condition)])
    }

    fn null(&mut self) -> Result<Register, LoadError> {
        self.constant(TY_NULL_LITERAL, &Constant::Bits(0))
    }

    fn unwrap_optional(&mut self, value: Register) -> Result<Register, LoadError> {
        self.emit(OP_UNWRAP_OPT, base(value.ty), [Reg(value), ZERO, ZERO])
    }

    fn coalesce(
        &mut self,
        left: &Expr,
        right: &Expr,
        ty: u16,
        depth: usize,
    ) -> Result<Register, LoadError> {
        let left = self.lower(left, depth)?;
        if left.ty == TY_NULL_LITERAL {
            let right = self.lower(right, depth)?;
            return self.convert(right, ty);
        }
        if !is_nullable(left.ty) {
            // Secret<T?> still has a non-null outer value. Its inner null state
            // cannot be observed here, even when the result remains secret.
            if self.types.secret_inner(left.ty).is_some_and(is_nullable) {
                return Err(INVALID);
            }
            return self.convert(left, ty);
        }
        let is_null = self.emit(OP_IS_NULL, TY_BOOL_ID, [Reg(left), ZERO, ZERO])?;
        self.branch(
            is_null,
            [self.ty(right)?, base(left.ty)],
            ty,
            |builder| builder.lower(right, depth),
            |builder| builder.unwrap_optional(left),
        )
    }

    fn field(
        &mut self,
        receiver: Register,
        index: u16,
        optional: bool,
        ty: u16,
    ) -> Result<Register, LoadError> {
        let raw_receiver = base(receiver.ty);
        let wrapped = self.types.secret_inner(raw_receiver);
        let container = wrapped.unwrap_or(raw_receiver);
        if !matches!(
            self.types.kind(base(container)),
            Some(NominalTypeKind::Struct | NominalTypeKind::Tuple)
        ) || ((is_nullable(receiver.ty) || is_nullable(container)) && !optional)
        {
            return Err(INVALID);
        }
        let child = self.types.child(base(container), index).ok_or(INVALID)?;
        let projected = if wrapped.is_some() {
            let inner = flattened_inner(self.types, child) | (container & NULLABLE_TYPE_BIT);
            self.types.secret_of(inner).ok_or(INVALID)?
        } else {
            child
        };
        let secret_arg = if wrapped.is_some() {
            Imm(projected)
        } else {
            ZERO
        };
        let project = |builder: &mut Self, value| {
            builder.emit(
                OP_FIELD_OR_TUPLE_GET,
                projected,
                [Reg(value), Imm(index), secret_arg],
            )
        };
        if is_nullable(receiver.ty) {
            self.optional_projection(receiver, projected, ty, project)
        } else {
            let value = project(self, receiver)?;
            self.convert(value, ty)
        }
    }

    fn index(
        &mut self,
        receiver: Register,
        index: &Expr,
        optional: bool,
        ty: u16,
        depth: usize,
    ) -> Result<Register, LoadError> {
        let list = base(receiver.ty);
        if self.types.kind(list) != Some(NominalTypeKind::List)
            || (is_nullable(receiver.ty) && !optional)
        {
            return Err(INVALID);
        }
        let elem = self.types.child(list, 0).ok_or(INVALID)?;
        let project = |builder: &mut Self, value| {
            let index = builder.lower(index, depth)?;
            builder.emit(OP_INDEX_LIST, elem, [Reg(value), Reg(index), ZERO])
        };
        if is_nullable(receiver.ty) {
            self.optional_projection(receiver, elem, ty, project)
        } else {
            let value = project(self, receiver)?;
            self.convert(value, ty)
        }
    }

    fn optional_projection(
        &mut self,
        receiver: Register,
        projected: u16,
        ty: u16,
        project: impl FnOnce(&mut Self, Register) -> Result<Register, LoadError>,
    ) -> Result<Register, LoadError> {
        let is_null = self.emit(OP_IS_NULL, TY_BOOL_ID, [Reg(receiver), ZERO, ZERO])?;
        self.branch(
            is_null,
            [TY_NULL_LITERAL, projected],
            ty,
            Self::null,
            |builder| {
                let value = builder.unwrap_optional(receiver)?;
                project(builder, value)
            },
        )
    }

    fn composite(
        &mut self,
        ty: u16,
        slots: &[(u16, Expr)],
        depth: usize,
    ) -> Result<Register, LoadError> {
        let comp = base(ty);
        let Some(NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List) =
            self.types.kind(comp)
        else {
            return Err(INVALID);
        };
        let mut seen = BTreeSet::new();
        let mut operand = |builder: &mut Self, slot, expr| {
            if !seen.insert(slot) {
                return Err(INVALID);
            }
            let slot_ty = builder.types.child(comp, slot).ok_or(INVALID)?;
            let value = builder.lower(expr, depth)?;
            builder.for_slot(value, slot_ty).map(Reg)
        };
        let (mut result, rest) = match slots {
            [] => (
                self.emit(OP_MAKE_COMPOSITE, comp, [Imm(comp), ZERO, ZERO])?,
                slots,
            ),
            [(0, a), (1, b), tail @ ..] => {
                let a = operand(self, 0, a)?;
                let b = operand(self, 1, b)?;
                (self.emit(OP_MAKE_COMPOSITE, comp, [Imm(comp), a, b])?, tail)
            }
            [(slot, first), tail @ ..] => {
                let first = operand(self, *slot, first)?;
                (
                    self.emit(OP_MAKE_COMPOSITE, comp, [Imm(comp), first, Imm(*slot)])?,
                    tail,
                )
            }
        };
        for (slot, expr) in rest {
            let value = operand(self, *slot, expr)?;
            result = self.emit(OP_MAKE_COMPOSITE, comp, [Reg(result), value, Imm(*slot)])?;
        }
        self.convert(result, ty)
    }

    fn enum_value(
        &mut self,
        ty: u16,
        variant: u16,
        payload: Option<&Expr>,
        depth: usize,
    ) -> Result<Register, LoadError> {
        let enum_ty = base(ty);
        if self.types.kind(enum_ty) != Some(NominalTypeKind::Enum)
            || variant >= self.types.slot_count(enum_ty).ok_or(INVALID)?
        {
            return Err(INVALID);
        }
        let args = match (payload, self.types.child(enum_ty, variant)) {
            (None, None) => [Imm(enum_ty), Imm(variant), ZERO],
            (Some(payload), Some(slot_ty)) => {
                let value = self.lower(payload, depth)?;
                let payload = self.for_slot(value, slot_ty)?;
                [Imm(enum_ty), Reg(payload), Imm(variant)]
            }
            _ => return Err(INVALID),
        };
        let result = self.emit(OP_MAKE_COMPOSITE, enum_ty, args)?;
        self.convert(result, ty)
    }

    fn format(
        &mut self,
        parts: &[(Expr, Option<u8>)],
        ty: u16,
        depth: usize,
    ) -> Result<Register, LoadError> {
        let mut prefix = None;
        for (part, precision) in parts {
            let value = self.lower(part, depth)?;
            let spec = precision.map_or(0, |digits| FMT_PRECISION_FLAG | u16::from(digits));
            let out = lifted_result(
                self.types,
                [prefix.map(|reg: Register| reg.ty), Some(value.ty), None],
                TY_STRING_ID,
            )
            .ok_or(INVALID)?;
            prefix = Some(self.emit(
                OP_FORMAT,
                out,
                [prefix.map_or(ZERO, Reg), Reg(value), Imm(spec)],
            )?);
        }
        let value = match prefix {
            Some(value) => value,
            None => self.constant(TY_STRING_ID, &Constant::String(String::new()))?,
        };
        self.convert(value, ty)
    }

    fn rich(&mut self, spans: &[Expr], ty: u16, depth: usize) -> Result<Register, LoadError> {
        let mut prefix = None;
        for spans in spans.chunks(2) {
            let first = self.lower(spans.first().ok_or(INVALID)?, depth)?;
            let second = spans
                .get(1)
                .map(|span| self.lower(span, depth))
                .transpose()?;
            let out = lifted_result(
                self.types,
                [
                    prefix.map(|reg: Register| reg.ty),
                    Some(first.ty),
                    second.map(|reg| reg.ty),
                ],
                TY_RICH_TEXT_ID,
            )
            .ok_or(INVALID)?;
            prefix = Some(self.emit(
                OP_BUILD_RICH_TEXT,
                out,
                [
                    prefix.map_or(ZERO, Reg),
                    Reg(first),
                    second.map_or(ZERO, Reg),
                ],
            )?);
        }
        // A typed empty list uses RichList, since chained mode needs a span.
        self.convert(prefix.ok_or(INVALID)?, ty)
    }
}

fn base(ty: u16) -> u16 {
    ty & !NULLABLE_TYPE_BIT
}

fn is_nullable(ty: u16) -> bool {
    ty & NULLABLE_TYPE_BIT != 0
}

fn nullable(ty: u16) -> u16 {
    ty | NULLABLE_TYPE_BIT
}

fn flattened_inner(types: &EncodedTypes, ty: u16) -> u16 {
    types.secret_inner(base(ty)).unwrap_or(ty) | (ty & NULLABLE_TYPE_BIT)
}

fn continues_optional_chain(mut expr: &Expr) -> bool {
    while let ExprKind::Field {
        receiver, optional, ..
    }
    | ExprKind::Index {
        receiver, optional, ..
    } = &expr.kind
    {
        if *optional {
            return true;
        }
        expr = receiver;
    }
    false
}

fn lifted_result(types: &EncodedTypes, operands: [Option<u16>; 3], result: u16) -> Option<u16> {
    let joined = operands
        .into_iter()
        .flatten()
        .try_fold(TAINT_PUBLIC, |joined, ty| {
            Some(join_taint(joined, types.taint(ty)?))
        })?;
    if joined == TAINT_PUBLIC {
        Some(result)
    } else {
        types.secret_of(result)
    }
}

/// Verifies the serialized section using the exact type graph and resolved
/// constant/source tables. The loader owns register liveness, opcode admission,
/// and taint enforcement. The callbacks resolve operands in the bundle's scope.
fn verify(
    encoded: &EncodedDags,
    types: &EncodedTypes,
    role: BundleRole,
    allow_mod_hdr_headroom: bool,
) -> Result<(), LoadError> {
    if encoded.bytes.is_empty() && encoded.constants.is_empty() && encoded.sources.is_empty() {
        return Ok(());
    }
    let (count, op_base) = verify_flat_expr_dag_directory(&encoded.bytes, role)?;
    if encoded.sources.len() != count {
        return Err(INVALID);
    }
    let bytes = SafeBytes(&encoded.bytes);
    let mut const_base = 0;
    for (index, sources) in encoded.sources.iter().enumerate() {
        let desc = HEADER_LEN + index * DESC_LEN;
        let start = bytes.u32_le(desc).ok_or(INVALID)? as usize;
        let len = usize::from(bytes.u16_le(desc + 4).ok_or(INVALID)?);
        let ty = bytes.u16_le(desc + 6).ok_or(INVALID)?;
        let taint = bytes.u8_at(desc + 8).ok_or(INVALID)?;
        let owner = bytes
            .u8_at(desc + 9)
            .and_then(DagOwnerKind::from_u8)
            .ok_or(INVALID)?;
        if bytes.u32_le(desc + 12).ok_or(INVALID)? as usize != const_base {
            return Err(INVALID);
        }
        let const_end = if index + 1 == count {
            encoded.constants.len()
        } else {
            bytes.u32_le(desc + DESC_LEN + 12).ok_or(INVALID)? as usize
        };
        let constants = encoded
            .constants
            .get(const_base..const_end)
            .ok_or(INVALID)?;
        for constant in constants {
            if let Constant::Color(rgba) = constant.value {
                verify_static_rgba_slot(rgba.map(f32::from_bits), role, allow_mod_hdr_headroom)?;
            }
        }
        const_base = const_end;
        let ops = bytes
            .slice(op_base + start * OP_LEN, len * OP_LEN)
            .ok_or(INVALID)?;
        let context = Verification {
            types,
            constants,
            sources,
        };
        verify_single_flat_expr_dag(
            ops,
            role,
            owner,
            allow_mod_hdr_headroom,
            ty,
            taint,
            |id| types.coarse(id),
            |id| types.kind(id),
            |id| types.inherent(id),
            |id| types.secret_inner(id),
            |opcode, a, b| context.source(opcode, a, b),
            |opcode, ty, b, c| child_type(types, opcode, ty, b, c),
            |opcode, _, _, ta, tb, tc, a, b, c| context.infer(opcode, [ta, tb, tc], [a, b, c]),
        )?;
    }
    Ok(())
}

#[derive(Debug)]
struct Verification<'a> {
    types: &'a EncodedTypes,
    constants: &'a [EncodedConstant],
    sources: &'a [EncodedSource],
}

impl Verification<'_> {
    fn source(&self, opcode: u8, a: u16, b: u16) -> Option<u16> {
        match opcode {
            OP_CONST_COLOR => constant_ty(self.constants.get(usize::from(a))?, opcode),
            OP_MAKE_COMPOSITE if !is_nullable(a) => match self.types.kind(a)? {
                NominalTypeKind::Enum
                    if b < self.types.slot_count(a)? && self.types.child(a, b).is_none() =>
                {
                    Some(a)
                }
                NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List
                    if b == 0 =>
                {
                    Some(a)
                }
                _ => None,
            },
            OP_LOAD_PARAM | OP_LOAD_EXTERN | OP_LOAD_STATE | OP_LOAD_CONTEXT
            | OP_LOAD_CONTAINER | OP_LOAD_TOKEN | OP_LOAD_I18N | OP_IS_PROVIDED => {
                let index = self
                    .sources
                    .binary_search_by_key(&(opcode, a, b), |source| {
                        (source.opcode, source.a, source.b)
                    })
                    .ok()?;
                let ty = self.sources.get(index)?.ty;
                self.types.taint(ty)?;
                Some(ty)
            }
            _ => None,
        }
    }

    fn infer(&self, opcode: u8, operands: [Option<u16>; 3], args: [u16; 3]) -> Option<u16> {
        let [a, b, c] = args;
        match opcode {
            OP_CONST_SCALAR => constant_ty(self.constants.get(usize::from(a))?, opcode),
            OP_LOAD_I18N => {
                let [None, arg_types, inline_types] = operands else {
                    return None;
                };
                if !i18n_record(self.types, arg_types, b)
                    || !i18n_record(self.types, inline_types, c)
                {
                    return None;
                }
                self.source(opcode, a, 0)
            }
            _ => operator_type(self.types, opcode, operands, args),
        }
    }
}

fn operator_type(
    types: &EncodedTypes,
    opcode: u8,
    operands: [Option<u16>; 3],
    [_, b, c]: [u16; 3],
) -> Option<u16> {
    let result = match opcode {
        OP_EQ_NE_CMP => TY_BOOL_ID,
        OP_RICH_SPAN => TY_RICH_SPAN_ID,
        OP_BUILD_RICH_TEXT => TY_RICH_TEXT_ID,
        OP_FORMAT => TY_STRING_ID,
        OP_PURE_ARITH if (ARITH_SIZE_MODE_BASE..=ARITH_SIZE_MODE_END).contains(&c) => {
            let [_, _, None] = operands else {
                return None;
            };
            return size_type(operands, b, c - ARITH_SIZE_MODE_BASE);
        }
        OP_PURE_ARITH | OP_PURE_CLAMP | OP_PURE_COLOR_OP => {
            let input = operands.map(|id| id.map(|ty| types.secret_inner(ty).unwrap_or(ty)));
            match opcode {
                OP_PURE_ARITH => arithmetic_type(types, input, b, c),
                OP_PURE_CLAMP => clamp_type(input, c),
                _ => color_type(types, input, b, c),
            }?
        }
        OP_BUILD_GRADIENT => return gradient_type(types, operands, b, c),
        OP_CONSTRUCT_SIZE => return size_type(operands, b, c),
        _ => return None,
    };
    lifted_result(types, operands, result)
}

fn constant_ty(constant: &EncodedConstant, opcode: u8) -> Option<u16> {
    let ty = constant.ty;
    match (&constant.value, opcode) {
        (Constant::Color(_), OP_CONST_COLOR) if ty == TY_COLOR_ID => Some(ty),
        (Constant::String(_), OP_CONST_SCALAR) if base(ty) == TY_STRING_ID => Some(ty),
        (Constant::Bits(bits), OP_CONST_SCALAR) => match base(ty) {
            TY_BOOL_ID if *bits <= 1 => Some(ty),
            TY_NULL_BASE_ID if ty == TY_NULL_LITERAL && *bits == 0 => Some(ty),
            TY_RATIO_ID if (0.0..=1.0).contains(&f64::from_bits(*bits)) => Some(ty),
            TY_NUMBER_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID
                if f64::from_bits(*bits).is_finite() =>
            {
                Some(ty)
            }
            TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID
                if f32::from_bits(*bits as u32).is_finite() =>
            {
                Some(ty)
            }
            TY_INT_ID | TY_U64_ID | TY_ASSET_ICON_ID | TY_ASSET_IMAGE_ID | TY_ASSET_CUE_ID
            | TY_ASSET_FONT_ID | TY_ASSET_CURSOR_ID => Some(ty),
            _ => None,
        },
        _ => None,
    }
}

fn child_type(types: &EncodedTypes, opcode: u8, ty: u16, b: u16, c: u16) -> Option<u16> {
    if is_nullable(ty) {
        return None;
    }
    match opcode {
        OP_FIELD_OR_TUPLE_GET | OP_MAKE_COMPOSITE if c == 0 => types.child(ty, b),
        OP_INDEX_LIST if b == 0 && c == 0 && types.kind(ty) == Some(NominalTypeKind::List) => {
            types.child(ty, 0)
        }
        OP_LIST_LEN if b == 0 && c == 0 => {
            if let Some(inner) = types.secret_inner(ty) {
                (types.kind(inner) == Some(NominalTypeKind::List))
                    .then(|| types.secret_of(TY_INT_ID))?
            } else {
                (types.kind(ty) == Some(NominalTypeKind::List)).then_some(TY_INT_ID)
            }
        }
        OP_IS_VARIANT
            if c == 0
                && types.kind(ty) == Some(NominalTypeKind::Enum)
                && b < types.slot_count(ty)? =>
        {
            Some(types.child(ty, b).unwrap_or(TY_BOOL_ID))
        }
        OP_VARIANT_PAYLOAD_GET if types.kind(ty) == Some(NominalTypeKind::Enum) => {
            let payload = types.child(ty, b)?;
            if c == 0 {
                return Some(payload);
            }
            if is_nullable(payload)
                || !matches!(
                    types.kind(payload),
                    Some(NominalTypeKind::Struct | NominalTypeKind::Tuple)
                )
            {
                return None;
            }
            types.child(payload, c - 1)
        }
        _ => None,
    }
}

fn i18n_record(types: &EncodedTypes, ty: Option<u16>, arg: u16) -> bool {
    match ty {
        None => arg == 0,
        Some(ty) => {
            !is_nullable(ty)
                && matches!(
                    types.kind(ty),
                    Some(NominalTypeKind::Struct | NominalTypeKind::Tuple)
                )
        }
    }
}

fn number(ty: u16) -> bool {
    matches!(ty, TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID)
}

fn dimension(ty: u16) -> bool {
    matches!(ty, TY_LENGTH_ID | TY_ANGLE_ID | TY_DURATION_ID)
}

fn arithmetic_type(
    types: &EncodedTypes,
    inputs: [Option<u16>; 3],
    b: u16,
    mode: u16,
) -> Option<u16> {
    match (inputs, mode) {
        ([Some(TY_BOOL_ID), None, None], ARITH_NOT) if b == 0 => Some(TY_BOOL_ID),
        ([Some(a), None, None], ARITH_NEG | ARITH_ABS) if b == 0 && (number(a) || dimension(a)) => {
            Some(if mode == ARITH_NEG && a == TY_RATIO_ID {
                TY_NUMBER_ID
            } else {
                a
            })
        }
        ([Some(a), None, None], ARITH_ROUND | ARITH_FLOOR | ARITH_CEIL) if b == 0 && number(a) => {
            Some(if a == TY_INT_ID { a } else { TY_NUMBER_ID })
        }
        ([Some(a), None, None], ARITH_RATIO) if b == 0 && number(a) => Some(TY_RATIO_ID),
        ([Some(a), None, None], ARITH_NUMBER) if b == 0 && number(a) => Some(TY_NUMBER_ID),
        ([Some(a), None, None], ARITH_PCT) if b == 0 && number(a) => Some(TY_LENGTH_ID),
        ([Some(a), None, None], ARITH_SIN | ARITH_COS)
            if b == 0 && (number(a) || a == TY_ANGLE_ID) =>
        {
            Some(TY_NUMBER_ID)
        }
        ([Some(TY_LENGTH_ID), None, None], ARITH_LENGTH_TO_SIZE) if b == 0 => Some(TY_SIZE_SPEC_ID),
        ([Some(TY_LENGTH_ID | TY_SIZE_SPEC_ID), None, None], ARITH_LENGTH_TO_TRACK) if b == 0 => {
            Some(TY_TRACK_SIZE_ID)
        }
        ([Some(TY_STRING_ID), Some(TY_STRING_ID), None], ARITH_CONCAT) => Some(TY_STRING_ID),
        ([Some(a), Some(b), None], ARITH_ATAN2) if number(a) && number(b) => Some(TY_ANGLE_ID),
        ([Some(a), Some(b), None], ARITH_LT | ARITH_LE | ARITH_GT | ARITH_GE)
            if (number(a) && number(b)) || (a == b && (dimension(a) || a == TY_U64_ID)) =>
        {
            Some(TY_BOOL_ID)
        }
        ([Some(a), Some(b), None], ARITH_ADD | ARITH_SUB | ARITH_MUL | ARITH_DIV | ARITH_REM) => {
            binary_math(a, b, mode)
        }
        ([Some(a), Some(b), None], ARITH_MIN | ARITH_MAX) => clamp_join(a, b),
        ([Some(pair), Some(value), None], ARITH_LERP | ARITH_INVERSE_LERP)
            if tuple_arity(types, pair, 2) =>
        {
            let a = types.child(pair, 0)?;
            let b = types.child(pair, 1)?;
            interpolation_type(a, b, value, mode)
        }
        ([Some(tuple), None, None], ARITH_REMAP) if b == 0 && tuple_arity(types, tuple, 5) => {
            let value = types.child(tuple, 0)?;
            let lo = types.child(tuple, 1)?;
            let hi = types.child(tuple, 2)?;
            interpolation_type(lo, hi, value, ARITH_INVERSE_LERP)?;
            interpolation_type(
                types.child(tuple, 3)?,
                types.child(tuple, 4)?,
                TY_NUMBER_ID,
                ARITH_LERP,
            )
        }
        _ => None,
    }
}

fn binary_math(a: u16, b: u16, mode: u16) -> Option<u16> {
    if number(a) && number(b) {
        return Some(if a == b && a == TY_INT_ID && mode != ARITH_DIV {
            TY_INT_ID
        } else {
            TY_NUMBER_ID
        });
    }
    if a == b && a == TY_U64_ID {
        return Some(TY_U64_ID);
    }
    match mode {
        ARITH_ADD | ARITH_SUB if a == b && dimension(a) => Some(a),
        ARITH_MUL | ARITH_DIV if dimension(a) && number(b) => Some(a),
        ARITH_MUL if number(a) && dimension(b) => Some(b),
        ARITH_DIV if a == b && dimension(a) => Some(TY_NUMBER_ID),
        _ => None,
    }
}

fn interpolation_type(a: u16, b: u16, value: u16, mode: u16) -> Option<u16> {
    let range = if a == b && dimension(a) {
        a
    } else if number(a) && number(b) {
        TY_NUMBER_ID
    } else {
        return None;
    };
    match mode {
        ARITH_LERP if number(value) => Some(range),
        ARITH_INVERSE_LERP if value == range || (range == TY_NUMBER_ID && number(value)) => {
            Some(TY_NUMBER_ID)
        }
        _ => None,
    }
}

fn clamp_join(a: u16, b: u16) -> Option<u16> {
    if a == b && (number(a) || dimension(a) || a == TY_SIZE_SPEC_ID) {
        Some(a)
    } else if number(a) && number(b) {
        Some(TY_NUMBER_ID)
    } else if matches!(
        (a, b),
        (TY_SIZE_SPEC_ID, TY_LENGTH_ID) | (TY_LENGTH_ID, TY_SIZE_SPEC_ID)
    ) {
        Some(TY_SIZE_SPEC_ID)
    } else {
        None
    }
}

fn clamp_type(operands: [Option<u16>; 3], c: u16) -> Option<u16> {
    match operands {
        [Some(a), Some(b), Some(c)] => clamp_join(clamp_join(a, b)?, c),
        [Some(a), Some(b), None] if matches!(c, ARITH_MIN | ARITH_MAX) => clamp_join(a, b),
        _ => None,
    }
}

fn tuple_arity(types: &EncodedTypes, ty: u16, count: u16) -> bool {
    !is_nullable(ty)
        && types.kind(ty) == Some(NominalTypeKind::Tuple)
        && types.slot_count(ty) == Some(count)
}

fn color_type(types: &EncodedTypes, operands: [Option<u16>; 3], b: u16, c: u16) -> Option<u16> {
    let valid = match (operands, c) {
        ([Some(TY_COLOR_ID), Some(alpha), None], COLOR_WITH_ALPHA) => number(alpha),
        ([Some(tuple), Some(alpha), None], COLOR_LINEAR_RGBA | COLOR_SRGBA) => {
            number(alpha)
                && tuple_arity(types, tuple, 3)
                && (0..3).all(|i| types.child(tuple, i).is_some_and(number))
        }
        ([Some(tuple), None, None], COLOR_LINEAR_RGBA | COLOR_SRGBA) if b == 0 => {
            tuple_arity(types, tuple, 4)
                && (0..4).all(|i| types.child(tuple, i).is_some_and(number))
        }
        ([Some(TY_COLOR_ID), Some(TY_COLOR_ID), Some(ratio)], _) => number(ratio),
        ([Some(l), Some(chroma), Some(hue)], _) => {
            number(l) && number(chroma) && (number(hue) || hue == TY_ANGLE_ID)
        }
        _ => false,
    };
    valid.then_some(TY_COLOR_ID)
}

fn gradient_type(types: &EncodedTypes, operands: [Option<u16>; 3], b: u16, c: u16) -> Option<u16> {
    let stops = |list| {
        !is_nullable(list)
            && types.kind(list) == Some(NominalTypeKind::List)
            && types.child(list, 0).is_some_and(|stop| {
                tuple_arity(types, stop, 2)
                    && types.child(stop, 0) == Some(TY_COLOR_ID)
                    && types.child(stop, 1) == Some(TY_RATIO_ID)
            })
    };
    let center =
        |ty| tuple_arity(types, ty, 2) && (0..2).all(|i| types.child(ty, i) == Some(TY_RATIO_ID));
    let valid = match (operands, c) {
        ([Some(TY_ANGLE_ID), Some(list), None], GRADIENT_LINEAR) => stops(list),
        ([Some(list), None, None], GRADIENT_RADIAL | GRADIENT_CONIC) if b == 0 => stops(list),
        ([Some(list), Some(point), None], GRADIENT_RADIAL) => stops(list) && center(point),
        ([Some(list), Some(value), None], GRADIENT_CONIC) => {
            stops(list) && (value == TY_ANGLE_ID || center(value))
        }
        ([Some(list), Some(TY_ANGLE_ID), Some(point)], _) => stops(list) && center(point),
        _ => false,
    };
    valid.then_some(TY_GRADIENT_ID)
}

fn size_type(operands: [Option<u16>; 3], b: u16, mode: u16) -> Option<u16> {
    match (operands, mode) {
        ([Some(a), Some(b), Some(c)], _)
            if clamp_join(clamp_join(a, b)?, c)? == TY_SIZE_SPEC_ID =>
        {
            Some(TY_SIZE_SPEC_ID)
        }
        ([Some(n), None, None], SIZE_FR | SIZE_FLEX_FIT) if b == 0 && number(n) => {
            Some(TY_SIZE_SPEC_ID)
        }
        ([Some(n), None, None], SIZE_TRACK_FR) if b == 0 && number(n) => Some(TY_TRACK_SIZE_ID),
        ([Some(TY_LENGTH_ID), None, None], SIZE_FIT_CONTENT) if b == 0 => Some(TY_TRACK_SIZE_ID),
        ([Some(TY_LENGTH_ID), None, None], SIZE_FROM_LENGTH) if b == 0 => Some(TY_SIZE_SPEC_ID),
        ([Some(a), Some(b), None], SIZE_MINMAX)
            if [a, b]
                .into_iter()
                .all(|ty| matches!(ty, TY_LENGTH_ID | TY_TRACK_SIZE_ID)) =>
        {
            Some(TY_TRACK_SIZE_ID)
        }
        ([Some(TY_INT_ID | TY_U64_ID), Some(TY_TRACK_SIZE_ID), None], SIZE_REPEAT) => {
            Some(TY_TRACK_SIZE_ID)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typecheck::types::{TypeError, Types};

    fn register(result: Result<u16, TypeError>) -> Result<u16, LoadError> {
        result.map_err(|_| INVALID)
    }

    fn bits(ty: u16, value: u64) -> Expr {
        Expr {
            ty,
            kind: ExprKind::Constant(Constant::Bits(value)),
        }
    }

    fn string(text: &str) -> Expr {
        Expr {
            ty: TY_STRING_ID,
            kind: ExprKind::Constant(Constant::String(text.to_owned())),
        }
    }

    fn load(ty: u16, opcode: u8, a: u16, b: u16) -> Expr {
        Expr {
            ty,
            kind: ExprKind::Load { opcode, a, b },
        }
    }

    fn project(ty: u16, receiver: Expr, index: u16, optional: bool) -> Expr {
        Expr {
            ty,
            kind: ExprKind::Field {
                receiver: Box::new(receiver),
                index,
                optional,
            },
        }
    }

    fn apply(ty: u16, opcode: u8, mode: u16, args: Vec<Expr>) -> Expr {
        Expr {
            ty,
            kind: ExprKind::Apply { opcode, mode, args },
        }
    }

    fn tuple(ty: u16, items: Vec<Expr>) -> Expr {
        let slots = (0u16..).zip(items).collect();
        Expr {
            ty,
            kind: ExprKind::Composite { slots },
        }
    }

    fn dag(root: Expr) -> Dag {
        Dag {
            owner: DagOwnerKind::AppComponent,
            owner_id: 23,
            root,
        }
    }

    fn app(types: &EncodedTypes, root: Expr) -> Result<EncodedDags, LoadError> {
        encode(&[dag(root)], types, BundleRole::App, false)
    }

    fn ops(encoded: &EncodedDags, index: usize, role: BundleRole) -> Result<&[u8], LoadError> {
        let (count, start) = verify_flat_expr_dag_directory(&encoded.bytes, role)?;
        if index >= count {
            return Err(INVALID);
        }
        let reader = SafeBytes(&encoded.bytes);
        let desc = HEADER_LEN + index * DESC_LEN;
        let offset = reader.u32_le(desc).ok_or(INVALID)? as usize;
        let len = usize::from(reader.u16_le(desc + 4).ok_or(INVALID)?);
        reader
            .slice(start + offset * OP_LEN, len * OP_LEN)
            .ok_or(INVALID)
    }

    fn opcodes(raw: &[u8]) -> Vec<u8> {
        let (ops, rest) = raw.as_chunks::<OP_LEN>();
        assert!(rest.is_empty());
        ops.iter().map(|&[opcode, ..]| opcode).collect()
    }

    #[test]
    fn directory_and_source_operands_are_deterministic() -> Result<(), LoadError> {
        let types = Types::default().encode(BundleRole::App)?;
        assert_eq!(
            encode(&[], &types, BundleRole::App, false)?,
            EncodedDags::default()
        );
        let dags = [
            dag(bits(TY_U64_ID, u64::MAX)),
            dag(load(TY_NUMBER_ID, OP_LOAD_TOKEN, 17, 26)),
            dag(string("exact")),
        ];
        let output = encode(&dags, &types, BundleRole::App, false)?;
        assert_eq!(encode(&dags, &types, BundleRole::App, false)?, output);
        assert_eq!(
            verify_flat_expr_dag_directory(&output.bytes, BundleRole::App),
            Ok((3, 64))
        );
        let read = SafeBytes(&output.bytes);
        assert_eq!(read.u16_le(HEADER_LEN + 10), Some(23));
        assert_eq!(read.u32_le(HEADER_LEN + 12), Some(0));
        assert_eq!(read.u32_le(HEADER_LEN + DESC_LEN * 2 + 12), Some(1));
        assert_eq!(
            output.constants,
            vec![
                EncodedConstant {
                    ty: TY_U64_ID,
                    value: Constant::Bits(u64::MAX)
                },
                EncodedConstant {
                    ty: TY_STRING_ID,
                    value: Constant::String("exact".to_owned())
                },
            ]
        );
        assert_eq!(
            output.sources.get(1).and_then(|dag| dag.first()),
            Some(&EncodedSource {
                opcode: OP_LOAD_TOKEN,
                a: 17,
                b: 26,
                ty: TY_NUMBER_ID
            })
        );
        let token = SafeBytes(ops(&output, 1, BundleRole::App)?);
        assert_eq!(
            (token.u8_at(0), token.u16_le(2), token.u16_le(4)),
            (Some(OP_LOAD_TOKEN), Some(17), Some(26))
        );
        Ok(())
    }

    #[test]
    fn coalesce_branches_on_outer_null_and_promotes_fallback() -> Result<(), LoadError> {
        let mut types = Types::default();
        let secret = register(types.secret(TY_STRING_ID))?;
        let encoded = types.encode(BundleRole::App)?;
        let expr = Expr {
            ty: secret,
            kind: ExprKind::Coalesce {
                left: Box::new(load(nullable(secret), OP_LOAD_EXTERN, 19, 0)),
                right: Box::new(string("fallback")),
            },
        };
        let output = app(&encoded, expr)?;
        let raw = ops(&output, 0, BundleRole::App)?;
        assert_eq!(
            opcodes(raw),
            [
                OP_LOAD_EXTERN,
                OP_IS_NULL,
                OP_BRANCH_FALSE,
                OP_CONST_SCALAR,
                OP_WRAP_SECRET,
                OP_UNWRAP_OPT,
                OP_PHI_MERGE
            ]
        );
        let read = SafeBytes(raw);
        assert_eq!(read.u8_at(2 * OP_LEN + 1), Some(1));
        assert_eq!(
            (read.u16_le(2 * OP_LEN + 4), read.u16_le(2 * OP_LEN + 6)),
            (Some(2), Some(1))
        );
        assert_eq!(read.u16_le(4 * OP_LEN + 4), encoded.id(secret));
        assert_eq!(read.u16_le(6 * OP_LEN + 6), Some(2));
        Ok(())
    }

    #[test]
    fn ternary_lifts_nullable_secret_and_pads_reused_arms() -> Result<(), LoadError> {
        let mut types = Types::default();
        let secret = register(types.secret(TY_STRING_ID))?;
        let inner_optional = register(types.secret(nullable(TY_STRING_ID)))?;
        let types = types.encode(BundleRole::App)?;
        let expr = Expr {
            ty: inner_optional,
            kind: ExprKind::Branch {
                condition: Box::new(load(TY_BOOL_ID, OP_LOAD_PARAM, 42, 0)),
                yes: Box::new(load(inner_optional, OP_LOAD_EXTERN, 2, 0)),
                no: Box::new(load(nullable(secret), OP_LOAD_EXTERN, 3, 0)),
            },
        };
        let output = app(&types, expr)?;
        assert_eq!(
            opcodes(ops(&output, 0, BundleRole::App)?),
            [
                OP_LOAD_PARAM,
                OP_BRANCH_FALSE,
                OP_LOAD_EXTERN,
                OP_LOAD_EXTERN,
                OP_WRAP_SECRET,
                OP_PHI_MERGE
            ]
        );

        let mut builder = Builder::new(&types, DagOwnerKind::AppComponent);
        let cond = builder.constant(TY_BOOL_ID, &Constant::Bits(1))?;
        builder.branch(
            cond,
            [TY_BOOL_ID; 2],
            TY_BOOL_ID,
            |_| Ok(cond),
            |_| Ok(cond),
        )?;
        assert_eq!(builder.ops.get(1).map(|op| op.args), Some([0, 1, 1]));
        assert_eq!(builder.ops.get(4).map(|op| op.args), Some([2, 3, 1]));
        Ok(())
    }

    #[test]
    fn monadic_projection_is_branchless_and_flattens_secret_fields() -> Result<(), LoadError> {
        let mut types = Types::default();
        let secret_text = register(types.secret(TY_STRING_ID))?;
        let fields = register(types.tuple([TY_NUMBER_ID, nullable(secret_text)]))?;
        let secret_fields = register(types.secret(fields))?;
        let secret_optional_fields = register(types.secret(nullable(fields)))?;
        let secret_number = register(types.secret(TY_NUMBER_ID))?;
        let secret_optional_text = register(types.secret(nullable(TY_STRING_ID)))?;
        let types = types.encode(BundleRole::App)?;

        for (receiver, index, optional, ty) in [
            (secret_fields, 0, false, secret_number),
            (secret_optional_fields, 1, true, secret_optional_text),
        ] {
            let output = app(
                &types,
                project(ty, load(receiver, OP_LOAD_EXTERN, 83, 0), index, optional),
            )?;
            let raw = ops(&output, 0, BundleRole::App)?;
            assert_eq!(opcodes(raw), [OP_LOAD_EXTERN, OP_FIELD_OR_TUPLE_GET]);
            let read = SafeBytes(raw);
            assert_eq!(read.u16_le(OP_LEN + 4), Some(index));
            assert_eq!(read.u16_le(OP_LEN + 6), types.id(ty));
        }
        let output = app(
            &types,
            project(
                secret_optional_text,
                load(nullable(secret_fields), OP_LOAD_EXTERN, 83, 0),
                1,
                true,
            ),
        )?;
        assert_eq!(
            opcodes(ops(&output, 0, BundleRole::App)?),
            [
                OP_LOAD_EXTERN,
                OP_IS_NULL,
                OP_BRANCH_FALSE,
                OP_CONST_SCALAR,
                OP_UNWRAP_OPT,
                OP_FIELD_OR_TUPLE_GET,
                OP_PHI_MERGE,
                OP_WRAP_SECRET
            ]
        );
        Ok(())
    }

    #[test]
    fn public_optional_chain_reads_receiver_once_and_preserves_exact_type() -> Result<(), LoadError>
    {
        let mut types = Types::default();
        let material = register(types.tuple([TY_STRING_ID]))?;
        let node = register(types.tuple([material]))?;
        let list = register(types.list(material))?;
        let types = types.encode(BundleRole::App)?;
        let material_expr = project(
            nullable(material),
            load(nullable(node), OP_LOAD_EXTERN, 33, 0),
            0,
            true,
        );
        let name = project(nullable(TY_STRING_ID), material_expr, 0, false);
        let output = app(&types, name)?;
        let codes = opcodes(ops(&output, 0, BundleRole::App)?);
        assert_eq!(
            codes.iter().filter(|&&code| code == OP_LOAD_EXTERN).count(),
            1
        );
        assert_eq!(
            codes.iter().filter(|&&code| code == OP_PHI_MERGE).count(),
            2
        );

        let output = app(
            &types,
            Expr {
                ty: nullable(material),
                kind: ExprKind::Index {
                    receiver: Box::new(load(nullable(list), OP_LOAD_PARAM, 12, 0)),
                    index: Box::new(load(TY_INT_ID, OP_LOAD_STATE, 3, 0)),
                    optional: true,
                },
            },
        )?;
        assert_eq!(
            opcodes(ops(&output, 0, BundleRole::App)?),
            [
                OP_LOAD_PARAM,
                OP_IS_NULL,
                OP_BRANCH_FALSE,
                OP_CONST_SCALAR,
                OP_UNWRAP_OPT,
                OP_LOAD_STATE,
                OP_INDEX_LIST,
                OP_PHI_MERGE
            ]
        );
        Ok(())
    }

    #[test]
    fn format_and_rich_text_chain_across_public_and_secret_inputs() -> Result<(), LoadError> {
        let mut types = Types::default();
        let sec_number = register(types.secret(TY_NUMBER_ID))?;
        let sec_string = register(types.secret(TY_STRING_ID))?;
        let sec_span = register(types.secret(TY_RICH_SPAN_ID))?;
        let sec_rich = register(types.secret(TY_RICH_TEXT_ID))?;
        let span_list = register(types.list(TY_RICH_SPAN_ID))?;
        let types = types.encode(BundleRole::App)?;
        let formatted = Expr {
            ty: sec_string,
            kind: ExprKind::Format(vec![
                (string("HP "), None),
                (load(sec_number, OP_LOAD_EXTERN, 8, 0), Some(0)),
                (string("!"), None),
            ]),
        };
        let output = app(&types, formatted.clone())?;
        let raw = ops(&output, 0, BundleRole::App)?;
        assert_eq!(
            opcodes(raw),
            [
                OP_CONST_SCALAR,
                OP_FORMAT,
                OP_LOAD_EXTERN,
                OP_FORMAT,
                OP_CONST_SCALAR,
                OP_FORMAT
            ]
        );
        assert_eq!(
            SafeBytes(raw).u16_le(3 * OP_LEN + 6),
            Some(FMT_PRECISION_FLAG)
        );

        let plain = || apply(TY_RICH_SPAN_ID, OP_RICH_SPAN, 0, vec![string("public")]);
        let secret = apply(sec_span, OP_RICH_SPAN, 0, vec![formatted]);
        let output = app(
            &types,
            Expr {
                ty: sec_rich,
                kind: ExprKind::Rich(vec![plain(), plain(), secret]),
            },
        )?;
        let raw = ops(&output, 0, BundleRole::App)?;
        let codes = opcodes(raw);
        assert_eq!(codes.get(4), Some(&OP_BUILD_RICH_TEXT));
        assert_eq!(codes.last(), Some(&OP_BUILD_RICH_TEXT));
        assert_eq!(
            SafeBytes(raw).u8_at(4 * OP_LEN + 1).map(|flags| flags & 7),
            Some(0b110)
        );
        assert_eq!(
            SafeBytes(raw)
                .u8_at(raw.len() - OP_LEN + 1)
                .map(|flags| flags & 7),
            Some(0b011)
        );
        let empty = tuple(span_list, vec![]);
        let output = app(
            &types,
            Expr {
                ty: TY_RICH_TEXT_ID,
                kind: ExprKind::RichList(Box::new(empty)),
            },
        )?;
        assert_eq!(
            opcodes(ops(&output, 0, BundleRole::App)?),
            [OP_MAKE_COMPOSITE, OP_BUILD_RICH_TEXT]
        );
        assert_eq!(
            app(
                &types,
                Expr {
                    ty: TY_STRING_ID,
                    kind: ExprKind::Format(vec![(bits(TY_INT_ID, 1), Some(2))])
                }
            ),
            Err(INVALID)
        );
        Ok(())
    }

    #[test]
    fn enum_forms_preserve_full_variant_and_exact_payload() -> Result<(), LoadError> {
        let mut types = Types::default();
        let payload = register(types.tuple([TY_STRING_ID, TY_U64_ID]))?;
        let enum_ty = register(
            types.anonymous(
                NominalTypeKind::Enum,
                (0..302)
                    .map(|i| (i.to_string(), if i == 300 { TY_BOOL_ID } else { payload }))
                    .collect(),
            ),
        )?;
        let mut types = types.encode(BundleRole::App)?;
        let encoded_enum = types.id(enum_ty).ok_or(INVALID)?;
        types
            .units
            .get_mut(usize::from(encoded_enum - FIRST_NOMINAL_TYPE_ID))
            .ok_or(INVALID)?
            .insert(300);
        let unit = Expr {
            ty: enum_ty,
            kind: ExprKind::Enum {
                variant: 300,
                payload: None,
            },
        };
        let output = app(&types, unit.clone())?;
        assert_eq!(
            SafeBytes(ops(&output, 0, BundleRole::App)?).u16_le(4),
            Some(300)
        );
        let output = app(
            &types,
            apply(TY_BOOL_ID, OP_IS_VARIANT, 300, vec![unit.clone()]),
        )?;
        assert_eq!(
            opcodes(ops(&output, 0, BundleRole::App)?),
            [OP_MAKE_COMPOSITE, OP_IS_VARIANT]
        );
        assert_eq!(
            app(&types, apply(TY_BOOL_ID, OP_IS_VARIANT, 302, vec![unit])),
            Err(INVALID)
        );

        let value = Expr {
            ty: enum_ty,
            kind: ExprKind::Enum {
                variant: 301,
                payload: Some(Box::new(tuple(
                    payload,
                    vec![string("p"), bits(TY_U64_ID, u64::MAX)],
                ))),
            },
        };
        let output = app(
            &types,
            Expr {
                ty: TY_U64_ID,
                kind: ExprKind::VariantPayload {
                    value: Box::new(value),
                    variant: 301,
                    index: 2,
                },
            },
        )?;
        let raw = ops(&output, 0, BundleRole::App)?;
        assert_eq!(
            opcodes(raw),
            [
                OP_CONST_SCALAR,
                OP_CONST_SCALAR,
                OP_MAKE_COMPOSITE,
                OP_MAKE_COMPOSITE,
                OP_VARIANT_PAYLOAD_GET
            ]
        );
        assert_eq!(SafeBytes(raw).u16_le(3 * OP_LEN + 6), Some(301));
        Ok(())
    }

    #[test]
    fn loader_infers_real_arithmetic_color_and_localization_operands() -> Result<(), LoadError> {
        let mut types = Types::default();
        let rgb = register(types.tuple([TY_NUMBER_ID; 3]))?;
        let args = register(types.tuple([TY_STRING_ID]))?;
        let types = types.encode(BundleRole::App)?;
        let number = |n: f64| bits(TY_NUMBER_ID, n.to_bits());
        let energy = load(TY_NUMBER_ID, OP_LOAD_EXTERN, 14, 0);
        let max = load(TY_NUMBER_ID, OP_LOAD_EXTERN, 15, 0);
        let divide = apply(
            TY_NUMBER_ID,
            OP_PURE_ARITH,
            ARITH_DIV,
            vec![energy, max.clone()],
        );
        let ratio = apply(TY_RATIO_ID, OP_PURE_ARITH, ARITH_RATIO, vec![divide]);
        let test = apply(TY_BOOL_ID, OP_PURE_ARITH, ARITH_GT, vec![max, number(0.0)]);
        let ternary = Expr {
            ty: TY_RATIO_ID,
            kind: ExprKind::Branch {
                condition: Box::new(test),
                yes: Box::new(ratio),
                no: Box::new(bits(TY_RATIO_ID, 0)),
            },
        };
        let dim = apply(
            TY_LENGTH_ID,
            OP_PURE_ARITH,
            ARITH_MUL,
            vec![
                load(TY_INT_ID, OP_LOAD_PARAM, 16, 0),
                bits(TY_LENGTH_ID, u64::from(14.0f32.to_bits())),
            ],
        );
        let color = apply(
            TY_COLOR_ID,
            OP_PURE_COLOR_OP,
            COLOR_LINEAR_RGBA,
            vec![
                tuple(
                    rgb,
                    vec![
                        load(TY_NUMBER_ID, OP_LOAD_TOKEN, 1, 0),
                        number(0.12),
                        number(0.04),
                    ],
                ),
                number(1.0),
            ],
        );
        let i18n = apply(
            TY_RICH_TEXT_ID,
            OP_LOAD_I18N,
            0,
            vec![bits(TY_U64_ID, 59), tuple(args, vec![string("Rift")])],
        );
        let mut output = encode(
            &[dag(ternary), dag(dim), dag(color), dag(i18n)],
            &types,
            BundleRole::App,
            false,
        )?;
        let raw = ops(&output, 3, BundleRole::App)?;
        assert_eq!(
            opcodes(raw),
            [OP_CONST_SCALAR, OP_MAKE_COMPOSITE, OP_LOAD_I18N]
        );
        assert_eq!(SafeBytes(raw).u16_le(2 * OP_LEN + 2), Some(59));
        // Tampering with the scalar mode fails the real verifier through inference.
        let (_, start) = verify_flat_expr_dag_directory(&output.bytes, BundleRole::App)?;
        *output
            .bytes
            .get_mut(start + 2 * OP_LEN + 6)
            .ok_or(INVALID)? = u8::MAX;
        assert_eq!(
            verify(&output, &types, BundleRole::App, false),
            Err(INVALID)
        );
        Ok(())
    }

    #[test]
    fn loader_enforces_secret_firewall_and_mod_opcode_zones() -> Result<(), LoadError> {
        let mut app_types = Types::default();
        let sec = register(app_types.secret(TY_BOOL_ID))?;
        let inner_null = register(app_types.secret(nullable(TY_BOOL_ID)))?;
        let app_types = app_types.encode(BundleRole::App)?;
        let expr = Expr {
            ty: TY_BOOL_ID,
            kind: ExprKind::Branch {
                condition: Box::new(load(sec, OP_LOAD_PARAM, 3, 0)),
                yes: Box::new(bits(TY_BOOL_ID, 1)),
                no: Box::new(bits(TY_BOOL_ID, 0)),
            },
        };
        assert_eq!(app(&app_types, expr), Err(INVALID));
        let inner_null = load(inner_null, OP_LOAD_PARAM, 3, 0);
        let is_null = apply(TY_BOOL_ID, OP_IS_NULL, 0, vec![inner_null.clone()]);
        assert_eq!(app(&app_types, is_null), Err(INVALID));
        let coalesced = Expr {
            ty: inner_null.ty,
            kind: ExprKind::Coalesce {
                left: Box::new(inner_null),
                right: Box::new(bits(TY_BOOL_ID, 0)),
            },
        };
        assert_eq!(app(&app_types, coalesced), Err(INVALID));

        let types = Types::default().encode(BundleRole::Mod)?;
        let mod_dag = |root| Dag {
            owner: DagOwnerKind::ModOverride,
            owner_id: 0,
            root,
        };
        let hdr = || mod_dag(load(TY_NUMBER_ID, OP_LOAD_TOKEN, 1, 0));
        encode(&[hdr()], &types, BundleRole::Mod, true)?;
        assert_eq!(
            encode(&[hdr()], &types, BundleRole::Mod, false),
            Err(LoadError::ModPolicyOrBoundsViolation)
        );
        assert_eq!(
            encode(
                &[mod_dag(load(TY_NUMBER_ID, OP_LOAD_EXTERN, 3, 0))],
                &types,
                BundleRole::Mod,
                true
            ),
            Err(LoadError::ModForbiddenBinarySection)
        );
        let clamp = apply(
            TY_SIZE_SPEC_ID,
            OP_CONSTRUCT_SIZE,
            0,
            vec![bits(TY_SIZE_SPEC_ID, 0); 3],
        );
        let fr = apply(
            TY_SIZE_SPEC_ID,
            OP_CONSTRUCT_SIZE,
            SIZE_FR,
            vec![bits(TY_NUMBER_ID, 2.0_f64.to_bits())],
        );
        let output = encode(
            &[mod_dag(clamp.clone()), mod_dag(fr)],
            &types,
            BundleRole::Mod,
            false,
        )?;
        let raw = ops(&output, 1, BundleRole::Mod)?;
        assert_eq!(opcodes(raw), [OP_CONST_SCALAR, OP_PURE_ARITH]);
        assert_eq!(
            SafeBytes(raw).u16_le(OP_LEN + 6),
            Some(ARITH_SIZE_MODE_BASE + SIZE_FR)
        );
        assert_eq!(
            opcodes(ops(&output, 0, BundleRole::Mod)?).last(),
            Some(&OP_PURE_CLAMP)
        );
        let output = app(&app_types, clamp)?;
        assert_eq!(
            opcodes(ops(&output, 0, BundleRole::App)?).last(),
            Some(&OP_CONSTRUCT_SIZE)
        );
        Ok(())
    }

    #[test]
    fn enforces_exact_operation_count_and_branch_depth_limits() -> Result<(), LoadError> {
        let types = Types::default().encode(BundleRole::App)?;
        let format = |count| Expr {
            ty: TY_STRING_ID,
            kind: ExprKind::Format(vec![(string("s"), None); count]),
        };
        assert_eq!(
            ops(&app(&types, format(MAX_DAG_LEN / 2))?, 0, BundleRole::App)?.len(),
            MAX_DAG_LEN * OP_LEN
        );
        assert_eq!(app(&types, format(MAX_DAG_LEN / 2 + 1)), Err(INVALID));
        let nested = |count| {
            (0..count).fold(bits(TY_BOOL_ID, 0), |yes, _| Expr {
                ty: TY_BOOL_ID,
                kind: ExprKind::Branch {
                    condition: Box::new(bits(TY_BOOL_ID, 1)),
                    yes: Box::new(yes),
                    no: Box::new(bits(TY_BOOL_ID, 0)),
                },
            })
        };
        app(&types, nested(MAX_BRANCH_DEPTH))?;
        assert_eq!(app(&types, nested(MAX_BRANCH_DEPTH + 1)), Err(INVALID));
        Ok(())
    }
}
