#![forbid(unsafe_code)]

use fret_loader::*;

// Test nominal TypeTable fixture:
// 32: Struct Point { x: Number (3), y: Number (3) } -> PUBLIC
// 33: SecretWrap(String = 11) -> OUTER_SECRET
// 34: Struct AccountProfile { username: String (11), api_key: 33, nick: String? (11|0x8000), opt_key: 33|0x8000 } -> CONTAINS_SECRET
// 35: SecretWrap(Point = 32) -> OUTER_SECRET
// 36: SecretWrap(Point? = 32|0x8000) -> OUTER_SECRET
// 37: SecretWrap(Number = 3) -> OUTER_SECRET
// 38: SecretWrap(Number? = 3|0x8000) -> OUTER_SECRET
// 39: SecretWrap(Int = 1) -> OUTER_SECRET
// 40: SecretWrap(Int? = 1|0x8000) -> OUTER_SECRET
// 41: SecretWrap(Bool = 0) -> OUTER_SECRET
// 42: SecretWrap(AccountProfile = 34) -> OUTER_SECRET
// 43: SecretWrap(AccountProfile? = 34|0x8000) -> OUTER_SECRET
// 44: SecretWrap(String? = 11|0x8000) -> OUTER_SECRET
// 45: SecretWrap(RichSpan = 12) -> OUTER_SECRET
// 46: SecretWrap(RichText = 13) -> OUTER_SECRET
// 47: List<RichSpan (12)> -> PUBLIC
// 48: List<SecretWrap(RichSpan) = 45> -> CONTAINS_SECRET
// 49: List<Int (1)> -> PUBLIC
// 50: Enum AuthEvent { PublicNote(0: String), SecretLogin(1: Secret<String>), UnitIdle(300), BigPayload(301: String) } -> CONTAINS_SECRET
// 51: SecretWrap(List<Int> = 49) -> OUTER_SECRET
// 52: SecretWrap(List<Int>? = 49|0x8000) -> OUTER_SECRET
// 53: SecretWrap(List<RichSpan>? = 47|0x8000) -> OUTER_SECRET

const TY_POINT: u16 = 32;
const TY_SEC_STRING: u16 = 33;
const TY_ACCOUNT: u16 = 34;
const TY_SEC_POINT: u16 = 35;
const TY_SEC_OPT_POINT: u16 = 36;
const TY_SEC_NUMBER: u16 = 37;
const TY_SEC_OPT_NUMBER: u16 = 38;
const TY_SEC_INT: u16 = 39;
const TY_SEC_OPT_INT: u16 = 40;
const TY_SEC_BOOL: u16 = 41;
const TY_SEC_ACCOUNT: u16 = 42;
const TY_SEC_OPT_ACCOUNT: u16 = 43;
const TY_SEC_OPT_STRING: u16 = 44;
const TY_SEC_RICH_SPAN: u16 = 45;
const TY_SEC_RICH_TEXT: u16 = 46;
const TY_LIST_RICH_SPAN: u16 = 47;
const TY_LIST_SEC_RICH_SPAN: u16 = 48;
const TY_LIST_INT: u16 = 49;
const TY_AUTH_EVENT: u16 = 50;
const TY_SEC_LIST_INT: u16 = 51;
const TY_SEC_OPT_LIST_INT: u16 = 52;
const TY_SEC_OPT_LIST_RICH_SPAN: u16 = 53;

fn fixture_unwrap_secret(ty: u16) -> Option<u16> {
    if (ty & NULLABLE_TYPE_BIT) != 0 {
        return None;
    }
    match ty {
        TY_SEC_STRING => Some(TY_STRING_ID),
        TY_SEC_POINT => Some(TY_POINT),
        TY_SEC_OPT_POINT => Some(TY_POINT | NULLABLE_TYPE_BIT),
        TY_SEC_NUMBER => Some(TY_NUMBER_ID),
        TY_SEC_OPT_NUMBER => Some(TY_NUMBER_ID | NULLABLE_TYPE_BIT),
        TY_SEC_INT => Some(TY_INT_ID),
        TY_SEC_OPT_INT => Some(TY_INT_ID | NULLABLE_TYPE_BIT),
        TY_SEC_BOOL => Some(TY_BOOL_ID),
        TY_SEC_ACCOUNT => Some(TY_ACCOUNT),
        TY_SEC_OPT_ACCOUNT => Some(TY_ACCOUNT | NULLABLE_TYPE_BIT),
        TY_SEC_OPT_STRING => Some(TY_STRING_ID | NULLABLE_TYPE_BIT),
        TY_SEC_RICH_SPAN => Some(TY_RICH_SPAN_ID),
        TY_SEC_RICH_TEXT => Some(TY_RICH_TEXT_ID),
        TY_SEC_LIST_INT => Some(TY_LIST_INT),
        TY_SEC_OPT_LIST_INT => Some(TY_LIST_INT | NULLABLE_TYPE_BIT),
        TY_SEC_OPT_LIST_RICH_SPAN => Some(TY_LIST_RICH_SPAN | NULLABLE_TYPE_BIT),
        _ => None,
    }
}

