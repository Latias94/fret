/// Declares a group of typed path handles interned into a [`DataStore`](crate::DataStore).
///
/// ```
/// use fret_data::{DataStore, fret_paths};
/// fret_paths! {
///     pub struct HudPaths {
///         pub health: i32 = "player.health",
///         pub paused: bool = "game.paused",
///     }
/// }
/// let mut store = DataStore::new();
/// let paths = HudPaths::intern(&mut store);
/// store.set_typed(paths.health, 100);
/// ```
#[macro_export]
macro_rules! fret_paths {
    ($vis:vis struct $name:ident {
        $($field_vis:vis $field:ident : $ty:ty = $path:literal),+ $(,)?
    }) => {
        #[derive(Debug, Clone, Copy)]
        $vis struct $name {
            $($field_vis $field: $crate::PathKey<$ty>,)*
        }

        impl $name {
            /// Interns the declared paths in the supplied store.
            $vis fn intern(store: &mut $crate::DataStore) -> Self {
                Self { $($field: store.key::<$ty>($path),)* }
            }
        }
    };
}

/// Declares a group of action handles interned into an [`ActionInterner`](crate::ActionInterner).
///
/// ```
/// use fret_data::{DataStore, fret_actions};
/// fret_actions! { pub struct HudActions { pub use_item = "hud.use-item" } }
/// let mut store = DataStore::new();
/// let actions = HudActions::intern(store.action_interner_mut());
/// assert_eq!(store.action_interner().resolve(actions.use_item), Some("hud.use-item"));
/// ```
#[macro_export]
macro_rules! fret_actions {
    ($vis:vis struct $name:ident {
        $($field_vis:vis $field:ident = $action:literal),+ $(,)?
    }) => {
        #[derive(Debug, Clone, Copy)]
        $vis struct $name {
            $($field_vis $field: $crate::ActionId,)*
        }

        impl $name {
            /// Interns the declared names in the supplied action interner.
            $vis fn intern(actions: &mut $crate::ActionInterner) -> Self {
                Self { $($field: actions.intern($action),)* }
            }
        }
    };
}

/// Builds a reflection [`UiSchema`](crate::UiSchema).
///
/// ```
/// use fret_data::{FieldKind, fret_schema};
/// let schema = fret_schema!("HUD";
///     "visible" => "Visible", FieldKind::Bool;
///     "title" => "Title", FieldKind::String, category = "Display", read_only = true;
/// );
/// assert_eq!(schema.fields.len(), 2);
/// ```
#[macro_export]
macro_rules! fret_schema {
    ($type_name:expr; $(
        $path:literal => $label:expr, $kind:expr
        $(, category = $category:expr)? $(, read_only = $read_only:expr)? ;
    )*) => {
        $crate::UiSchema {
            type_name: ($type_name).into(),
            fields: ::std::vec![$($crate::FieldMeta {
                path: $path.into(),
                label: ($label).into(),
                kind: $kind,
                category: $crate::fret_schema!(@category $($category)?),
                read_only: $crate::fret_schema!(@read_only $($read_only)?),
            },)*],
        }
    };
    (@category) => { ::core::option::Option::None };
    (@category $value:expr) => { ::core::option::Option::Some(($value).into()) };
    (@read_only) => { false };
    (@read_only $value:expr) => { $value };
}
