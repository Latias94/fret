//! Type rules for ABI v1 opcode modes emitted by the compiler.

use fret_loader::*;

use super::super::types::{TypeTable, is_nullable};

const ARITH_ADD: u16 = 0;
const ARITH_SUB: u16 = 1;
const ARITH_MUL: u16 = 2;
const ARITH_DIV: u16 = 3;
const ARITH_REM: u16 = 4;
const ARITH_NEG: u16 = 5;
const ARITH_NOT: u16 = 6;
const ARITH_LT: u16 = 7;
const ARITH_LE: u16 = 8;
const ARITH_GT: u16 = 9;
const ARITH_GE: u16 = 10;
const ARITH_RATIO: u16 = 13;
const ARITH_MIN: u16 = 14;
const ARITH_MAX: u16 = 15;
const ARITH_ABS: u16 = 16;
const ARITH_ROUND: u16 = 17;
const ARITH_FLOOR: u16 = 18;
const ARITH_CEIL: u16 = 19;
const ARITH_SIN: u16 = 20;
const ARITH_COS: u16 = 21;
const ARITH_ATAN2: u16 = 22;
const ARITH_NUMBER: u16 = 23;
const ARITH_PCT: u16 = 24;
const ARITH_CONCAT: u16 = 25;
const ARITH_LENGTH_TO_SIZE: u16 = 26;
const ARITH_LENGTH_TO_TRACK: u16 = 27;
const ARITH_LERP: u16 = 28;
const ARITH_INVERSE_LERP: u16 = 29;
const ARITH_REMAP: u16 = 30;

const COLOR_WITH_ALPHA: u16 = 1;
const COLOR_LINEAR_RGBA: u16 = 2;
const COLOR_SRGBA: u16 = 3;
const GRADIENT_LINEAR: u16 = 0;
const GRADIENT_RADIAL: u16 = 1;
const GRADIENT_CONIC: u16 = 2;
const SIZE_FR: u16 = 0;
const SIZE_FLEX_FIT: u16 = 1;
const SIZE_MINMAX: u16 = 2;
const SIZE_FIT_CONTENT: u16 = 3;
const SIZE_TRACK_FR: u16 = 4;
const SIZE_FROM_LENGTH: u16 = 5;
const SIZE_REPEAT: u16 = 6;
// Pure-opcode owners reuse the sizing modes as a separate arithmetic range.
const ARITH_SIZE_MODE_BASE: u16 = 32;
const ARITH_SIZE_MODE_END: u16 = ARITH_SIZE_MODE_BASE + SIZE_REPEAT;

fn lifted_result(types: &TypeTable, operands: [Option<u16>; 3], result: u16) -> Option<u16> {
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

pub(super) fn operator_type(
    types: &TypeTable,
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

fn number(ty: u16) -> bool {
    matches!(ty, TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID)
}

fn dimension(ty: u16) -> bool {
    matches!(ty, TY_LENGTH_ID | TY_ANGLE_ID | TY_DURATION_ID)
}

fn arithmetic_type(types: &TypeTable, inputs: [Option<u16>; 3], b: u16, mode: u16) -> Option<u16> {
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

fn tuple_arity(types: &TypeTable, ty: u16, count: u16) -> bool {
    !is_nullable(ty)
        && types.kind(ty) == Some(NominalTypeKind::Tuple)
        && types.slot_count(ty) == Some(count)
}

fn color_type(types: &TypeTable, operands: [Option<u16>; 3], b: u16, c: u16) -> Option<u16> {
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

fn gradient_type(types: &TypeTable, operands: [Option<u16>; 3], b: u16, c: u16) -> Option<u16> {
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