fn fixture_nominal_kind(ty: u16) -> Option<NominalTypeKind> {
    if (ty & NULLABLE_TYPE_BIT) != 0 || ty < FIRST_NOMINAL_TYPE_ID {
        return None;
    }
    match ty {
        TY_POINT | TY_ACCOUNT => Some(NominalTypeKind::Struct),
        TY_LIST_RICH_SPAN | TY_LIST_SEC_RICH_SPAN | TY_LIST_INT => Some(NominalTypeKind::List),
        TY_AUTH_EVENT => Some(NominalTypeKind::Enum),
        TY_SEC_STRING
        | TY_SEC_POINT
        | TY_SEC_OPT_POINT
        | TY_SEC_NUMBER
        | TY_SEC_OPT_NUMBER
        | TY_SEC_INT
        | TY_SEC_OPT_INT
        | TY_SEC_BOOL
        | TY_SEC_ACCOUNT
        | TY_SEC_OPT_ACCOUNT
        | TY_SEC_OPT_STRING
        | TY_SEC_RICH_SPAN
        | TY_SEC_RICH_TEXT
        | TY_SEC_LIST_INT
        | TY_SEC_OPT_LIST_INT
        | TY_SEC_OPT_LIST_RICH_SPAN => Some(NominalTypeKind::SecretWrap),
        _ => None,
    }
}

fn fixture_nominal_taint(base_ty: u16) -> Option<u8> {
    match base_ty {
        TY_POINT | TY_LIST_RICH_SPAN | TY_LIST_INT => Some(TAINT_PUBLIC),
        TY_ACCOUNT | TY_LIST_SEC_RICH_SPAN | TY_AUTH_EVENT => Some(TAINT_CONTAINS_SECRET),
        TY_SEC_STRING
        | TY_SEC_POINT
        | TY_SEC_OPT_POINT
        | TY_SEC_NUMBER
        | TY_SEC_OPT_NUMBER
        | TY_SEC_INT
        | TY_SEC_OPT_INT
        | TY_SEC_BOOL
        | TY_SEC_ACCOUNT
        | TY_SEC_OPT_ACCOUNT
        | TY_SEC_OPT_STRING
        | TY_SEC_RICH_SPAN
        | TY_SEC_RICH_TEXT
        | TY_SEC_LIST_INT
        | TY_SEC_OPT_LIST_INT
        | TY_SEC_OPT_LIST_RICH_SPAN => Some(TAINT_OUTER_SECRET),
        _ => None,
    }
}

fn fixture_coarse_ty(ty: u16) -> Option<u8> {
    if ty == TY_NULL_LITERAL {
        return Some(15);
    }
    let s1 = ty & !NULLABLE_TYPE_BIT;
    let base = fixture_unwrap_secret(s1).unwrap_or(s1) & !NULLABLE_TYPE_BIT;
    if base < FIRST_NOMINAL_TYPE_ID {
        builtin_coarse_ty(base)
    } else {
        match fixture_nominal_kind(base)? {
            NominalTypeKind::Enum => Some(11),
            NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::List => Some(14),
            NominalTypeKind::SecretWrap => None,
        }
    }
}

fn fixture_source_ty(opcode: u8, arg_a: u16, arg_b: u16) -> Option<u16> {
    match opcode {
        OP_LOAD_EXTERN | OP_LOAD_PARAM => Some(arg_a),
        OP_MAKE_COMPOSITE => match (arg_a, arg_b) {
            (
                TY_POINT | TY_ACCOUNT | TY_LIST_RICH_SPAN | TY_LIST_SEC_RICH_SPAN | TY_LIST_INT,
                0,
            ) => Some(arg_a),
            (TY_AUTH_EVENT, 300) => Some(TY_AUTH_EVENT),
            _ => None,
        },
        _ => None,
    }
}

