use core::cmp::Ordering;

use fret_core::layout::{Length, ViewportMetrics};
use fret_loader::*;
use fret_render::{Color, GradientStop, oklab_to_linear_srgb};

use super::text::concat;
use super::value::{Payload, Read, Scope};
use super::{Operands, Register, ValSlot, VmFault, VmResult};

// Mode numbers are shared with the compiler's canonical FlatExprDag emitter.
const ADD: u16 = 0;
const SUB: u16 = 1;
const MUL: u16 = 2;
const DIV: u16 = 3;
const REM: u16 = 4;
const NEG: u16 = 5;
const NOT: u16 = 6;
const LT: u16 = 7;
const LE: u16 = 8;
const GT: u16 = 9;
const GE: u16 = 10;
const RATIO: u16 = 13;
const MIN: u16 = 14;
const MAX: u16 = 15;
const ABS: u16 = 16;
const ROUND: u16 = 17;
const FLOOR: u16 = 18;
const CEIL: u16 = 19;
const SIN: u16 = 20;
const COS: u16 = 21;
const ATAN2: u16 = 22;
const NUMBER: u16 = 23;
const PCT: u16 = 24;
const CONCAT: u16 = 25;
const LENGTH_TO_SIZE: u16 = 26;
const LENGTH_TO_TRACK: u16 = 27;
const LERP: u16 = 28;
const INVERSE_LERP: u16 = 29;
const REMAP: u16 = 30;
const ARITH_SIZE_BASE: u16 = 32;

const SIZE_FR: u16 = 0;
const SIZE_FLEX_FIT: u16 = 1;
const SIZE_MINMAX: u16 = 2;
const SIZE_FIT_CONTENT: u16 = 3;
const SIZE_TRACK_FR: u16 = 4;
const SIZE_FROM_LENGTH: u16 = 5;
const SIZE_REPEAT: u16 = 6;
const ARITH_SIZE_END: u16 = ARITH_SIZE_BASE + SIZE_REPEAT;

const COLOR_WITH_ALPHA: u16 = 1;
const COLOR_LINEAR_RGBA: u16 = 2;
const COLOR_SRGBA: u16 = 3;
const LENGTH_PERCENT: u32 = 6;
const MAX_TRACK_REPEAT: u8 = 64;
const MAX_STOPS: usize = 8;

/// The ABI's length units with percentages expressed from zero to one hundred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum LengthUnit {
    Px,
    Dp,
    Rem,
    Percent,
    Vw,
    Vh,
    Vmin,
    Vmax,
}

const UNITS: [LengthUnit; 8] = [
    LengthUnit::Px,
    LengthUnit::Dp,
    LengthUnit::Rem,
    LengthUnit::Percent,
    LengthUnit::Vw,
    LengthUnit::Vh,
    LengthUnit::Vmin,
    LengthUnit::Vmax,
];

impl LengthUnit {
    pub(in crate::runtime) fn tag(self) -> u32 {
        match self {
            Self::Px => LEN_TAG_PX,
            Self::Dp => LEN_TAG_DP,
            Self::Rem => LEN_TAG_REM,
            Self::Percent => LENGTH_PERCENT,
            Self::Vw => LEN_TAG_VW,
            Self::Vh => LEN_TAG_VH,
            Self::Vmin => LEN_TAG_VMIN,
            Self::Vmax => LEN_TAG_VMAX,
        }
    }

    fn from_tag(tag: u32) -> Option<Self> {
        UNITS.into_iter().find(|unit| unit.tag() == tag)
    }

    fn viewport(self) -> bool {
        matches!(self, Self::Vw | Self::Vh | Self::Vmin | Self::Vmax)
    }
}

/// A length with one unit or an in-register sum of the eight unit coefficients.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::runtime) enum LengthValue {
    Unit(LengthUnit, f32),
    Linear([f32; 8]),
}

impl LengthValue {
    pub(in crate::runtime) fn terms(self) -> impl Iterator<Item = (LengthUnit, f32)> {
        let (terms, single) = match self {
            Self::Unit(unit, value) => (self.lanes(), (value == 0.0).then_some(unit)),
            Self::Linear(terms) => (terms, None),
        };
        UNITS
            .into_iter()
            .zip(terms)
            .filter(move |(unit, value)| *value != 0.0 || single == Some(*unit))
    }

    pub(in crate::runtime) fn to_core(self, density: f32) -> Option<Length> {
        let Self::Unit(unit, value) = self else {
            // Px and dp can share a single logical-pixel projection.
            if self
                .terms()
                .all(|(unit, _)| matches!(unit, LengthUnit::Px | LengthUnit::Dp))
            {
                return self
                    .pixels(None, density)
                    .ok()
                    .and_then(|px| finite_f32(px).ok())
                    .map(Length::Px);
            }
            return None;
        };
        let out = match unit {
            LengthUnit::Px => Length::Px(value),
            LengthUnit::Dp => {
                Length::Px(finite_f32(f64::from(value) * density_scale(density).ok()?).ok()?)
            }
            LengthUnit::Rem => Length::Rem(value),
            LengthUnit::Percent => Length::Percent(value),
            LengthUnit::Vw => Length::Vw(value),
            LengthUnit::Vh => Length::Vh(value),
            LengthUnit::Vmin => Length::Vmin(value),
            LengthUnit::Vmax => Length::Vmax(value),
        };
        value.is_finite().then_some(out)
    }

    pub(super) fn from_core(length: Length) -> VmResult<Self> {
        let (unit, value) = match length {
            Length::Px(v) => (LengthUnit::Px, v),
            Length::Rem(v) => (LengthUnit::Rem, v),
            Length::Percent(v) => (LengthUnit::Percent, v),
            Length::Vw(v) => (LengthUnit::Vw, v),
            Length::Vh(v) => (LengthUnit::Vh, v),
            Length::Vmin(v) => (LengthUnit::Vmin, v),
            Length::Vmax(v) => (LengthUnit::Vmax, v),
            _ => return Err(VmFault::Type),
        };
        Ok(Self::Unit(unit, value))
    }

