use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::{
    Error, Expr, GenericArgument, Ident, Lit, Path, PathArguments, Result, Type, TypeArray,
    TypePath, spanned::Spanned,
};

use crate::options::{Bounds, Options, Variant, float, integer, optional, validate_variants};

pub(crate) enum Shape<'a> {
    Leaf {
        ty: &'a Type,
        leaf: Leaf,
    },
    Enum {
        ty: Tokens,
        variants: Vec<Variant>,
        non_exhaustive: bool,
    },
    Optional {
        ty: &'a Type,
        inner: Box<Self>,
    },
    List {
        ty: &'a Type,
        inner: Box<Self>,
    },
    Map {
        ty: &'a Type,
        map: Map,
        key: Key<'a>,
        value: Box<Self>,
    },
    Record(&'a Type),
}

pub(crate) enum Leaf {
    Bool,
    Int(Ident, Bounds<i64>),
    UInt(Ident, Bounds<u64>),
    Float {
        narrow: bool,
        bounds: Bounds<f64>,
        speed: f32,
    },
    Vector {
        len: Option<usize>,
        speed: f32,
    },
    Color,
    Text(Text),
}

#[derive(Clone, Copy)]
pub(crate) enum Text {
    String,
    Arc,
    Smol,
}

#[derive(Clone, Copy)]
pub(crate) enum Map {
    Hash,
    Tree,
}

impl Map {
    pub(crate) fn path(self) -> Tokens {
        match self {
            Self::Hash => quote!(::std::collections::HashMap),
            Self::Tree => quote!(::std::collections::BTreeMap),
        }
    }
}

pub(crate) struct Key<'a> {
    ty: &'a Type,
    kind: KeyKind,
}

enum KeyKind {
    Text,
    Bool,
    Int,
}