fn fixture_child_ty(opcode: u8, obj_ty: u16, arg_b: u16, arg_c: u16) -> Option<u16> {
    match opcode {
        OP_FIELD_OR_TUPLE_GET | OP_MAKE_COMPOSITE => match (obj_ty, arg_b) {
            (TY_POINT, 0) | (TY_POINT, 1) => Some(TY_NUMBER_ID),
            (TY_ACCOUNT, 0) => Some(TY_STRING_ID),
            (TY_ACCOUNT, 1) => Some(TY_SEC_STRING),
            (TY_ACCOUNT, 2) => Some(TY_STRING_ID | NULLABLE_TYPE_BIT),
            (TY_ACCOUNT, 3) => Some(TY_SEC_STRING | NULLABLE_TYPE_BIT),
            (TY_LIST_RICH_SPAN, _) => Some(TY_RICH_SPAN_ID),
            (TY_LIST_SEC_RICH_SPAN, _) => Some(TY_SEC_RICH_SPAN),
            (TY_LIST_INT, _) => Some(TY_INT_ID),
            _ => None,
        },
        OP_VARIANT_PAYLOAD_GET => match (obj_ty, arg_b, arg_c) {
            (TY_AUTH_EVENT, 0, 0) => Some(TY_STRING_ID),
            (TY_AUTH_EVENT, 1, 0) => Some(TY_SEC_STRING),
            (TY_AUTH_EVENT, 301, 0) => Some(TY_STRING_ID),
            _ => None,
        },
        OP_IS_VARIANT => match (obj_ty, arg_b) {
            (TY_AUTH_EVENT, 0 | 1 | 300 | 301) => Some(TY_BOOL_ID),
            _ => None,
        },
        OP_LIST_LEN => match obj_ty {
            TY_LIST_RICH_SPAN | TY_LIST_SEC_RICH_SPAN | TY_LIST_INT => Some(TY_INT_ID),
            // Intentionally permissive so tests prove verifier blocks TY_SEC_OPT_LIST_INT:
            TY_SEC_LIST_INT | TY_SEC_OPT_LIST_INT => Some(TY_SEC_INT),
            _ => None,
        },
        OP_INDEX_LIST => match obj_ty {
            TY_LIST_RICH_SPAN => Some(TY_RICH_SPAN_ID),
            TY_LIST_SEC_RICH_SPAN => Some(TY_SEC_RICH_SPAN),
            TY_LIST_INT => Some(TY_INT_ID),
            _ => None,
        },
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn fixture_infer(
    opcode: u8,
    out_coarse: u8,
    out_nullable: bool,
    ty_a: Option<u16>,
    _ty_b: Option<u16>,
    _ty_c: Option<u16>,
    arg_a: u16,
    _arg_b: u16,
    _arg_c: u16,
) -> Option<u16> {
    match opcode {
        OP_CONST_SCALAR => Some(arg_a),
        OP_EQ_NE_CMP => Some(TY_SEC_BOOL),
        OP_RICH_SPAN => Some(TY_SEC_RICH_SPAN),
        OP_BUILD_RICH_TEXT => Some(TY_SEC_RICH_TEXT),
        OP_FORMAT => Some(TY_SEC_STRING),
        OP_PURE_ARITH => {
            if out_coarse == 2 && !out_nullable {
                if ty_a == Some(TY_SEC_NUMBER) || ty_a == Some(TY_SEC_OPT_NUMBER) {
                    Some(TY_SEC_NUMBER)
                } else {
                    Some(TY_NUMBER_ID)
                }
            } else if out_coarse == 14 {
                Some(TY_ACCOUNT)
            } else {
                Some(TY_SEC_NUMBER)
            }
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn enc_op(
    opcode: u8,
    a_reg: bool,
    b_reg: bool,
    c_reg: bool,
    out_ty: u16,
    arg_a: u16,
    arg_b: u16,
    arg_c: u16,
) -> [u8; 8] {
    let coarse = if opcode == OP_BRANCH_FALSE {
        0
    } else {
        fixture_coarse_ty(out_ty).unwrap()
    };
    let nullable = if opcode == OP_BRANCH_FALSE {
        false
    } else {
        (out_ty & NULLABLE_TYPE_BIT) != 0
    };
    let flags = (a_reg as u8)
        | ((b_reg as u8) << 1)
        | ((c_reg as u8) << 2)
        | ((coarse & 0x0F) << 3)
        | ((nullable as u8) << 7);
    let mut b = [0u8; 8];
    b[0] = opcode;
    b[1] = flags;
    b[2..4].copy_from_slice(&arg_a.to_le_bytes());
    b[4..6].copy_from_slice(&arg_b.to_le_bytes());
    b[6..8].copy_from_slice(&arg_c.to_le_bytes());
    b
}

fn run_app_dag(ops: &[[u8; 8]], exp_ty: u16, exp_taint: u8) -> Result<(), LoadError> {
    let mut raw = Vec::with_capacity(ops.len() * 8);
    for op in ops {
        raw.extend_from_slice(op);
    }
    verify_single_flat_expr_dag(
        &raw,
        BundleRole::App,
        DagOwnerKind::AppComponent,
        false,
        exp_ty,
        exp_taint,
        fixture_coarse_ty,
        fixture_nominal_kind,
        fixture_nominal_taint,
        fixture_unwrap_secret,
        fixture_source_ty,
        fixture_child_ty,
        fixture_infer,
    )
}

#[test]
fn p0_1_secret_field_projection_and_optional_chain() {
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_POINT,
                    TY_SEC_POINT,
                    0,
                    0
                ),
                enc_op(
                    OP_FIELD_OR_TUPLE_GET,
                    true,
                    false,
                    false,
                    TY_SEC_NUMBER,
                    0,
                    0,
                    TY_SEC_NUMBER
                ),
            ],
            TY_SEC_NUMBER,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_OPT_POINT,
                    TY_SEC_OPT_POINT,
                    0,
                    0
                ),
                enc_op(
                    OP_FIELD_OR_TUPLE_GET,
                    true,
                    false,
                    false,
                    TY_SEC_OPT_NUMBER,
                    0,
                    0,
                    TY_SEC_OPT_NUMBER
                ),
            ],
            TY_SEC_OPT_NUMBER,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_ACCOUNT,
                    TY_SEC_ACCOUNT,
                    0,
                    0
                ),
                enc_op(
                    OP_FIELD_OR_TUPLE_GET,
                    true,
                    false,
                    false,
                    TY_SEC_STRING,
                    0,
                    1,
                    TY_SEC_STRING
                ),
            ],
            TY_SEC_STRING,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_ACCOUNT,
                    TY_SEC_ACCOUNT,
                    0,
                    0
                ),
                enc_op(
                    OP_FIELD_OR_TUPLE_GET,
                    true,
                    false,
                    false,
                    TY_SEC_OPT_STRING,
                    0,
                    3,
                    TY_SEC_OPT_STRING
                ),
            ],
            TY_SEC_OPT_STRING,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_OPT_ACCOUNT,
                    TY_SEC_OPT_ACCOUNT,
                    0,
                    0
                ),
                enc_op(
                    OP_FIELD_OR_TUPLE_GET,
                    true,
                    false,
                    false,
                    TY_SEC_OPT_STRING,
                    0,
                    3,
                    TY_SEC_OPT_STRING
                ),
            ],
            TY_SEC_OPT_STRING,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_POINT,
                    TY_SEC_POINT,
                    0,
                    0
                ),
                enc_op(
                    OP_FIELD_OR_TUPLE_GET,
                    true,
                    false,
                    false,
                    TY_NUMBER_ID,
                    0,
                    0,
                    0
                ),
            ],
            TY_NUMBER_ID,
            TAINT_PUBLIC,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_OPT_POINT,
                    TY_SEC_OPT_POINT,
                    0,
                    0
                ),
                enc_op(
                    OP_FIELD_OR_TUPLE_GET,
                    true,
                    false,
                    false,
                    TY_SEC_NUMBER,
                    0,
                    0,
                    TY_SEC_NUMBER
                ),
            ],
            TY_SEC_NUMBER,
            TAINT_OUTER_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
}