    pub(super) fn has_percent(self) -> bool {
        self.terms().any(|(unit, _)| unit == LengthUnit::Percent)
    }

    pub(super) fn lanes(self) -> [f32; 8] {
        match self {
            Self::Unit(unit, value) => UNITS.map(|lane| if lane == unit { value } else { 0.0 }),
            Self::Linear(terms) => terms,
        }
    }

    pub(super) fn normalize(terms: [f32; 8]) -> VmResult<Self> {
        let mut nonzero = UNITS
            .into_iter()
            .zip(terms)
            .filter(|&(_, term)| term != 0.0);
        let Some((unit, value)) = nonzero.next() else {
            return Ok(Self::Unit(LengthUnit::Px, 0.0));
        };
        if !terms.into_iter().all(f32::is_finite) {
            return Err(VmFault::Arithmetic);
        }
        Ok(if nonzero.next().is_none() {
            Self::Unit(unit, value)
        } else {
            Self::Linear(terms)
        })
    }

    pub(super) fn check(self, scope: Scope<'_>) -> VmResult<Self> {
        if !self.lanes().into_iter().all(f32::is_finite) {
            return Err(VmFault::Arithmetic);
        }
        if scope.is_mod && self.terms().any(|(unit, _)| unit.viewport()) {
            return Err(VmFault::Type);
        }
        Ok(self)
    }

    fn combine(self, other: Self, subtract: bool) -> VmResult<Self> {
        let sign = if subtract { -1.0 } else { 1.0 };
        if let (Self::Unit(a, x), Self::Unit(b, y)) = (self, other)
            && a == b
        {
            return Ok(Self::Unit(a, finite_f32(f64::from(x + sign * y))?));
        }
        let mut lanes = self.lanes();
        for (a, b) in lanes.iter_mut().zip(other.lanes()) {
            *a += sign * b;
        }
        Self::normalize(lanes)
    }

    fn scale(self, factor: f64, divide: bool) -> VmResult<Self> {
        let factor = finite(factor)?;
        let scale = |x: f32| {
            let x = f64::from(x);
            if divide { x / factor } else { x * factor }
        };
        match self {
            Self::Unit(unit, value) => Ok(Self::Unit(unit, finite_f32(scale(value))?)),
            Self::Linear(terms) => Self::normalize(terms.map(|value| scale(value) as f32)),
        }
    }

    fn absolute(self, scope: Scope<'_>) -> VmResult<Self> {
        match self {
            Self::Unit(unit, value) => Ok(Self::Unit(unit, value.abs())),
            linear => {
                if linear.pixels(scope.inputs.viewport(), scope.inputs.density())? < 0.0 {
                    linear.scale(-1.0, false)
                } else {
                    Ok(linear)
                }
            }
        }
    }

    fn pixels(self, viewport: Option<ViewportMetrics>, density: f32) -> VmResult<f64> {
        let mut pixels = 0.0;
        for (unit, coefficient) in self.terms() {
            let factor = match unit {
                LengthUnit::Px => 1.0,
                LengthUnit::Dp => density_scale(density)?,
                LengthUnit::Rem => {
                    let ViewportMetrics { root_font_size, .. } =
                        viewport.ok_or(VmFault::MissingInput)?;
                    density_scale(root_font_size)?
                }
                LengthUnit::Percent => return Err(VmFault::Type),
                unit => {
                    let [w, h] = viewport.ok_or(VmFault::MissingInput)?.size.map(f64::from);
                    if ![w, h].into_iter().all(|x| x.is_finite() && x >= 0.0) {
                        return Err(VmFault::Arithmetic);
                    }
                    (match unit {
                        LengthUnit::Vw => w,
                        LengthUnit::Vh => h,
                        LengthUnit::Vmin => w.min(h),
                        LengthUnit::Vmax => w.max(h),
                        _ => return Err(VmFault::Type),
                    }) / 100.0
                }
            };
            pixels += f64::from(coefficient) * factor;
        }
        finite(pixels)
    }

    fn commensurable(self, other: Self) -> VmResult<(f64, f64)> {
        match (self, other) {
            (Self::Unit(a, x), Self::Unit(b, y)) if a == b && a != LengthUnit::Percent => {
                Ok((f64::from(x), f64::from(y)))
            }
            _ => Err(VmFault::Type),
        }
    }

    pub(super) fn compare_with(
        self,
        other: Self,
        viewport: Option<ViewportMetrics>,
        density: f32,
    ) -> VmResult<(f64, f64)> {
        if self.has_percent() || other.has_percent() {
            return Err(VmFault::Type);
        }
        if viewport.is_none()
            && let Ok(values) = self.commensurable(other)
        {
            return Ok(values);
        }
        Ok((
            self.pixels(viewport, density)?,
            other.pixels(viewport, density)?,
        ))
    }
}

fn density_scale(value: f32) -> VmResult<f64> {
    (value.is_finite() && value > 0.0)
        .then_some(f64::from(value))
        .ok_or(VmFault::Arithmetic)
}

