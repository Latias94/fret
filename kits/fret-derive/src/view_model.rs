use std::collections::HashSet;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Error, Fields, Ident, Index, LitStr, Path, Result, ext::IdentExt};

pub(crate) fn expand(input: &DeriveInput) -> Result<TokenStream> {
    let Data::Struct(model) = &input.data else {
        return Err(Error::new_spanned(
            input,
            "UiViewModel requires a named struct",
        ));
    };
    let Fields::Named(named) = &model.fields else {
        return Err(Error::new_spanned(
            input,
            "UiViewModel requires a named struct",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &input.generics,
            "UiViewModel requires a concrete struct with closed extern types",
        ));
    }
    let name = &input.ident;
    let visibility = &input.vis;
    let (prefix, data, snapshot) = model_options(input)?;
    let mut seen = HashSet::new();
    let mut slots = Vec::new();
    let mut fields = Vec::new();
    let mut manifest = Vec::new();
    let mut extern_types = Vec::new();
    for field in &named.named {
        let member = field.ident.as_ref().expect("named field");
        let Some(alias) = field_name(field, member)? else {
            continue;
        };
        let alias_text = alias.value();
        if !is_bindable(&alias_text) || !seen.insert(alias_text) {
            return Err(Error::new(
                alias.span(),
                "expected a unique Fret extern name",
            ));
        }
        let path = format!("{}.{}", prefix.value(), alias.value());
        if path == "ui.input.device" || path.starts_with("ui.input.device.") {
            return Err(Error::new(alias.span(), "reserved store path"));
        }
        let path = LitStr::new(&path, alias.span());
        let ty = &field.ty;
        let index = Index::from(slots.len());
        slots.push(quote!(::core::option::Option<(#data::PathKey<#ty>, #ty)>));
        fields.push(quote! {
            changed += __fret_sync_field(store, &mut previous.fields.#index, #path, &self.#member)?
                as ::core::primitive::usize;
        });
        let extern_type = quote!(__FretExternType::<#ty, {
            ::core::matches!(<#ty as #data::UiValueCodec>::KIND, #data::ValueKind::Str)
        }>);
        manifest.push(quote!((#alias, #path, #extern_type::ABI.0)));
        extern_types.push(quote!((#path, #extern_type::ABI.1)));
    }
    if fields.is_empty() {
        return Err(Error::new(
            name.span(),
            "UiViewModel requires at least one extern field",
        ));
    }

    let helpers = helpers(&data);
    Ok(quote! {
        /// Cached store keys and the last synchronized values for this view model.
        #[derive(::core::default::Default, ::core::fmt::Debug)]
        #visibility struct #snapshot {
            store: ::core::option::Option<#data::store::StoreId>,
            fields: (#(#slots,)*),
        }

        const _: () = {
            #helpers

            const __FRET_EXTERN_TYPES: &[(&::core::primitive::str, ::core::primitive::u16)] =
                &[#(#extern_types,)*];

            impl #name {
                /// Publishes changed fields and returns the number of store values updated.
                /// On rejection, returns the host path. Earlier fields remain synchronized.
                pub fn sync_to_store(
                    &self,
                    store: &mut #data::DataStore,
                    previous: &mut #snapshot,
                ) -> ::core::result::Result<::core::primitive::usize, &'static ::core::primitive::str> {
                    if previous.store != ::core::option::Option::Some(store.id()) {
                        *previous = <#snapshot as ::core::default::Default>::default();
                        previous.store = ::core::option::Option::Some(store.id());
                    }
                    let mut changed = 0;
                    #(#fields)*
                    ::core::result::Result::Ok(changed)
                }

                /// Returns the Fret declaration name, host path, and authored type for each field.
                pub const fn extern_schema_manifest() -> &'static [(
                    &'static ::core::primitive::str,
                    &'static ::core::primitive::str,
                    &'static ::core::primitive::str,
                )] {
                    &[#(#manifest,)*]
                }

                /// Emits `extern readonly` declarations for use in a Fret source module.
                pub fn extern_declarations() -> ::std::string::String {
                    use ::core::fmt::Write as _;

                    let mut output = ::std::string::String::new();
                    for &(name, path, ty) in Self::extern_schema_manifest() {
                        let _ = ::core::writeln!(output, "extern readonly {name}: {ty} = \"{path}\"");
                    }
                    output
                }

                /// Checks host paths, public read-only access, and exact v1 ABI types.
                /// Returns the first missing or incompatible host path.
                pub fn verify_extern_schema(
                    module: &#data::patch::CompiledModule,
                ) -> ::core::result::Result<(), &'static ::core::primitive::str> {
                    let externs = module.public_bundle_externs().map_err(|_| __FRET_EXTERN_TYPES[0].0)?;
                    for &(path, ty) in __FRET_EXTERN_TYPES {
                        let matched = ::core::iter::Iterator::any(
                            &mut externs.iter(),
                            |&(host_path, readonly, type_id)| host_path == path && readonly && type_id == ty,
                        );
                        if !matched {
                            return ::core::result::Result::Err(path);
                        }
                    }
                    ::core::result::Result::Ok(())
                }
            }
        };
    })
}

fn model_options(input: &DeriveInput) -> Result<(LitStr, Path, Ident)> {
    let mut prefix = None;
    let mut data = None;
    let mut snapshot = None;
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("view_model"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("prefix") && prefix.is_none() {
                prefix = Some(meta.value()?.parse::<LitStr>()?);
            } else if meta.path.is_ident("data_crate") && data.is_none() {
                data = Some(meta.value()?.parse::<Path>()?);
            } else if meta.path.is_ident("snapshot") && snapshot.is_none() {
                snapshot = Some(meta.value()?.parse::<Ident>()?);
            } else {
                return Err(meta.error("expected a unique `prefix`, `data_crate`, or `snapshot`"));
            }
            Ok(())
        })?;
    }
    let prefix = prefix.ok_or_else(|| {
        Error::new(
            input.ident.span(),
            "expected #[view_model(prefix = \"...\")]",
        )
    })?;
    if !prefix.value().split('.').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    }) {
        return Err(Error::new(
            prefix.span(),
            "expected a nonempty dotted host path prefix",
        ));
    }
    let data = data.unwrap_or_else(|| syn::parse_quote!(::fret_data));
    let snapshot = snapshot.unwrap_or_else(|| format_ident!("{}Snapshot", input.ident.unraw()));
    Ok((prefix, data, snapshot))
}

fn field_name(field: &syn::Field, member: &Ident) -> Result<Option<LitStr>> {
    let mut rename = None;
    let mut skip = false;
    for attr in field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("view_model"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") && rename.is_none() && !skip {
                rename = Some(meta.value()?.parse::<LitStr>()?);
            } else if meta.path.is_ident("skip") && rename.is_none() && !skip {
                skip = true;
            } else {
                return Err(meta.error("expected a single `rename` or `skip`"));
            }
            Ok(())
        })?;
    }
    Ok((!skip)
        .then(|| rename.unwrap_or_else(|| LitStr::new(&member.unraw().to_string(), member.span()))))
}