#[test]
fn p0_1_op_wrap_secret_coalesce_and_monadic_lift() {
    let opt_sec_str = TY_SEC_STRING | NULLABLE_TYPE_BIT;
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    opt_sec_str,
                    opt_sec_str,
                    0,
                    0
                ),
                enc_op(OP_IS_NULL, true, false, false, TY_BOOL_ID, 0, 0, 0),
                enc_op(OP_BRANCH_FALSE, true, false, false, 0, 1, 2, 1),
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_STRING_ID,
                    TY_STRING_ID,
                    0,
                    0
                ),
                enc_op(
                    OP_WRAP_SECRET,
                    true,
                    false,
                    false,
                    TY_SEC_STRING,
                    3,
                    TY_SEC_STRING,
                    0
                ),
                enc_op(OP_UNWRAP_OPT, true, false, false, TY_SEC_STRING, 0, 0, 0),
                enc_op(OP_PHI_MERGE, true, true, false, TY_SEC_STRING, 4, 5, 2),
            ],
            TY_SEC_STRING,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    let opt_sec_num = TY_SEC_NUMBER | NULLABLE_TYPE_BIT;
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    opt_sec_num,
                    opt_sec_num,
                    0,
                    0
                ),
                enc_op(
                    OP_WRAP_SECRET,
                    true,
                    false,
                    false,
                    TY_SEC_OPT_NUMBER,
                    0,
                    TY_SEC_OPT_NUMBER,
                    0
                ),
            ],
            TY_SEC_OPT_NUMBER,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_STRING,
                    TY_SEC_STRING,
                    0,
                    0
                ),
                enc_op(
                    OP_WRAP_SECRET,
                    true,
                    false,
                    false,
                    TY_SEC_STRING,
                    0,
                    TY_SEC_STRING,
                    0
                ),
            ],
            TY_SEC_STRING,
            TAINT_OUTER_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
}

#[test]
fn p0_1_eq_ne_cmp_double_strip_nullable() {
    let opt_sec_int = TY_SEC_INT | NULLABLE_TYPE_BIT;
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    opt_sec_int,
                    opt_sec_int,
                    0,
                    0
                ),
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_INT_ID,
                    TY_INT_ID,
                    0,
                    0
                ),
                enc_op(OP_EQ_NE_CMP, true, true, false, TY_SEC_BOOL, 0, 1, 0),
            ],
            TY_SEC_BOOL,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    opt_sec_int,
                    opt_sec_int,
                    0,
                    0
                ),
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_INT,
                    TY_SEC_INT,
                    0,
                    0
                ),
                enc_op(OP_EQ_NE_CMP, true, true, false, TY_SEC_BOOL, 0, 1, 1),
            ],
            TY_SEC_BOOL,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    let opt_u64 = TY_U64_ID | NULLABLE_TYPE_BIT;
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_U64_ID,
                    TY_U64_ID,
                    0,
                    0
                ),
                enc_op(OP_LOAD_EXTERN, false, false, false, opt_u64, opt_u64, 0, 0),
                enc_op(OP_EQ_NE_CMP, true, true, false, TY_BOOL_ID, 0, 1, 0),
            ],
            TY_BOOL_ID,
            TAINT_PUBLIC,
        ),
        Ok(())
    );
}