impl Scope<'_> {
    pub(super) fn length(self, value: LengthValue) -> VmResult<LengthValue> {
        value.check(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::runtime) enum SizeAtom {
    Auto,
    Fit,
    Fr(f32),
    FlexFit(f32),
    SplitLead,
    Unbounded,
    Length(LengthValue),
}

impl SizeAtom {
    pub(super) fn checked(self, scope: Scope<'_>) -> VmResult<Self> {
        match self {
            Self::Fr(value) => Ok(Self::Fr(weight(f64::from(value))?)),
            Self::FlexFit(value) => Ok(Self::FlexFit(weight(f64::from(value))?)),
            Self::Length(value) => Ok(Self::Length(scope.length(value)?)),
            _ => Ok(self),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::runtime) enum SizeValue {
    Simple(SizeAtom),
    Clamp {
        min: SizeAtom,
        preferred: SizeAtom,
        max: SizeAtom,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::runtime) enum TrackBreadth {
    Auto,
    Fit,
    Length(LengthValue),
    Fraction(f32),
    FitContent(LengthValue),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::runtime) struct TrackValue {
    pub(in crate::runtime) min: TrackBreadth,
    pub(in crate::runtime) max: TrackBreadth,
    pub(in crate::runtime) repeat: u8,
}

impl TrackValue {
    pub(super) fn checked(self, scope: Scope<'_>) -> VmResult<Self> {
        if !(1..=MAX_TRACK_REPEAT).contains(&self.repeat)
            || !matches!(
                self.min,
                TrackBreadth::Auto | TrackBreadth::Fit | TrackBreadth::Length(_)
            )
        {
            return Err(VmFault::Bounds);
        }
        let check = |breadth| match breadth {
            TrackBreadth::Length(value) => Ok(TrackBreadth::Length(scope.length(value)?)),
            TrackBreadth::FitContent(value) if !value.has_percent() => {
                Ok(TrackBreadth::FitContent(scope.length(value)?))
            }
            TrackBreadth::FitContent(_) => Err(VmFault::Type),
            TrackBreadth::Fraction(value) => Ok(TrackBreadth::Fraction(weight(f64::from(value))?)),
            _ => Ok(breadth),
        };
        Ok(Self {
            min: check(self.min)?,
            max: check(self.max)?,
            repeat: self.repeat,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Track<'a> {
    Simple(SizeAtom),
    FitContent(Register),
    MinMax([Register; 2]),
    Repeat { count: u8, track: Register },
    Stored(&'a fret_core::value::UiValue),
}

impl<'a> Track<'a> {
    pub(super) fn from_atom(atom: SizeAtom) -> VmResult<TrackValue> {
        let (min, max) = match atom {
            SizeAtom::Auto => (TrackBreadth::Auto, TrackBreadth::Auto),
            SizeAtom::Fit => (TrackBreadth::Fit, TrackBreadth::Fit),
            SizeAtom::Fr(weight) => (
                TrackBreadth::Length(LengthValue::Unit(LengthUnit::Px, 0.0)),
                TrackBreadth::Fraction(weight),
            ),
            SizeAtom::Length(length) => {
                (TrackBreadth::Length(length), TrackBreadth::Length(length))
            }
            _ => return Err(VmFault::Type),
        };
        Ok(TrackValue {
            min,
            max,
            repeat: 1,
        })
    }

    pub(super) fn project(self, read: Read<'_, 'a>) -> VmResult<TrackValue> {
        let mut value = self;
        let mut repeat = 1u8;
        for _ in 0..super::MAX_DAG_LEN {
            let result = match value {
                Self::Simple(atom) => Self::from_atom(atom)?,
                Self::FitContent(index) => {
                    let Payload::Length(value) = read.reg(index)?.get()? else {
                        return Err(VmFault::Type);
                    };
                    TrackValue {
                        min: TrackBreadth::Auto,
                        max: TrackBreadth::FitContent(value),
                        repeat: 1,
                    }
                }
                Self::MinMax([a, b]) => TrackValue {
                    min: Self::bound(read.reg(a)?.get()?, read.scope)?,
                    max: Self::bound(read.reg(b)?.get()?, read.scope)?,
                    repeat: 1,
                },
                Self::Repeat { count, track } => {
                    repeat = repeat.checked_mul(count).ok_or(VmFault::Bounds)?;
                    let Payload::Track(next) = read.reg(track)?.get()? else {
                        return Err(VmFault::Type);
                    };
                    value = next;
                    continue;
                }
                Self::Stored(track) => super::stored::decode_track(track, read.scope)?,
            };
            return TrackValue {
                repeat: repeat.checked_mul(result.repeat).ok_or(VmFault::Bounds)?,
                ..result
            }
            .checked(read.scope);
        }
        Err(VmFault::Bounds)
    }

    fn bound(value: Payload<'a>, scope: Scope<'a>) -> VmResult<TrackBreadth> {
        let track = match value {
            Payload::Length(value) => return Ok(TrackBreadth::Length(value)),
            Payload::Track(Self::Simple(value)) => return Ok(Self::from_atom(value)?.max),
            Payload::Track(Self::Stored(value)) => super::stored::decode_track(value, scope)?,
            _ => return Err(VmFault::Type),
        };
        if track.repeat == 1
            && (track.min == track.max
                || matches!(
                    (track.min, track.max),
                    (
                        TrackBreadth::Length(LengthValue::Unit(LengthUnit::Px, 0.0)),
                        TrackBreadth::Fraction(_),
                    )
                ))
        {
            return Ok(track.max);
        }
        Err(VmFault::Type)
    }
}

pub(super) fn sizing_bits<'a>(scope: Scope<'a>, ty: u16, bits: u64) -> VmResult<Payload<'a>> {
    let code = (bits >> 32) as u32;
    let number = f32::from_bits(bits as u32);
    if let Some(unit) = LengthUnit::from_tag(code) {
        let length = scope.length(LengthValue::Unit(unit, number))?;
        return match ty {
            TY_LENGTH_ID => Ok(Payload::Length(length)),
            TY_SIZE_SPEC_ID => Ok(Payload::Size(SizeAtom::Length(length))),
            TY_TRACK_SIZE_ID => Ok(Payload::Track(Track::Simple(SizeAtom::Length(length)))),
            _ => Err(VmFault::Type),
        };
    }
    let atom = match (code, number) {
        (0, 0.0) => SizeAtom::Auto,
        (1, 0.0) => SizeAtom::Fit,
        (2, n) => SizeAtom::Fr(weight(f64::from(n))?),
        (7, 0.0) => SizeAtom::SplitLead,
        (8, 0.0) => SizeAtom::Unbounded,
        _ => return Err(VmFault::Type),
    };
    match ty {
        TY_SIZE_SPEC_ID => Ok(Payload::Size(atom)),
        TY_TRACK_SIZE_ID => {
            Track::from_atom(atom)?;
            Ok(Payload::Track(Track::Simple(atom)))
        }
        _ => Err(VmFault::Type),
    }
}

fn finite(value: f64) -> VmResult<f64> {
    value
        .is_finite()
        .then_some(value)
        .ok_or(VmFault::Arithmetic)
}

fn finite_f32(value: f64) -> VmResult<f32> {
    let value = value as f32;
    value
        .is_finite()
        .then_some(value)
        .ok_or(VmFault::Arithmetic)
}

fn weight(value: f64) -> VmResult<f32> {
    finite_f32(finite(value)?.max(0.0))
}

fn number(slot: ValSlot<'_>) -> VmResult<f64> {
    match (slot.ty.inner, slot.get()?) {
        (TY_INT_ID, Payload::Int(value)) => Ok(value as f64),
        (TY_NUMBER_ID | TY_RATIO_ID, Payload::Float(value)) => Ok(value),
        _ => Err(VmFault::Type),
    }
}

fn angular_number(slot: ValSlot<'_>) -> VmResult<f64> {
    if let (TY_ANGLE_ID, Payload::Float(angle)) = (slot.ty.inner, slot.get()?) {
        Ok(angle)
    } else {
        number(slot)
    }
}

fn floating<'a>(x: Operands<'_, 'a>, ty: u16, value: f64) -> VmResult<Payload<'a>> {
    if x.out.inner != ty {
        return Err(VmFault::Type);
    }
    Ok(Payload::Float(finite(value)?))
}

fn typed<'a>(x: Operands<'_, 'a>, ty: u16, value: Payload<'a>) -> VmResult<Payload<'a>> {
    if x.out.inner != ty {
        return Err(VmFault::Type);
    }
    Ok(value)
}

pub(super) fn arithmetic<'a>(
    x: Operands<'_, 'a>,
    tree: &mut super::Scratch<'_>,
) -> VmResult<Payload<'a>> {
    x.scalar_flow()?;
    let [_, _, mode] = x.op.operands;
    let a = x.arg(0)?;
    match mode {
        ARITH_SIZE_BASE..=ARITH_SIZE_END => size(x, mode - ARITH_SIZE_BASE),
        ADD..=REM | LT..=GE => {
            x.shape(3, 0)?;
            binary(x, a, x.arg(1)?, mode)
        }
        MIN | MAX => clamp(x),
        ATAN2 => {
            x.shape(3, 0)?;
            floating(x, TY_ANGLE_ID, number(a)?.atan2(number(x.arg(1)?)?))
        }
        CONCAT => {
            x.shape(3, 0)?;
            typed(x, TY_STRING_ID, concat(x.read.scope, tree, a, x.arg(1)?)?)
        }
        LERP | INVERSE_LERP | REMAP => interpolation(x, a, mode),
        _ => {
            x.shape(1, 2)?;
            unary(x, a, mode)
        }
    }
}

fn unary<'a>(x: Operands<'_, 'a>, a: ValSlot<'a>, mode: u16) -> VmResult<Payload<'a>> {
    let ty = a.ty.inner;
    match mode {
        NOT if ty == TY_BOOL_ID => {
            let Payload::Bool(value) = a.get()? else {
                return Err(VmFault::Type);
            };
            typed(x, TY_BOOL_ID, Payload::Bool(!value))
        }
        NEG | ABS => match a.get()? {
            Payload::Int(value) => {
                let value = if mode == NEG {
                    value.checked_neg()
                } else {
                    value.checked_abs()
                }
                .ok_or(VmFault::Arithmetic)?;
                typed(x, TY_INT_ID, Payload::Int(value))
            }
            Payload::Length(value) => {
                let value = if mode == NEG {
                    value.scale(-1.0, false)?
                } else {
                    value.absolute(x.read.scope)?
                };
                typed(x, TY_LENGTH_ID, Payload::Length(value))
            }
            Payload::Float(value)
                if matches!(
                    ty,
                    TY_NUMBER_ID | TY_RATIO_ID | TY_ANGLE_ID | TY_DURATION_ID
                ) =>
            {
                let out = if ty == TY_RATIO_ID && mode == NEG {
                    TY_NUMBER_ID
                } else {
                    ty
                };
                floating(x, out, if mode == NEG { -value } else { value.abs() })
            }
            _ => Err(VmFault::Type),
        },
        ROUND | FLOOR | CEIL => match a.get()? {
            Payload::Int(value) => typed(x, TY_INT_ID, Payload::Int(value)),
            _ => {
                let value = number(a)?;
                floating(
                    x,
                    TY_NUMBER_ID,
                    match mode {
                        ROUND => value.round(),
                        FLOOR => value.floor(),
                        _ => value.ceil(),
                    },
                )
            }
        },
        RATIO => floating(x, TY_RATIO_ID, number(a)?.clamp(0.0, 1.0)),
        NUMBER => floating(x, TY_NUMBER_ID, number(a)?),
        SIN => floating(x, TY_NUMBER_ID, angular_number(a)?.sin()),
        COS => floating(x, TY_NUMBER_ID, angular_number(a)?.cos()),
        PCT => typed(
            x,
            TY_LENGTH_ID,
            Payload::Length(LengthValue::Unit(
                LengthUnit::Percent,
                finite_f32(number(a)?)?,
            )),
        ),
        LENGTH_TO_SIZE if ty == TY_LENGTH_ID => match a.get()? {
            Payload::Length(value) => {
                typed(x, TY_SIZE_SPEC_ID, Payload::Size(SizeAtom::Length(value)))
            }
            _ => Err(VmFault::Type),
        },
        LENGTH_TO_TRACK if matches!(ty, TY_LENGTH_ID | TY_SIZE_SPEC_ID) => {
            let value = size_atom(a)?;
            Track::from_atom(value)?;
            typed(x, TY_TRACK_SIZE_ID, Payload::Track(Track::Simple(value)))
        }
        _ => Err(VmFault::Type),
    }
}

