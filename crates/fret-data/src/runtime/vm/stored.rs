//! The mount's owned representation for state, computed values, and parameters.

use fret_core::value::UiValue;
use fret_loader::*;
use fret_render::GradientStop;

use super::scalar::{
    Gradient, GradientKind, GradientValue, LengthValue, SizeAtom, Track, TrackBreadth, TrackValue,
};
use super::text::{ResolveText, Rich, Span, SpanStyle, Text};
use super::value::{
    Collection, ColorValue, EnumPayload, Payload, Read, Scope, Type, base, is_nullable,
};
use super::{ValSlot, VmFault, VmResult};

const MAX_STORED_VALUES: usize = 1 << 16;
const FLEX_FIT_TAG: u64 = 1 << 63;

pub(super) fn decode<'a>(scope: Scope<'a>, ty: Type, value: &'a UiValue) -> VmResult<Payload<'a>> {
    if matches!(value, UiValue::Null) {
        return scope.ui(ty, value);
    }
    // A present envelope with two layers of nullability carries one item.
    // This distinguishes a missing inner value from a present list containing null.
    let value = if has_two_optional_layers(ty) {
        let [inner] = values(value)? else {
            return Err(VmFault::Type);
        };
        if matches!(inner, UiValue::Null) {
            return Ok(Payload::SecretNull);
        }
        inner
    } else {
        value
    };
    let inner = base(ty.inner);
    match (inner, value) {
        (TY_COLOR_ID, UiValue::Vec4(lanes)) => scope.rgba(*lanes),
        (TY_LENGTH_ID, UiValue::U64(_) | UiValue::List(_)) => {
            decode_length(scope, value).map(Payload::Length)
        }
        (TY_SIZE_SPEC_ID, UiValue::U64(_) | UiValue::List(_)) => decode_size(scope, value),
        (TY_TRACK_SIZE_ID, _) => Ok(Payload::Track(Track::Stored(value))),
        (TY_GRADIENT_ID, _) => Ok(Payload::Gradient(Gradient::Stored(value))),
        (TY_RICH_SPAN_ID, _) => decode_span(value).map(Payload::Span),
        (TY_RICH_TEXT_ID, UiValue::List(spans)) => Ok(Payload::Rich(Rich::Stored(spans))),
        (_, UiValue::List(list)) if scope.is_collection(inner) => {
            if scope.is_record(inner) && list.len() != scope.count(inner)? {
                return Err(VmFault::Bounds);
            }
            Ok(Payload::Collection(Collection::Stored(list)))
        }
        (_, UiValue::List(list)) if scope.is_kind(inner, NominalTypeKind::Enum) => {
            let [UiValue::U64(variant), payload] = list.as_ref() else {
                return Err(VmFault::Type);
            };
            let variant = u16::try_from(*variant).map_err(|_| VmFault::Bounds)?;
            scope.variant(inner, variant)?.ok_or(VmFault::Type)?;
            Ok(Payload::Enum {
                variant,
                payload: EnumPayload::Stored(payload),
            })
        }
        _ => scope.ui(ty, value),
    }
}

fn has_two_optional_layers(ty: Type) -> bool {
    ty.has_secret_envelope() && is_nullable(ty.id) && is_nullable(ty.inner)
}

fn values(value: &UiValue) -> VmResult<&[UiValue]> {
    value.as_list().ok_or(VmFault::Type)
}

fn list<const N: usize>(values: [UiValue; N]) -> UiValue {
    UiValue::List(values.into())
}

pub(super) fn encode(
    read: Read<'_, '_>,
    slot: ValSlot<'_>,
    tree: &impl ResolveText,
    allow_secret: bool,
) -> VmResult<UiValue> {
    let mut encoder = Encoder {
        read,
        tree,
        allow_secret,
        remaining: MAX_STORED_VALUES,
    };
    encoder.value(slot, 0)
}

struct Encoder<'r, 'a, T> {
    read: Read<'r, 'a>,
    tree: &'r T,
    allow_secret: bool,
    remaining: usize,
}

