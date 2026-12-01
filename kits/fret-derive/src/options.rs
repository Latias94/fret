use std::collections::HashSet;

use proc_macro2::{Span, TokenStream as Tokens};
use quote::{ToTokens, quote};
use syn::{
    Attribute, Error, Ident, Lit, LitStr, Path, Result, Token,
    ext::IdentExt,
    parse::{Parse, ParseStream},
    parse_quote,
};

pub(crate) fn data_crate(attrs: &[Attribute]) -> Result<Path> {
    let mut path = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("ui")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("data_crate") {
                return Err(meta.error("expected `data_crate` on the model"));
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
pub(crate) struct Options {
    pub(crate) rename: Option<LitStr>,
    pub(crate) label: Option<LitStr>,
    pub(crate) category: Option<LitStr>,
    pub(crate) min: Option<Lit>,
    pub(crate) max: Option<Lit>,
    pub(crate) drag_speed: Option<Lit>,
    pub(crate) unit: Option<LitStr>,
    pub(crate) precision: Option<u8>,
    pub(crate) step: Option<f64>,
    pub(crate) tooltip: Option<LitStr>,
    pub(crate) variants: Option<Vec<Variant>>,
    pub(crate) non_exhaustive: bool,
    pub(crate) skip: bool,
    pub(crate) read_only: bool,
}

impl Options {
    pub(crate) fn parse(attrs: &[Attribute]) -> Result<Self> {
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
                            Some(meta.value()?.parse::<syn::LitInt>()?.base10_parse()?)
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
                        options.variants = Some(
                            contents
                                .parse_terminated(Variant::parse, Token![,])?
                                .into_iter()
                                .collect(),
                        );
                    }
                    "non_exhaustive" => options.non_exhaustive = true,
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

#[derive(Clone)]
pub(crate) struct Variant {
    pub(crate) ident: Ident,
    pub(crate) label: LitStr,
}

impl Variant {
    pub(crate) fn from_enum(variant: &syn::Variant) -> Result<Self> {
        let mut label = None;
        for attr in variant
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("ui"))
        {
            attr.parse_nested_meta(|meta| {
                if !meta.path.is_ident("label") || label.is_some() {
                    return Err(meta.error("expected one `label` on the enum variant"));
                }
                label = Some(meta.value()?.parse()?);
                Ok(())
            })?;
        }
        let ident = variant.ident.clone();
        Ok(Self {
            label: label.unwrap_or_else(|| variant_name(&ident)),
            ident,
        })
    }
}

impl Parse for Variant {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let ident: Ident = input.parse()?;
        let label = if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            input.parse()?
        } else {
            variant_name(&ident)
        };
        Ok(Self { ident, label })
    }
}

fn variant_name(ident: &Ident) -> LitStr {
    LitStr::new(&ident.unraw().to_string(), ident.span())
}

pub(crate) fn validate_variants(variants: &[Variant], span: Span) -> Result<()> {
    if variants.is_empty() {
        return Err(Error::new(span, "expected at least one unit enum variant"));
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
    Ok(())
}

pub(crate) fn optional(value: Option<impl ToTokens>) -> Tokens {
    match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    }
}

pub(crate) fn integer(lit: &Lit) -> Result<i64> {
    match lit {
        Lit::Int(number) => number.base10_parse(),
        _ => Err(Error::new_spanned(lit, "expected an i64 literal")),
    }
}

pub(crate) fn float(lit: &Lit) -> Result<f64> {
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

pub(crate) struct Bounds<T> {
    pub(crate) min: Option<T>,
    pub(crate) max: Option<T>,
}

impl<T: Copy + PartialOrd + ToTokens> Bounds<T> {
    pub(crate) fn parse(opts: &Options, parse: impl Fn(&Lit) -> Result<T>) -> Result<Self> {
        let min = opts.min.as_ref().map(&parse).transpose()?;
        let max = opts.max.as_ref().map(parse).transpose()?;
        if min.zip(max).is_some_and(|(min, max)| min > max) {
            return Err(Error::new(
                opts.max.as_ref().map_or(Span::call_site(), Lit::span),
                "`max` must be at least `min`",
            ));
        }
        Ok(Self { min, max })
    }

    pub(crate) fn check(&self) -> Tokens {
        let condition = match (self.min, self.max) {
            (Some(min), Some(max)) => {
                quote!(!::core::ops::RangeInclusive::contains(&(#min..=#max), &next))
            }
            (Some(min), None) => quote!(next < #min),
            (None, Some(max)) => quote!(next > #max),
            (None, None) => return Tokens::new(),
        };
        quote!(if #condition { return ::core::option::Option::None; })
    }
}
