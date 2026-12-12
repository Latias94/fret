use core::fmt;

use fret_core::{runtime::StrRef, value::UiValue};
use fret_loader::*;
use fret_render::Color;

use super::scalar::{Gradient, GradientValue, LengthValue, SizeAtom, SizeValue, Track, TrackValue};
use super::text::{Piece, ResolveText, Rich, Span, Text};
use super::{FretBundle, MAX_DAG_LEN, Register, ValSlot, VmFault, VmInputs, VmResult};

/// A borrowed runtime value tagged with the adapter's exact ABI type.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct InputValue<'a> {
    pub(in crate::runtime) ty: u16,
    pub(in crate::runtime) value: Input<'a>,
}

impl fmt::Debug for InputValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputValue")
            .field("ty", &self.ty)
            .finish_non_exhaustive()
    }
}

/// Runtime storage borrowed from the active mount, store, or bundle.
#[derive(Clone, Copy)]
pub(in crate::runtime) enum Input<'a> {
    /// Canonical scalar bits, or a unit enum discriminant for a token.
    Bits(u64),
    Color(Color),
    PremultipliedColor([f32; 4]),
    Text(&'a str),
    TextRef(StrRef),
    /// A host value. Records use ABI field order or `VmInputs::record_field`.
    /// An enum with a payload uses `[U64(discriminant), payload]`.
    Ui(&'a UiValue),
    /// A value saved by `ValueRef::to_owned_value` in its original ABI type.
    Stored(&'a UiValue),
}

impl fmt::Debug for Input<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Input").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
pub(super) struct Type {
    pub(super) id: u16,
    pub(super) inner: u16,
    pub(super) taint: u8,
}

impl Type {
    pub(super) const UNWRITTEN: Self = Self {
        id: TY_NULL_BASE_ID,
        inner: TY_NULL_BASE_ID,
        taint: u8::MAX,
    };

    pub(super) fn any_nullable(self) -> bool {
        is_nullable(self.id) || is_nullable(self.inner)
    }

    pub(super) fn flatten(self) -> u16 {
        self.inner | (self.id & NULLABLE_TYPE_BIT)
    }

    pub(super) fn has_secret_envelope(self) -> bool {
        self.id != self.inner
    }
}

pub(super) const fn base(ty: u16) -> u16 {
    ty & !NULLABLE_TYPE_BIT
}

pub(super) const fn is_nullable(ty: u16) -> bool {
    ty & NULLABLE_TYPE_BIT != 0
}

#[derive(Clone, Copy)]
pub(super) enum Payload<'a> {
    Null,
    SecretNull,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Text(Text<'a>),
    Color(ColorValue),
    Length(LengthValue),
    Size(SizeAtom),
    SizeClamp([Register; 3]),
    StoredSizeClamp(&'a [UiValue; 3]),
    Track(Track<'a>),
    Asset(u32),
    Collection(Collection<'a>),
    Enum {
        variant: u16,
        payload: EnumPayload<'a>,
    },
    Gradient(Gradient<'a>),
    Span(Span<'a>),
    Rich(Rich<'a>),
}

#[derive(Clone, Copy)]
pub(super) enum ColorValue {
    // Keep host channels exact across projections and action payloads.
    Straight(Color),
    Premultiplied([f32; 4]),
}

impl ColorValue {
    pub(super) fn straight(self) -> Color {
        match self {
            Self::Straight(color) => color,
            Self::Premultiplied(rgba) => straight(rgba),
        }
    }

    pub(super) fn premultiplied(self) -> [f32; 4] {
        match self {
            Self::Straight(color) => {
                let [r, g, b, a] = color.to_array();
                [r * a, g * a, b * a, a]
            }
            Self::Premultiplied(rgba) => rgba,
        }
    }
}

impl Payload<'_> {
    pub(super) fn lift_null(self) -> Self {
        if matches!(self, Self::Null) {
            Self::SecretNull
        } else {
            self
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Collection<'a> {
    Ui(&'a UiValue),
    Stored(&'a [UiValue]),
    Written {
        previous: Option<Register>,
        fields: [Option<(u16, Register)>; 2],
        len: usize,
    },
}

#[derive(Clone, Copy)]
pub(super) enum EnumPayload<'a> {
    Unit,
    Register(Register),
    Ui(&'a UiValue),
    Stored(&'a UiValue),
}

#[derive(Clone, Copy)]
pub(super) struct Scope<'a> {
    pub(super) bundle: &'a FretBundle,
    pub(super) inputs: &'a dyn VmInputs,
    pub(super) is_mod: bool,
    pub(super) mod_hdr: bool,
}

impl<'a> Scope<'a> {
    pub(super) fn ty(self, id: u16) -> VmResult<Type> {
        let taint = self.bundle.taint(id).ok_or(VmFault::Type)?;
        let inner = if self.is_kind(id, NominalTypeKind::SecretWrap) {
            self.bundle.child_type(base(id), 0).ok_or(VmFault::Type)?
        } else {
            id
        };
        Ok(Type { id, inner, taint })
    }

    pub(super) fn is_kind(self, ty: u16, kind: NominalTypeKind) -> bool {
        self.bundle.nominal_kind(base(ty)) == Some(kind)
    }

    pub(super) fn is_record(self, ty: u16) -> bool {
        matches!(
            self.bundle.nominal_kind(base(ty)),
            Some(NominalTypeKind::Struct | NominalTypeKind::Tuple)
        )
    }

    pub(super) fn is_collection(self, ty: u16) -> bool {
        self.is_record(ty) || self.is_kind(ty, NominalTypeKind::List)
    }

    pub(super) fn count(self, ty: u16) -> VmResult<usize> {
        self.bundle
            .child_count(base(ty))
            .map(usize::from)
            .ok_or(VmFault::Type)
    }

    pub(super) fn child(self, ty: u16, ordinal: u16) -> VmResult<Type> {
        let parent = base(ty);
        let index = if self.is_kind(parent, NominalTypeKind::List) {
            0
        } else {
            ordinal
        };
        self.ty(self
            .bundle
            .child_type(parent, index)
            .ok_or(VmFault::Bounds)?)
    }

    pub(super) fn variant(self, ty: u16, variant: u16) -> VmResult<Option<Type>> {
        if !self.is_kind(ty, NominalTypeKind::Enum) || usize::from(variant) >= self.count(ty)? {
            return Err(VmFault::Bounds);
        }
        self.bundle
            .child_type(base(ty), variant)
            .map(|child| self.ty(child))
            .transpose()
    }

    pub(super) fn rgba(self, lanes: [f32; 4]) -> VmResult<Payload<'a>> {
        verify_static_rgba_slot(lanes, BundleRole::App, true).map_err(|_| VmFault::Arithmetic)?;
        let [r, g, b, a] = lanes;
        let rgb = if self.is_mod && !self.mod_hdr {
            // SDR straight-alpha channels are at most 1.0 before premultiplication.
            [r.min(a), g.min(a), b.min(a)]
        } else {
            [r, g, b]
        };
        let [r, g, b] = rgb;
        // Ensure this value also has a finite straight-alpha projection.
        if a > 0.0 && !rgb.into_iter().all(|channel| (channel / a).is_finite()) {
            return Err(VmFault::Arithmetic);
        }
        Ok(Payload::Color(ColorValue::Premultiplied([r, g, b, a])))
    }

    pub(super) fn input_color(self, color: Color) -> VmResult<Payload<'a>> {
        let [r, g, b, a] = color.to_array();
        verify_static_rgba_slot([r, g, b, a], BundleRole::App, true)
            .map_err(|_| VmFault::Arithmetic)?;
        let color = ColorValue::Straight(color);
        if self.is_mod {
            self.rgba(color.premultiplied())
        } else {
            Ok(Payload::Color(color))
        }
    }

    pub(super) fn input(
        self,
        ty: Type,
        value: Input<'a>,
        tree: &impl ResolveText,
    ) -> VmResult<Payload<'a>> {
        let payload = self.input_value(ty, value)?;
        if let Payload::Text(text) = payload {
            text.resolve(tree, self.bundle.text_bytes())
                .ok_or(VmFault::Bounds)?;
        }
        Ok(payload)
    }

    pub(super) fn input_value(self, ty: Type, value: Input<'a>) -> VmResult<Payload<'a>> {
        let inner = base(ty.inner);
        match value {
            Input::Bits(bits) => self.bits(ty, bits),
            Input::Color(color) if inner == TY_COLOR_ID => self.input_color(color),
            Input::PremultipliedColor(rgba) if inner == TY_COLOR_ID => self.rgba(rgba),
            Input::Text(text) if inner == TY_STRING_ID => Ok(Payload::Text(Text::Borrowed(text))),
            Input::TextRef(text) if inner == TY_STRING_ID => Ok(Payload::Text(Text::Ref(text))),
            Input::Ui(value) => self.ui(ty, value),
            Input::Stored(value) => super::stored::decode(self, ty, value),
            _ => Err(VmFault::Type),
        }
    }

    fn bits(self, ty: Type, bits: u64) -> VmResult<Payload<'a>> {
        let inner = base(ty.inner);
        match inner {
            TY_NULL_BASE_ID if ty.id == TY_NULL_LITERAL && bits == 0 => Ok(Payload::Null),
            TY_BOOL_ID if bits <= 1 => Ok(Payload::Bool(bits == 1)),
            TY_INT_ID => Ok(Payload::Int(bits as i64)),
            TY_U64_ID => Ok(Payload::Uint(bits)),
            TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID => {
                let number = f64::from_bits(bits);
                if !number.is_finite() || (inner == TY_RATIO_ID && !(0.0..=1.0).contains(&number)) {
                    return Err(VmFault::Arithmetic);
                }
                Ok(Payload::Float(number))
            }
            TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID => {
                super::scalar::sizing_bits(self, inner, bits)
            }
            TY_ASSET_ICON_ID | TY_ASSET_IMAGE_ID | TY_ASSET_CUE_ID | TY_ASSET_FONT_ID
            | TY_ASSET_CURSOR_ID => {
                let id = u32::try_from(bits).map_err(|_| VmFault::Bounds)?;
                let expected = match inner {
                    TY_ASSET_ICON_ID => 1,
                    TY_ASSET_IMAGE_ID => 2,
                    TY_ASSET_CUE_ID => 3,
                    TY_ASSET_FONT_ID => 4,
                    _ => 5,
                };
                let asset = self.bundle.asset(id).ok_or(VmFault::Bounds)?;
                if asset.kind != expected {
                    return Err(VmFault::Type);
                }
                Ok(Payload::Asset(id))
            }
            TY_STRING_ID => {
                let id = u32::try_from(bits).map_err(|_| VmFault::Bounds)?;
                let text = self.bundle.str_ref(id).ok_or(VmFault::Bounds)?;
                Ok(Payload::Text(Text::Ref(text)))
            }
            _ if self.is_kind(inner, NominalTypeKind::Enum) => {
                let variant = u16::try_from(bits).map_err(|_| VmFault::Bounds)?;
                if self.variant(inner, variant)?.is_some() {
                    return Err(VmFault::Type);
                }
                Ok(Payload::Enum {
                    variant,
                    payload: EnumPayload::Unit,
                })
            }
            _ => Err(VmFault::Type),
        }
    }

    pub(super) fn ui(self, ty: Type, value: &'a UiValue) -> VmResult<Payload<'a>> {
        let inner = base(ty.inner);
        match value {
            UiValue::Null if is_nullable(ty.id) => Ok(Payload::Null),
            UiValue::Null if ty.has_secret_envelope() && is_nullable(ty.inner) => {
                Ok(Payload::SecretNull)
            }
            UiValue::Bool(value) if inner == TY_BOOL_ID => Ok(Payload::Bool(*value)),
            UiValue::I64(value) if inner == TY_INT_ID => Ok(Payload::Int(*value)),
            UiValue::U64(value) if inner == TY_U64_ID => Ok(Payload::Uint(*value)),
            UiValue::U64(bits) if self.is_kind(inner, NominalTypeKind::Enum) => {
                self.bits(ty, *bits)
            }
            UiValue::U64(bits)
                if matches!(
                    inner,
                    TY_ASSET_ICON_ID
                        | TY_ASSET_IMAGE_ID
                        | TY_ASSET_CUE_ID
                        | TY_ASSET_FONT_ID
                        | TY_ASSET_CURSOR_ID
                ) =>
            {
                self.bits(ty, *bits)
            }
            UiValue::F64(value)
                if matches!(
                    inner,
                    TY_NUMBER_ID | TY_RATIO_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID
                ) =>
            {
                self.bits(ty, value.to_bits())
            }
            UiValue::Str(text) => self.input_value(ty, Input::Text(text)),
            UiValue::Color(color) => self.input_value(ty, Input::Color(*color)),
            UiValue::Length(length) if inner == TY_LENGTH_ID => Ok(Payload::Length(
                self.length(LengthValue::from_core(*length)?)?,
            )),
            UiValue::Length(length) if inner == TY_SIZE_SPEC_ID => {
                use fret_core::layout::Length;
                let size = match length {
                    Length::Auto => SizeAtom::Auto,
                    Length::MaxContent => SizeAtom::Fit,
                    _ => SizeAtom::Length(LengthValue::from_core(*length)?),
                };
                Ok(Payload::Size(size.checked(self)?))
            }
            UiValue::List(_) if self.is_kind(inner, NominalTypeKind::List) => {
                Ok(Payload::Collection(Collection::Ui(value)))
            }
            UiValue::List(items)
                if self.is_record(inner) && items.len() == self.count(inner)? =>
            {
                Ok(Payload::Collection(Collection::Ui(value)))
            }
            UiValue::List(items) if self.is_kind(inner, NominalTypeKind::Enum) => {
                let [UiValue::U64(variant), payload] = items.as_ref() else {
                    return Err(VmFault::Type);
                };
                let variant = u16::try_from(*variant).map_err(|_| VmFault::Bounds)?;
                self.variant(inner, variant)?.ok_or(VmFault::Type)?;
                Ok(Payload::Enum {
                    variant,
                    payload: EnumPayload::Ui(payload),
                })
            }
            UiValue::Object(_) if self.is_record(inner) => {
                Ok(Payload::Collection(Collection::Ui(value)))
            }
            UiValue::Vec2(_) | UiValue::Vec3(_) | UiValue::Vec4(_)
                if value.as_vector().is_some_and(|lanes| {
                    super::vector_width(self.bundle, inner) == Some(lanes.len())
                        && lanes.iter().all(|lane| lane.is_finite())
                }) =>
            {
                Ok(Payload::Collection(Collection::Ui(value)))
            }
            _ => Err(VmFault::Type),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Read<'r, 'a> {
    pub(super) scope: Scope<'a>,
    pub(super) slots: &'r [ValSlot<'a>],
    pub(super) pieces: &'r [Piece],
}

impl<'a> Read<'_, 'a> {
    pub(super) fn reg(self, index: Register) -> VmResult<ValSlot<'a>> {
        self.slots
            .get(usize::from(index))
            .copied()
            .filter(|slot| slot.ty.id != Type::UNWRITTEN.id)
            .ok_or(VmFault::InvalidDag)
    }

    pub(super) fn collection_len(self, slot: ValSlot<'a>) -> VmResult<usize> {
        let Payload::Collection(collection) = slot.get()? else {
            return Err(VmFault::Type);
        };
        if self.scope.is_record(slot.ty.inner) {
            return self.scope.count(slot.ty.inner);
        }
        let len = match collection {
            Collection::Written { len, .. } => Ok(len),
            Collection::Stored(values) => Ok(values.len()),
            Collection::Ui(UiValue::List(values)) => Ok(values.len()),
            Collection::Ui(_) => Err(VmFault::Type),
        }?;
        if self
            .scope
            .inputs
            .sandbox_limits()
            .is_some_and(|limits| len > limits.max_for_items)
        {
            return Err(VmFault::Budget);
        }
        Ok(len)
    }

    pub(super) fn field(self, value: ValSlot<'a>, ordinal: usize) -> VmResult<ValSlot<'a>> {
        if ordinal >= self.collection_len(value)? {
            return Err(VmFault::Bounds);
        }
        let ty = base(value.ty.inner);
        let list = self.scope.is_kind(ty, NominalTypeKind::List);
        let expected = self.scope.child(
            ty,
            if list {
                0
            } else {
                u16::try_from(ordinal).map_err(|_| VmFault::Bounds)?
            },
        )?;
        let mut source = value;
        for _ in 0..MAX_DAG_LEN {
            let Payload::Collection(collection) = source.get()? else {
                return Err(VmFault::Type);
            };
            match collection {
                Collection::Stored(values) => {
                    let value = values.get(ordinal).ok_or(VmFault::Bounds)?;
                    return Ok(ValSlot::new(
                        expected,
                        super::stored::decode(self.scope, expected, value)?,
                    ));
                }
                Collection::Ui(object) => {
                    if let Some(lanes) = object.as_vector() {
                        let lane = *lanes.get(ordinal).ok_or(VmFault::Bounds)?;
                        return Ok(ValSlot::new(expected, Payload::Float(f64::from(lane))));
                    }
                    let field = if let UiValue::List(list) = object {
                        list.get(ordinal)
                    } else {
                        self.scope.inputs.record_field(ty, object, ordinal)
                    }
                    .ok_or(VmFault::Bounds)?;
                    return Ok(ValSlot::new(expected, self.scope.ui(expected, field)?));
                }
                Collection::Written {
                    previous, fields, ..
                } => {
                    if let Some((_, reg)) = fields
                        .into_iter()
                        .flatten()
                        .find(|&(index, _)| usize::from(index) == ordinal)
                    {
                        return assign_slot(self.reg(reg)?, expected);
                    }
                    source = self.reg(previous.ok_or(VmFault::Bounds)?)?;
                }
            }
        }
        Err(VmFault::Bounds)
    }

    pub(super) fn variant(self, slot: ValSlot<'a>) -> VmResult<(u16, Option<ValSlot<'a>>)> {
        let Payload::Enum { variant, payload } = slot.get()? else {
            return Err(VmFault::Type);
        };
        let expected = self.scope.variant(slot.ty.inner, variant)?;
        let value = match (expected, payload) {
            (None, EnumPayload::Unit) => None,
            (Some(ty), EnumPayload::Register(reg)) => Some(assign_slot(self.reg(reg)?, ty)?),
            (Some(ty), EnumPayload::Ui(value)) => Some(ValSlot::new(ty, self.scope.ui(ty, value)?)),
            (Some(ty), EnumPayload::Stored(value)) => Some(ValSlot::new(
                ty,
                super::stored::decode(self.scope, ty, value)?,
            )),
            _ => return Err(VmFault::Type),
        };
        Ok((variant, value))
    }

    pub(super) fn discriminant(self, slot: ValSlot<'a>) -> VmResult<u16> {
        match slot.get()? {
            Payload::Enum { variant, .. } => Ok(variant),
            _ => Err(VmFault::Type),
        }
    }

    pub(super) fn gradient(self, slot: ValSlot<'a>) -> VmResult<GradientValue> {
        let Payload::Gradient(gradient) = slot.get()? else {
            return Err(VmFault::Type);
        };
        gradient.project(self)
    }

    pub(super) fn compare_lengths(self, a: LengthValue, b: LengthValue) -> VmResult<(f64, f64)> {
        a.compare_with(b, self.scope.inputs.viewport(), self.scope.inputs.density())
    }

    pub(super) fn size_bounds(self, slot: ValSlot<'a>) -> VmResult<[ValSlot<'a>; 3]> {
        match slot.get()? {
            Payload::SizeClamp([min, preferred, max]) => {
                let size = |reg| {
                    let slot = self.reg(reg)?;
                    match slot.get()? {
                        Payload::Length(value) => Ok(ValSlot::new(
                            self.scope.ty(TY_SIZE_SPEC_ID)?,
                            Payload::Size(SizeAtom::Length(value)),
                        )),
                        _ if slot.ty.id == TY_SIZE_SPEC_ID => Ok(slot),
                        _ => Err(VmFault::Type),
                    }
                };
                Ok([size(min)?, size(preferred)?, size(max)?])
            }
            Payload::StoredSizeClamp(bounds) => {
                let [min, preferred, max] = bounds;
                let decode = |value| super::stored::decode_size_bound(self.scope, value);
                Ok([decode(min)?, decode(preferred)?, decode(max)?])
            }
            _ => Err(VmFault::Type),
        }
    }
}

fn assign_slot<'a>(value: ValSlot<'a>, expected: Type) -> VmResult<ValSlot<'a>> {
    if !type_assignable_to_slot(value.ty.id, expected.id) {
        return Err(VmFault::Type);
    }
    Ok(ValSlot {
        ty: expected,
        value: value.value,
    })
}

/// A view of a checked value, tied to the registers and borrowed input scope.
/// Public accessors expose only public scalar content or public outer structure.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct ValueRef<'a> {
    read: Read<'a, 'a>,
    slot: ValSlot<'a>,
}

impl fmt::Debug for ValueRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValueRef")
            .field("ty", &self.ty())
            .field("taint", &self.taint())
            .finish_non_exhaustive()
    }
}

impl<'a> ValueRef<'a> {
    pub(super) fn new(read: Read<'a, 'a>, slot: ValSlot<'a>) -> Self {
        Self { read, slot }
    }

    pub(in crate::runtime) fn ty(self) -> u16 {
        self.slot.ty.id
    }

    pub(in crate::runtime) fn taint(self) -> u8 {
        self.slot.ty.taint
    }

    pub(in crate::runtime) fn is_null(self) -> VmResult<bool> {
        if !is_nullable(self.ty()) || self.taint() == TAINT_OUTER_SECRET {
            return Err(VmFault::Type);
        }
        Ok(matches!(self.slot.get()?, Payload::Null))
    }

    fn public(self) -> Option<Payload<'a>> {
        (self.taint() == TAINT_PUBLIC).then(|| self.slot.get().ok())?
    }

    pub(in crate::runtime) fn as_bool(self) -> Option<bool> {
        match self.public()? {
            Payload::Bool(v) => Some(v),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_i64(self) -> Option<i64> {
        match self.public()? {
            Payload::Int(v) => Some(v),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_u64(self) -> Option<u64> {
        match self.public()? {
            Payload::Uint(v) => Some(v),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_f64(self) -> Option<f64> {
        match self.public()? {
            Payload::Float(v) => Some(v),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_color(self) -> Option<Color> {
        match self.public()? {
            Payload::Color(v) => Some(v.straight()),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_text(self) -> Option<Text<'a>> {
        match self.public()? {
            Payload::Text(v) => Some(v),
            _ => None,
        }
    }

    /// Borrows a `Secret<String>` for an already masked editor.
    pub(in crate::runtime) fn as_secret_text(self) -> Option<Text<'a>> {
        match self.slot.value {
            Ok(Payload::Text(text))
                if self.slot.ty.has_secret_envelope()
                    && base(self.slot.ty.inner) == TY_STRING_ID =>
            {
                Some(text)
            }
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_length(self) -> Option<LengthValue> {
        match self.public()? {
            Payload::Length(v) => Some(v),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_asset(self) -> Option<u32> {
        match self.public()? {
            Payload::Asset(v) => Some(v),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_size(self) -> Option<SizeValue> {
        match self.public()? {
            Payload::Size(v) => Some(SizeValue::Simple(v)),
            Payload::SizeClamp(_) | Payload::StoredSizeClamp(_) => {
                let [min, preferred, max] = self.read.size_bounds(self.slot).ok()?;
                let atom = super::scalar::size_atom;
                Some(SizeValue::Clamp {
                    min: atom(min).ok()?,
                    preferred: atom(preferred).ok()?,
                    max: atom(max).ok()?,
                })
            }
            _ => None,
        }
    }

    /// Projects a public track or a public fixed length or simple size that widens to a track.
    pub(in crate::runtime) fn as_track(self) -> Option<TrackValue> {
        match self.public()? {
            Payload::Track(v) => v.project(self.read).ok(),
            Payload::Size(atom) => Track::from_atom(atom).ok(),
            Payload::Length(length) => Track::from_atom(SizeAtom::Length(length)).ok(),
            _ => None,
        }
    }

    pub(in crate::runtime) fn as_gradient(self) -> Option<GradientValue> {
        self.public()?;
        self.read.gradient(self.slot).ok()
    }

    pub(in crate::runtime) fn len(self) -> Option<usize> {
        (!self.slot.ty.has_secret_envelope()).then(|| self.read.collection_len(self.slot).ok())?
    }

    pub(in crate::runtime) fn is_list_or_tuple(self) -> bool {
        let inner = base(self.slot.ty.inner);
        self.read.scope.is_kind(inner, NominalTypeKind::List)
            || self.read.scope.is_kind(inner, NominalTypeKind::Tuple)
    }

    pub(in crate::runtime) fn as_enum_variant(
        self,
        allow_secret: bool,
    ) -> Option<(u16, Option<Self>)> {
        if !allow_secret && self.slot.ty.taint != TAINT_PUBLIC {
            return None;
        }
        if self.slot.ty.has_secret_envelope() {
            return None;
        }
        let Payload::Enum { .. } = self.slot.get().ok()? else {
            return None;
        };
        let (variant, payload) = self.read.variant(self.slot).ok()?;
        Some((variant, payload.map(|slot| Self::new(self.read, slot))))
    }

    pub(in crate::runtime) fn field(self, ordinal: usize) -> Option<Self> {
        if self.slot.ty.has_secret_envelope() {
            return None;
        }
        let slot = self.read.field(self.slot, ordinal).ok()?;
        slot.get().ok()?;
        Some(Self::new(self.read, slot))
    }

    pub(in crate::runtime) fn as_span(self) -> Option<RichSpan<'a>> {
        let Payload::Span(span) = self.public()? else {
            return None;
        };
        self.project_span(span)
    }

    pub(in crate::runtime) fn span_count(self) -> Option<usize> {
        self.public()?;
        self.read.rich_len(self.slot).ok()
    }

    pub(in crate::runtime) fn span(self, ordinal: usize) -> Option<RichSpan<'a>> {
        self.public()?;
        self.project_span(self.read.span(self.slot, ordinal).ok()?)
    }

    fn project_span(self, span: Span<'a>) -> Option<RichSpan<'a>> {
        let public = |style| {
            let Some(slot) = self.read.span_style(style).ok()? else {
                return Some(None);
            };
            slot.get().ok()?;
            (slot.ty.taint == TAINT_PUBLIC).then(|| Some(Self::new(self.read, slot)))
        };
        let [a, b] = span.style;
        Some(RichSpan {
            text: span.text,
            style: [public(a)?, public(b)?],
            inline_size: span.inline_size,
        })
    }

    pub(in crate::runtime) fn matches_stored(
        self,
        tree: &impl ResolveText,
        value: &UiValue,
    ) -> bool {
        let Ok(payload) = super::stored::decode(self.read.scope, self.slot.ty, value) else {
            return false;
        };
        equal(
            self.read,
            tree,
            self.slot,
            ValSlot::new(self.slot.ty, payload),
        )
        .unwrap_or(false)
    }

    /// Copies a value into the mount's typed state or parameter storage.
    /// `allow_secret` grants access to private payloads and requires private storage.
    pub(in crate::runtime) fn to_owned_value(
        self,
        tree: &impl ResolveText,
        allow_secret: bool,
    ) -> VmResult<UiValue> {
        super::stored::encode(self.read, self.slot, tree, allow_secret)
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct RichSpan<'a> {
    pub(in crate::runtime) text: Text<'a>,
    pub(in crate::runtime) style: [Option<ValueRef<'a>>; 2],
    pub(in crate::runtime) inline_size: Option<[f32; 2]>,
}

pub(super) fn straight([r, g, b, a]: [f32; 4]) -> Color {
    if a > 0.0 {
        Color::from_linear(r / a, g / a, b / a, a)
    } else {
        Color::TRANSPARENT
    }
}

// Depth is bounded independently of the number of elements compared in a list.
const MAX_EQUALITY_STEPS: usize = 1 << 16;

#[derive(Clone, Copy)]
enum Fields {
    Collection,
    Rich,
    Span,
    Clamp,
}

impl<'a> Read<'_, 'a> {
    fn member(
        self,
        value: ValSlot<'a>,
        fields: Fields,
        index: usize,
    ) -> VmResult<Option<ValSlot<'a>>> {
        let slot = match fields {
            Fields::Collection => self.field(value, index)?,
            Fields::Rich => ValSlot::new(value.ty, Payload::Span(self.span(value, index)?)),
            Fields::Span => {
                let Payload::Span(span) = value.get()? else {
                    return Err(VmFault::Type);
                };
                return self.span_style(*span.style.get(index).ok_or(VmFault::Bounds)?);
            }
            Fields::Clamp => *self.size_bounds(value)?.get(index).ok_or(VmFault::Bounds)?,
        };
        Ok(Some(slot))
    }
}

pub(super) fn equal<'a>(
    read: Read<'_, 'a>,
    tree: &impl ResolveText,
    mut a: ValSlot<'a>,
    mut b: ValSlot<'a>,
) -> VmResult<bool> {
    #[derive(Clone, Copy)]
    struct Frame<'a> {
        a: ValSlot<'a>,
        b: ValSlot<'a>,
        fields: Fields,
        next: usize,
        len: usize,
    }
    let mut frames = [None::<Frame<'a>>; MAX_DAG_LEN];
    let mut depth = 0usize;
    let mut steps = MAX_EQUALITY_STEPS;
    loop {
        steps = steps.checked_sub(1).ok_or(VmFault::Bounds)?;
        if base(a.ty.inner) != base(b.ty.inner) {
            return Err(VmFault::Type);
        }
        let children = match (a.get()?, b.get()?) {
            (Payload::Null, Payload::Null) | (Payload::SecretNull, Payload::SecretNull) => None,
            (Payload::Null, Payload::SecretNull) if a.ty.id == a.ty.inner => None,
            (Payload::SecretNull, Payload::Null) if b.ty.id == b.ty.inner => None,
            (Payload::Bool(a), Payload::Bool(b)) if a == b => None,
            (Payload::Int(a), Payload::Int(b)) if a == b => None,
            (Payload::Uint(a), Payload::Uint(b)) if a == b => None,
            (Payload::Float(a), Payload::Float(b)) if a == b => None,
            (Payload::Asset(a), Payload::Asset(b)) if a == b => None,
            (Payload::Color(a), Payload::Color(b)) if a.premultiplied() == b.premultiplied() => {
                None
            }
            (Payload::Text(a), Payload::Text(b)) => {
                if !equal_text(read, tree, a, b)? {
                    return Ok(false);
                }
                None
            }
            (Payload::Length(a), Payload::Length(b)) => {
                let (a, b) = read.compare_lengths(a, b)?;
                if a != b {
                    return Ok(false);
                }
                None
            }
            (Payload::Size(a), Payload::Size(b)) if a == b => None,
            (Payload::Track(a), Payload::Track(b)) if a.project(read)? == b.project(read)? => None,
            (Payload::Gradient(_), Payload::Gradient(_))
                if read.gradient(a)? == read.gradient(b)? =>
            {
                None
            }
            (Payload::Enum { variant: x, .. }, Payload::Enum { variant: y, .. }) if x == y => {
                match (read.variant(a)?.1, read.variant(b)?.1) {
                    (None, None) => None,
                    (Some(x), Some(y)) => {
                        a = x;
                        b = y;
                        continue;
                    }
                    _ => return Err(VmFault::Type),
                }
            }
            (Payload::Collection(_), Payload::Collection(_)) => {
                let len = read.collection_len(a)?;
                if len != read.collection_len(b)? {
                    return Ok(false);
                }
                (len != 0).then_some((Fields::Collection, len))
            }
            (Payload::Span(x), Payload::Span(y)) => {
                if x.inline_size != y.inline_size || !equal_text(read, tree, x.text, y.text)? {
                    return Ok(false);
                }
                Some((Fields::Span, 2))
            }
            (Payload::Rich(_), Payload::Rich(_)) => {
                let len = read.rich_len(a)?;
                if len != read.rich_len(b)? {
                    return Ok(false);
                }
                (len != 0).then_some((Fields::Rich, len))
            }
            (
                Payload::SizeClamp(_) | Payload::StoredSizeClamp(_),
                Payload::SizeClamp(_) | Payload::StoredSizeClamp(_),
            ) => Some((Fields::Clamp, 3)),
            _ => return Ok(false),
        };
        if let Some((fields, len)) = children {
            *frames.get_mut(depth).ok_or(VmFault::Bounds)? = Some(Frame {
                a,
                b,
                fields,
                next: 0,
                len,
            });
            depth += 1;
        }
        loop {
            let Some(top) = depth.checked_sub(1) else {
                return Ok(true);
            };
            let frame = frames
                .get_mut(top)
                .and_then(Option::as_mut)
                .ok_or(VmFault::InvalidDag)?;
            if frame.next < frame.len {
                let index = frame.next;
                frame.next += 1;
                match (
                    read.member(frame.a, frame.fields, index)?,
                    read.member(frame.b, frame.fields, index)?,
                ) {
                    (Some(left), Some(right)) => {
                        if matches!(frame.fields, Fields::Span) && left.ty.id != right.ty.id {
                            return Ok(false);
                        }
                        (a, b) = (left, right);
                        break;
                    }
                    (None, None) => continue,
                    _ => return Ok(false),
                }
            } else {
                depth -= 1;
            }
        }
    }
}

fn equal_text(
    read: Read<'_, '_>,
    tree: &impl ResolveText,
    a: Text<'_>,
    b: Text<'_>,
) -> VmResult<bool> {
    let rom = read.scope.bundle.text_bytes();
    Ok(a.resolve(tree, rom).ok_or(VmFault::Bounds)?
        == b.resolve(tree, rom).ok_or(VmFault::Bounds)?)
}
