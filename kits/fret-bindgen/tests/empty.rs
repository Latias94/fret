#![deny(warnings)]

use fret_bindgen::{Options, generate};
use fret_data::{DataStore, MountId, parse_blueprint};

mod support;

mod generated {
    include!("fixtures/empty.rs");
}

#[test]
fn an_empty_manifest_emits_warning_free_zero_sized_bindings() {
    let output = generate(&parse_blueprint("@fret(1)\n").unwrap(), &Options::default()).unwrap();
    support::assert_fixture("empty.rs", &output);
    let mut store = DataStore::new();
    let bindings = generated::Bindings::intern(&mut store, &MountId("empty".into()));
    assert_eq!(std::mem::size_of_val(&bindings), 0);
    let _writer = bindings.paths.writer(&mut store);
}