#[test]
fn p0_2_make_composite_laundering_blocked_and_scalar_fallback() {
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_STRING_ID,
                    TY_STRING_ID,
                    0,
                    0
                ),
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_STRING,
                    TY_SEC_STRING,
                    0,
                    0
                ),
                enc_op(
                    OP_MAKE_COMPOSITE,
                    false,
                    true,
                    true,
                    TY_ACCOUNT,
                    TY_ACCOUNT,
                    0,
                    1
                ),
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_NULL_LITERAL,
                    TY_NULL_LITERAL,
                    0,
                    0
                ),
                enc_op(OP_MAKE_COMPOSITE, true, true, false, TY_ACCOUNT, 2, 3, 2),
            ],
            TY_ACCOUNT,
            TAINT_CONTAINS_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_STRING,
                    TY_SEC_STRING,
                    0,
                    0
                ),
                enc_op(
                    OP_MAKE_COMPOSITE,
                    false,
                    true,
                    false,
                    TY_ACCOUNT,
                    TY_ACCOUNT,
                    0,
                    0
                ),
            ],
            TY_ACCOUNT,
            TAINT_CONTAINS_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_ACCOUNT,
                    TY_ACCOUNT,
                    0,
                    0
                ),
                enc_op(OP_PURE_ARITH, true, false, false, TY_ACCOUNT, 0, 0, 0),
            ],
            TY_ACCOUNT,
            TAINT_CONTAINS_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
}

#[test]
fn p0_2_type_table_acyclicity_and_fixed_point_taint() {
    let scene_headers = [
        NominalTypeHeader {
            kind: NominalTypeKind::List,
            declared_taint: TAINT_PUBLIC,
            child_offset: 0,
            child_count: 1,
        },
        NominalTypeHeader {
            kind: NominalTypeKind::Struct,
            declared_taint: TAINT_PUBLIC,
            child_offset: 1,
            child_count: 2,
        },
    ];
    let scene_children = [33, TY_U64_ID, 32];
    assert_eq!(
        verify_type_table(&scene_headers, &scene_children, BundleRole::App),
        Ok(())
    );
    assert_eq!(
        verify_type_table(&scene_headers, &scene_children, BundleRole::Mod),
        Ok(())
    );

    let sec_headers = [
        NominalTypeHeader {
            kind: NominalTypeKind::SecretWrap,
            declared_taint: TAINT_OUTER_SECRET,
            child_offset: 0,
            child_count: 1,
        },
        NominalTypeHeader {
            kind: NominalTypeKind::List,
            declared_taint: TAINT_CONTAINS_SECRET,
            child_offset: 1,
            child_count: 1,
        },
        NominalTypeHeader {
            kind: NominalTypeKind::Struct,
            declared_taint: TAINT_CONTAINS_SECRET,
            child_offset: 2,
            child_count: 2,
        },
    ];
    let sec_children = [TY_STRING_ID, 34, 32, 33];
    assert_eq!(
        verify_type_table(&sec_headers, &sec_children, BundleRole::App),
        Ok(())
    );
    assert_eq!(
        verify_type_table(&sec_headers, &sec_children, BundleRole::Mod),
        Err(LoadError::ModForbiddenBinarySection)
    );

    // Value-type cycle rejected
    let cycle_headers = [
        NominalTypeHeader {
            kind: NominalTypeKind::Struct,
            declared_taint: TAINT_PUBLIC,
            child_offset: 0,
            child_count: 1,
        },
        NominalTypeHeader {
            kind: NominalTypeKind::Struct,
            declared_taint: TAINT_PUBLIC,
            child_offset: 1,
            child_count: 1,
        },
    ];
    assert_eq!(
        verify_type_table(&cycle_headers, &[33, 32], BundleRole::App),
        Err(LoadError::InvalidHeaderOrDigest)
    );

    // Nested Secret<Secret<String>> rejected (E506)
    let nested_sec_headers = [
        NominalTypeHeader {
            kind: NominalTypeKind::SecretWrap,
            declared_taint: TAINT_OUTER_SECRET,
            child_offset: 0,
            child_count: 1,
        },
        NominalTypeHeader {
            kind: NominalTypeKind::SecretWrap,
            declared_taint: TAINT_OUTER_SECRET,
            child_offset: 1,
            child_count: 1,
        },
    ];
    assert_eq!(
        verify_type_table(&nested_sec_headers, &[TY_STRING_ID, 32], BundleRole::App),
        Err(LoadError::InvalidHeaderOrDigest)
    );
}

