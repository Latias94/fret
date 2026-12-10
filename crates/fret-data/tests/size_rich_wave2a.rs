#![cfg(feature = "source")]

use fret_core::{
    NodeKind, UiTree,
    layout::{AxisSizing, LayoutPass, Length, ViewportMetrics},
};
use fret_data::{DataStore, omega::OmegaBundle};

#[test]
fn mixed_grid_tracks_resolve_against_the_parent_span() {
    let bundle = OmegaBundle::compile_single_module(
        r#"@fret(1)
export component Main() {
    grid(w: 360px, h: 20px, cols: [80px, minmax(40px, 1fr), 20%], rows: [20px], align_x: .stretch) {
        row &fixed
        row &flex
        row &percent
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([360.0, 100.0])));
    for (name, x, w) in [
        ("fixed", 0.0, 80.0),
        ("flex", 80.0, 208.0),
        ("percent", 288.0, 72.0),
    ] {
        let rect = tree.bounds(mount.named_node(name).unwrap()).unwrap();
        assert!((rect.x - x).abs() < 0.01, "{name}: {rect:?}");
        assert!((rect.width - w).abs() < 0.01, "{name}: {rect:?}");
    }
}

#[test]
fn size_tokens_project_to_single_axes_and_cannot_be_used_as_scalars() {
    let source = r#"@fret(1)
const bound: Size = clamp(40px, 70px, 100px)
export component Main() { row &box(w: bound, h: .fit) }
"#;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let node = mount.named_node("box").unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([200.0; 2])));
    assert_eq!(tree.bounds(node).unwrap().width, 70.0);
    assert_ne!(
        tree.style(node).unwrap().h,
        Some(AxisSizing::Fixed(Length::Px(70.0)))
    );
    assert!(
        OmegaBundle::compile_single_module(&source.replace("w: bound", "w: bound + 1px")).is_err()
    );
}

#[test]
fn plain_structured_spans_preserve_ranges_and_require_typed_styles() {
    let source = r#"@fret(1)
export component Main() { rich_text &copy(rich([span("One"), span(" two", font_weight: 700)])) }
"#;
    let bundle = OmegaBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let Some(NodeKind::RichText(rich)) = tree.kind(mount.named_node("copy").unwrap()) else {
        panic!("expected rich text");
    };
    assert_eq!(rich.text, "One two");
    let bold = rich
        .spans
        .iter()
        .find(|span| span.weight.is_some())
        .unwrap();
    assert_eq!(bold.weight, Some(fret_core::text::FontWeight::new(700.0)));
    assert_eq!(bold.range, 3..7);
    for invalid in [
        "span(1)",
        r#"span("text", font_weight: true)"#,
        r#"span("text", font_weight: 400, font_weight: 700)"#,
    ] {
        let edited = source.replace(r#"span("One")"#, invalid);
        assert!(
            OmegaBundle::compile_single_module(&edited).is_err(),
            "{invalid}"
        );
    }
}