fn binary<'a>(
    x: Operands<'_, 'a>,
    a: ValSlot<'a>,
    b: ValSlot<'a>,
    mode: u16,
) -> VmResult<Payload<'a>> {
    let ordered = |order| {
        typed(
            x,
            TY_BOOL_ID,
            Payload::Bool(match mode {
                LT => order == Ordering::Less,
                LE => order != Ordering::Greater,
                GT => order == Ordering::Greater,
                _ => order != Ordering::Less,
            }),
        )
    };
    let relation = matches!(mode, LT..=GE);
    if matches!(mode, DIV | REM)
        && matches!(
            b.get()?,
            Payload::Int(0) | Payload::Uint(0) | Payload::Float(0.0)
        )
    {
        return Err(VmFault::ZeroDivisor);
    }
    match (a.get()?, b.get()?) {
        (Payload::Int(a), Payload::Int(b)) if relation => ordered(a.cmp(&b)),
        (Payload::Uint(a), Payload::Uint(b)) if relation => ordered(a.cmp(&b)),
        (Payload::Int(a), Payload::Int(b)) if mode != DIV => {
            let value = match mode {
                ADD => a.checked_add(b),
                SUB => a.checked_sub(b),
                MUL => a.checked_mul(b),
                REM => a.checked_rem(b),
                _ => None,
            }
            .ok_or(VmFault::Arithmetic)?;
            typed(x, TY_INT_ID, Payload::Int(value))
        }
        (Payload::Uint(a), Payload::Uint(b)) => {
            let value = match mode {
                ADD => a.checked_add(b),
                SUB => a.checked_sub(b),
                MUL => a.checked_mul(b),
                DIV => a.checked_div(b),
                REM => a.checked_rem(b),
                _ => None,
            }
            .ok_or(VmFault::Arithmetic)?;
            typed(x, TY_U64_ID, Payload::Uint(value))
        }
        (Payload::Length(a), Payload::Length(b)) => match mode {
            LT..=GE => {
                let (a, b) = x.read.compare_lengths(a, b)?;
                ordered(a.partial_cmp(&b).ok_or(VmFault::Arithmetic)?)
            }
            ADD | SUB => typed(x, TY_LENGTH_ID, Payload::Length(a.combine(b, mode == SUB)?)),
            DIV => {
                let (a, b) = a.commensurable(b)?;
                floating(x, TY_NUMBER_ID, a / b)
            }
            _ => Err(VmFault::Type),
        },
        (Payload::Length(length), _) if matches!(mode, MUL | DIV) => typed(
            x,
            TY_LENGTH_ID,
            Payload::Length(length.scale(number(b)?, mode == DIV)?),
        ),
        (_, Payload::Length(length)) if mode == MUL => typed(
            x,
            TY_LENGTH_ID,
            Payload::Length(length.scale(number(a)?, false)?),
        ),
        (left, right) => {
            let (left, right, ty) = dimensional_numbers(a, b, left, right, mode)?;
            if relation {
                return ordered(left.partial_cmp(&right).ok_or(VmFault::Arithmetic)?);
            }
            let result = match mode {
                ADD => left + right,
                SUB => left - right,
                MUL => left * right,
                DIV => left / right,
                REM => left % right,
                _ => return Err(VmFault::Type),
            };
            floating(x, ty, result)
        }
    }
}