impl<'a, T: ResolveText> Encoder<'_, 'a, T> {
    fn text(&self, text: Text<'a>) -> VmResult<UiValue> {
        text.resolve(self.tree, self.read.scope.bundle.text_bytes())
            .map(UiValue::from)
            .ok_or(VmFault::Bounds)
    }

    fn items(
        &mut self,
        len: usize,
        mut item: impl FnMut(&mut Self, usize) -> VmResult<UiValue>,
    ) -> VmResult<UiValue> {
        if len > self.remaining {
            return Err(VmFault::Bounds);
        }
        let mut values = Vec::new();
        values.try_reserve_exact(len).map_err(|_| VmFault::Bounds)?;
        for index in 0..len {
            values.push(item(self, index)?);
        }
        Ok(UiValue::List(values.into()))
    }

    fn span(&mut self, span: Span<'a>, depth: usize) -> VmResult<UiValue> {
        let mut style = |style| {
            let Some(slot) = self.read.span_style(style)? else {
                return Ok(UiValue::Null);
            };
            if !self.allow_secret && slot.ty.taint != TAINT_PUBLIC {
                return Err(VmFault::Type);
            }
            Ok(list([
                UiValue::U64(u64::from(slot.ty.id)),
                self.value(slot, depth)?,
            ]))
        };
        let [a, b] = span.style;
        let (a, b) = (style(a)?, style(b)?);
        let size = span.inline_size.map_or(UiValue::Null, UiValue::Vec2);
        Ok(list([self.text(span.text)?, a, b, size]))
    }

    fn value(&mut self, slot: ValSlot<'a>, depth: usize) -> VmResult<UiValue> {
        if !self.allow_secret && slot.ty.taint != TAINT_PUBLIC {
            return Err(VmFault::Type);
        }
        if depth >= MAX_DAG_LEN {
            return Err(VmFault::Bounds);
        }
        self.remaining = self.remaining.checked_sub(1).ok_or(VmFault::Bounds)?;
        let next = depth + 1;
        let read = self.read;
        let value = match slot.get()? {
            Payload::Null => return Ok(UiValue::Null),
            Payload::SecretNull => UiValue::Null,
            Payload::Bool(n) => UiValue::Bool(n),
            Payload::Int(n) => UiValue::I64(n),
            Payload::Uint(n) => UiValue::U64(n),
            Payload::Float(n) => UiValue::F64(n),
            Payload::Color(ColorValue::Straight(color)) => UiValue::Color(color),
            Payload::Color(ColorValue::Premultiplied(lanes)) => UiValue::Vec4(lanes),
            Payload::Text(text) => self.text(text)?,
            Payload::Asset(id) => UiValue::U64(u64::from(id)),
            Payload::Length(value) => encode_length(value),
            Payload::Size(atom) => encode_size_atom(atom),
            Payload::SizeClamp(_) | Payload::StoredSizeClamp(_) => {
                let [a, b, c] = read.size_bounds(slot)?;
                list([
                    self.value(a, next)?,
                    self.value(b, next)?,
                    self.value(c, next)?,
                ])
            }
            Payload::Track(track) => encode_track(track.project(read)?),
            Payload::Gradient(gradient) => encode_gradient(gradient.project(read)?),
            Payload::Span(span) => self.span(span, next)?,
            Payload::Rich(_) => self.items(read.rich_len(slot)?, |this, index| {
                this.remaining = this.remaining.checked_sub(1).ok_or(VmFault::Bounds)?;
                this.span(read.span(slot, index)?, next)
            })?,
            Payload::Collection(Collection::Ui(value)) if value.as_vector().is_some() => {
                value.clone()
            }
            Payload::Collection(_) => self.items(read.collection_len(slot)?, |this, index| {
                this.value(read.field(slot, index)?, next)
            })?,
            Payload::Enum { .. } => {
                let (variant, payload) = read.variant(slot)?;
                let variant = UiValue::U64(u64::from(variant));
                match payload {
                    None => variant,
                    Some(payload) => list([variant, self.value(payload, next)?]),
                }
            }
        };
        Ok(if has_two_optional_layers(slot.ty) {
            list([value])
        } else {
            value
        })
    }
}

