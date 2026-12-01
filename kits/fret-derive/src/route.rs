use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::Path;

use crate::{Field, shape::Shape};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Get,
    Set,
    Present,
    SetPresent,
    Len,
    Push,
    Remove,
    Move,
    Keys,
}

impl Operation {
    pub(crate) const ALL: [Self; 9] = [
        Self::Get,
        Self::Set,
        Self::Present,
        Self::SetPresent,
        Self::Len,
        Self::Push,
        Self::Remove,
        Self::Move,
        Self::Keys,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Get => "get_field",
            Self::Set => "set_field",
            Self::Present => "is_present",
            Self::SetPresent => "set_present",
            Self::Len => "list_len",
            Self::Push => "list_push_default",
            Self::Remove => "list_remove",
            Self::Move => "list_move",
            Self::Keys => "map_keys",
        }
    }

    fn mutable(self) -> bool {
        matches!(
            self,
            Self::Set | Self::SetPresent | Self::Push | Self::Remove | Self::Move
        )
    }

    fn supported(self, shape: &Shape<'_>) -> bool {
        if matches!(self, Self::Get | Self::Set | Self::Present) {
            return true;
        }
        match shape {
            Shape::Record(_) => true,
            Shape::Optional { inner, .. } => self == Self::SetPresent || self.supported(inner),
            Shape::List { inner, .. } => {
                matches!(self, Self::Len | Self::Push | Self::Remove | Self::Move)
                    || self.supported(inner)
            }
            Shape::Map { value, .. } => self == Self::Keys || self.supported(value),
            _ => false,
        }
    }

    fn delegate(self, data: &Path) -> Tokens {
        let method = format_ident!("{}", self.name());
        let args = match self {
            Self::Set => quote!(, value),
            Self::SetPresent => quote!(, present),
            Self::Remove => quote!(, index),
            Self::Move => quote!(, from, to),
            _ => Tokens::new(),
        };
        let call = quote!(#data::UiReflect::#method(subject, tail #args));
        if self.mutable() {
            quote!(::core::primitive::bool::then_some(#call, ()))
        } else if self == Self::Present {
            quote!(::core::option::Option::Some(#call))
        } else {
            call
        }
    }

    pub(crate) fn method(self, data: &Path, fields: &[Field<'_>]) -> Tokens {
        let name = format_ident!("{}", self.name());
        let receiver = if self.mutable() {
            quote!(&mut self)
        } else {
            quote!(&self)
        };
        let (args, variables) = match self {
            Self::Set => (quote!(, value: #data::UiValue), quote!(, &value)),
            Self::SetPresent => (
                quote!(, present: ::core::primitive::bool),
                quote!(, present),
            ),
            Self::Remove => (quote!(, index: ::core::primitive::usize), quote!(, index)),
            Self::Move => (
                quote!(, from: ::core::primitive::usize, to: ::core::primitive::usize),
                quote!(, from, to),
            ),
            _ => (Tokens::new(), Tokens::new()),
        };
        let routes = fields.iter().filter(|field| (!self.mutable() || !field.options.read_only) && self.supported(&field.shape)).map(|field| {
            let path = field.path();
            let target = field.access(self.mutable());
            let visit = self.visit(data, &field.shape);
            if matches!(field.shape, Shape::Leaf { .. } | Shape::Enum { .. }) {
                let exact = self.exact(data, &field.shape);
                quote! {
                    if path == #path {
                        let subject = #target;
                        return { #exact };
                    }
                }
            } else {
                quote! {
                    if let ::core::option::Option::Some(tail) = ::core::primitive::str::strip_prefix(path, #path)
                        && (::core::primitive::str::is_empty(tail) || ::core::primitive::str::starts_with(tail, '.') || ::core::primitive::str::starts_with(tail, '['))
                    {
                        let subject = #target;
                        return { #visit };
                    }
                }
            }
        }).collect::<Vec<_>>();
        if routes.is_empty() && !matches!(self, Self::Get | Self::Set) {
            return Tokens::new();
        }
        let unused = routes
            .is_empty()
            .then(|| quote!(let _ = (path #variables);));
        let body = quote! {
            #unused
            #(#routes)*
            ::core::option::Option::None
        };
        let (result, body) = match self {
            Self::Get => (quote!(::core::option::Option<#data::UiValue>), body),
            Self::Len => (
                quote!(::core::option::Option<::core::primitive::usize>),
                body,
            ),
            Self::Keys => (
                quote!(::core::option::Option<::std::vec::Vec<#data::reflect::SmolStr>>),
                body,
            ),
            Self::Present => (
                quote!(::core::primitive::bool),
                quote! {
                    let route = || -> ::core::option::Option<::core::primitive::bool> { #body };
                    ::core::option::Option::unwrap_or(route(), false)
                },
            ),
            _ => (
                quote!(::core::primitive::bool),
                quote! {
                    __fret_ui_apply(|| { #body })
                },
            ),
        };
        quote! {
            fn #name(#receiver, path: &::core::primitive::str #args) -> #result {
                #body
            }
        }
    }

    fn visit(self, data: &Path, shape: &Shape<'_>) -> Tokens {
        if !self.supported(shape) {
            return quote!(::core::option::Option::None);
        }
        if matches!(shape, Shape::Leaf { .. } | Shape::Enum { .. }) {
            let exact = self.exact(data, shape);
            return quote! {
                if !::core::primitive::str::is_empty(tail) {
                    return ::core::option::Option::None;
                }
                #exact
            };
        }
        let exact = self.exact(data, shape);
        let rest = match shape {
            Shape::Optional { inner, .. } => {
                if !self.supported(inner) {
                    quote!(::core::option::Option::None)
                } else {
                    let child = self.visit(data, inner);
                    let access = if self.mutable() {
                        quote!(as_mut)
                    } else {
                        quote!(as_ref)
                    };
                    quote! {
                        let subject = ::core::option::Option::#access(subject)?;
                        #child
                    }
                }
            }
            Shape::List { inner, .. } => {
                if !self.supported(inner) {
                    quote!(::core::option::Option::None)
                } else {
                    let child = self.visit(data, inner);
                    let access = if self.mutable() {
                        quote!(get_mut)
                    } else {
                        quote!(get)
                    };
                    quote! {
                        let (item, tail) = __fret_ui_index(tail)?;
                        let subject = <[_]>::#access(subject, item)?;
                        #child
                    }
                }
            }
            Shape::Map {
                map, key, value, ..
            } => {
                if !self.supported(value) {
                    quote!(::core::option::Option::None)
                } else {
                    let lookup = key.lookup(map.path(), self.mutable());
                    let child = self.visit(data, value);
                    quote! {
                        let (key, tail) = __fret_ui_key(tail)?;
                        let subject = #lookup;
                        #child
                    }
                }
            }
            Shape::Record(_) => {
                let delegate = self.delegate(data);
                quote! {
                    let tail = ::core::primitive::str::strip_prefix(tail, '.')?;
                    #delegate
                }
            }
            _ => unreachable!(),
        };
        let exact = (!exact.is_empty()).then(|| {
            quote! {
                if ::core::primitive::str::is_empty(tail) {
                    return { #exact };
                }
            }
        });
        quote! { #exact #rest }
    }

    fn exact(self, data: &Path, shape: &Shape<'_>) -> Tokens {
        match self {
            Self::Get => shape.encode(data),
            Self::Set => {
                let decode = shape.decode(data);
                quote! {
                    let incoming = &value;
                    *subject = { #decode }?;
                    ::core::option::Option::Some(())
                }
            }
            Self::Present => match shape {
                Shape::Optional { .. } => quote!(::core::option::Option::Some(
                    ::core::option::Option::is_some(subject)
                )),
                _ => quote!({
                    let _ = subject;
                    ::core::option::Option::Some(true)
                }),
            },
            _ => match (self, shape) {
                (Self::SetPresent, Shape::Optional { ty, .. }) => quote! {
                    if !present {
                        *subject = ::core::option::Option::None;
                    } else if ::core::option::Option::is_none(subject) {
                        *subject = ::core::option::Option::Some(<#ty as ::core::default::Default>::default());
                    }
                    ::core::option::Option::Some(())
                },
                (Self::Len, Shape::List { .. }) => {
                    quote!(::core::option::Option::Some(::std::vec::Vec::len(subject)))
                }
                (Self::Push, Shape::List { .. }) => quote! {
                    ::std::vec::Vec::push(subject, ::core::default::Default::default());
                    ::core::option::Option::Some(())
                },
                (Self::Remove, Shape::List { .. }) => quote! {
                    if index >= ::std::vec::Vec::len(subject) {
                        return ::core::option::Option::None;
                    }
                    let _ = ::std::vec::Vec::remove(subject, index);
                    ::core::option::Option::Some(())
                },
                (Self::Move, Shape::List { .. }) => quote! {
                    let len = ::std::vec::Vec::len(subject);
                    if from >= len || to >= len {
                        return ::core::option::Option::None;
                    }
                    if from != to {
                        let item = ::std::vec::Vec::remove(subject, from);
                        ::std::vec::Vec::insert(subject, to, item);
                    }
                    ::core::option::Option::Some(())
                },
                (Self::Keys, Shape::Map { map, key, .. }) => {
                    let collection = map.path();
                    let encode = key.encode();
                    quote! {
                        let mut keys: ::std::vec::Vec<#data::reflect::SmolStr> = ::core::iter::Iterator::collect(
                            ::core::iter::Iterator::map(#collection::keys(subject), |key| #encode)
                        );
                        <[_]>::sort_unstable(&mut keys);
                        ::core::option::Option::Some(keys)
                    }
                }
                _ => Tokens::new(),
            },
        }
    }
}

pub(crate) fn helpers(fields: &[Field<'_>]) -> Tokens {
    fn contains_list(shape: &Shape<'_>) -> bool {
        match shape {
            Shape::List { .. } => true,
            Shape::Optional { inner, .. } | Shape::Map { value: inner, .. } => contains_list(inner),
            _ => false,
        }
    }
    fn contains_map(shape: &Shape<'_>) -> bool {
        match shape {
            Shape::Map { .. } => true,
            Shape::Optional { inner, .. } | Shape::List { inner, .. } => contains_map(inner),
            _ => false,
        }
    }

    let index = fields.iter().any(|field| contains_list(&field.shape)).then(|| quote! {
        fn __fret_ui_index(path: &::core::primitive::str) -> ::core::option::Option<(::core::primitive::usize, &::core::primitive::str)> {
            let path = ::core::primitive::str::strip_prefix(path, '[')?;
            let (index, tail) = ::core::primitive::str::split_once(path, ']')?;
            if ::core::primitive::str::is_empty(index)
                || !::core::iter::Iterator::all(&mut ::core::primitive::str::bytes(index), |digit| ::core::primitive::u8::is_ascii_digit(&digit))
                || (index != "0" && ::core::primitive::str::starts_with(index, '0'))
            {
                return ::core::option::Option::None;
            }
            let index = ::core::result::Result::ok(<::core::primitive::usize as ::core::str::FromStr>::from_str(index))?;
            ::core::option::Option::Some((index, tail))
        }
    });
    let key = fields.iter().any(|field| contains_map(&field.shape)).then(|| quote! {
        fn __fret_ui_key(path: &::core::primitive::str) -> ::core::option::Option<(::std::borrow::Cow<'_, ::core::primitive::str>, &::core::primitive::str)> {
            let text = ::core::primitive::str::strip_prefix(path, "[\"")?;
            let offset = ::core::primitive::str::find(text, ['"', '\\'])?;
            let (plain, rest) = ::core::primitive::str::split_at(text, offset);
            if let ::core::option::Option::Some(tail) = ::core::primitive::str::strip_prefix(rest, "\"]") {
                return ::core::option::Option::Some((::std::borrow::Cow::Borrowed(plain), tail));
            }
            if !::core::primitive::str::starts_with(rest, '\\') {
                return ::core::option::Option::None;
            }
            let mut decoded = <::std::string::String as ::core::convert::From<&::core::primitive::str>>::from(plain);
            let mut chars = ::core::primitive::str::chars(rest);
            while let ::core::option::Option::Some(next) = ::core::iter::Iterator::next(&mut chars) {
                match next {
                    '"' => {
                        let tail = ::core::primitive::str::strip_prefix(::core::str::Chars::as_str(&chars), ']')?;
                        return ::core::option::Option::Some((::std::borrow::Cow::Owned(decoded), tail));
                    }
                    '\\' => {
                        let decoded_char = match ::core::iter::Iterator::next(&mut chars)? {
                            '0' => '\0', 't' => '\t', 'n' => '\n', 'r' => '\r', '"' => '"', '\\' => '\\',
                            'u' => {
                                let escaped = ::core::primitive::str::strip_prefix(::core::str::Chars::as_str(&chars), '{')?;
                                let (digits, rest) = ::core::primitive::str::split_once(escaped, '}')?;
                                chars = ::core::primitive::str::chars(rest);
                                ::core::primitive::char::from_u32(::core::result::Result::ok(::core::primitive::u32::from_str_radix(digits, 16))?)?
                            }
                            _ => return ::core::option::Option::None,
                        };
                        ::std::string::String::push(&mut decoded, decoded_char);
                    }
                    _ => ::std::string::String::push(&mut decoded, next),
                }
            }
            ::core::option::Option::None
        }
    });
    quote! {
        fn __fret_ui_apply(edit: impl ::core::ops::FnOnce() -> ::core::option::Option<()>) -> ::core::primitive::bool {
            ::core::option::Option::is_some(&edit())
        }
        #index
        #key
    }
}