fn dimensional_numbers(
    left: ValSlot<'_>,
    right: ValSlot<'_>,
    a: Payload<'_>,
    b: Payload<'_>,
    mode: u16,
) -> VmResult<(f64, f64, u16)> {
    let dimension = |ty| matches!(ty, TY_ANGLE_ID | TY_DURATION_ID);
    let (l, r) = (left.ty.inner, right.ty.inner);
    match (a, b) {
        (Payload::Float(a), Payload::Float(b)) if l == r && dimension(l) => match mode {
            ADD | SUB | LT..=GE => Ok((a, b, l)),
            DIV => Ok((a, b, TY_NUMBER_ID)),
            _ => Err(VmFault::Type),
        },
        (Payload::Float(a), _) if dimension(l) && matches!(mode, MUL | DIV) => {
            Ok((a, number(right)?, l))
        }
        (_, Payload::Float(b)) if dimension(r) && mode == MUL => Ok((number(left)?, b, r)),
        _ => Ok((number(left)?, number(right)?, TY_NUMBER_ID)),
    }
}

fn clamp_type(a: u16, b: u16) -> VmResult<u16> {
    let ordinary = |ty| matches!(ty, TY_INT_ID | TY_NUMBER_ID | TY_RATIO_ID);
    if a == b
        && (ordinary(a)
            || matches!(
                a,
                TY_LENGTH_ID | TY_ANGLE_ID | TY_DURATION_ID | TY_SIZE_SPEC_ID
            ))
    {
        Ok(a)
    } else if ordinary(a) && ordinary(b) {
        Ok(TY_NUMBER_ID)
    } else if matches!(
        (a, b),
        (TY_SIZE_SPEC_ID, TY_LENGTH_ID) | (TY_LENGTH_ID, TY_SIZE_SPEC_ID)
    ) {
        Ok(TY_SIZE_SPEC_ID)
    } else {
        Err(VmFault::Type)
    }
}

fn pick<'a>(
    read: Read<'_, 'a>,
    a: ValSlot<'a>,
    b: ValSlot<'a>,
    min: bool,
) -> VmResult<ValSlot<'a>> {
    let order = match (a.get()?, b.get()?) {
        (Payload::Int(a), Payload::Int(b)) => a.cmp(&b),
        (Payload::Float(a), Payload::Float(b)) => a.partial_cmp(&b).ok_or(VmFault::Arithmetic)?,
        (Payload::Length(a), Payload::Length(b)) => {
            let (a, b) = read.compare_lengths(a, b)?;
            a.partial_cmp(&b).ok_or(VmFault::Arithmetic)?
        }
        (Payload::Size(a), Payload::Size(b)) if a == b => Ordering::Equal,
        (Payload::Size(_) | Payload::Length(_), Payload::Size(_) | Payload::Length(_)) => {
            match (size_atom(a)?, size_atom(b)?) {
                (SizeAtom::Unbounded, _) => Ordering::Greater,
                (_, SizeAtom::Unbounded) => Ordering::Less,
                (SizeAtom::Fr(a), SizeAtom::Fr(b))
                | (SizeAtom::FlexFit(a), SizeAtom::FlexFit(b)) => {
                    a.partial_cmp(&b).ok_or(VmFault::Arithmetic)?
                }
                (SizeAtom::Length(a), SizeAtom::Length(b)) => {
                    let (a, b) = read.compare_lengths(a, b)?;
                    a.partial_cmp(&b).ok_or(VmFault::Arithmetic)?
                }
                _ => return Err(VmFault::Type),
            }
        }
        _ => number(a)?
            .partial_cmp(&number(b)?)
            .ok_or(VmFault::Arithmetic)?,
    };
    Ok(
        if (min && order == Ordering::Greater) || (!min && order == Ordering::Less) {
            b
        } else {
            a
        },
    )
}