fn packed(tag: u32, value: f32) -> UiValue {
    UiValue::U64((u64::from(tag) << 32) | u64::from(value.to_bits()))
}

fn encode_length(length: LengthValue) -> UiValue {
    match length {
        LengthValue::Unit(unit, value) => packed(unit.tag(), value),
        LengthValue::Linear([a, b, c, d, e, f, g, h]) => {
            list([UiValue::Vec4([a, b, c, d]), UiValue::Vec4([e, f, g, h])])
        }
    }
}

fn decode_length(scope: Scope<'_>, value: &UiValue) -> VmResult<LengthValue> {
    let length = match value {
        UiValue::Length(value) => LengthValue::from_core(*value)?,
        UiValue::U64(bits) => {
            let Payload::Length(length) = super::scalar::sizing_bits(scope, TY_LENGTH_ID, *bits)?
            else {
                return Err(VmFault::Type);
            };
            return Ok(length);
        }
        UiValue::List(terms) => {
            let [UiValue::Vec4([a, b, c, d]), UiValue::Vec4([e, f, g, h])] = terms.as_ref() else {
                return Err(VmFault::Type);
            };
            LengthValue::normalize([*a, *b, *c, *d, *e, *f, *g, *h])?
        }
        _ => return Err(VmFault::Type),
    };
    scope.length(length)
}

fn encode_size_atom(value: SizeAtom) -> UiValue {
    match value {
        SizeAtom::Auto => packed(0, 0.0),
        SizeAtom::Fit => packed(1, 0.0),
        SizeAtom::Fr(value) => packed(2, value),
        SizeAtom::SplitLead => packed(7, 0.0),
        SizeAtom::Unbounded => packed(8, 0.0),
        SizeAtom::FlexFit(value) => UiValue::U64(FLEX_FIT_TAG | u64::from(value.to_bits())),
        SizeAtom::Length(value) => encode_length(value),
    }
}

fn decode_size<'a>(scope: Scope<'a>, value: &'a UiValue) -> VmResult<Payload<'a>> {
    match value {
        UiValue::U64(bits) if bits >> 32 == FLEX_FIT_TAG >> 32 => Ok(Payload::Size(
            SizeAtom::FlexFit(f32::from_bits(*bits as u32)).checked(scope)?,
        )),
        UiValue::U64(bits) => super::scalar::sizing_bits(scope, TY_SIZE_SPEC_ID, *bits),
        UiValue::List(values) if values.len() == 3 => Ok(Payload::StoredSizeClamp(
            values.as_ref().try_into().map_err(|_| VmFault::Type)?,
        )),
        _ => Ok(Payload::Size(SizeAtom::Length(decode_length(
            scope, value,
        )?))),
    }
}

pub(super) fn decode_size_bound<'a>(scope: Scope<'a>, value: &'a UiValue) -> VmResult<ValSlot<'a>> {
    Ok(ValSlot::new(
        scope.ty(TY_SIZE_SPEC_ID)?,
        decode_size(scope, value)?,
    ))
}

fn encode_track(track: TrackValue) -> UiValue {
    let breadth = |value| match value {
        TrackBreadth::Auto => UiValue::Null,
        TrackBreadth::Fit => UiValue::Bool(true),
        TrackBreadth::Fraction(value) => UiValue::F64(f64::from(value)),
        TrackBreadth::Length(value) => encode_length(value),
        TrackBreadth::FitContent(value) => list([encode_length(value)]),
    };
    list([
        breadth(track.min),
        breadth(track.max),
        UiValue::U64(u64::from(track.repeat)),
    ])
}

