use crate::container::BundleRole;
use crate::error::{LoadError, SafeBytes};
use crate::type_table::{
    FIRST_NOMINAL_TYPE_ID, NULLABLE_TYPE_BIT, NominalTypeKind, TAINT_CONTAINS_SECRET,
    TAINT_OUTER_SECRET, TAINT_PUBLIC, TY_BOOL_ID, TY_COLOR_ID, TY_GRADIENT_ID, TY_INT_ID,
    TY_NULL_LITERAL, TY_NUMBER_ID, TY_RATIO_ID, TY_RICH_SPAN_ID, TY_RICH_TEXT_ID, TY_SIZE_SPEC_ID,
    TY_STRING_ID, TY_TRACK_SIZE_ID, TY_U64_ID, join_taint, merge_branch_types, taint_of_type_id,
    type_assignable_to_slot,
};

pub const MAX_DAG_LEN: usize = 256;
pub const MAX_BRANCH_DEPTH: usize = 16;
pub const FMT_PRECISION_FLAG: u16 = 0x0100;
pub const FMT_MAX_PRECISION: u16 = 18;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DagOwnerKind {
    AppComponent = 0,
    AppSkin = 1,
    ModOverride = 2,
    ModSkin = 3,
}

impl DagOwnerKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::AppComponent),
            1 => Some(Self::AppSkin),
            2 => Some(Self::ModOverride),
            3 => Some(Self::ModSkin),
            _ => None,
        }
    }
}

// Shared pure static & algebraic opcodes: 0x01..=0x13 (zero host bus, zero ambient state; shared by App & Mod)
pub const OP_CONST_SCALAR: u8 = 0x01;
pub const OP_CONST_COLOR: u8 = 0x02;
pub const OP_LOAD_TOKEN: u8 = 0x03;
pub const OP_LOAD_PSEUDO_STATE: u8 = 0x04;
pub const OP_PURE_ARITH: u8 = 0x05;
pub const OP_PURE_CLAMP: u8 = 0x06;
pub const OP_PURE_COLOR_OP: u8 = 0x07;
pub const OP_BUILD_GRADIENT: u8 = 0x08;
pub const OP_SELECT: u8 = 0x09;
pub const OP_BRANCH_FALSE: u8 = 0x0A;
pub const OP_EQ_NE_CMP: u8 = 0x0B;
pub const OP_IS_NULL: u8 = 0x0C;
pub const OP_PHI_MERGE: u8 = 0x0D;
pub const OP_FIELD_OR_TUPLE_GET: u8 = 0x0E;
pub const OP_UNWRAP_OPT: u8 = 0x0F;
pub const OP_MAKE_COMPOSITE: u8 = 0x10;
pub const OP_LIST_LEN: u8 = 0x11;
pub const OP_IS_VARIANT: u8 = 0x12;
pub const OP_VARIANT_PAYLOAD_GET: u8 = 0x13;

// Parameter and host-state extension opcodes: 0x14..=0x20
pub const OP_LOAD_PARAM: u8 = 0x14;
pub const OP_LOAD_EXTERN: u8 = 0x15;
pub const OP_LOAD_STATE: u8 = 0x16;
pub const OP_LOAD_CONTEXT: u8 = 0x17;
pub const OP_LOAD_CONTAINER: u8 = 0x18;
pub const OP_INDEX_LIST: u8 = 0x19;
pub const OP_LOAD_I18N: u8 = 0x1A;
pub const OP_CONSTRUCT_SIZE: u8 = 0x1B;
pub const OP_IS_PROVIDED: u8 = 0x1C;
pub const OP_RICH_SPAN: u8 = 0x1D;
pub const OP_BUILD_RICH_TEXT: u8 = 0x1E;
pub const OP_WRAP_SECRET: u8 = 0x1F;
pub const OP_FORMAT: u8 = 0x20;

#[derive(Clone, Copy, Default)]
struct BranchFrame {
    branch_idx: u16,
    then_end: usize,
    merge_idx: usize,
    saved_live: [u64; 4],
    then_result_live: [u64; 4],
}

#[inline]
fn bit_is_set(mask: &[u64; 4], idx: usize) -> bool {
    mask.get(idx >> 6)
        .is_some_and(|word| (*word & (1u64 << (idx & 63))) != 0)
}

#[inline]
fn bit_set(mask: &mut [u64; 4], idx: usize) {
    if let Some(word) = mask.get_mut(idx >> 6) {
        *word |= 1u64 << (idx & 63);
    }
}

