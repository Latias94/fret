use std::{env, path::PathBuf};

use fret_test::{FretTester, golden::CpuGoldenRenderer};

pub fn write(ui: &FretTester, name: &str) {
    if let Some(directory) = env::var_os("FRET_REGISTRY_PREVIEW_DIR") {
        CpuGoldenRenderer::default()
            .capture(ui)
            .unwrap()
            .assert_golden(&PathBuf::from(directory).join(format!("{name}.png")))
            .unwrap();
    }
}