pub(super) fn clamp<'a>(x: Operands<'_, 'a>) -> VmResult<Payload<'a>> {
    x.scalar_flow()?;
    let (a, b) = (x.arg(0)?, x.arg(1)?);
    let out = clamp_type(a.ty.inner, b.ty.inner)?;
    let (out, result) = if x.op.regs() == 7 {
        let max = x.arg(2)?;
        let out = clamp_type(out, max.ty.inner)?;
        if out == TY_SIZE_SPEC_ID {
            return size(x, 0);
        }
        (out, pick(x.read, a, pick(x.read, b, max, true)?, false)?)
    } else {
        x.shape(3, 0)?;
        let [_, _, mode] = x.op.operands;
        if !matches!(mode, MIN | MAX) {
            return Err(VmFault::Type);
        }
        (out, pick(x.read, a, b, mode == MIN)?)
    };
    match (out, result.get()?) {
        (TY_NUMBER_ID, Payload::Int(int)) => floating(x, out, int as f64),
        (TY_SIZE_SPEC_ID, Payload::Length(value)) => {
            typed(x, out, Payload::Size(SizeAtom::Length(value)))
        }
        (_, payload) => typed(x, out, payload),
    }
}

fn interpolation<'a>(x: Operands<'_, 'a>, tuple: ValSlot<'a>, mode: u16) -> VmResult<Payload<'a>> {
    let tuple_len = if mode == REMAP { 5 } else { 2 };
    if !x.read.scope.is_kind(tuple.ty.inner, NominalTypeKind::Tuple)
        || x.read.collection_len(tuple)? != tuple_len
    {
        return Err(VmFault::Type);
    }
    let field = |ordinal| {
        let slot = x.read.field(tuple, ordinal)?;
        if slot.ty.any_nullable() || slot.ty.taint != TAINT_PUBLIC {
            return Err(VmFault::Type);
        }
        Ok(slot)
    };
    match mode {
        LERP => {
            x.shape(3, 0)?;
            lerp(x, field(0)?, field(1)?, number(x.arg(1)?)?)
        }
        INVERSE_LERP => {
            x.shape(3, 0)?;
            floating(x, TY_NUMBER_ID, inverse(field(0)?, field(1)?, x.arg(1)?)?)
        }
        REMAP => {
            x.shape(1, 2)?;
            lerp(
                x,
                field(3)?,
                field(4)?,
                inverse(field(1)?, field(2)?, field(0)?)?,
            )
        }
        _ => Err(VmFault::Type),
    }
}

fn lerp<'a>(x: Operands<'_, 'a>, a: ValSlot<'a>, b: ValSlot<'a>, t: f64) -> VmResult<Payload<'a>> {
    let blend = |a: f64, b: f64| a * (1.0 - t) + b * t;
    match (a.get()?, b.get()?) {
        (Payload::Length(a), Payload::Length(b)) => {
            if a.has_percent() || b.has_percent() {
                return Err(VmFault::Type);
            }
            let (a, b) = (a.lanes(), b.lanes());
            let values = core::array::from_fn(|i| blend(f64::from(a[i]), f64::from(b[i])) as f32);
            typed(
                x,
                TY_LENGTH_ID,
                Payload::Length(LengthValue::normalize(values)?),
            )
        }
        (Payload::Float(l), Payload::Float(r))
            if a.ty.inner == b.ty.inner && matches!(a.ty.inner, TY_ANGLE_ID | TY_DURATION_ID) =>
        {
            floating(x, a.ty.inner, blend(l, r))
        }
        _ => floating(x, TY_NUMBER_ID, blend(number(a)?, number(b)?)),
    }
}

fn inverse(a: ValSlot<'_>, b: ValSlot<'_>, v: ValSlot<'_>) -> VmResult<f64> {
    let (a, b, v) = match (a.get()?, b.get()?, v.get()?) {
        (Payload::Length(a), Payload::Length(b), Payload::Length(v)) => {
            let (a_val, b_val) = a.commensurable(b)?;
            (a_val, b_val, a.commensurable(v)?.1)
        }
        (Payload::Float(a_val), Payload::Float(b_val), Payload::Float(v_val))
            if a.ty.inner == b.ty.inner
                && b.ty.inner == v.ty.inner
                && matches!(a.ty.inner, TY_ANGLE_ID | TY_DURATION_ID) =>
        {
            (a_val, b_val, v_val)
        }
        _ => (number(a)?, number(b)?, number(v)?),
    };
    finite(finite(v - a)? / finite(b - a)?)
}

pub(super) fn size_atom(value: ValSlot<'_>) -> VmResult<SizeAtom> {
    match value.get()? {
        Payload::Length(value) => Ok(SizeAtom::Length(value)),
        Payload::Size(value) => Ok(value),
        _ => Err(VmFault::Type),
    }
}