/// Verifies the zero-orphan `0x0D FlatExprDag` header and directory and returns `(dag_count, ops_byte_offset)`.
pub fn verify_flat_expr_dag_directory(
    sec: &[u8],
    role: BundleRole,
) -> Result<(usize, usize), LoadError> {
    if sec.len() < 16 {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let r = SafeBytes(sec);
    let dag_count = r.u32_le(0).ok_or(LoadError::InvalidExprDagTopology)? as usize;
    let total_ops = r.u32_le(4).ok_or(LoadError::InvalidExprDagTopology)? as usize;
    if r.u32_le(8) != Some(0) || r.u32_le(12) != Some(0) || dag_count == 0 {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let dir_bytes = dag_count
        .checked_mul(16)
        .ok_or(LoadError::InvalidExprDagTopology)?;
    let ops_bytes = total_ops
        .checked_mul(8)
        .ok_or(LoadError::InvalidExprDagTopology)?;
    let expected_len = 16usize
        .checked_add(dir_bytes)
        .and_then(|v| v.checked_add(ops_bytes))
        .ok_or(LoadError::InvalidExprDagTopology)?;
    if expected_len != sec.len() {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let mut cursor: usize = 0;
    for k in 0..dag_count {
        let off = 16 + k * 16;
        let op_off = r.u32_le(off).ok_or(LoadError::InvalidExprDagTopology)? as usize;
        let op_len = r.u16_le(off + 4).ok_or(LoadError::InvalidExprDagTopology)? as usize;
        let exp_taint = r.u8_at(off + 8).ok_or(LoadError::InvalidExprDagTopology)?;
        let owner_raw = r.u8_at(off + 9).ok_or(LoadError::InvalidExprDagTopology)?;
        let is_mod_owner = owner_raw == (DagOwnerKind::ModOverride as u8)
            || owner_raw == (DagOwnerKind::ModSkin as u8);
        if owner_raw > (DagOwnerKind::ModSkin as u8) || (role == BundleRole::Mod) != is_mod_owner {
            return Err(LoadError::ModForbiddenBinarySection);
        }
        if op_off != cursor || op_len == 0 || op_len > MAX_DAG_LEN || exp_taint > TAINT_OUTER_SECRET
        {
            return Err(LoadError::InvalidExprDagTopology);
        }
        if (role == BundleRole::Mod || owner_raw == DagOwnerKind::AppSkin as u8)
            && exp_taint != TAINT_PUBLIC
        {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        cursor = cursor
            .checked_add(op_len)
            .ok_or(LoadError::InvalidExprDagTopology)?;
    }
    if cursor != total_ops {
        return Err(LoadError::InvalidExprDagTopology);
    }
    Ok((dag_count, 16 + dir_bytes))
}

/// Single-pass `O(N)` verifier for one `0x0D FlatExprDag` instruction sequence (`§3.6`, `§5`).
#[allow(clippy::too_many_arguments)]
pub fn verify_single_flat_expr_dag(
    raw_ops: &[u8],
    role: BundleRole,
    owner_kind: DagOwnerKind,
    allow_mod_hdr_headroom: bool,
    expected_result_ty_id: u16,
    expected_result_taint: u8,
    coarse_ty_of: impl Fn(u16) -> Option<u8>,
    nominal_kind_of: impl Fn(u16) -> Option<NominalTypeKind>,
    nominal_inherent_taint_of: impl Fn(u16) -> Option<u8>,
    unwrap_secret_of: impl Fn(u16) -> Option<u16>,
    source_ty_of: impl Fn(u8, u16, u16) -> Option<u16>,
    child_ty_of: impl Fn(u8, u16, u16, u16) -> Option<u16>,
    infer_opcode_ty: impl Fn(
        u8,
        u8,
        bool,
        Option<u16>,
        Option<u16>,
        Option<u16>,
        u16,
        u16,
        u16,
    ) -> Option<u16>,
) -> Result<(), LoadError> {
    if raw_ops.is_empty() || !raw_ops.len().is_multiple_of(8) || (raw_ops.len() / 8) > MAX_DAG_LEN {
        return Err(LoadError::InvalidExprDagTopology);
    }
    let is_mod_owner = matches!(
        owner_kind,
        DagOwnerKind::ModOverride | DagOwnerKind::ModSkin
    );
    if (role == BundleRole::Mod) != is_mod_owner {
        return Err(LoadError::ModForbiddenBinarySection);
    }
    if matches!(
        owner_kind,
        DagOwnerKind::ModOverride | DagOwnerKind::ModSkin | DagOwnerKind::AppSkin
    ) && expected_result_taint != TAINT_PUBLIC
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }

    // Dual-layer nullability predicate: catches both outer T? and inner-nullable Secret<T?> (SecretWrap(T | 0x8000))
    let is_any_nullable = |t: u16| {
        (t & NULLABLE_TYPE_BIT) != 0
            || matches!(unwrap_secret_of(t), Some(inner) if (inner & NULLABLE_TYPE_BIT) != 0)
    };

    let count = raw_ops.len() / 8;
    let reader = SafeBytes(raw_ops);
    let mut reg_type_id = [0u16; MAX_DAG_LEN];
    let mut live_mask = [0u64; 4];
    let mut branch_stack = [BranchFrame::default(); MAX_BRANCH_DEPTH];
    let mut branch_sp: usize = 0;

    for idx in 0..count {
        if let Some(top) = branch_sp
            .checked_sub(1)
            .and_then(|top_idx| branch_stack.get_mut(top_idx))
            && idx == top.then_end.saturating_add(1)
        {
            top.then_result_live = live_mask;
            live_mask = top.saved_live;
        }

        let base = idx * 8;
        let opcode = reader
            .u8_at(base)
            .ok_or(LoadError::InvalidExprDagTopology)?;
        let flags = reader
            .u8_at(base + 1)
            .ok_or(LoadError::InvalidExprDagTopology)?;
        let arg_a = reader
            .u16_le(base + 2)
            .ok_or(LoadError::InvalidExprDagTopology)?;
        let arg_b = reader
            .u16_le(base + 4)
            .ok_or(LoadError::InvalidExprDagTopology)?;
        let arg_c = reader
            .u16_le(base + 6)
            .ok_or(LoadError::InvalidExprDagTopology)?;

        let is_pure_op = (OP_CONST_SCALAR..=OP_VARIANT_PAYLOAD_GET).contains(&opcode);
        let is_app_op = (OP_LOAD_PARAM..=OP_FORMAT).contains(&opcode);
        match owner_kind {
            DagOwnerKind::ModOverride => {
                if !is_pure_op {
                    return Err(LoadError::ModForbiddenBinarySection);
                }
            }
            DagOwnerKind::ModSkin => {
                if !is_pure_op && opcode != OP_LOAD_PARAM {
                    return Err(LoadError::ModForbiddenBinarySection);
                }
            }
            DagOwnerKind::AppSkin => {
                if !is_pure_op && opcode != OP_LOAD_PARAM {
                    return Err(LoadError::InvalidExprDagTopology);
                }
            }
            DagOwnerKind::AppComponent => {
                if !is_pure_op && !is_app_op {
                    return Err(LoadError::InvalidExprDagTopology);
                }
            }
        }

        let a_is_reg = (flags & 0b001) != 0;
        let b_is_reg = (flags & 0b010) != 0;
        let c_is_reg = (flags & 0b100) != 0;
        let out_coarse_ty = (flags >> 3) & 0x0F;
        let out_nullable = (flags & 0x80) != 0;

        let at_merge = branch_sp
            .checked_sub(1)
            .and_then(|top_idx| branch_stack.get(top_idx))
            .is_some_and(|frame| idx == frame.merge_idx);
        if at_merge != (opcode == OP_PHI_MERGE) {
            return Err(LoadError::InvalidExprDagTopology);
        }
        if opcode == OP_PHI_MERGE {
            let frame = branch_sp
                .checked_sub(1)
                .and_then(|top_idx| branch_stack.get(top_idx))
                .copied()
                .ok_or(LoadError::InvalidExprDagTopology)?;
            if !a_is_reg || !b_is_reg || c_is_reg || arg_c != frame.branch_idx {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let (ta, tb) = (arg_a as usize, arg_b as usize);
            if ta >= idx
                || tb >= idx
                || !bit_is_set(&frame.then_result_live, ta)
                || !bit_is_set(&live_mask, tb)
            {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let ty_ta = *reg_type_id
                .get(ta)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            let ty_tb = *reg_type_id
                .get(tb)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            let merged_ty =
                merge_branch_types(ty_ta, ty_tb).ok_or(LoadError::InvalidExprDagTopology)?;
            taint_of_type_id(merged_ty, &nominal_inherent_taint_of)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            if coarse_ty_of(merged_ty) != Some(out_coarse_ty)
                || ((merged_ty & NULLABLE_TYPE_BIT) != 0) != out_nullable
            {
                return Err(LoadError::InvalidExprDagTopology);
            }
            branch_sp -= 1;
            live_mask = frame.saved_live;
            *reg_type_id
                .get_mut(idx)
                .ok_or(LoadError::InvalidExprDagTopology)? = merged_ty;
            bit_set(&mut live_mask, idx);
            continue;
        }

        let fetch_live = |is_reg: bool, r_idx: u16| -> Result<(Option<u16>, u8), LoadError> {
            if !is_reg {
                return Ok((None, TAINT_PUBLIC));
            }
            let u = r_idx as usize;
            if u >= idx || !bit_is_set(&live_mask, u) {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let ty = *reg_type_id
                .get(u)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            let taint = taint_of_type_id(ty, &nominal_inherent_taint_of)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            Ok((Some(ty), taint))
        };
        let (ty_a, taint_a) = fetch_live(a_is_reg, arg_a)?;
        let (ty_b, taint_b) = fetch_live(b_is_reg, arg_b)?;
        let (ty_c, taint_c) = fetch_live(c_is_reg, arg_c)?;

        if opcode == OP_BRANCH_FALSE {
            if !a_is_reg
                || b_is_reg
                || c_is_reg
                || out_coarse_ty != 0
                || out_nullable
                || ty_a != Some(TY_BOOL_ID)
                || taint_a != TAINT_PUBLIC
                || arg_b == 0
                || arg_c == 0
                || branch_sp >= MAX_BRANCH_DEPTH
            {
                return Err(LoadError::InvalidExprDagTopology);
            }
            let then_end = idx
                .checked_add(arg_b as usize)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            let merge_idx = then_end
                .checked_add(arg_c as usize)
                .and_then(|v| v.checked_add(1))
                .ok_or(LoadError::InvalidExprDagTopology)?;
            if merge_idx >= count {
                return Err(LoadError::InvalidExprDagTopology);
            }
            if let Some(&parent) = branch_sp
                .checked_sub(1)
                .and_then(|top_idx| branch_stack.get(top_idx))
            {
                let parent_limit = if idx <= parent.then_end {
                    parent.then_end
                } else {
                    parent.merge_idx - 1
                };
                if merge_idx > parent_limit {
                    return Err(LoadError::InvalidExprDagTopology);
                }
            }
            let slot = branch_stack
                .get_mut(branch_sp)
                .ok_or(LoadError::InvalidExprDagTopology)?;
            *slot = BranchFrame {
                branch_idx: idx as u16,
                then_end,
                merge_idx,
                saved_live: live_mask,
                then_result_live: [0u64; 4],
            };
            branch_sp += 1;
            continue;
        }

        let joined_taint = join_taint(join_taint(taint_a, taint_b), taint_c);
        let computed_ty_id = match opcode {
            OP_CONST_SCALAR => {
                if a_is_reg || b_is_reg || c_is_reg || arg_b != 0 || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(
                    opcode,
                    out_coarse_ty,
                    out_nullable,
                    ty_a,
                    ty_b,
                    ty_c,
                    arg_a,
                    arg_b,
                    arg_c,
                )
                .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_of_type_id(res_ty, &nominal_inherent_taint_of) != Some(TAINT_PUBLIC) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            OP_CONST_COLOR => {
                if a_is_reg || b_is_reg || c_is_reg || arg_b != 0 || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if source_ty_of(opcode, arg_a, 0) != Some(TY_COLOR_ID) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_COLOR_ID
            }
            OP_LOAD_PSEUDO_STATE => {
                if a_is_reg
                    || b_is_reg
                    || c_is_reg
                    || arg_b != 0
                    || arg_c != 0
                    || (arg_a & !0x7FFF) != 0
                {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                TY_BOOL_ID
            }
            OP_LOAD_TOKEN => {
                if a_is_reg || b_is_reg || c_is_reg || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if role == BundleRole::Mod {
                    // Mod forbids $view(0); $env(1) permits slots 0..=1 only with HDR grant (forbids pointer_coarse/keyboard_inset)
                    if arg_a == 0 || (arg_a == 1 && (!allow_mod_hdr_headroom || arg_b > 1)) {
                        return Err(LoadError::ModPolicyOrBoundsViolation);
                    }
                }
                source_ty_of(opcode, arg_a, arg_b).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_LOAD_EXTERN | OP_LOAD_STATE | OP_LOAD_PARAM | OP_LOAD_CONTEXT
            | OP_LOAD_CONTAINER => {
                if a_is_reg || b_is_reg || c_is_reg || arg_b != 0 || arg_c != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                source_ty_of(opcode, arg_a, 0).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_SELECT => {
                let (Some(ta), Some(tb)) = (ty_a, ty_b) else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                if ty_c != Some(TY_BOOL_ID) || taint_c != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                merge_branch_types(ta, tb).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_IS_NULL => {
                let Some(ta) = ty_a else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                if b_is_reg
                    || c_is_reg
                    || arg_b != 0
                    || arg_c != 0
                    || (ta & NULLABLE_TYPE_BIT) == 0
                    || taint_a == TAINT_OUTER_SECRET
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_BOOL_ID
            }
            OP_EQ_NE_CMP => {
                let (Some(ta), Some(tb)) = (ty_a, ty_b) else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                if c_is_reg || arg_c > 1 || ta == TY_NULL_LITERAL || tb == TY_NULL_LITERAL {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                // Double-strip NULLABLE_TYPE_BIT (supports RowKey==RowKey?, Secret<Int>?==Int, and Secret<Int?>==Int)
                let strip_base = |t: u16| {
                    let s1 = t & !NULLABLE_TYPE_BIT;
                    unwrap_secret_of(s1).unwrap_or(s1) & !NULLABLE_TYPE_BIT
                };
                if strip_base(ta) != strip_base(tb) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if joined_taint == TAINT_PUBLIC {
                    TY_BOOL_ID
                } else {
                    let sec_bool = infer_opcode_ty(
                        opcode,
                        out_coarse_ty,
                        out_nullable,
                        ty_a,
                        ty_b,
                        ty_c,
                        arg_a,
                        arg_b,
                        arg_c,
                    )
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (sec_bool & NULLABLE_TYPE_BIT) != 0
                        || unwrap_secret_of(sec_bool) != Some(TY_BOOL_ID)
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    sec_bool
                }
            }
            OP_FIELD_OR_TUPLE_GET => {
                let obj_ty = ty_a
                    .filter(|&id| !b_is_reg && !c_is_reg && (id & NULLABLE_TYPE_BIT) == 0)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET {
                    // Natively supports Secret<Struct>.field and branchless Secret<Struct?>?.field (automatic E506 monadic flattening)
                    let inner_obj =
                        unwrap_secret_of(obj_ty).ok_or(LoadError::InvalidExprDagTopology)?;
                    let inner_nullable = (inner_obj & NULLABLE_TYPE_BIT) != 0;
                    let base_struct = inner_obj & !NULLABLE_TYPE_BIT;
                    if !matches!(
                        nominal_kind_of(base_struct),
                        Some(NominalTypeKind::Struct | NominalTypeKind::Tuple)
                    ) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let raw_field_ty = child_ty_of(opcode, base_struct, arg_b, 0)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    let flat_field = unwrap_secret_of(raw_field_ty & !NULLABLE_TYPE_BIT)
                        .map(|u| u | (raw_field_ty & NULLABLE_TYPE_BIT))
                        .unwrap_or(raw_field_ty);
                    let expected_inner = if inner_nullable {
                        flat_field | NULLABLE_TYPE_BIT
                    } else {
                        flat_field
                    };
                    if arg_c == 0
                        || (arg_c & NULLABLE_TYPE_BIT) != 0
                        || unwrap_secret_of(arg_c) != Some(expected_inner)
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    arg_c
                } else {
                    if arg_c != 0
                        || !matches!(
                            nominal_kind_of(obj_ty),
                            Some(NominalTypeKind::Struct | NominalTypeKind::Tuple)
                        )
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    child_ty_of(opcode, obj_ty, arg_b, 0)
                        .ok_or(LoadError::InvalidExprDagTopology)?
                }
            }
            OP_UNWRAP_OPT => {
                let opt_ty = ty_a
                    .filter(|&id| {
                        !b_is_reg
                            && !c_is_reg
                            && arg_b == 0
                            && arg_c == 0
                            && (id & NULLABLE_TYPE_BIT) != 0
                            && id != TY_NULL_LITERAL
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let base_ty = opt_ty & !NULLABLE_TYPE_BIT;
                taint_of_type_id(base_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                base_ty
            }
            OP_MAKE_COMPOSITE => {
                // 4 legal forms, all enforcing exact per-slot type_assignable_to_slot;
                // Enum restricted exclusively to immutable single-op Forms 1/2 (full u16 variant); Forms 3/4 forbid Enum:
                let comp_ty = match (a_is_reg, b_is_reg, c_is_reg) {
                    (false, false, false) => {
                        if arg_c != 0 {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        match nominal_kind_of(arg_a) {
                            Some(NominalTypeKind::Enum) => {
                                if source_ty_of(opcode, arg_a, arg_b) != Some(arg_a) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            Some(
                                NominalTypeKind::Struct
                                | NominalTypeKind::Tuple
                                | NominalTypeKind::List,
                            ) => {
                                if arg_b != 0 || source_ty_of(opcode, arg_a, 0) != Some(arg_a) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            _ => return Err(LoadError::InvalidExprDagTopology),
                        }
                        arg_a
                    }
                    (false, true, false) => {
                        let Some(tb) = ty_b else {
                            return Err(LoadError::InvalidExprDagTopology);
                        };
                        match nominal_kind_of(arg_a) {
                            Some(NominalTypeKind::Enum) => {
                                let slot_ty = child_ty_of(OP_VARIANT_PAYLOAD_GET, arg_a, arg_c, 0)
                                    .ok_or(LoadError::InvalidExprDagTopology)?;
                                if !type_assignable_to_slot(tb, slot_ty) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            Some(
                                NominalTypeKind::Struct
                                | NominalTypeKind::Tuple
                                | NominalTypeKind::List,
                            ) => {
                                let slot_ty = child_ty_of(opcode, arg_a, arg_c, 0)
                                    .ok_or(LoadError::InvalidExprDagTopology)?;
                                if !type_assignable_to_slot(tb, slot_ty) {
                                    return Err(LoadError::InvalidExprDagTopology);
                                }
                            }
                            _ => return Err(LoadError::InvalidExprDagTopology),
                        }
                        arg_a
                    }
                    (false, true, true) => {
                        let (Some(tb), Some(tc)) = (ty_b, ty_c) else {
                            return Err(LoadError::InvalidExprDagTopology);
                        };
                        if !matches!(
                            nominal_kind_of(arg_a),
                            Some(
                                NominalTypeKind::Struct
                                    | NominalTypeKind::Tuple
                                    | NominalTypeKind::List
                            )
                        ) {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        let slot0 = child_ty_of(opcode, arg_a, 0, 0)
                            .ok_or(LoadError::InvalidExprDagTopology)?;
                        let slot1 = child_ty_of(opcode, arg_a, 1, 0)
                            .ok_or(LoadError::InvalidExprDagTopology)?;
                        if !type_assignable_to_slot(tb, slot0)
                            || !type_assignable_to_slot(tc, slot1)
                        {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        arg_a
                    }
                    (true, true, false) => {
                        let (Some(ta), Some(tb)) = (ty_a, ty_b) else {
                            return Err(LoadError::InvalidExprDagTopology);
                        };
                        if (ta & NULLABLE_TYPE_BIT) != 0
                            || taint_a == TAINT_OUTER_SECRET
                            || !matches!(
                                nominal_kind_of(ta),
                                Some(
                                    NominalTypeKind::Struct
                                        | NominalTypeKind::Tuple
                                        | NominalTypeKind::List
                                )
                            )
                        {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        let slot_ty = child_ty_of(opcode, ta, arg_c, 0)
                            .ok_or(LoadError::InvalidExprDagTopology)?;
                        if !type_assignable_to_slot(tb, slot_ty) {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                        ta
                    }
                    _ => return Err(LoadError::InvalidExprDagTopology),
                };
                if (comp_ty & NULLABLE_TYPE_BIT) != 0
                    || comp_ty < FIRST_NOMINAL_TYPE_ID
                    || unwrap_secret_of(comp_ty).is_some()
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let ct = taint_of_type_id(comp_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if joined_taint != TAINT_PUBLIC && ct == TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                comp_ty
            }
            OP_LIST_LEN => {
                let list_ty = ty_a
                    .filter(|&id| {
                        !b_is_reg
                            && !c_is_reg
                            && arg_b == 0
                            && arg_c == 0
                            && !is_any_nullable(id)
                            && id >= FIRST_NOMINAL_TYPE_ID
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                let list_base = unwrap_secret_of(list_ty).unwrap_or(list_ty);
                if nominal_kind_of(list_base) != Some(NominalTypeKind::List) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty =
                    child_ty_of(opcode, list_ty, 0, 0).ok_or(LoadError::InvalidExprDagTopology)?;
                let rt = taint_of_type_id(res_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET {
                    if (res_ty & NULLABLE_TYPE_BIT) != 0
                        || unwrap_secret_of(res_ty) != Some(TY_INT_ID)
                        || rt != TAINT_OUTER_SECRET
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else if res_ty != TY_INT_ID {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            OP_IS_VARIANT => {
                let enum_ty = ty_a
                    .filter(|&id| {
                        !b_is_reg
                            && !c_is_reg
                            && arg_c == 0
                            && (id & NULLABLE_TYPE_BIT) == 0
                            && id >= FIRST_NOMINAL_TYPE_ID
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET
                    || nominal_kind_of(enum_ty) != Some(NominalTypeKind::Enum)
                    || child_ty_of(opcode, enum_ty, arg_b, 0).is_none()
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_BOOL_ID
            }
            OP_VARIANT_PAYLOAD_GET => {
                let enum_ty = ty_a
                    .filter(|&id| {
                        !b_is_reg
                            && !c_is_reg
                            && (id & NULLABLE_TYPE_BIT) == 0
                            && id >= FIRST_NOMINAL_TYPE_ID
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if taint_a == TAINT_OUTER_SECRET
                    || nominal_kind_of(enum_ty) != Some(NominalTypeKind::Enum)
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                child_ty_of(opcode, enum_ty, arg_b, arg_c)
                    .ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_INDEX_LIST => {
                let list_ty = ty_a
                    .filter(|&id| {
                        b_is_reg
                            && !c_is_reg
                            && arg_c == 0
                            && (id & NULLABLE_TYPE_BIT) == 0
                            && id >= FIRST_NOMINAL_TYPE_ID
                    })
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if !matches!(ty_b, Some(TY_INT_ID | TY_U64_ID))
                    || taint_a == TAINT_OUTER_SECRET
                    || taint_b != TAINT_PUBLIC
                    || nominal_kind_of(list_ty) != Some(NominalTypeKind::List)
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                child_ty_of(opcode, list_ty, 0, 0).ok_or(LoadError::InvalidExprDagTopology)?
            }
            OP_IS_PROVIDED => {
                if a_is_reg
                    || b_is_reg
                    || c_is_reg
                    || arg_c != 0
                    || source_ty_of(opcode, arg_a, arg_b).is_none()
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_BOOL_ID
            }
            OP_RICH_SPAN => {
                let Some(ta) = ty_a else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                let inner_a = unwrap_secret_of(ta).unwrap_or(ta);
                if (ta & NULLABLE_TYPE_BIT) != 0
                    || (inner_a != TY_STRING_ID && inner_a != TY_RICH_SPAN_ID)
                    || taint_b != TAINT_PUBLIC
                    || taint_c != TAINT_PUBLIC
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if taint_a == TAINT_OUTER_SECRET {
                    let res_ty = infer_opcode_ty(
                        opcode,
                        out_coarse_ty,
                        out_nullable,
                        ty_a,
                        ty_b,
                        ty_c,
                        arg_a,
                        arg_b,
                        arg_c,
                    )
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (res_ty & NULLABLE_TYPE_BIT) != 0
                        || unwrap_secret_of(res_ty) != Some(TY_RICH_SPAN_ID)
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    res_ty
                } else {
                    TY_RICH_SPAN_ID
                }
            }
            OP_BUILD_RICH_TEXT => {
                if a_is_reg && !b_is_reg && !c_is_reg {
                    let Some(ta) = ty_a else {
                        return Err(LoadError::InvalidExprDagTopology);
                    };
                    if arg_b != 0 || arg_c != 0 || is_any_nullable(ta) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let list_ty = unwrap_secret_of(ta).unwrap_or(ta);
                    if nominal_kind_of(list_ty) != Some(NominalTypeKind::List) {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let elem_ty = child_ty_of(OP_INDEX_LIST, list_ty, 0, 0)
                        .ok_or(LoadError::InvalidExprDagTopology)?;
                    let elem_inner = unwrap_secret_of(elem_ty).unwrap_or(elem_ty);
                    if (elem_ty & NULLABLE_TYPE_BIT) != 0 || elem_inner != TY_RICH_SPAN_ID {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else if b_is_reg {
                    if let Some(ta) = ty_a {
                        let inner_a = unwrap_secret_of(ta).unwrap_or(ta);
                        if (ta & NULLABLE_TYPE_BIT) != 0 || inner_a != TY_RICH_TEXT_ID {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                    } else if arg_a != 0 {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    let Some(tb) = ty_b else {
                        return Err(LoadError::InvalidExprDagTopology);
                    };
                    let inner_b = unwrap_secret_of(tb).unwrap_or(tb);
                    if (tb & NULLABLE_TYPE_BIT) != 0 || inner_b != TY_RICH_SPAN_ID {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    if let Some(tc) = ty_c {
                        let inner_c = unwrap_secret_of(tc).unwrap_or(tc);
                        if (tc & NULLABLE_TYPE_BIT) != 0 || inner_c != TY_RICH_SPAN_ID {
                            return Err(LoadError::InvalidExprDagTopology);
                        }
                    } else if arg_c != 0 {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else {
                    return Err(LoadError::InvalidExprDagTopology);
                }

                if joined_taint != TAINT_PUBLIC {
                    let res_ty = infer_opcode_ty(
                        opcode,
                        out_coarse_ty,
                        out_nullable,
                        ty_a,
                        ty_b,
                        ty_c,
                        arg_a,
                        arg_b,
                        arg_c,
                    )
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (res_ty & NULLABLE_TYPE_BIT) != 0
                        || unwrap_secret_of(res_ty) != Some(TY_RICH_TEXT_ID)
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    res_ty
                } else {
                    TY_RICH_TEXT_ID
                }
            }
            OP_WRAP_SECRET => {
                let Some(ta) = ty_a else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                if b_is_reg
                    || c_is_reg
                    || arg_c != 0
                    || ta == TY_NULL_LITERAL
                    || taint_a == TAINT_OUTER_SECRET
                    || (arg_b & NULLABLE_TYPE_BIT) != 0
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let expected_inner = unwrap_secret_of(ta & !NULLABLE_TYPE_BIT)
                    .map(|u| u | (ta & NULLABLE_TYPE_BIT))
                    .unwrap_or(ta);
                if unwrap_secret_of(arg_b) != Some(expected_inner) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                arg_b
            }
            OP_FORMAT => {
                let Some(tb) = ty_b else {
                    return Err(LoadError::InvalidExprDagTopology);
                };
                if c_is_reg || (tb & NULLABLE_TYPE_BIT) != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if let Some(ta) = ty_a {
                    let inner_a = unwrap_secret_of(ta).unwrap_or(ta);
                    if (ta & NULLABLE_TYPE_BIT) != 0 || inner_a != TY_STRING_ID {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                } else if arg_a != 0 {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let inner_b = unwrap_secret_of(tb).unwrap_or(tb);
                if !matches!(
                    inner_b,
                    TY_STRING_ID | TY_INT_ID | TY_U64_ID | TY_NUMBER_ID | TY_RATIO_ID | TY_BOOL_ID
                ) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                if arg_c != 0 {
                    let prec = arg_c & 0x00FF;
                    if (arg_c & !0x01FF) != 0
                        || (arg_c & FMT_PRECISION_FLAG) == 0
                        || prec > FMT_MAX_PRECISION
                        || !matches!(inner_b, TY_NUMBER_ID | TY_RATIO_ID)
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                }
                if joined_taint != TAINT_PUBLIC {
                    let res_ty = infer_opcode_ty(
                        opcode,
                        out_coarse_ty,
                        out_nullable,
                        ty_a,
                        ty_b,
                        ty_c,
                        arg_a,
                        arg_b,
                        arg_c,
                    )
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                    if (res_ty & NULLABLE_TYPE_BIT) != 0
                        || unwrap_secret_of(res_ty) != Some(TY_STRING_ID)
                    {
                        return Err(LoadError::InvalidExprDagTopology);
                    }
                    res_ty
                } else {
                    TY_STRING_ID
                }
            }
            OP_BUILD_GRADIENT => {
                if joined_taint != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(
                    opcode,
                    out_coarse_ty,
                    out_nullable,
                    ty_a,
                    ty_b,
                    ty_c,
                    arg_a,
                    arg_b,
                    arg_c,
                )
                .ok_or(LoadError::InvalidExprDagTopology)?;
                if res_ty != TY_GRADIENT_ID {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                TY_GRADIENT_ID
            }
            OP_CONSTRUCT_SIZE => {
                if joined_taint != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(
                    opcode,
                    out_coarse_ty,
                    out_nullable,
                    ty_a,
                    ty_b,
                    ty_c,
                    arg_a,
                    arg_b,
                    arg_c,
                )
                .ok_or(LoadError::InvalidExprDagTopology)?;
                if !matches!(res_ty, TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            OP_LOAD_I18N => {
                if joined_taint != TAINT_PUBLIC {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(
                    opcode,
                    out_coarse_ty,
                    out_nullable,
                    ty_a,
                    ty_b,
                    ty_c,
                    arg_a,
                    arg_b,
                    arg_c,
                )
                .ok_or(LoadError::InvalidExprDagTopology)?;
                if !matches!(res_ty, TY_STRING_ID | TY_RICH_TEXT_ID) {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
            _ => {
                if matches!(ty_a, Some(t) if is_any_nullable(t))
                    || matches!(ty_b, Some(t) if is_any_nullable(t))
                    || matches!(ty_c, Some(t) if is_any_nullable(t))
                {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                let res_ty = infer_opcode_ty(
                    opcode,
                    out_coarse_ty,
                    out_nullable,
                    ty_a,
                    ty_b,
                    ty_c,
                    arg_a,
                    arg_b,
                    arg_c,
                )
                .ok_or(LoadError::InvalidExprDagTopology)?;
                let rt = taint_of_type_id(res_ty, &nominal_inherent_taint_of)
                    .ok_or(LoadError::InvalidExprDagTopology)?;
                if joined_taint == TAINT_CONTAINS_SECRET || rt != joined_taint {
                    return Err(LoadError::InvalidExprDagTopology);
                }
                res_ty
            }
        };

        let computed_taint = taint_of_type_id(computed_ty_id, &nominal_inherent_taint_of)
            .ok_or(LoadError::InvalidExprDagTopology)?;
        if is_mod_owner && computed_taint != TAINT_PUBLIC {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        if coarse_ty_of(computed_ty_id) != Some(out_coarse_ty)
            || ((computed_ty_id & NULLABLE_TYPE_BIT) != 0) != out_nullable
        {
            return Err(LoadError::InvalidExprDagTopology);
        }
        *reg_type_id
            .get_mut(idx)
            .ok_or(LoadError::InvalidExprDagTopology)? = computed_ty_id;
        bit_set(&mut live_mask, idx);
    }

    let last_idx = count
        .checked_sub(1)
        .ok_or(LoadError::InvalidExprDagTopology)?;
    let last_ty = *reg_type_id
        .get(last_idx)
        .ok_or(LoadError::InvalidExprDagTopology)?;
    let final_taint = taint_of_type_id(last_ty, &nominal_inherent_taint_of)
        .ok_or(LoadError::InvalidExprDagTopology)?;
    if branch_sp != 0
        || !bit_is_set(&live_mask, last_idx)
        || last_ty != expected_result_ty_id
        || final_taint != expected_result_taint
    {
        return Err(LoadError::InvalidExprDagTopology);
    }
    Ok(())
}