#[test]
fn p0_3_builtin_type_ids_rich_text_chained_and_op_format() {
    for id in 0..BUILTIN_TYPE_LIMIT {
        if id == TY_NULL_BASE_ID {
            assert_eq!(taint_of_type_id(id, &fixture_nominal_taint), None);
            assert_eq!(
                taint_of_type_id(id | NULLABLE_TYPE_BIT, &fixture_nominal_taint),
                Some(TAINT_PUBLIC)
            );
        } else {
            assert_eq!(
                taint_of_type_id(id, &fixture_nominal_taint),
                Some(TAINT_PUBLIC)
            );
            assert!(builtin_coarse_ty(id).is_some());
        }
    }
    for id in BUILTIN_TYPE_LIMIT..FIRST_NOMINAL_TYPE_ID {
        assert_eq!(taint_of_type_id(id, &fixture_nominal_taint), None);
    }

    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_STRING_ID,
                    TY_STRING_ID,
                    0,
                    0
                ),
                enc_op(OP_RICH_SPAN, true, false, false, TY_RICH_SPAN_ID, 0, 0, 0),
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_STRING,
                    TY_SEC_STRING,
                    0,
                    0
                ),
                enc_op(OP_RICH_SPAN, true, false, false, TY_SEC_RICH_SPAN, 2, 0, 0),
                enc_op(
                    OP_BUILD_RICH_TEXT,
                    false,
                    true,
                    true,
                    TY_SEC_RICH_TEXT,
                    0,
                    1,
                    3
                ),
                enc_op(
                    OP_BUILD_RICH_TEXT,
                    true,
                    true,
                    false,
                    TY_SEC_RICH_TEXT,
                    4,
                    1,
                    0
                ),
            ],
            TY_SEC_RICH_TEXT,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_STRING_ID,
                    TY_STRING_ID,
                    0,
                    0
                ),
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_NUMBER,
                    TY_SEC_NUMBER,
                    0,
                    0
                ),
                enc_op(
                    OP_FORMAT,
                    true,
                    true,
                    false,
                    TY_SEC_STRING,
                    0,
                    1,
                    FMT_PRECISION_FLAG | 2
                ),
            ],
            TY_SEC_STRING,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_INT_ID,
                    TY_INT_ID,
                    0,
                    0
                ),
                enc_op(
                    OP_FORMAT,
                    false,
                    true,
                    false,
                    TY_STRING_ID,
                    0,
                    0,
                    FMT_PRECISION_FLAG | 2
                ),
            ],
            TY_STRING_ID,
            TAINT_PUBLIC,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
}

#[test]
fn abi_f1_enum_cross_variant_laundering_blocked_and_u16_variant() {
    assert_eq!(
        run_app_dag(
            &[enc_op(
                OP_MAKE_COMPOSITE,
                false,
                false,
                false,
                TY_AUTH_EVENT,
                TY_AUTH_EVENT,
                300,
                0
            )],
            TY_AUTH_EVENT,
            TAINT_CONTAINS_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_STRING,
                    TY_SEC_STRING,
                    0,
                    0
                ),
                enc_op(
                    OP_MAKE_COMPOSITE,
                    false,
                    true,
                    false,
                    TY_AUTH_EVENT,
                    TY_AUTH_EVENT,
                    0,
                    1
                ),
            ],
            TY_AUTH_EVENT,
            TAINT_CONTAINS_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_STRING_ID,
                    TY_STRING_ID,
                    0,
                    0
                ),
                enc_op(
                    OP_MAKE_COMPOSITE,
                    false,
                    true,
                    false,
                    TY_AUTH_EVENT,
                    TY_AUTH_EVENT,
                    0,
                    301
                ),
            ],
            TY_AUTH_EVENT,
            TAINT_CONTAINS_SECRET,
        ),
        Ok(())
    );

    // Cross-variant Form 4 chained write attack on Enum -> blocked!
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_STRING,
                    TY_SEC_STRING,
                    0,
                    0
                ),
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_STRING_ID,
                    TY_STRING_ID,
                    0,
                    0
                ),
                enc_op(
                    OP_MAKE_COMPOSITE,
                    false,
                    true,
                    false,
                    TY_AUTH_EVENT,
                    TY_AUTH_EVENT,
                    1,
                    0
                ),
                enc_op(OP_MAKE_COMPOSITE, true, true, false, TY_AUTH_EVENT, 2, 0, 1),
                enc_op(
                    OP_VARIANT_PAYLOAD_GET,
                    true,
                    false,
                    false,
                    TY_STRING_ID,
                    3,
                    0,
                    0
                ),
            ],
            TY_STRING_ID,
            TAINT_PUBLIC,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );

    // Form 3 forbidden on Enum
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_CONST_SCALAR,
                    false,
                    false,
                    false,
                    TY_STRING_ID,
                    TY_STRING_ID,
                    0,
                    0
                ),
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_STRING,
                    TY_SEC_STRING,
                    0,
                    0
                ),
                enc_op(
                    OP_MAKE_COMPOSITE,
                    false,
                    true,
                    true,
                    TY_AUTH_EVENT,
                    TY_AUTH_EVENT,
                    0,
                    1
                ),
            ],
            TY_AUTH_EVENT,
            TAINT_CONTAINS_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );

    // Form 1 non-zero arg_b forbidden on Struct
    assert_eq!(
        run_app_dag(
            &[enc_op(
                OP_MAKE_COMPOSITE,
                false,
                false,
                false,
                TY_POINT,
                TY_POINT,
                1,
                0
            )],
            TY_POINT,
            TAINT_PUBLIC,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
}

#[test]
fn abi_f2_secret_inner_nullable_blocked_in_arith_and_list_len() {
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_NUMBER,
                    TY_SEC_NUMBER,
                    0,
                    0
                ),
                enc_op(OP_PURE_ARITH, true, false, false, TY_SEC_NUMBER, 0, 0, 0),
            ],
            TY_SEC_NUMBER,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_LIST_INT,
                    TY_SEC_LIST_INT,
                    0,
                    0
                ),
                enc_op(OP_LIST_LEN, true, false, false, TY_SEC_INT, 0, 0, 0),
            ],
            TY_SEC_INT,
            TAINT_OUTER_SECRET,
        ),
        Ok(())
    );

    // Secret<Number?> in OP_PURE_ARITH -> blocked!
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_OPT_NUMBER,
                    TY_SEC_OPT_NUMBER,
                    0,
                    0
                ),
                enc_op(OP_PURE_ARITH, true, false, false, TY_SEC_NUMBER, 0, 0, 0),
            ],
            TY_SEC_NUMBER,
            TAINT_OUTER_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );

    // Secret<List<Int>?> in OP_LIST_LEN -> blocked!
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_OPT_LIST_INT,
                    TY_SEC_OPT_LIST_INT,
                    0,
                    0
                ),
                enc_op(OP_LIST_LEN, true, false, false, TY_SEC_INT, 0, 0, 0),
            ],
            TY_SEC_INT,
            TAINT_OUTER_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );

    // Secret<List<RichSpan>?> in OP_BUILD_RICH_TEXT -> blocked!
    assert_eq!(
        run_app_dag(
            &[
                enc_op(
                    OP_LOAD_EXTERN,
                    false,
                    false,
                    false,
                    TY_SEC_OPT_LIST_RICH_SPAN,
                    TY_SEC_OPT_LIST_RICH_SPAN,
                    0,
                    0
                ),
                enc_op(
                    OP_BUILD_RICH_TEXT,
                    true,
                    false,
                    false,
                    TY_SEC_RICH_TEXT,
                    0,
                    0,
                    0
                ),
            ],
            TY_SEC_RICH_TEXT,
            TAINT_OUTER_SECRET,
        ),
        Err(LoadError::InvalidExprDagTopology)
    );
}

