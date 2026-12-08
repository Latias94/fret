#![deny(warnings)]

use fret_bindgen::{Options, generate};
use fret_data::{DataStore, MountId, parse_blueprint};

mod generated {
    include!("fixtures/empty.rs");
}

#[test]
fn an_empty_manifest_emits_warning_free_zero_sized_bindings() {
    let output = generate(&parse_blueprint("@fret(1)\n").unwrap(), &Options::default()).unwrap();
    assert_eq!(
        output.code,
        include_str!("fixtures/empty.rs").replace("\r\n", "\n")
    );
    let mut store = DataStore::new();
    let bindings = generated::Bindings::intern(&mut store, &MountId("empty".into()));
    assert_eq!(std::mem::size_of_val(&bindings), 0);
    let _writer = bindings.paths.writer(&mut store);
}
