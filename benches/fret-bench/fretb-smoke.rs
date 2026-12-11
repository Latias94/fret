#![forbid(unsafe_code)]

use std::sync::Arc;

use fret_core::{
    UiTree,
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{
    DataStore,
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::DrawList;

fn main() {
    let bytes = include_bytes!("../page.fretb");
    let options = BundleMountOptions::default();
    let bundle = FretBundle::from_fretb(bytes, &options.profile).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let extern_paths: Vec<_> = (0..64)
        .map(|card| {
            let label = store.path(&format!("label_{card}"));
            assert!(store.set(
                label,
                format!("Channel {card:02} ready for monitoring").into()
            ));
            label
        })
        .collect();
    let mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &extern_paths,
                ..Default::default()
            },
        )
        .unwrap();
    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let fonts = text.font_collection_mut();
    let font: &[u8] = include_bytes!("../font.ttf");
    let families = fonts.register_fonts(Blob::new(Arc::new(font)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([960.0, 768.0])).with_text(&mut text, 1.0));
    extract_draw_list(
        &tree,
        mount.root(),
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    assert_eq!(tree.len(), 194);
    assert!(list.commands().len() >= 128);
    assert!(list.glyphs().len() >= 64 * 20);
    println!(
        "{{\"nodes\":{},\"draw_commands\":{},\"glyph_instances\":{},\"archive_bytes\":{}}}",
        tree.len(),
        list.commands().len(),
        list.glyphs().len(),
        bytes.len()
    );
}