pub(super) fn size<'a>(x: Operands<'_, 'a>, mode: u16) -> VmResult<Payload<'a>> {
    if x.joined() != TAINT_PUBLIC || x.out.taint != TAINT_PUBLIC {
        return Err(VmFault::Type);
    }
    if x.op.regs() == 7 {
        x.exact(TY_SIZE_SPEC_ID)?;
        let [(min, min_slot), (pref, pref_slot), (max, max_slot)] =
            [x.register(0)?, x.register(1)?, x.register(2)?];
        if [min_slot, pref_slot, max_slot].into_iter().any(|slot| {
            slot.ty.any_nullable() || !matches!(slot.ty.id, TY_LENGTH_ID | TY_SIZE_SPEC_ID)
        }) {
            return Err(VmFault::Type);
        }
        min_slot.get()?;
        pref_slot.get()?;
        max_slot.get()?;
        return Ok(Payload::SizeClamp([min, pref, max]));
    }
    let (a_index, a) = x.register(0)?;
    if a.ty.any_nullable() {
        return Err(VmFault::Type);
    }
    let track = match mode {
        SIZE_FR | SIZE_FLEX_FIT => {
            x.shape(1, 2)?;
            x.exact(TY_SIZE_SPEC_ID)?;
            let value = weight(number(a)?)?;
            return Ok(Payload::Size(if mode == SIZE_FR {
                SizeAtom::Fr(value)
            } else {
                SizeAtom::FlexFit(value)
            }));
        }
        SIZE_FROM_LENGTH if a.ty.id == TY_LENGTH_ID => {
            x.shape(1, 2)?;
            x.exact(TY_SIZE_SPEC_ID)?;
            return Ok(Payload::Size(size_atom(a)?));
        }
        SIZE_TRACK_FR => {
            x.shape(1, 2)?;
            Track::Simple(SizeAtom::Fr(weight(number(a)?)?))
        }
        SIZE_FIT_CONTENT if a.ty.id == TY_LENGTH_ID => {
            x.shape(1, 2)?;
            Track::FitContent(a_index)
        }
        SIZE_MINMAX => {
            x.shape(3, 0)?;
            let (b_index, b) = x.register(1)?;
            if ![a, b]
                .into_iter()
                .all(|slot| matches!(slot.ty.id, TY_LENGTH_ID | TY_TRACK_SIZE_ID))
            {
                return Err(VmFault::Type);
            }
            Track::MinMax([a_index, b_index])
        }
        SIZE_REPEAT => {
            x.shape(3, 0)?;
            let (track, b) = x.register(1)?;
            if b.ty.id != TY_TRACK_SIZE_ID {
                return Err(VmFault::Type);
            }
            let count = match a.get()? {
                Payload::Int(value) => u8::try_from(value),
                Payload::Uint(value) => u8::try_from(value),
                _ => return Err(VmFault::Type),
            }
            .map_err(|_| VmFault::Bounds)?;
            Track::Repeat { count, track }
        }
        _ => return Err(VmFault::Type),
    };
    x.exact(TY_TRACK_SIZE_ID)?;
    track.project(x.read)?;
    Ok(Payload::Track(track))
}

pub(super) fn color<'a>(x: Operands<'_, 'a>) -> VmResult<Payload<'a>> {
    x.scalar_flow()?;
    if x.out.inner != TY_COLOR_ID {
        return Err(VmFault::Type);
    }
    let mode = x.op.operands[2];
    let a = x.arg(0)?;
    let premultiplied = |slot: ValSlot<'a>| match slot.get()? {
        Payload::Color(color) if slot.ty.inner == TY_COLOR_ID => {
            Ok(color.premultiplied().map(f64::from))
        }
        _ => Err(VmFault::Type),
    };
    let lanes = match x.op.regs() {
        7 if a.ty.inner == TY_COLOR_ID => {
            let t = number(x.arg(2)?)?.clamp(0.0, 1.0);
            let mut rgba = premultiplied(a)?;
            for (a, b) in rgba.iter_mut().zip(premultiplied(x.arg(1)?)?) {
                *a += (b - *a) * t;
            }
            rgba
        }
        7 => {
            let l = number(a)?;
            let chroma = number(x.arg(1)?)?;
            let hue = angular_number(x.arg(2)?)?;
            let [r, g, b] = oklab_to_linear_srgb([l, chroma * hue.cos(), chroma * hue.sin()]);
            [
                finite(r)?.max(0.0),
                finite(g)?.max(0.0),
                finite(b)?.max(0.0),
                1.0,
            ]
        }
        3 if mode == COLOR_WITH_ALPHA => {
            let [r, g, b, old] = match a.get()? {
                Payload::Color(color) if a.ty.inner == TY_COLOR_ID => color.premultiplied(),
                _ => return Err(VmFault::Type),
            };
            let alpha = number(x.arg(1)?)?.clamp(0.0, 1.0) as f32;
            let lanes = if old > 0.0 {
                let unpremul = |c: f32| if old == 1.0 { c } else { c / old };
                [
                    unpremul(r) * alpha,
                    unpremul(g) * alpha,
                    unpremul(b) * alpha,
                    alpha,
                ]
            } else {
                [0.0, 0.0, 0.0, alpha]
            };
            return x.read.scope.rgba(lanes);
        }
        regs @ (1 | 3) if matches!(mode, COLOR_LINEAR_RGBA | COLOR_SRGBA) => {
            if regs == 1 {
                x.shape(1, 2)?;
            }
            let channel = |i| number(x.read.field(a, i)?);
            if !x.read.scope.is_kind(a.ty.inner, NominalTypeKind::Tuple)
                || x.read.collection_len(a)? != if regs == 3 { 3 } else { 4 }
            {
                return Err(VmFault::Type);
            }
            let alpha = if regs == 3 {
                number(x.arg(1)?)?
            } else {
                channel(3)?
            }
            .clamp(0.0, 1.0) as f32;
            let encode = |v: f64| {
                let v = (v as f32).max(0.0);
                if mode == COLOR_LINEAR_RGBA {
                    return v * alpha;
                }
                let v = v.min(1.0);
                let linear = if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                };
                linear * alpha
            };
            let lanes = [
                encode(channel(0)?),
                encode(channel(1)?),
                encode(channel(2)?),
                alpha,
            ];
            return x.read.scope.rgba(lanes);
        }
        _ => return Err(VmFault::Type),
    };
    x.read.scope.rgba(lanes.map(|value| value as f32))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum GradientKind {
    Linear,
    Radial,
    Conic,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::runtime) struct GradientValue {
    pub(in crate::runtime) kind: GradientKind,
    pub(in crate::runtime) angle: f32,
    pub(in crate::runtime) center: [f32; 2],
    stops: [GradientStop; MAX_STOPS],
    count: usize,
}