fn is_bindable(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.split('_').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
        && !matches!(
            name,
            "true"
                | "false"
                | "null"
                | "let"
                | "if"
                | "else"
                | "match"
                | "for"
                | "in"
                | "when"
                | "as"
                | "part"
                | "export"
                | "override"
                | "slot"
                | "fill"
                | "on"
                | "set"
                | "emit"
                | "provide"
                | "consume"
                | "command_context"
        )
}

const TY_BOOL_ID: u16 = 0;
const TY_INT_ID: u16 = 1;
const TY_U64_ID: u16 = 2;
const TY_NUMBER_ID: u16 = 3;
const TY_LENGTH_ID: u16 = 6;
const TY_COLOR_ID: u16 = 9;
const TY_STRING_ID: u16 = 11;
const NULLABLE_TYPE_BIT: u16 = 0x8000;

fn helpers(data: &Path) -> TokenStream {
    let nullable_string_id = TY_STRING_ID | NULLABLE_TYPE_BIT;
    quote! {
        fn __fret_sync_field<T: #data::UiValueCodec + ::core::clone::Clone + ::core::cmp::PartialEq>(
            store: &mut #data::DataStore,
            previous: &mut ::core::option::Option<(#data::PathKey<T>, T)>,
            path: &'static ::core::primitive::str,
            current: &T,
        ) -> ::core::result::Result<::core::primitive::bool, &'static ::core::primitive::str> {
            let bound = match previous.as_ref() {
                ::core::option::Option::Some((_, saved)) if saved == current => {
                    return ::core::result::Result::Ok(false);
                }
                ::core::option::Option::Some((bound, _)) => *bound,
                ::core::option::Option::None => {
                    let bound = store.try_key::<T>(path).map_err(|_| path)?;
                    if store.origin(bound.id()) != ::core::option::Option::Some(#data::PathOrigin::Host) {
                        return ::core::result::Result::Err(path);
                    }
                    bound
                }
            };
            if store.privacy(bound.id()) != ::core::option::Option::Some(#data::PathPrivacy::Public) {
                return ::core::result::Result::Err(path);
            }
            let value = <T as #data::UiValueCodec>::encode(::core::clone::Clone::clone(current))
                .ok_or(path)?;
            // A newly interned slot also reads as null. Check null admission before
            // treating an identical null as successfully published.
            if ::core::matches!(value, #data::UiValue::Null) {
                store.try_key::<()>(path).map_err(|_| path)?;
            }
            let changed = store.set(bound.id(), ::core::clone::Clone::clone(&value));
            if !changed && store.public_value(bound.id()) != ::core::option::Option::Some(&value) {
                return ::core::result::Result::Err(path);
            }
            *previous = ::core::option::Option::Some((bound, ::core::clone::Clone::clone(current)));
            ::core::result::Result::Ok(changed)
        }

        struct __FretExternType<T, const TEXT: ::core::primitive::bool>(::core::marker::PhantomData<T>);

        impl<T: #data::UiValueCodec> __FretExternType<T, false> {
            const ABI: (&'static ::core::primitive::str, ::core::primitive::u16) = match T::KIND {
                #data::ValueKind::Bool => ("Bool", #TY_BOOL_ID),
                #data::ValueKind::I64 => ("Int", #TY_INT_ID),
                #data::ValueKind::U64 => ("u64", #TY_U64_ID),
                #data::ValueKind::F64 => ("Number", #TY_NUMBER_ID),
                #data::ValueKind::Color => ("Color", #TY_COLOR_ID),
                #data::ValueKind::Length => ("Length", #TY_LENGTH_ID),
                _ => ::core::panic!("UiViewModel field has no supported @fret(1) extern type; use #[view_model(skip)] for host-only fields"),
            };
        }

        // The codec's borrowed view carries nullability even through Rust type aliases.
        trait __FretTextType {
            const ABI: (&'static ::core::primitive::str, ::core::primitive::u16);
        }

        impl __FretTextType for &::core::primitive::str {
            const ABI: (&'static ::core::primitive::str, ::core::primitive::u16) =
                ("String", #TY_STRING_ID);
        }

        impl __FretTextType for ::core::option::Option<&::core::primitive::str> {
            const ABI: (&'static ::core::primitive::str, ::core::primitive::u16) =
                ("String?", #nullable_string_id);
        }

        impl<T: #data::UiValueCodec> __FretExternType<T, true>
        where
            T::Borrowed<'static>: __FretTextType,
        {
            const ABI: (&'static ::core::primitive::str, ::core::primitive::u16) =
                <T::Borrowed<'static> as __FretTextType>::ABI;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::expand;
    use syn::parse_quote;

    #[test]
    fn rejects_invalid_or_duplicate_extern_names() {
        let duplicate = parse_quote! {
            #[view_model(prefix = "panel")]
            struct Panel {
                active: bool,
                #[view_model(rename = "active")]
                enabled: bool,
            }
        };
        assert!(
            expand(&duplicate)
                .unwrap_err()
                .to_string()
                .contains("unique Fret extern name")
        );

        let reserved = parse_quote! {
            #[view_model(prefix = "panel")]
            struct Panel { r#match: bool }
        };
        assert!(expand(&reserved).is_err());
    }

    #[test]
    fn rejects_malformed_prefixes_and_reserved_store_paths() {
        let malformed = parse_quote! {
            #[view_model(prefix = "hud..player")]
            struct Hud { active: bool }
        };
        assert!(
            expand(&malformed)
                .unwrap_err()
                .to_string()
                .contains("host path prefix")
        );

        let reserved = parse_quote! {
            #[view_model(prefix = "ui.input")]
            struct Panel { device: bool }
        };
        assert!(
            expand(&reserved)
                .unwrap_err()
                .to_string()
                .contains("reserved store path")
        );
    }
}
