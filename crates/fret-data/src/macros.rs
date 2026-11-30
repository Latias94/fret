macro_rules! accessors {
    ($($(#[$attr:meta])* $vis:vis fn $name:ident $(<$param:tt $(: $bound:path)?>)? ($($args:tt)*) -> $ty:ty = $value:expr;)*) => {
        $($(#[$attr])* $vis fn $name $(<$param $(: $bound)?>)? ($($args)*) -> $ty { $value })*
    };
}
pub(crate) use accessors;

macro_rules! data_records {
    ($($(#[$doc:meta])* [$($derive:ident),*] $vis:vis $kind:ident $name:ident $fields:tt)+) => {
        $($(#[$doc])* #[derive(Debug $(, $derive)*)] $vis $kind $name $fields)+
    };
}
pub(crate) use data_records;

/// Declares a group of typed path handles interned into a [`DataStore`](crate::DataStore).
#[macro_export]
macro_rules! fret_paths {
    ($($tokens:tt)*) => {
        $crate::__fret_handles!(@attrs (path $crate::DataStore) [] $($tokens)*);
    };
}

/// Declares a group of action handles interned into an [`ActionInterner`](crate::ActionInterner).
#[macro_export]
macro_rules! fret_actions {
    ($($tokens:tt)*) => {
        $crate::__fret_handles!(@attrs (action $crate::ActionInterner) [] $($tokens)*);
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __fret_handles {
    // Gate both generated items while keeping ordinary attributes on the struct.
    (@attrs $mode:tt $attrs:tt #[cfg($($predicate:tt)*)] $($rest:tt)*) => {
        #[cfg($($predicate)*)]
        $crate::__fret_handles!(@attrs $mode $attrs $($rest)*);
    };
    (@attrs $mode:tt [$($attrs:tt)*] #[cfg_attr($when:meta, $($inner:tt)*)] $($rest:tt)*) => {
        $crate::__fret_handles!(@gate [$when,] [$($inner)*]
            @attrs $mode [$($attrs)* #[cfg_attr($when, $($inner)*)]] $($rest)*);
    };
    (@attrs $mode:tt [$($attrs:tt)*] #[$meta:meta] $($rest:tt)*) => {
        $crate::__fret_handles!(@attrs $mode [$($attrs)* #[$meta]] $($rest)*);
    };
    (@gate [$($when:meta,)*] [cfg($predicate:meta) $(, $($tail:tt)*)?] $($next:tt)*) => {
        #[cfg(any($(not($when),)* $predicate))]
        $crate::__fret_handles!(@gate [$($when,)*] [$($($tail)*)?] $($next)*);
    };
    (@gate [$($when:meta,)*] [cfg_attr($condition:meta, $($inner:tt)*) $(, $($tail:tt)*)?] $($next:tt)*) => {
        $crate::__fret_handles!(@gate [$($when,)* $condition,] [$($inner)*]
            @gate [$($when,)*] [$($($tail)*)?] $($next)*);
    };
    (@gate $when:tt [$other:meta $(, $($tail:tt)*)?] $($next:tt)*) => {
        $crate::__fret_handles!(@gate $when [$($($tail)*)?] $($next)*);
    };
    (@gate $when:tt [] $($next:tt)*) => {
        $crate::__fret_handles!($($next)*);
    };
    (@attrs (path $context:ty) [$(#[$meta:meta])*] $vis:vis struct $name:ident {}) => {
        $(#[$meta])*
        #[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy)]
        $vis struct $name {}

        impl $name {
            /// Interns the declared names in the supplied context.
            $vis fn intern(_context: &mut $context) -> Self {
                Self {}
            }
        }
    };
    (@attrs ($mode:ident $context:ty) [$(#[$meta:meta])*] $vis:vis struct $name:ident {
        $($field_vis:vis $field:ident $(: $ty:ty)? = $value:literal),+ $(,)?
    }) => {
        $(#[$meta])*
        #[derive(::core::fmt::Debug, ::core::clone::Clone, ::core::marker::Copy)]
        $vis struct $name {
            $($field_vis $field: $crate::__fret_handles!(@type $mode $($ty)?),)*
        }

        impl $name {
            /// Interns the declared names in the supplied context.
            $vis fn intern(context: &mut $context) -> Self {
                Self { $($field: $crate::__fret_handles!(@intern $mode context $value $($ty)?),)* }
            }
        }
    };
    (@type path $ty:ty) => { $crate::PathKey<$ty> };
    (@type action) => { $crate::ActionId };
    (@intern path $ctx:ident $name:literal $ty:ty) => { $ctx.key::<$ty>($name) };
    (@intern action $ctx:ident $name:literal) => { $ctx.intern($name) };
}

/// Builds a reflection [`UiSchema`](crate::UiSchema).
#[macro_export]
macro_rules! fret_schema {
    ($type_name:expr; $(
        $path:literal => $label:expr, $kind:expr
        $(, category = $category:expr)? $(, read_only = $read_only:expr)? ;
    )*) => {
        $crate::UiSchema {
            type_name: ::core::convert::Into::into($type_name),
            fields: ::std::vec![$($crate::FieldMeta {
                path: ::core::convert::Into::into($path),
                label: ::core::convert::Into::into($label),
                kind: $kind,
                category: $crate::fret_schema!(@default ::core::option::Option::None
                    $(, ::core::option::Option::Some(::core::convert::Into::into($category)))?),
                read_only: $crate::fret_schema!(@default false $(, $read_only)?),
                unit: ::core::option::Option::None,
                precision: ::core::option::Option::None,
                step: ::core::option::Option::None,
                tooltip: ::core::option::Option::None,
            },)*],
        }
    };
    (@default $default:expr) => { $default };
    (@default $default:expr, $value:expr) => { $value };
}
