#![forbid(unsafe_code)]

use std::sync::Arc;

use fret_core::{
    UiTree,
    layout::{LayoutPass, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{
    DataStore, SandboxPolicy,
    patch::{CompiledIr, MountOptions},
    schema::EngineSchemaManifest,
};
use fret_render::DrawList;

fn main() {
    let bytes = include_bytes!("../page.fretb");
    let pins = EngineSchemaManifest::from_json(include_str!("../schema.json")).unwrap();
    let module =
        CompiledIr::load_fretb(bytes, &pins, &[], &SandboxPolicy::trusted(), None).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for card in 0..64 {
        let label = store.path(&format!("label_{card}"));
        assert!(store.set(
            label,
            format!("Channel {card:02} ready for monitoring").into()
        ));
    }
    let mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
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
