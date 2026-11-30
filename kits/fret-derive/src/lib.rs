#![doc = include_str!("../README.md")]

use std::collections::HashSet;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{ToTokens, format_ident, quote};
use syn::{
    Attribute, Data, DeriveInput, Error, Expr, ExprLit, Fields, GenericArgument, Ident, Lit,
    LitStr, Path, PathArguments, PathSegment, Result, Token, Type,
    ext::IdentExt,
    parse::{Parse, ParseStream},
    parse_macro_input, parse_quote,
    punctuated::Punctuated,
};

/// Implements `fret_data::UiReflect` for a named-field struct.
#[proc_macro_derive(UiReflect, attributes(ui))]
pub fn derive_ui_reflect(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn expand(input: &DeriveInput) -> Result<Tokens> {
    let Data::Struct(data) = &input.data else {
        return Err(Error::new_spanned(
            input,
            "UiReflect requires a named-field struct",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(Error::new_spanned(
            input,
            "UiReflect requires a named-field struct",
        ));
    };
    let data = data_crate(&input.attrs)?;
    let mut reflected = HashSet::new();
    let mut metadata = Vec::new();
    let mut getters = Vec::new();
    let mut setters = Vec::new();
    for field in &fields.named {
        let options = Options::parse(&field.attrs)?;
        if options.skip {
            continue;
        }
        let ident = field
            .ident
            .as_ref()
            .ok_or_else(|| Error::new_spanned(field, "UiReflect requires a named field"))?;
        let name = LitStr::new(&ident.unraw().to_string(), ident.span());
        let path = options.rename.as_ref().unwrap_or(&name);
        if path.value().trim().is_empty() || !reflected.insert(path.value()) {
            return Err(Error::new(
                path.span(),
                "reflected paths must be nonempty and unique",
            ));
        }
        let Access { kind, read, write } = field_access(&data, ident, &field.ty, path, &options)?;
        let label = options.label.as_ref().unwrap_or(&name);
        let category = optional(
            options
                .category
                .as_ref()
                .map(|lit| quote!(::core::convert::From::from(#lit))),
        );
        let read_only = options.read_only;
        let unit = optional(
            options
                .unit
                .as_ref()
                .map(|lit| quote!(::core::convert::From::from(#lit))),
        );
        let precision = optional(options.precision);
        let step = optional(options.step);
        let tooltip = optional(
            options
                .tooltip
                .as_ref()
                .map(|lit| quote!(::core::convert::From::from(#lit))),
        );
        metadata.push(quote!(#data::FieldMeta {
            path: ::core::convert::From::from(#path),
            label: ::core::convert::From::from(#label),
            category: #category,
            kind: #kind,
            read_only: #read_only,
            unit: #unit,
            precision: #precision,
            step: #step,
            tooltip: #tooltip,
        }));
        getters.push(quote!(#path => ::core::option::Option::Some(#read)));
        if !read_only {
            setters.push(write);
        }
    }

    let name = &input.ident;
    let type_name = name.unraw().to_string();
    let (params, args, constraints) = input.generics.split_for_impl();
    Ok(quote! {
        impl #params #data::UiReflect for #name #args #constraints {
            fn schema(&self) -> ::std::borrow::Cow<'static, #data::UiSchema> {
                static SCHEMA: ::std::sync::OnceLock<#data::UiSchema> = ::std::sync::OnceLock::new();
                ::std::borrow::Cow::Borrowed(SCHEMA.get_or_init(|| #data::UiSchema {
                    type_name: ::core::convert::From::from(#type_name),
                    fields: ::std::vec![#(#metadata),*],
                }))
            }

            fn get_field(&self, path: &::core::primitive::str) -> ::core::option::Option<#data::UiValue> {
                match path {
                    #(#getters,)*
                    _ => ::core::option::Option::None,
                }
            }

            fn set_field(&mut self, path: &::core::primitive::str, value: #data::UiValue) -> ::core::primitive::bool {
                match (path, value) {
                    #(#setters,)*
                    _ => false,
                }
            }
        }
    })
}

fn data_crate(attrs: &[Attribute]) -> Result<Path> {
    let mut path = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("ui")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("data_crate") {
                return Err(meta.error("expected `data_crate` on the struct"));
            }
            if path.is_some() {
                return Err(meta.error("duplicate `data_crate`"));
            }
            path = Some(meta.value()?.parse()?);
            Ok(())
        })?;
    }
    Ok(path.unwrap_or_else(|| parse_quote!(::fret_data)))
}

#[derive(Default)]
struct Options {
    rename: Option<LitStr>,
    label: Option<LitStr>,
    category: Option<LitStr>,
    min: Option<Lit>,
    max: Option<Lit>,
    drag_speed: Option<Lit>,
    unit: Option<LitStr>,
    precision: Option<u8>,
    step: Option<f64>,
    tooltip: Option<LitStr>,
    variants: Option<Punctuated<Variant, Token![,]>>,
    skip: bool,
    read_only: bool,
}

impl Options {
    fn parse(attrs: &[Attribute]) -> Result<Self> {
        let mut options = Self::default();
        let mut seen = HashSet::new();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("ui")) {
            attr.parse_nested_meta(|meta| {
                let Some(ident) = meta.path.get_ident() else {
                    return Err(meta.error("expected a field option"));
                };
                let name = ident.to_string();
                if !seen.insert(name.clone()) {
                    return Err(meta.error("duplicate field option"));
                }
                match name.as_str() {
                    "rename" => options.rename = Some(meta.value()?.parse()?),
                    "label" => options.label = Some(meta.value()?.parse()?),
                    "category" => options.category = Some(meta.value()?.parse()?),
                    "min" => options.min = Some(meta.value()?.parse()?),
                    "max" => options.max = Some(meta.value()?.parse()?),
                    "drag_speed" => options.drag_speed = Some(meta.value()?.parse()?),
                    "unit" => options.unit = Some(meta.value()?.parse()?),
                    "precision" => {
                        options.precision =
                            Some(meta.value()?.parse::<syn::LitInt>()?.base10_parse()?);
                    }
                    "step" => {
                        let step = float(&meta.value()?.parse()?)?;
                        if step <= 0.0 {
                            return Err(meta.error("expected a positive step"));
                        }
                        options.step = Some(step);
                    }
                    "tooltip" => options.tooltip = Some(meta.value()?.parse()?),
                    "variants" => {
                        let contents;
                        syn::parenthesized!(contents in meta.input);
                        options.variants =
                            Some(contents.parse_terminated(Variant::parse, Token![,])?);
                    }
                    "skip" => options.skip = true,
                    "read_only" => options.read_only = true,
                    _ => return Err(meta.error("unknown UiReflect field option")),
                }
                Ok(())
            })?;
        }
        Ok(options)
    }
}

struct Variant {
    ident: Ident,
    label: LitStr,
}

impl Parse for Variant {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let ident: Ident = input.parse()?;
        let label = if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            input.parse()?
        } else {
            LitStr::new(&ident.unraw().to_string(), ident.span())
        };
        Ok(Self { ident, label })
    }
}

struct Access {
    kind: Tokens,
    read: Tokens,
    write: Tokens,
}

enum Kind {
    Bool,
    Int,
    Float,
    Vector(Ident),
    Color,
    String,
    SmolStr,
    ArcStr,
}

fn segment(ty: &Type) -> Option<&PathSegment> {
    match ungroup_type(ty) {
        Type::Path(path) if path.qself.is_none() => path.path.segments.last(),
        _ => None,
    }
}

fn ungroup_type(mut ty: &Type) -> &Type {
    while let Type::Group(group) = ty {
        ty = &group.elem;
    }
    ty
}

fn ungroup_expr(mut expr: &Expr) -> &Expr {
    while let Expr::Group(group) = expr {
        expr = &group.expr;
    }
    expr
}

fn is_type(ty: &Type, name: &str) -> bool {
    segment(ty).is_some_and(|part| part.ident == name && part.arguments.is_none())
}

fn infer_type(ty: &Type) -> Result<Kind> {
    if let Type::Array(array) = ungroup_type(ty)
        && is_type(&array.elem, "f32")
        && let Expr::Lit(ExprLit {
            lit: Lit::Int(len), ..
        }) = ungroup_expr(&array.len)
        && let Ok(len @ 2..=4) = len.base10_parse::<usize>()
    {
        return Ok(Kind::Vector(format_ident!("Vec{len}")));
    }
    if let Some(part) = segment(ty) {
        if part.ident == "Arc"
            && let PathArguments::AngleBracketed(args) = &part.arguments
            && args.args.len() == 1
            && let Some(GenericArgument::Type(inner)) = args.args.first()
            && is_type(inner, "str")
        {
            return Ok(Kind::ArcStr);
        }
        if part.arguments.is_none() {
            let kind = match part.ident.to_string().as_str() {
                "bool" => Some(Kind::Bool),
                "i64" => Some(Kind::Int),
                "f64" => Some(Kind::Float),
                "Color" => Some(Kind::Color),
                "String" => Some(Kind::String),
                "SmolStr" => Some(Kind::SmolStr),
                _ => None,
            };
            if let Some(kind) = kind {
                return Ok(kind);
            }
        }
    }
    Err(Error::new_spanned(
        ty,
        "unsupported field type; use `#[ui(skip)]` or list unit enum variants with `#[ui(variants(...))]`",
    ))
}

fn field_access(
    data: &Path,
    field: &Ident,
    ty: &Type,
    path: &LitStr,
    options: &Options,
) -> Result<Access> {
    if let Some(variants) = &options.variants {
        if let Some(option) = options
            .min
            .as_ref()
            .or(options.max.as_ref())
            .or(options.drag_speed.as_ref())
        {
            return Err(Error::new_spanned(
                option,
                "numeric options require a numeric field",
            ));
        }
        return enum_access(data, field, ty, path, variants);
    }
    let kind = infer_type(ty)?;
    if let Some(limit) = options.min.as_ref().or(options.max.as_ref())
        && !matches!(kind, Kind::Int | Kind::Float)
    {
        return Err(Error::new_spanned(
            limit,
            "`min` and `max` require i64 or f64",
        ));
    }
    let mut speed = 0.1_f32;
    if let Some(lit) = &options.drag_speed {
        if !matches!(kind, Kind::Float | Kind::Vector(_)) {
            return Err(Error::new_spanned(
                lit,
                "`drag_speed` requires f64 or a vector",
            ));
        }
        speed = float(lit)? as f32;
        if !speed.is_finite() || speed <= 0.0 {
            return Err(Error::new_spanned(
                lit,
                "expected a positive finite f32 drag speed",
            ));
        }
    }
    let field_kind = quote!(#data::FieldKind);
    let mut guard = Tokens::new();
    let mut read = quote!(self.#field);
    let mut write = quote!(next);
    let (kind, variant) = match kind {
        Kind::Bool => (quote!(#field_kind::Bool), format_ident!("Bool")),
        Kind::Int => {
            let (min, max, range) = bounds(options, integer, None)?;
            guard = range;
            (
                quote!(#field_kind::Int { min: #min, max: #max }),
                format_ident!("I64"),
            )
        }
        Kind::Float => {
            let (min, max, range) = bounds(options, float, Some(quote!(next.is_finite())))?;
            guard = range;
            (
                quote!(#field_kind::Float { min: #min, max: #max, drag_speed: #speed }),
                format_ident!("F64"),
            )
        }
        Kind::Vector(variant) => {
            guard = quote!(if ::core::iter::Iterator::all(
                &mut ::core::iter::IntoIterator::into_iter(next),
                ::core::primitive::f32::is_finite
            ));
            (
                quote!(#field_kind::#variant { drag_speed: #speed }),
                variant,
            )
        }
        Kind::Color => {
            guard = quote!(if ::core::iter::Iterator::all(
                &mut ::core::iter::IntoIterator::into_iter(next.to_array()),
                ::core::primitive::f32::is_finite
            ));
            (quote!(#field_kind::Color), format_ident!("Color"))
        }
        Kind::String => {
            read = quote!(::core::convert::From::from(::std::string::String::as_str(&self.#field)));
            write = quote!(::core::convert::From::from(&*next));
            (quote!(#field_kind::String), format_ident!("Str"))
        }
        Kind::SmolStr => {
            read = quote!(::core::convert::From::from(::core::clone::Clone::clone(&self.#field)));
            write = quote!(::core::convert::From::from(next));
            (quote!(#field_kind::String), format_ident!("Str"))
        }
        Kind::ArcStr => {
            read = quote!(::std::sync::Arc::clone(&self.#field));
            (quote!(#field_kind::String), format_ident!("Str"))
        }
    };
    let variant = quote!(#data::UiValue::#variant);
    Ok(Access {
        kind,
        read: quote!(#variant(#read)),
        write: quote!((#path, #variant(next)) #guard => { self.#field = #write; true }),
    })
}

fn enum_access(
    data: &Path,
    field: &Ident,
    ty: &Type,
    path: &LitStr,
    variants: &Punctuated<Variant, Token![,]>,
) -> Result<Access> {
    if variants.is_empty() {
        return Err(Error::new_spanned(
            ty,
            "expected at least one unit enum variant",
        ));
    }
    let mut names = HashSet::new();
    let mut labels = HashSet::new();
    for variant in variants {
        if !names.insert(variant.ident.unraw())
            || variant.label.value().trim().is_empty()
            || !labels.insert(variant.label.value())
        {
            return Err(Error::new(
                variant.label.span(),
                "enum variants and labels must be nonempty and unique",
            ));
        }
    }
    let names = variants
        .iter()
        .map(|variant| &variant.ident)
        .collect::<Vec<_>>();
    let labels = variants
        .iter()
        .map(|variant| &variant.label)
        .collect::<Vec<_>>();
    Ok(Access {
        kind: quote!(#data::FieldKind::Enum(::std::vec![#(::core::convert::From::from(#labels)),*])),
        read: quote!(#data::UiValue::Str(::core::convert::From::from(match &self.#field {
            #(<#ty>::#names => #labels,)*
        }))),
        write: quote!((#path, #data::UiValue::Str(next)) => {
            self.#field = match &*next { #(#labels => <#ty>::#names,)* _ => return false };
            true
        }),
    })
}

fn optional(value: Option<impl ToTokens>) -> Tokens {
    match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    }
}

fn integer(lit: &Lit) -> Result<i64> {
    match lit {
        Lit::Int(number) => number.base10_parse(),
        _ => Err(Error::new_spanned(lit, "expected an i64 literal")),
    }
}

fn float(lit: &Lit) -> Result<f64> {
    let value: f64 = match lit {
        Lit::Int(number) => number.base10_parse()?,
        Lit::Float(number) => number.base10_parse()?,
        _ => return Err(Error::new_spanned(lit, "expected a number literal")),
    };
    if !value.is_finite() {
        return Err(Error::new_spanned(lit, "expected a finite number"));
    }
    Ok(value)
}

fn bounds<T: Copy + PartialOrd + ToTokens>(
    options: &Options,
    parse: fn(&Lit) -> Result<T>,
    check: Option<Tokens>,
) -> Result<(Tokens, Tokens, Tokens)> {
    let min = options.min.as_ref().map(parse).transpose()?;
    let max = options.max.as_ref().map(parse).transpose()?;
    if min.zip(max).is_some_and(|(min, max)| min > max) {
        return Err(Error::new(
            options.max.as_ref().map_or(Span::call_site(), Lit::span),
            "`max` must be at least `min`",
        ));
    }
    let range = match (min, max) {
        (Some(min), Some(max)) => Some(quote!((#min..=#max).contains(&next))),
        (Some(min), None) => Some(quote!((#min..).contains(&next))),
        (None, Some(max)) => Some(quote!((..=#max).contains(&next))),
        (None, None) => None,
    };
    let conditions = [check, range];
    let guard = conditions
        .into_iter()
        .flatten()
        .reduce(|left, right| quote!(#left && #right))
        .map_or_else(Tokens::new, |condition| quote!(if #condition));
    Ok((optional(min), optional(max), guard))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_field_declarations() {
        let cases = [
            (
                parse_quote!(
                    struct Example(bool);
                ),
                "UiReflect requires a named-field struct",
            ),
            (
                parse_quote!(
                    struct Example {
                        field: Vec<i64>,
                    }
                ),
                "unsupported field type; use `#[ui(skip)]` or list unit enum variants with `#[ui(variants(...))]`",
            ),
            (
                parse_quote!(
                    struct Example {
                        field: bool,
                        #[ui(rename = "field")]
                        other: bool,
                    }
                ),
                "reflected paths must be nonempty and unique",
            ),
            (
                parse_quote!(
                    struct Example {
                        #[ui(read_only, read_only)]
                        field: bool,
                    }
                ),
                "duplicate field option",
            ),
            (
                parse_quote!(
                    struct Example {
                        #[ui(min = 3, max = -2)]
                        field: i64,
                    }
                ),
                "`max` must be at least `min`",
            ),
            (
                parse_quote!(
                    struct Example {
                        #[ui(min = 0)]
                        field: bool,
                    }
                ),
                "`min` and `max` require i64 or f64",
            ),
            (
                parse_quote!(
                    struct Example {
                        #[ui(drag_speed = 0)]
                        field: f64,
                    }
                ),
                "expected a positive finite f32 drag speed",
            ),
            (
                parse_quote!(
                    struct Example {
                        #[ui(variants(A = "same", B = "same"))]
                        field: Mode,
                    }
                ),
                "enum variants and labels must be nonempty and unique",
            ),
            (
                parse_quote!(
                    struct Example {
                        #[ui(variants())]
                        field: Mode,
                    }
                ),
                "expected at least one unit enum variant",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(expand(&input).unwrap_err().to_string(), expected);
        }
    }
}
