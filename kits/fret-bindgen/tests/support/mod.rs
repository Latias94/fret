use std::{ffi::OsStr, path::Path};

use fret_bindgen::Generated;
use fret_core::{NodeId, UiTree};
use fret_data::{patch::CompiledModule, runtime::FretBundle};

pub fn bundle(compiled: &CompiledModule) -> FretBundle {
    FretBundle::from_fretb(compiled.fretb_bytes().unwrap(), &Default::default()).unwrap()
}

pub fn text(tree: &UiTree, node: NodeId) -> &str {
    match tree.text_content(node).unwrap() {
        fret_core::text::TextContent::Plain(text) => text,
        _ => panic!("expected plain text"),
    }
}

pub fn assert_fixture(name: &str, generated: &Generated) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    if std::env::var_os("FRET_SYNC_BINDINGS").as_deref() == Some(OsStr::new("1")) {
        generated.write_if_changed(&path).unwrap();
    }
    generated.assert_bindings_in_sync(&path).unwrap();
}