#[test]
fn abi_f3_f4_motion_reloc_imported_enum_and_app_zero_semver() {
    assert_eq!(
        verify_mod_motion_timing(0.0, 0.0, f32::MAX, false, false, false),
        Err(LoadError::ModPolicyOrBoundsViolation)
    );
    assert_eq!(
        verify_mod_motion_timing(0.0, 0.0, 2.0, false, false, false),
        Err(LoadError::ModPolicyOrBoundsViolation)
    );
    assert_eq!(
        verify_mod_motion_timing(10.0, 0.0, 200.0, false, false, false),
        Err(LoadError::ModPolicyOrBoundsViolation)
    );
    assert_eq!(
        verify_mod_motion_timing(0.0, 0.0, 1.0, false, false, false),
        Ok(())
    );

    let reloc = PoolRelocationBase {
        type_base: 100,
        ..PoolRelocationBase::default()
    };
    assert_eq!(
        relocate_type_id(32 | NULLABLE_TYPE_BIT, 5, &reloc),
        Ok(132 | NULLABLE_TYPE_BIT)
    );

    let local_hash_fn = |id: u16| {
        if id == TY_AUTH_EVENT {
            Some(0xDEAD_BEEF)
        } else {
            None
        }
    };
    let imp_enum = ImportedTokenSlotDesc {
        slot_path_hash: 1,
        type_abi_hash: 0xDEAD_BEEF,
        local_slot: 0,
        expected_type_tag: SLOT_TYPE_TAG_DISCRETE_ENUM,
        flags: 0,
        local_type_id: TY_AUTH_EVENT,
        reserved: 0,
    };
    assert_eq!(
        verify_imported_token_slot(
            imp_enum,
            SLOT_TYPE_TAG_DISCRETE_ENUM,
            0xDEAD_BEEF,
            local_hash_fn
        ),
        Ok(())
    );
    assert_eq!(
        verify_imported_token_slot(
            imp_enum,
            SLOT_TYPE_TAG_DISCRETE_ENUM,
            0xCAFE_BABE,
            local_hash_fn
        ),
        Err(LoadError::TokenAbiMismatch)
    );
    let mut bad_local = imp_enum;
    bad_local.local_type_id = TY_POINT;
    assert_eq!(
        verify_imported_token_slot(
            bad_local,
            SLOT_TYPE_TAG_DISCRETE_ENUM,
            0xDEAD_BEEF,
            local_hash_fn
        ),
        Err(LoadError::TokenAbiMismatch)
    );

    let imp_color = ImportedTokenSlotDesc {
        slot_path_hash: 2,
        type_abi_hash: 0,
        local_slot: 1,
        expected_type_tag: 7,
        flags: 0,
        local_type_id: TY_COLOR_ID,
        reserved: 0,
    };
    assert_eq!(
        verify_imported_token_slot(imp_color, 7, 0, local_hash_fn),
        Ok(())
    );
    let mut bad_reserved = imp_color;
    bad_reserved.reserved = 1;
    assert_eq!(
        verify_imported_token_slot(bad_reserved, 7, 0, local_hash_fn),
        Err(LoadError::TokenAbiMismatch)
    );

    let mut app_sec = [0u8; STATIC_ADMISSION_LEN];
    app_sec[24..26].copy_from_slice(&1u16.to_le_bytes());
    assert!(StaticAdmissionSummary::decode_48b(&app_sec, BundleRole::App).is_ok());

    let mut dirty_app = app_sec;
    dirty_app[30..32].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(
        StaticAdmissionSummary::decode_48b(&dirty_app, BundleRole::App),
        Err(LoadError::InvalidHeaderOrDigest)
    );
    let mut dirty_app2 = app_sec;
    dirty_app2[36..38].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        StaticAdmissionSummary::decode_48b(&dirty_app2, BundleRole::App),
        Err(LoadError::InvalidHeaderOrDigest)
    );

    let mut mod_sec = app_sec;
    mod_sec[30..32].copy_from_slice(&1u16.to_le_bytes());
    mod_sec[36..38].copy_from_slice(&2u16.to_le_bytes());
    mod_sec[42..44].copy_from_slice(&1u16.to_le_bytes());
    assert!(StaticAdmissionSummary::decode_48b(&mod_sec, BundleRole::Mod).is_ok());
}