pub(super) fn decode_track(value: &UiValue, scope: Scope<'_>) -> VmResult<TrackValue> {
    let [min, max, UiValue::U64(repeat)] = values(value)? else {
        return Err(VmFault::Type);
    };
    let breadth = |value: &UiValue| match value {
        UiValue::Null => Ok(TrackBreadth::Auto),
        UiValue::Bool(true) => Ok(TrackBreadth::Fit),
        UiValue::F64(value) => Ok(TrackBreadth::Fraction(*value as f32)),
        UiValue::List(items) if items.len() == 1 => Ok(TrackBreadth::FitContent(decode_length(
            scope,
            items.first().ok_or(VmFault::Type)?,
        )?)),
        _ => Ok(TrackBreadth::Length(decode_length(scope, value)?)),
    };
    TrackValue {
        min: breadth(min)?,
        max: breadth(max)?,
        repeat: u8::try_from(*repeat).map_err(|_| VmFault::Bounds)?,
    }
    .checked(scope)
}

fn encode_gradient(value: GradientValue) -> UiValue {
    let kind = match value.kind {
        GradientKind::Linear => 0,
        GradientKind::Radial => 1,
        GradientKind::Conic => 2,
    };
    let stops: Vec<_> = value
        .stops()
        .iter()
        .map(|stop| {
            list([
                UiValue::Color(stop.color),
                UiValue::F64(f64::from(stop.offset)),
            ])
        })
        .collect();
    list([
        UiValue::U64(kind),
        UiValue::F64(f64::from(value.angle)),
        UiValue::Vec2(value.center),
        UiValue::List(stops.into()),
    ])
}

pub(super) fn decode_gradient(value: &UiValue, scope: Scope<'_>) -> VmResult<GradientValue> {
    let [
        UiValue::U64(kind),
        UiValue::F64(angle),
        UiValue::Vec2(center),
        UiValue::List(stops),
    ] = values(value)?
    else {
        return Err(VmFault::Type);
    };
    let kind = match kind {
        0 => GradientKind::Linear,
        1 => GradientKind::Radial,
        2 => GradientKind::Conic,
        _ => return Err(VmFault::Type),
    };
    let mut decoded = [GradientStop {
        color: fret_render::Color::TRANSPARENT,
        offset: 0.0,
    }; 8];
    let slots = decoded.get_mut(..stops.len()).ok_or(VmFault::Bounds)?;
    for (target, pair) in slots.iter_mut().zip(stops.iter()) {
        let [UiValue::Color(color), UiValue::F64(offset)] = values(pair)? else {
            return Err(VmFault::Type);
        };
        *target = GradientStop {
            color: *color,
            offset: *offset as f32,
        };
    }
    GradientValue::new(kind, *angle as f32, *center, slots.iter().copied())?.check(scope)
}

pub(super) fn decode_span(value: &UiValue) -> VmResult<Span<'_>> {
    let [UiValue::Str(text), a, b, size] = values(value)? else {
        return Err(VmFault::Type);
    };
    let inline_size = match size {
        UiValue::Null => None,
        UiValue::Vec2(size) if size.iter().all(|n| n.is_finite() && *n > 0.0) => Some(*size),
        _ => return Err(VmFault::Type),
    };
    Ok(Span {
        text: Text::Borrowed(text),
        style: [SpanStyle::Stored(a), SpanStyle::Stored(b)],
        inline_size,
    })
}

pub(super) fn decode_style<'a>(
    scope: Scope<'a>,
    value: &'a UiValue,
) -> VmResult<Option<ValSlot<'a>>> {
    if matches!(value, UiValue::Null) {
        return Ok(None);
    }
    let [UiValue::U64(ty), payload] = values(value)? else {
        return Err(VmFault::Type);
    };
    let ty = scope.ty(u16::try_from(*ty).map_err(|_| VmFault::Type)?)?;
    if ty.taint != TAINT_PUBLIC {
        return Err(VmFault::Type);
    }
    Ok(Some(ValSlot::new(ty, decode(scope, ty, payload)?)))
}
