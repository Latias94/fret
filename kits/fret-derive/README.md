# fret-derive

Derive `fret_data::UiReflect` for host structs, tuple structs, and unit enums.
Add both `fret-derive` and `fret-data` to the consuming crate.

```rust
use fret_data::{UiReflect, UiValue};
use fret_derive::UiReflect;

#[derive(Debug)]
enum Mode { Local, World }

#[derive(Debug, UiReflect)]
struct Transform {
    #[ui(rename = "transform.scale", label = "Scale", category = "Transform", min = 0.0)]
    scale: f64,
    #[ui(variants(Local, World = "World space"))]
    mode: Mode,
    #[ui(read_only)]
    id: i64,
    #[ui(skip)]
    history: Vec<f64>,
}

let mut model = Transform { scale: 1.0, mode: Mode::Local, id: 42, history: vec![] };
assert_eq!(model.schema().fields.len(), 3);
assert!(model.set_field("transform.scale", UiValue::F64(2.0)));
assert!(model.set_field("mode", UiValue::Str("World space".into())));
assert!(!model.set_field("id", UiValue::I64(0)));
```

## Fields and paths

Fields support `bool`, all integer primitives, `f32` and `f64`, `String`, `Arc<str>`,
`SmolStr`, two- to four-element `f32` arrays (including const lengths), and
`fret_render::Color`. Integers use `UiValue::I64`: a read outside that range returns
`None`, and writes outside the native range fail. `f32` uses `UiValue::F64`; writes
round to the native precision and reject non-finite results.

Field names or zero-based tuple positions supply the default paths and labels.
`rename` can use dotted names such as `transform.scale`; paths cannot collide with
other fields or their descendants, include collection brackets, or use reserved
store paths such as `$env.*` and `ui.input.device`.
`label`, `category`, `unit`, `precision`, `step`, and `tooltip` set inspector metadata.
`skip` omits a field. `read_only` rejects writes, including writes through descendants.

`min` and `max` are independent, inclusive bounds and accept decimal, hex, octal,
and binary integer literals. Invalid writes leave the model unchanged. Float and
vector writes require finite components. Colors require finite channels and alpha
in `0..=1`; linear RGB is not clamped. `drag_speed` is a positive finite `f32`
for floating-point scalars and vectors and defaults to `0.1`.

## Collections and enums

Nest other derived models, `Option<T>`, `Vec<T>`, and `HashMap<K, V>` or
`BTreeMap<K, V>` (string, `bool`, and integer keys). Use paths such as
`transform.scale` and `layers[0].opacity`. Build map paths with
`fret_data::reflect::map_entry_path`; numeric keys use their decimal strings.
Absent options read as `UiValue::Null`, and a present option shares the path of its
payload. Inserting an optional payload or appending a list item uses its `Default`.
Whole-collection reads and writes support `UiValue` snapshots for structural undo.
A record with skipped or read-only fields supports individual field access but not
whole-record snapshots, which could otherwise overwrite hidden or protected state.

Concrete models borrow a schema built once. Generic models also borrow when their
reflected field kinds are fixed; otherwise they return an owned schema so different
instantiations cannot share the wrong schema.

A derived unit enum exposes `variant`; use `#[ui(label = "…")]` on a variant to
customize its wire string and dropdown label. For an enum that cannot derive
`UiReflect`, list its unit variants with `#[ui(variants(...))]` on the field.
The generated match checks exhaustiveness. Pair `variants(...)` with
`#[ui(non_exhaustive)]` (or write both options in one attribute) for a partial view
of an external enum: unlisted variants read as `None`.

```compile_fail,E0004
use fret_derive::UiReflect;

enum Mode { Local, World }

#[derive(UiReflect)]
struct Transform {
    #[ui(variants(Local))]
    mode: Mode,
}
```

If the `fret-data` dependency has a different name, set `#[ui(data_crate = ::your_alias)]` on the struct.