impl GradientValue {
    pub(in crate::runtime) fn stops(&self) -> &[GradientStop] {
        self.stops.get(..self.count).unwrap_or_default()
    }

    pub(super) fn new(
        kind: GradientKind,
        angle: f32,
        center: [f32; 2],
        stops: impl IntoIterator<Item = GradientStop>,
    ) -> VmResult<Self> {
        let mut value = Self {
            kind,
            angle,
            center,
            stops: [GradientStop {
                color: Color::TRANSPARENT,
                offset: 0.0,
            }; MAX_STOPS],
            count: 0,
        };
        for stop in stops {
            *value.stops.get_mut(value.count).ok_or(VmFault::Bounds)? = stop;
            value.count += 1;
        }
        Ok(value)
    }

    pub(super) fn check(self, scope: Scope<'_>) -> VmResult<Self> {
        if !(2..=MAX_STOPS).contains(&self.count)
            || !self.angle.is_finite()
            || !self.center.into_iter().all(|v| (0.0..=1.0).contains(&v))
        {
            return Err(VmFault::Bounds);
        }
        let mut value = self;
        let mut previous = 0.0;
        for stop in value.stops.get_mut(..value.count).ok_or(VmFault::Bounds)? {
            if !(previous..=1.0).contains(&stop.offset) {
                return Err(VmFault::Bounds);
            }
            previous = stop.offset;
            let Payload::Color(color) = scope.input_color(stop.color)? else {
                return Err(VmFault::Type);
            };
            stop.color = color.straight();
        }
        Ok(value)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Gradient<'a> {
    Built {
        kind: GradientKind,
        angle: f32,
        center: [f32; 2],
        stops: Register,
    },
    Stored(&'a fret_core::value::UiValue),
}

impl Gradient<'_> {
    pub(super) fn project(self, read: Read<'_, '_>) -> VmResult<GradientValue> {
        let Self::Built {
            kind,
            angle,
            center,
            stops,
        } = self
        else {
            return match self {
                Self::Stored(value) => super::stored::decode_gradient(value, read.scope),
                _ => Err(VmFault::Type),
            };
        };
        let stops = read.reg(stops)?;
        let len = read.collection_len(stops)?;
        if !(2..=MAX_STOPS).contains(&len) {
            return Err(VmFault::Bounds);
        }
        let mut values = [GradientStop {
            color: Color::TRANSPARENT,
            offset: 0.0,
        }; MAX_STOPS];
        for (index, stop) in values.iter_mut().take(len).enumerate() {
            let tuple = read.field(stops, index)?;
            if !read.scope.is_kind(tuple.ty.inner, NominalTypeKind::Tuple)
                || read.collection_len(tuple)? != 2
            {
                return Err(VmFault::Type);
            }
            let (a, b) = (read.field(tuple, 0)?, read.field(tuple, 1)?);
            match (a.ty.id, a.get()?, b.ty.id, b.get()?) {
                (TY_COLOR_ID, Payload::Color(color), TY_RATIO_ID, Payload::Float(offset)) => {
                    *stop = GradientStop {
                        color: color.straight(),
                        offset: finite_f32(offset)?,
                    };
                }
                _ => return Err(VmFault::Type),
            }
        }
        GradientValue::new(kind, angle, center, values.into_iter().take(len))?.check(read.scope)
    }
}

pub(super) fn gradient<'a>(x: Operands<'_, 'a>) -> VmResult<Payload<'a>> {
    x.exact(TY_GRADIENT_ID)?;
    if x.joined() != TAINT_PUBLIC
        || x.registers
            .into_iter()
            .flatten()
            .any(|(_, slot)| slot.ty.any_nullable())
    {
        return Err(VmFault::Type);
    }
    let mode = x.op.operands[2];
    let (a_index, a) = x.register(0)?;
    let angle = |slot: ValSlot<'a>| match (slot.ty.id, slot.get()?) {
        (TY_ANGLE_ID, Payload::Float(angle)) => finite_f32(angle),
        _ => Err(VmFault::Type),
    };
    let center = |slot: ValSlot<'a>| {
        if !x.read.scope.is_kind(slot.ty.inner, NominalTypeKind::Tuple)
            || x.read.collection_len(slot)? != 2
        {
            return Err(VmFault::Type);
        }
        let ratio = |i| match x.read.field(slot, i)? {
            ValSlot {
                ty,
                value: Ok(Payload::Float(v)),
            } if ty.id == TY_RATIO_ID => finite_f32(v),
            _ => Err(VmFault::Type),
        };
        Ok([ratio(0)?, ratio(1)?])
    };
    let default_center = [0.5, 0.5];
    let (kind, index, stops, angle, center) = match (x.op.regs(), mode) {
        (3, 0) => {
            let (index, list) = x.register(1)?;
            (GradientKind::Linear, index, list, angle(a)?, default_center)
        }
        (1, 1 | 2) => {
            x.shape(1, 2)?;
            (
                if mode == 1 {
                    GradientKind::Radial
                } else {
                    GradientKind::Conic
                },
                a_index,
                a,
                0.0,
                default_center,
            )
        }
        (3, 1) => (GradientKind::Radial, a_index, a, 0.0, center(x.arg(1)?)?),
        (3, 2) => {
            let b = x.arg(1)?;
            let (angle, center) = if b.ty.id == TY_ANGLE_ID {
                (angle(b)?, default_center)
            } else {
                (0.0, center(b)?)
            };
            (GradientKind::Conic, a_index, a, angle, center)
        }
        (7, _) => (
            GradientKind::Conic,
            a_index,
            a,
            angle(x.arg(1)?)?,
            center(x.arg(2)?)?,
        ),
        _ => return Err(VmFault::Type),
    };
    if !x.read.scope.is_kind(stops.ty.id, NominalTypeKind::List) {
        return Err(VmFault::Type);
    }
    let gradient = Gradient::Built {
        kind,
        angle,
        center,
        stops: index,
    };
    gradient.project(x.read)?;
    Ok(Payload::Gradient(gradient))
}
