# fret-derive

Derive `fret_data::UiReflect` for a host struct with named fields. Add both `fret-derive` and `fret-data` to the consuming crate.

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

Fields support `bool`, `i64`, `f64`, `String`, `Arc<str>`, `SmolStr`, `[f32; 2]`, `[f32; 3]`, `[f32; 4]`, and `fret_render::Color`. The field name supplies the default path and label. `rename` changes the path, and `label` and `category` set inspector metadata. `skip` omits the field. `read_only` leaves the getter available and rejects writes.

`min` and `max` specify inclusive numeric bounds and can be supplied independently. The setter returns `false` and leaves the model intact for mismatched values, out-of-range values, and non-finite floats or channels. `drag_speed` sets the inspector's positive finite `f32` speed for a float or vector field and defaults to `0.1`.

List every unit enum variant in `variants(...)`. Labels become the wire strings as well as the dropdown options. The Rust variant name supplies the default label. The generated match checks that the variant list is exhaustive.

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