#[test]
fn security_and_budget_helpers_are_monotonic() {
    // Tightening motion bounds (increasing duration, delay, iterations, or switching to exit phase) never flips Err -> Ok.
    let dur_grid = [0.0f32, 50.0, 250.0, 600.0, 2001.0];
    let iter_grid = [0.0f32, 1.0, 4.0, 16.0, 17.0];
    for &d in &dur_grid {
        for &i in &iter_grid {
            let enter = verify_mod_motion_timing(d, 0.0, i, false, false, false);
            let exit = verify_mod_motion_timing(d, 0.0, i, true, false, false);
            if exit.is_ok() {
                assert!(
                    enter.is_ok(),
                    "exit cap must be <= enter cap for d={d}, i={i}"
                );
            }
            if enter.is_err() {
                assert!(
                    verify_mod_motion_timing(d + 10.0, 0.0, i, false, false, false).is_err()
                        || (d == 0.0 && i > 1.0 && i <= 16.0),
                    "increasing duration from non-zero rejected timing must stay rejected"
                );
            }
        }
    }

    // Tightening MountProfile quotas never flips Err -> Ok.
    let loose = MountProfile::default();
    let tight = MountProfile {
        max_mod_offscreen_layers: 2,
        max_mod_blur_radius_dp: 16.0,
        max_mod_dynamic_ink_slots: 16,
        max_mod_texture_atlas_bytes: 4 * 1024 * 1024,
        ..loose
    };
    let already = StaticAdmissionSummary::default();
    let derived = StaticAdmissionSummary {
        offscreen_layers: 1,
        max_blur_radius_dp: 12.0,
        dynamic_ink_slots: 8,
        texture_atlas_bytes: 1024 * 1024,
        has_target_range: true,
        target_min_semver: [1, 0, 0],
        target_max_excl_semver: [2, 0, 0],
        ..StaticAdmissionSummary::default()
    };
    for layers in [1u16, 2, 3, 5] {
        for blur in [12.0f32, 16.0, 32.0, 65.0] {
            let mut declared = derived;
            declared.offscreen_layers = layers;
            declared.max_blur_radius_dp = blur;
            let res_loose =
                check_mod_admission_and_semver([1, 2, 0], &already, &declared, &derived, &loose);
            let res_tight =
                check_mod_admission_and_semver([1, 2, 0], &already, &declared, &derived, &tight);
            if res_tight.is_ok() {
                assert!(res_loose.is_ok());
            }
        }
    }

    // NaN MountProfile blur cap fails closed.
    let nan_profile = MountProfile {
        max_mod_blur_radius_dp: f32::NAN,
        ..loose
    };
    assert_eq!(
        check_mod_admission_and_semver([1, 2, 0], &already, &derived, &derived, &nan_profile),
        Err(LoadError::ModPolicyOrBoundsViolation)
    );

    // Tightening static RGBA HDR permission never flips Err -> Ok.
    for rgba in [
        [0.5, 0.5, 0.5, 1.0],
        [2.0, 0.5, 0.5, 1.0],
        [-0.1, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0, 1.1],
        [f32::NAN, 0.0, 0.0, 1.0],
    ] {
        let sdr = verify_static_rgba_slot(rgba, BundleRole::Mod, false);
        let hdr = verify_static_rgba_slot(rgba, BundleRole::Mod, true);
        if sdr.is_ok() {
            assert!(hdr.is_ok());
        }
    }
}
