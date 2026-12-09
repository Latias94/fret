use std::fmt::Write;

use crate::paths::{PathHandle, PathType};

pub(super) fn render(out: &mut String, paths: &[PathHandle]) {
    let fields = paths
        .iter()
        .filter(|path| path.public_extern && path.channel.is_none())
        .filter_map(|path| Some((path, path.ty.as_ref()?)))
        .collect::<Vec<_>>();
    if fields.is_empty() {
        return;
    }

    out.push_str("\n#[allow(deprecated)]\n#[derive(::core::fmt::Debug, ::core::default::Default)]\nstruct ViewModelState {\n");
    for (path, ty) in &fields {
        let _ = writeln!(
            out,
            "    {}: ::core::option::Option<{}>,",
            path.name.ident,
            ty.rust(),
        );
    }
    let words = fields.len().div_ceil(64);
    let _ = writeln!(
        out,
        r#"}}

/// Host-owned values for public typed externs. Setters queue values for the next sync.
#[allow(dead_code)]
#[derive(::core::fmt::Debug)]
pub struct ViewModel {{
    store: ::fret_data::store::StoreId,
    state: ViewModelState,
    pending: ViewModelState,
    dirty_words: [::core::primitive::u64; {words}],"#,
    );
    for (index, (_, ty)) in fields.iter().enumerate() {
        let key = match ty {
            PathType::Stored(ty) => format!("::fret_data::PathKey<{ty}>"),
            PathType::Schema(_) => "::fret_data::PathId".to_owned(),
        };
        let _ = writeln!(out, "    key_{index}: {key},");
    }
    out.push_str("}\n");
    out.push_str(SYNC_ERROR);
    let _ = writeln!(
        out,
        r#"
#[allow(dead_code)]
impl ViewModel {{
    /// Binds this model to the store that owns the extern paths.
    pub fn bind(module: &::fret_data::patch::CompiledModule, store: &mut ::fret_data::DataStore) -> ::core::result::Result<Self, SchemaMismatch> {{
        Bindings::verify_schema(module)?;
        ::core::result::Result::Ok(Self {{
            store: store.id(),
            state: ViewModelState::default(),
            pending: ViewModelState::default(),
            dirty_words: [0; {words}],"#,
    );
    for (index, (path, ty)) in fields.iter().enumerate() {
        let intern = match ty {
            PathType::Stored(_) => "key",
            PathType::Schema(_) => "path",
        };
        let _ = writeln!(
            out,
            "            key_{index}: store.{intern}({:?}),",
            path.base
        );
    }
    out.push_str("        })\n    }\n");

    for (index, (path, ty)) in fields.iter().enumerate() {
        let name = &path.name.ident;
        let ty = ty.rust();
        let word = index / 64;
        let bit = 1_u64 << (index % 64);
        path.name.attributes.render(out, "    ");
        let _ = writeln!(
            out,
            r#"    pub fn set_{name}(&mut self, value: {ty}) {{
        let value = ::core::option::Option::Some(value);
        if self.state.{name} == value {{
            self.pending.{name} = ::core::option::Option::None;
            self.dirty_words[{word}] &= !{bit:#x};
        }} else if self.pending.{name} != value {{
            self.pending.{name} = value;
            self.dirty_words[{word}] |= {bit:#x};
        }}
    }}
"#,
        );
    }
    out.push_str(SYNC_START);
    for (index, (path, ty)) in fields.iter().enumerate() {
        let name = &path.name.ident;
        let base = &path.base;
        let (key, encode) = match ty {
            PathType::Stored(ty) => (
                format!("self.key_{index}.id()"),
                format!("<{ty} as ::fret_data::UiValueCodec>::encode"),
            ),
            PathType::Schema(codec) => (format!("self.key_{index}"), codec.encode()),
        };
        let _ = writeln!(
            out,
            r#"                    {index} => {{
                        let key = {key};
                        let value = self.pending.{name}.as_ref().expect("dirty view model field");
                        let changed = Self::publish(store, key, {base:?}, value, {encode})?;
                        self.state.{name} = self.pending.{name}.take();
                        changed
                    }}"#,
        );
    }
    out.push_str(SYNC_END);
}

const SYNC_ERROR: &str = r#"
#[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy, ::core::cmp::PartialEq, ::core::cmp::Eq)]
pub enum ViewModelSyncError {
    WrongStore,
    Rejected(::fret_data::PathId),
}

impl ::core::fmt::Display for ViewModelSyncError {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        match self {
            Self::WrongStore => f.write_str("view model belongs to a different DataStore"),
            Self::Rejected(path) => ::core::write!(f, "DataStore rejected view model path {path:?}"),
        }
    }
}

impl ::core::error::Error for ViewModelSyncError {}
"#;

const SYNC_START: &str = r#"    /// Publishes changed fields and returns the number of changed store values.
    /// If a write fails, the rejected and pending fields stay dirty for a retry.
    pub fn sync_to_store(&mut self, store: &mut ::fret_data::DataStore) -> ::core::result::Result<::core::primitive::usize, ViewModelSyncError> {
        if store.id() != self.store {
            return ::core::result::Result::Err(ViewModelSyncError::WrongStore);
        }
        let mut changed_count = 0;
        for word in 0..self.dirty_words.len() {
            while self.dirty_words[word] != 0 {
                let bit = self.dirty_words[word].trailing_zeros() as ::core::primitive::usize;
                let changed = match word * 64 + bit {
"#;

const SYNC_END: &str = r#"                    _ => ::core::unreachable!("dirty view model field"),
                };
                self.dirty_words[word] &= !(1 << bit);
                changed_count += ::core::primitive::usize::from(changed);
            }
        }
        ::core::result::Result::Ok(changed_count)
    }

    fn publish<T: ::core::clone::Clone>(
        store: &mut ::fret_data::DataStore,
        key: ::fret_data::PathId,
        path: &::core::primitive::str,
        value: &T,
        encode: impl ::core::ops::FnOnce(T) -> ::core::option::Option<::fret_data::UiValue>,
    ) -> ::core::result::Result<::core::primitive::bool, ViewModelSyncError> {
        let rejected = ViewModelSyncError::Rejected(key);
        if store.origin(key) != ::core::option::Option::Some(::fret_data::PathOrigin::Host)
            || store.privacy(key) != ::core::option::Option::Some(::fret_data::PathPrivacy::Public) {
            return ::core::result::Result::Err(rejected);
        }
        let value = encode(::core::clone::Clone::clone(value)).ok_or(rejected)?;
        // A newly interned slot reads as null even when its contract disallows null.
        if ::core::matches!(value, ::fret_data::UiValue::Null) {
            store.try_key::<()>(path).map_err(|_| rejected)?;
        }
        let changed = store.set(key, ::core::clone::Clone::clone(&value));
        if !changed && store.public_value(key) != ::core::option::Option::Some(&value) {
            return ::core::result::Result::Err(rejected);
        }
        ::core::result::Result::Ok(changed)
    }
}
"#;
