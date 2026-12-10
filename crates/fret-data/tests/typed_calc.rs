#![cfg(feature = "source")]

use fret_core::{
    UiTree,
    layout::{AxisSizing, LayoutPass, Length, ViewportMetrics},
};
use fret_data::{
    DataStore, UiValue,
    runtime::{BundleMountOptions, FretBundle},
};

#[test]
fn linear_calc_resolves_in_the_parent_and_updates_without_replacing_the_node() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly inset: Length
export component Main() {
    col(w: 200px, h: 100px) {
        row &leaf(w: 50% - inset + 1rem + 2vw, h: 10px)
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let inset = store.path("inset");
    assert!(store.set(inset, UiValue::Length(Length::Px(20.0))));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[inset],
                ..Default::default()
            },
        )
        .unwrap();
    let leaf = mount.named_node("leaf").unwrap();
    let mut metrics = ViewportMetrics::new([400.0, 200.0]);
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(leaf).unwrap().width, 104.0);
    assert!(store.set(inset, Length::Px(40.0).into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.named_node("leaf"), Some(leaf));
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(leaf).unwrap().width, 84.0);
    metrics.size[0] = 800.0;
    tree.layout(LayoutPass::new(metrics));
    assert_eq!(tree.bounds(leaf).unwrap().width, 92.0);
}

#[test]
fn computed_lengths_keep_their_units_through_abi_projection() {
    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly adjustment: Length
export component Main() {
    computed width: Length = 8px + adjustment
    row &leaf(w: width, h: 10px)
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let adjustment = store.path("adjustment");
    assert!(store.set(adjustment, Length::Px(16.0).into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[adjustment],
                ..Default::default()
            },
        )
        .unwrap();
    let leaf = mount.named_node("leaf").unwrap();
    assert_eq!(
        tree.style(leaf).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(24.0)))
    );
    assert!(!store.set(adjustment, Length::Px(16.0).into()));
    assert!(store.set(adjustment, Length::Px(28.0).into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.style(leaf).unwrap().w,
        Some(AxisSizing::Fixed(Length::Px(36.0)))
    );
}

#[test]
fn non_linear_and_dimensionally_invalid_calc_programs_are_rejected() {
    for expression in ["4px * 2rem", "100% + true", "4fr + 8px", ".fit - 1dp"] {
        let source = format!("@fret(1)\nexport component Main() {{ row(w: {expression}) }}");
        assert!(
            FretBundle::compile_single_module(&source).is_err(),
            "{expression}"
        );
    }
}