impl Key<'_> {
    fn infer(ty: &Type) -> Result<Key<'_>> {
        let kind = if text(ty).is_some() {
            KeyKind::Text
        } else {
            match primitive(ty).as_deref() {
                Some("bool") => KeyKind::Bool,
                Some(name) if integer_limits(name).is_some() => KeyKind::Int,
                _ => {
                    return Err(Error::new_spanned(
                        ty,
                        "map keys must be strings, bools, or Rust integers",
                    ));
                }
            }
        };
        Ok(Key { ty, kind })
    }

    fn metadata(&self, data: &Path) -> Tokens {
        match self.kind {
            KeyKind::Text => quote!(#data::FieldKind::String),
            KeyKind::Bool => quote!(#data::FieldKind::Bool),
            KeyKind::Int => quote!(#data::FieldKind::Int {
                min: ::core::option::Option::None,
                max: ::core::option::Option::None,
            }),
        }
    }

    pub(crate) fn encode(&self) -> Tokens {
        match self.kind {
            KeyKind::Text => quote!(::core::convert::From::from(&**key)),
            _ => quote!(::core::convert::From::from(
                ::std::string::ToString::to_string(key)
            )),
        }
    }

    fn decode(&self) -> Tokens {
        let ty = self.ty;
        match self.kind {
            KeyKind::Text => {
                quote!(<#ty as ::core::convert::From<&::core::primitive::str>>::from(&**key))
            }
            _ => self.parse(quote!(&**key)),
        }
    }

    fn parse(&self, text: Tokens) -> Tokens {
        let ty = self.ty;
        let canonical = matches!(self.kind, KeyKind::Int).then(|| {
            quote! {
                if ::core::primitive::str::starts_with(literal, '+')
                    || (::core::primitive::str::starts_with(literal, '0') && literal != "0")
                    || ::core::primitive::str::starts_with(literal, "-0")
                {
                    return ::core::option::Option::None;
                }
            }
        });
        quote!({
            let literal: &::core::primitive::str = #text;
            #canonical
            ::core::result::Result::ok(<#ty as ::core::str::FromStr>::from_str(literal))?
        })
    }

    pub(crate) fn lookup(&self, collection: Tokens, mutable: bool) -> Tokens {
        let access = if mutable {
            quote!(#collection::get_mut)
        } else {
            quote!(#collection::get)
        };
        match self.kind {
            KeyKind::Text => quote!(#access(subject, &*key)?),
            _ => {
                let decode = self.parse(quote!(&key));
                quote!({
                    let key = #decode;
                    #access(subject, &key)?
                })
            }
        }
    }
}

impl<'a> Shape<'a> {
    pub(crate) fn infer(ty: &'a Type, opts: &Options) -> Result<Self> {
        if opts.non_exhaustive && opts.variants.is_none() {
            return Err(Error::new_spanned(
                ty,
                "`non_exhaustive` requires `variants(...)`",
            ));
        }
        Self::infer_inner(ty, opts)
    }

    fn infer_inner(ty: &'a Type, opts: &Options) -> Result<Self> {
        let ty = ungroup_type(ty);
        if let Some(args) = arguments(ty, "Option", &["core", "option"], &["std", "option"]) {
            let [inner] = args.as_slice() else {
                return Err(Error::new_spanned(ty, "expected Option<T>"));
            };
            return Ok(Self::Optional {
                ty: inner,
                inner: Box::new(Self::infer_inner(inner, opts)?),
            });
        }
        if let Some(args) = arguments(ty, "Vec", &["alloc", "vec"], &["std", "vec"]) {
            let [inner] = args.as_slice() else {
                return Err(Error::new_spanned(ty, "expected Vec<T>"));
            };
            return Ok(Self::List {
                ty,
                inner: Box::new(Self::infer_inner(inner, opts)?),
            });
        }
        for (name, map) in [("HashMap", Map::Hash), ("BTreeMap", Map::Tree)] {
            if let Some(args) =
                arguments(ty, name, &["std", "collections"], &["std", "collections"])
            {
                let (key, value) = match (map, args.as_slice()) {
                    (_, [key, value]) | (Map::Hash, [key, value, _]) => (key, value),
                    _ => {
                        return Err(Error::new_spanned(
                            ty,
                            "expected a map with a key and value type",
                        ));
                    }
                };
                return Ok(Self::Map {
                    ty,
                    map,
                    key: Key::infer(key)?,
                    value: Box::new(Self::infer_inner(value, opts)?),
                });
            }
        }
        if let Some(variants) = &opts.variants {
            validate_numeric_options(opts, false, false)?;
            validate_variants(variants, ty.span())?;
            return Ok(Self::Enum {
                ty: quote!(#ty),
                variants: variants.clone(),
                non_exhaustive: opts.non_exhaustive,
            });
        }
        let primitive = primitive(ty);
        let leaf = match primitive.as_deref() {
            Some("bool") => Some(Leaf::Bool),
            Some(name @ ("u64" | "usize")) => {
                let bounds = Bounds::parse(opts, |lit| match lit {
                    Lit::Int(number) => number.base10_parse(),
                    _ => Err(Error::new_spanned(
                        lit,
                        "expected an unsigned integer literal",
                    )),
                })?;
                Some(Leaf::UInt(format_ident!("{name}"), bounds))
            }
            Some(name) if integer_limits(name).is_some() => {
                let (least, most) = integer_limits(name).expect("integer type");
                let bounds = Bounds::parse(opts, |lit| {
                    let bound = integer(lit)?;
                    if !(least..=most).contains(&bound) {
                        return Err(Error::new_spanned(
                            lit,
                            "integer bound is outside the field and I64 ranges",
                        ));
                    }
                    Ok(bound)
                })?;
                Some(Leaf::Int(format_ident!("{name}"), bounds))
            }
            Some("f32" | "f64") => {
                let narrow = primitive.as_deref() == Some("f32");
                let bounds = Bounds::parse(opts, |lit| {
                    let bound = float(lit)?;
                    if !narrow {
                        return Ok(bound);
                    }
                    let bound = bound as f32;
                    if !bound.is_finite() {
                        return Err(Error::new_spanned(
                            lit,
                            "float bound is outside the finite f32 range",
                        ));
                    }
                    Ok(f64::from(bound))
                })?;
                Some(Leaf::Float {
                    narrow,
                    bounds,
                    speed: speed(opts)?,
                })
            }
            _ => match ty {
                Type::Array(array) => Some(Leaf::Vector {
                    len: vector_length(array)?,
                    speed: speed(opts)?,
                }),
                _ if plain(ty, "Color", &["fret_render"], &["fret_render", "types"]) => {
                    Some(Leaf::Color)
                }
                _ => text(ty).map(Leaf::Text),
            },
        };
        let Some(leaf) = leaf else {
            validate_numeric_options(opts, false, false)?;
            if matches!(ty, Type::Path(_)) {
                return Ok(Self::Record(ty));
            }
            return Err(Error::new_spanned(
                ty,
                "unsupported field type; use `#[ui(skip)]`",
            ));
        };
        validate_numeric_options(
            opts,
            matches!(leaf, Leaf::Int(..) | Leaf::UInt(..) | Leaf::Float { .. }),
            matches!(leaf, Leaf::Float { .. } | Leaf::Vector { .. }),
        )?;
        Ok(Self::Leaf { ty, leaf })
    }

    pub(crate) fn fixed_schema(&self) -> bool {
        match self {
            Self::Record(_)
            | Self::Leaf {
                leaf: Leaf::Vector { len: None, .. },
                ..
            } => false,
            Self::Optional { inner, .. } | Self::List { inner, .. } => inner.fixed_schema(),
            Self::Map { value, .. } => value.fixed_schema(),
            _ => true,
        }
    }

    pub(crate) fn metadata(&self, data: &Path) -> Tokens {
        let kind = quote!(#data::FieldKind);
        match self {
            Self::Leaf { ty, leaf } => leaf.metadata(data, ty),
            Self::Enum { variants, .. } => {
                let labels = variants.iter().map(|variant| &variant.label);
                quote!(#kind::Enum(::std::vec![#(::core::convert::From::from(#labels)),*]))
            }
            Self::Optional { inner, .. } => {
                let inner = inner.metadata(data);
                quote!(#kind::Optional(::std::boxed::Box::new(#inner)))
            }
            Self::List { inner, .. } => {
                let inner = inner.metadata(data);
                quote!(#kind::List(::std::boxed::Box::new(#inner)))
            }
            Self::Map { key, value, .. } => {
                let key = key.metadata(data);
                let value = value.metadata(data);
                quote!(#kind::Map { key: ::std::boxed::Box::new(#key), value: ::std::boxed::Box::new(#value) })
            }
            Self::Record(ty) => {
                quote!(#kind::Record(::std::borrow::Cow::into_owned(<#ty>::__fret_ui_schema())))
            }
        }
    }

    pub(crate) fn encode(&self, data: &Path) -> Tokens {
        let value = quote!(#data::UiValue);
        match self {
            Self::Leaf { leaf, .. } => leaf.encode(data),
            Self::Enum {
                ty,
                variants,
                non_exhaustive,
            } => {
                let names = variants.iter().map(|variant| &variant.ident);
                let labels = variants.iter().map(|variant| &variant.label);
                let fallback =
                    non_exhaustive.then(|| quote!(_ => return ::core::option::Option::None,));
                quote!(::core::option::Option::Some(::core::convert::From::from(match subject {
                    #(<#ty>::#names => #labels,)*
                    #fallback
                })))
            }
            Self::Optional { inner, .. } => {
                let encode = inner.encode(data);
                quote!(match ::core::option::Option::as_ref(subject) {
                    ::core::option::Option::Some(subject) => #encode,
                    ::core::option::Option::None => ::core::option::Option::Some(#value::Null),
                })
            }
            Self::List { inner, .. } => {
                let encode = inner.encode(data);
                quote!({
                    let entries = ::core::iter::Iterator::collect::<::core::option::Option<::std::vec::Vec<#value>>>(
                        ::core::iter::Iterator::map(::core::iter::IntoIterator::into_iter(subject), |subject| #encode)
                    )?;
                    ::core::option::Option::Some(::core::convert::From::from(entries))
                })
            }
            Self::Map {
                key, value: inner, ..
            } => {
                let encode_key = key.encode();
                let encode = inner.encode(data);
                quote!({
                    let mut object = ::std::collections::BTreeMap::new();
                    for (key, subject) in subject {
                        let entry = { #encode }?;
                        let _ = ::std::collections::BTreeMap::insert(&mut object, #encode_key, entry);
                    }
                    ::core::option::Option::Some(::core::convert::From::from(object))
                })
            }
            Self::Record(ty) => quote!(<#ty>::__fret_ui_snapshot(subject)),
        }
    }

    pub(crate) fn decode(&self, data: &Path) -> Tokens {
        let value = quote!(#data::UiValue);
        match self {
            Self::Leaf { ty, leaf } => leaf.decode(data, ty),
            Self::Enum { ty, variants, .. } => {
                let names = variants.iter().map(|variant| &variant.ident);
                let labels = variants.iter().map(|variant| &variant.label);
                quote!(::core::option::Option::Some(match #value::as_str(incoming)? {
                    #(#labels => <#ty>::#names,)*
                    _ => return ::core::option::Option::None,
                }))
            }
            Self::Optional { inner, .. } => {
                let decode = inner.decode(data);
                quote!(::core::option::Option::Some(match incoming {
                    #value::Null => ::core::option::Option::None,
                    incoming => ::core::option::Option::Some({ #decode }?),
                }))
            }
            Self::List { ty, inner } => {
                let decode = inner.decode(data);
                quote!(::core::iter::Iterator::collect::<::core::option::Option<#ty>>(
                    ::core::iter::Iterator::map(::core::iter::IntoIterator::into_iter(#value::as_list(incoming)?), |incoming| #decode)
                ))
            }
            Self::Map {
                ty,
                map,
                key,
                value: inner,
            } => {
                let collection = map.path();
                let decode_key = key.decode();
                let decode = inner.decode(data);
                quote!({
                    let mut entries: #ty = ::core::default::Default::default();
                    for (key, incoming) in #value::as_object(incoming)? {
                        let key = #decode_key;
                        let entry = { #decode }?;
                        if ::core::option::Option::is_some(&#collection::insert(&mut entries, key, entry)) {
                            return ::core::option::Option::None;
                        }
                    }
                    ::core::option::Option::Some(entries)
                })
            }
            Self::Record(ty) => quote!(<#ty>::__fret_ui_restore(incoming)),
        }
    }
}

impl Leaf {
    fn metadata(&self, data: &Path, ty: &Type) -> Tokens {
        let kind = quote!(#data::FieldKind);
        match self {
            Self::Bool => quote!(#kind::Bool),
            Self::UInt(native, bounds) => {
                let native = quote!(::core::primitive::#native);
                let min = optional(bounds.min);
                let max = optional(bounds.max);
                let check = bounds.min.into_iter().chain(bounds.max).map(|bound| quote! {
                    ::core::assert!(((#bound) as #native) as ::core::primitive::u64 == #bound, "integer bound is outside the target field range");
                });
                quote!({ const { #(#check)* } #kind::UInt { min: #min, max: #max } })
            }
            Self::Int(native, bounds) => {
                let native = quote!(::core::primitive::#native);
                let min = optional(bounds.min);
                let max = optional(bounds.max);
                let check = bounds.min.into_iter().chain(bounds.max).map(|bound| quote! {
                    ::core::assert!(((#bound) as #native) as ::core::primitive::i64 == #bound, "integer bound is outside the target field range");
                });
                quote!({
                    const { #(#check)* }
                    #kind::Int { min: #min, max: #max }
                })
            }
            Self::Float { bounds, speed, .. } => {
                let min = optional(bounds.min);
                let max = optional(bounds.max);
                quote!(#kind::Float { min: #min, max: #max, drag_speed: #speed })
            }
            Self::Vector {
                len: Some(len),
                speed,
            } => {
                let variant = format_ident!("Vec{len}");
                quote!(#kind::#variant { drag_speed: #speed })
            }
            Self::Vector { len: None, speed } => quote!({
                match const {
                    let len = ::core::mem::size_of::<#ty>() / ::core::mem::size_of::<::core::primitive::f32>();
                    ::core::assert!(::core::matches!(len, 2..=4), "UiReflect vectors require two to four f32 elements");
                    len
                } {
                    2 => #kind::Vec2 { drag_speed: #speed },
                    3 => #kind::Vec3 { drag_speed: #speed },
                    _ => #kind::Vec4 { drag_speed: #speed },
                }
            }),
            Self::Color => quote!(#kind::Color),
            Self::Text(_) => quote!(#kind::String),
        }
    }

    fn encode(&self, data: &Path) -> Tokens {
        let value = quote!(#data::UiValue);
        let body = match self {
            Self::Bool => quote!(#value::Bool(*subject)),
            Self::UInt(native, ..) => {
                quote!(#value::U64(::core::result::Result::ok(
                <::core::primitive::u64 as ::core::convert::TryFrom<::core::primitive::#native>>::try_from(*subject)
            )?))
            }
            Self::Int(native, ..) => quote!(#value::I64(::core::result::Result::ok(
                <::core::primitive::i64 as ::core::convert::TryFrom<::core::primitive::#native>>::try_from(*subject)
            )?)),
            Self::Float { narrow: true, .. } => {
                quote!(#value::F64(<::core::primitive::f64 as ::core::convert::From<::core::primitive::f32>>::from(*subject)))
            }
            Self::Float { narrow: false, .. } => quote!(#value::F64(*subject)),
            Self::Vector { len: Some(len), .. } => {
                let variant = format_ident!("Vec{len}");
                quote!(#value::#variant(*subject))
            }
            Self::Vector { len: None, .. } => quote!(match subject as &[::core::primitive::f32] {
                &[first, second] => #value::Vec2([first, second]),
                &[first, second, third] => #value::Vec3([first, second, third]),
                &[first, second, third, fourth] => #value::Vec4([first, second, third, fourth]),
                _ => return ::core::option::Option::None,
            }),
            Self::Color => quote!(#value::Color(*subject)),
            Self::Text(Text::String) => {
                quote!(::core::convert::From::from(::std::string::String::as_str(
                    subject
                )))
            }
            Self::Text(Text::Smol) => quote!(::core::convert::From::from(
                ::core::clone::Clone::clone(subject)
            )),
            Self::Text(Text::Arc) => quote!(#value::Str(::std::sync::Arc::clone(subject))),
        };
        quote!(::core::option::Option::Some(#body))
    }

    fn decode(&self, data: &Path, ty: &Type) -> Tokens {
        let value = quote!(#data::UiValue);
        match self {
            Self::Bool => quote!(#value::as_bool(incoming)),
            Self::UInt(native, bounds) => {
                let check = bounds.check();
                quote!({
                    let next = #value::as_u64(incoming)?;
                    #check
                    ::core::result::Result::ok(<::core::primitive::#native as ::core::convert::TryFrom<::core::primitive::u64>>::try_from(next))
                })
            }
            Self::Int(native, bounds) => {
                let check = bounds.check();
                quote!({
                    let next = #value::as_i64(incoming)?;
                    #check
                    ::core::result::Result::ok(<::core::primitive::#native as ::core::convert::TryFrom<::core::primitive::i64>>::try_from(next))
                })
            }
            Self::Float { narrow, bounds, .. } => {
                let check = bounds.check();
                let conversion = if *narrow {
                    quote!(let stored = next as ::core::primitive::f32;
                        let next = <::core::primitive::f64 as ::core::convert::From<::core::primitive::f32>>::from(stored);)
                } else {
                    quote!(let stored = next;)
                };
                quote!({
                    let next = #value::as_f64(incoming)?;
                    #conversion
                    if !::core::primitive::f64::is_finite(next) {
                        return ::core::option::Option::None;
                    }
                    #check
                    ::core::option::Option::Some(stored)
                })
            }
            Self::Vector { len, .. } => {
                let read = if let Some(len) = len {
                    let method = format_ident!("as_vec{len}");
                    quote!(#value::#method(incoming)?)
                } else {
                    quote!(::core::result::Result::ok(<#ty as ::core::convert::TryFrom<&[::core::primitive::f32]>>::try_from(match incoming {
                        #value::Vec2(next) => next as &[::core::primitive::f32],
                        #value::Vec3(next) => next as &[::core::primitive::f32],
                        #value::Vec4(next) => next as &[::core::primitive::f32],
                        _ => return ::core::option::Option::None,
                    }))?)
                };
                quote!({
                    let next = #read;
                    ::core::primitive::bool::then_some(::core::iter::Iterator::all(
                        &mut ::core::iter::IntoIterator::into_iter(next), ::core::primitive::f32::is_finite,
                    ), next)
                })
            }
            Self::Color => quote!({
                let next = #value::as_color(incoming)?;
                let channels = <#ty>::to_array(next);
                ::core::primitive::bool::then_some(
                    ::core::ops::RangeInclusive::contains(&(0.0..=1.0), &channels[3])
                        && ::core::iter::Iterator::all(&mut ::core::iter::IntoIterator::into_iter(channels), ::core::primitive::f32::is_finite),
                    next,
                )
            }),
            Self::Text(Text::String | Text::Smol) => quote!(::core::option::Option::Some(
                <#ty as ::core::convert::From<&::core::primitive::str>>::from(#value::as_str(incoming)?)
            )),
            Self::Text(Text::Arc) => quote!(match incoming {
                #value::Str(next) => ::core::option::Option::Some(::std::sync::Arc::clone(next)),
                _ => ::core::option::Option::None,
            }),
        }
    }
}

fn validate_numeric_options(opts: &Options, bounded: bool, draggable: bool) -> Result<()> {
    if let Some(limit) = opts.min.as_ref().or(opts.max.as_ref()).filter(|_| !bounded) {
        return Err(Error::new_spanned(
            limit,
            "`min` and `max` require an integer or float",
        ));
    }
    if let Some(speed) = opts.drag_speed.as_ref().filter(|_| !draggable) {
        return Err(Error::new_spanned(
            speed,
            "`drag_speed` requires a float or vector",
        ));
    }
    Ok(())
}

fn speed(opts: &Options) -> Result<f32> {
    let Some(lit) = opts.drag_speed.as_ref() else {
        return Ok(0.1);
    };
    let speed = float(lit)? as f32;
    if !speed.is_finite() || speed <= 0.0 {
        return Err(Error::new_spanned(
            lit,
            "expected a positive finite f32 drag speed",
        ));
    }
    Ok(speed)
}

fn integer_limits(name: &str) -> Option<(i64, i64)> {
    Some(match name {
        "i8" => (i64::from(i8::MIN), i64::from(i8::MAX)),
        "i16" => (i64::from(i16::MIN), i64::from(i16::MAX)),
        "i32" => (i64::from(i32::MIN), i64::from(i32::MAX)),
        "i64" | "i128" | "isize" => (i64::MIN, i64::MAX),
        "u8" => (0, i64::from(u8::MAX)),
        "u16" => (0, i64::from(u16::MAX)),
        "u32" => (0, i64::from(u32::MAX)),
        "u64" | "u128" | "usize" => (0, i64::MAX),
        _ => return None,
    })
}

fn ungroup_type(mut ty: &Type) -> &Type {
    loop {
        ty = match ty {
            Type::Group(group) => &group.elem,
            Type::Paren(paren) => &paren.elem,
            _ => return ty,
        };
    }
}

fn vector_length(array: &TypeArray) -> Result<Option<usize>> {
    if primitive(&array.elem).as_deref() != Some("f32") {
        return Err(Error::new_spanned(
            array,
            "UiReflect vectors require two to four f32 elements",
        ));
    }
    let mut len = &array.len;
    loop {
        match len {
            Expr::Group(group) => len = &group.expr,
            Expr::Paren(paren) => len = &paren.expr,
            Expr::Lit(literal) if let Lit::Int(literal) = &literal.lit => {
                let len = literal.base10_parse::<usize>()?;
                if (2..=4).contains(&len) {
                    return Ok(Some(len));
                }
                return Err(Error::new_spanned(
                    literal,
                    "UiReflect vectors require two to four f32 elements",
                ));
            }
            _ => return Ok(None),
        }
    }
}

fn primitive(ty: &Type) -> Option<String> {
    let Type::Path(TypePath {
        qself: None, path, ..
    }) = ungroup_type(ty)
    else {
        return None;
    };
    let name = path.segments.last()?.ident.to_string();
    plain(ty, &name, &["core", "primitive"], &["std", "primitive"]).then_some(name)
}

fn qualified<'a>(
    ty: &'a Type,
    leaf: &str,
    first: &[&str],
    second: &[&str],
) -> Option<&'a PathArguments> {
    let Type::Path(TypePath {
        qself: None, path, ..
    }) = ungroup_type(ty)
    else {
        return None;
    };
    let last = path.segments.last()?;
    if last.ident != leaf {
        return None;
    }
    let matches = |qualifier: &[&str]| {
        path.segments.len() == qualifier.len() + 1
            && path
                .segments
                .iter()
                .zip(qualifier)
                .all(|(segment, name)| segment.ident == *name && segment.arguments.is_none())
    };
    ((path.segments.len() == 1 && path.leading_colon.is_none())
        || matches(first)
        || matches(second))
    .then_some(&last.arguments)
}

fn plain(ty: &Type, leaf: &str, first: &[&str], second: &[&str]) -> bool {
    qualified(ty, leaf, first, second).is_some_and(PathArguments::is_none)
}

fn arguments<'a>(
    ty: &'a Type,
    leaf: &str,
    first: &[&str],
    second: &[&str],
) -> Option<Vec<&'a Type>> {
    let PathArguments::AngleBracketed(args) = qualified(ty, leaf, first, second)? else {
        return None;
    };
    args.args
        .iter()
        .map(|arg| match arg {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .collect()
}

fn text(ty: &Type) -> Option<Text> {
    if plain(ty, "String", &["alloc", "string"], &["std", "string"]) {
        Some(Text::String)
    } else if plain(ty, "SmolStr", &["smol_str"], &["fret_data", "reflect"]) {
        Some(Text::Smol)
    } else if let Some(args) = arguments(ty, "Arc", &["alloc", "sync"], &["std", "sync"])
        && let [inner] = args.as_slice()
        && primitive(inner).as_deref() == Some("str")
    {
        Some(Text::Arc)
    } else {
        None
    }
}
