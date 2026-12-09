use std::{ffi::OsStr, path::Path};

use fret_bindgen::Generated;

pub fn assert_fixture(name: &str, generated: &Generated) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    if std::env::var_os("FRET_SYNC_BINDINGS").as_deref() == Some(OsStr::new("1")) {
        generated.write_if_changed(&path).unwrap();
    }
    generated.assert_bindings_in_sync(&path).unwrap();
}
