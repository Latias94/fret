#![doc = include_str!("../README.md")]

extern crate proc_macro;

mod options;
mod route;
mod shape;
mod view_model;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::quote;
use syn::{Data, DeriveInput, Error, Fields, Index, LitStr, Member, Path, Result, ext::IdentExt};

use options::{Options, Variant, data_crate, optional, validate_variants};
use route::Operation;
use shape::Shape;

/// Implements `fret_data::UiReflect` for a struct or unit enum.
#[proc_macro_derive(UiReflect, attributes(ui))]
pub fn derive_ui_reflect(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);
    expand(&input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

/// Generates a typed host-to-store binder and authored extern declarations for a view model.
#[proc_macro_derive(UiViewModel, attributes(view_model))]
pub fn derive_ui_view_model(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);
    view_model::expand(&input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

struct Field<'a> {
    member: Option<Member>,
    name: LitStr,
    options: Options,
    shape: Shape<'a>,
}

impl Field<'_> {
    fn path(&self) -> &LitStr {
        self.options.rename.as_ref().unwrap_or(&self.name)
    }

    fn metadata(&self, data: &Path) -> Tokens {
        let path = self.path();
        let label = self.options.label.as_ref().unwrap_or(&self.name);
        let category = string_option(self.options.category.as_ref());
        let unit = string_option(self.options.unit.as_ref());
        let tooltip = string_option(self.options.tooltip.as_ref());
        let precision = optional(self.options.precision);
        let step = optional(self.options.step);
        let read_only = self.options.read_only;
        let kind = self.shape.metadata(data);
        quote!(#data::FieldMeta {
            path: ::core::convert::From::from(#path),
            label: ::core::convert::From::from(#label),
            category: #category,
            kind: #kind,
            read_only: #read_only,
            unit: #unit,
            precision: #precision,
            step: #step,
            tooltip: #tooltip,
        })
    }

    fn access(&self, mutable: bool) -> Tokens {
        if let Some(member) = &self.member {
            if mutable {
                quote!(&mut self.#member)
            } else {
                quote!(&self.#member)
            }
        } else {
            quote!(self)
        }
    }
}

fn expand(input: &DeriveInput) -> Result<Tokens> {
    let data = data_crate(&input.attrs)?;
    let mut fields = Vec::new();
    let complete = match &input.data {
        Data::Struct(model) => {
            for (position, field) in model.fields.iter().enumerate() {
                let options = Options::parse(&field.attrs)?;
                if options.skip {
                    continue;
                }
                let (member, name) = match &field.ident {
                    Some(ident) => (
                        Member::Named(ident.clone()),
                        LitStr::new(&ident.unraw().to_string(), ident.span()),
                    ),
                    None => (
                        Member::Unnamed(Index::from(position)),
                        LitStr::new(&position.to_string(), Span::call_site()),
                    ),
                };
                let shape = Shape::infer(&field.ty, &options)?;
                let field = Field {
                    member: Some(member),
                    name,
                    options,
                    shape,
                };
                validate_path(field.path(), &fields)?;
                fields.push(field);
            }
            fields.len() == model.fields.len()
                && fields.iter().all(|field| !field.options.read_only)
        }
        Data::Enum(model) => {
            let mut variants = Vec::new();
            for variant in &model.variants {
                if !matches!(variant.fields, Fields::Unit) {
                    return Err(Error::new_spanned(
                        variant,
                        "UiReflect requires unit enum variants",
                    ));
                }
                variants.push(Variant::from_enum(variant)?);
            }
            validate_variants(&variants, input.ident.span())?;
            fields.push(Field {
                member: None,
                name: LitStr::new("variant", input.ident.span()),
                options: Options::default(),
                shape: Shape::Enum {
                    ty: quote!(Self),
                    variants,
                    non_exhaustive: false,
                },
            });
            true
        }
        Data::Union(_) => {
            return Err(Error::new_spanned(
                input,
                "UiReflect requires a struct or unit enum",
            ));
        }
    };

    let name = &input.ident;
    let type_name = name.unraw().to_string();
    let (params, args, constraints) = input.generics.split_for_impl();
    let metadata = fields.iter().map(|field| field.metadata(&data));
    let build_schema = quote!(#data::UiSchema {
        type_name: ::core::convert::From::from(#type_name),
        fields: ::std::vec![#(#metadata),*],
    });
    let schema = if input.generics.params.is_empty()
        || fields.iter().all(|field| field.shape.fixed_schema())
    {
        quote! {
            static SCHEMA: ::std::sync::OnceLock<#data::UiSchema> = ::std::sync::OnceLock::new();
            ::std::borrow::Cow::Borrowed(::std::sync::OnceLock::get_or_init(&SCHEMA, || #build_schema))
        }
    } else {
        quote!(::std::borrow::Cow::Owned(#build_schema))
    };
    let methods = Operation::ALL
        .into_iter()
        .map(|op| op.method(&data, &fields));
    let helpers = route::helpers(&fields);
    let (snapshot, restore) = if complete {
        aggregate(input, &data, &fields)
    } else {
        (
            quote!(::core::option::Option::None),
            quote!({
                let _ = incoming;
                ::core::option::Option::None
            }),
        )
    };

    Ok(quote! {
        const _: () = {
            #helpers

            impl #params #name #args #constraints {
                #[doc(hidden)]
                pub fn __fret_ui_schema() -> ::std::borrow::Cow<'static, #data::UiSchema> {
                    #schema
                }

                #[doc(hidden)]
                pub fn __fret_ui_snapshot(&self) -> ::core::option::Option<#data::UiValue> {
                    #snapshot
                }

                #[doc(hidden)]
                pub fn __fret_ui_restore(incoming: &#data::UiValue) -> ::core::option::Option<Self> {
                    #restore
                }
            }

            impl #params #data::UiReflect for #name #args #constraints {
                fn schema(&self) -> ::std::borrow::Cow<'static, #data::UiSchema> {
                    Self::__fret_ui_schema()
                }

                #(#methods)*
            }
        };
    })
}

fn aggregate(input: &DeriveInput, data: &Path, fields: &[Field<'_>]) -> (Tokens, Tokens) {
    let entries = fields.iter().map(|field| {
        let path = field.path();
        let subject = field.access(false);
        let encode = field.shape.encode(data);
        quote! {
            let entry = { let subject = #subject; #encode }?;
            let _ = ::std::collections::BTreeMap::insert(&mut object, ::core::convert::From::from(#path), entry);
        }
    });
    let snapshot = if fields.is_empty() {
        quote!(::core::option::Option::Some(::core::convert::From::from(
            ::std::collections::BTreeMap::new()
        )))
    } else {
        quote! {
            let mut object = ::std::collections::BTreeMap::new();
            #(#entries)*
            ::core::option::Option::Some(::core::convert::From::from(object))
        }
    };
    let values = fields.iter().map(|field| {
        let decode = decode_entry(field, data);
        let value = quote!({ #decode }?);
        if let Some(Member::Named(member)) = &field.member {
            quote!(#member: #value)
        } else {
            value
        }
    });
    let construct = match &input.data {
        Data::Struct(model) => {
            let model = match model.fields {
                Fields::Named(_) => quote!(Self { #(#values),* }),
                Fields::Unnamed(_) => quote!(Self(#(#values),*)),
                Fields::Unit => quote!(Self),
            };
            quote!(::core::option::Option::Some(#model))
        }
        Data::Enum(_) => decode_entry(&fields[0], data),
        Data::Union(_) => unreachable!(),
    };
    let len = fields.len();
    let restore = quote! {
        let object = #data::UiValue::as_object(incoming)?;
        if ::std::collections::BTreeMap::len(object) != #len {
            return ::core::option::Option::None;
        }
        #construct
    };
    (snapshot, restore)
}

fn decode_entry(field: &Field<'_>, data: &Path) -> Tokens {
    let path = field.path();
    let decode = field.shape.decode(data);
    quote! {
        let incoming = ::std::collections::BTreeMap::get(object, #path)?;
        #decode
    }
}

fn validate_path(path: &LitStr, fields: &[Field<'_>]) -> Result<()> {
    let name = path.value();
    if name.is_empty() {
        return Err(Error::new(
            path.span(),
            "reflected paths must be nonempty and unique",
        ));
    }
    if name.split('.').any(|part| {
        part.is_empty()
            || part.chars().any(|character| {
                character.is_whitespace()
                    || character.is_control()
                    || matches!(character, '[' | ']' | '$' | '\\' | '"')
            })
    }) || name == "ui.input.device"
        || name.starts_with("ui.input.device.")
    {
        return Err(Error::new(
            path.span(),
            "reserved or invalid reflection path",
        ));
    }
    for field in fields {
        let other = field.path().value();
        if name == other {
            return Err(Error::new(
                path.span(),
                "reflected paths must be nonempty and unique",
            ));
        }
        if name
            .strip_prefix(&other)
            .is_some_and(|tail| tail.starts_with('.'))
            || other
                .strip_prefix(&name)
                .is_some_and(|tail| tail.starts_with('.'))
        {
            return Err(Error::new(
                path.span(),
                "reflection path overlaps a reserved descendant namespace",
            ));
        }
    }
    Ok(())
}

fn string_option(value: Option<&LitStr>) -> Tokens {
    optional(value.map(|lit| quote!(::core::convert::From::from(#lit))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    #[test]
    fn parenthesized_scalar_and_array_types_are_accepted() {
        let input = parse_quote! {
            struct Model {
                number: (i32),
                vector: ([(f32); (3)]),
            }
        };
        assert!(expand(&input).is_ok());
    }

    #[test]
    fn rejects_invalid_field_declarations() {
        let cases = [
            (
                parse_quote!(union Model { flag: bool }),
                "UiReflect requires a struct or unit enum",
            ),
            (
                parse_quote!(
                    enum Model {
                        Tuple(bool),
                    }
                ),
                "UiReflect requires unit enum variants",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(rename = "flag")]
                        first: bool,
                        flag: bool,
                    }
                ),
                "reflected paths must be nonempty and unique",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(rename = "flag.value")]
                        first: bool,
                        flag: bool,
                    }
                ),
                "reflection path overlaps a reserved descendant namespace",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(rename = "$env.value")]
                        flag: bool,
                    }
                ),
                "reserved or invalid reflection path",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(rename = "ui.input.device")]
                        flag: bool,
                    }
                ),
                "reserved or invalid reflection path",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(rename = "values[0]")]
                        flag: bool,
                    }
                ),
                "reserved or invalid reflection path",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(rename = "values..item")]
                        flag: bool,
                    }
                ),
                "reserved or invalid reflection path",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(read_only, read_only)]
                        flag: bool,
                    }
                ),
                "duplicate field option",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(min = 3, max = -0b10)]
                        number: i64,
                    }
                ),
                "`max` must be at least `min`",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(min = -1)]
                        byte: u8,
                    }
                ),
                "integer bound is outside the field and I64 ranges",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(max = 0x100)]
                        byte: u8,
                    }
                ),
                "integer bound is outside the field and I64 ranges",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(min = 0)]
                        flag: bool,
                    }
                ),
                "`min` and `max` require an integer or float",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(drag_speed = 0)]
                        number: f64,
                    }
                ),
                "expected a positive finite f32 drag speed",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(variants(A = "same", B = "same"))]
                        mode: Mode,
                    }
                ),
                "enum variants and labels must be nonempty and unique",
            ),
            (
                parse_quote!(
                    struct Model {
                        #[ui(variants())]
                        mode: Mode,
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
