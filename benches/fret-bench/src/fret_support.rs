use std::{ops::Range, sync::Arc};

use fret_compiler::{CompileOptions, MemoryPackageFs, compile_package};
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    layout::{FlexDirection, LayoutPass, Length, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{
    DataStore, UiValue, ValueKey, parse_blueprint,
    patch::{
        CompiledModule, CustomTagSpec, MountOptions, MountedBlueprint, VirtualAdapterError,
        VirtualAdapters, VirtualAxis, VirtualAxisSize, VirtualAxisWindow, VirtualKeyOracle,
        VirtualRevision, VirtualWindowItem, VirtualWindowSnapshot,
    },
};
use fret_render::{Color, DrawList};

use crate::fixtures::{ROW_HEIGHT, row_label, row_window};

#[path = "fret/offscreen.rs"]
pub mod offscreen;

pub fn compile(source: &str, tags: &[CustomTagSpec]) -> Arc<CompiledModule> {
    parse_blueprint(source)
        .expect("valid benchmark source")
        .compile(tags)
        .expect("linked benchmark source")
}

pub fn compile_fretb(source: &str) -> Vec<u8> {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'bench'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text("src/main.fret", source);
    let output = compile_package(&fs, "", None, &CompileOptions::default());
    output
        .fretb
        .unwrap_or_else(|| panic!("encode benchmark ABI v1 .fretb: {:?}", output.diagnostics))
}

pub fn spawn_child(tree: &mut UiTree, parent: NodeId, kind: NodeKind, style: NodeStyle) -> NodeId {
    tree.spawn_child(parent, kind, style)
        .expect("valid benchmark parent")
}

pub fn text_cache() -> TextLayoutCache {
    cache_with_font(font_test_data::AHEM)
}

fn cache_with_font(font: &'static [u8]) -> TextLayoutCache {
    let mut cache = TextLayoutCache::new();
    let fonts = cache.font_collection_mut();
    let families = fonts.register_fonts(Blob::new(Arc::new(font)), None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    cache
}

pub fn layout_with_text(tree: &mut UiTree, text: &mut TextLayoutCache, viewport: (f32, f32)) {
    tree.layout(LayoutPass::new(ViewportMetrics::new(viewport.into())).with_text(text, 1.0));
}

#[derive(Debug)]
pub struct FrameOutput {
    pub text: TextLayoutCache,
    pub paint: PaintCache,
    pub list: DrawList,
}

impl Default for FrameOutput {
    fn default() -> Self {
        Self {
            text: cache_with_font(ttf_noto_sans::REGULAR),
            paint: PaintCache::new(),
            list: DrawList::new(),
        }
    }
}

impl FrameOutput {
    pub fn extract(&mut self, tree: &mut UiTree, root: NodeId, size: [u32; 2]) {
        layout_with_text(tree, &mut self.text, (size[0] as f32, size[1] as f32));
        extract_draw_list(
            tree,
            root,
            &mut self.text,
            &mut self.paint,
            1.0,
            &mut self.list,
        );
        tree.clear_dirty();
    }
}

const ADAPTER: &str = "rows";
const WINDOW_CAPACITY: usize = 48;
pub const WINDOW_OVERSCAN: usize = 2;

#[derive(Debug)]
struct RowKeys {
    count: usize,
    version: VirtualRevision,
}

impl VirtualKeyOracle for RowKeys {
    fn revision(&self) -> VirtualRevision {
        self.version
    }

    fn key_at(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<Option<ValueKey>, VirtualAdapterError> {
        if revision != self.version {
            return Err(VirtualAdapterError::StaleRevision);
        }
        Ok((axis == VirtualAxis::Row && index < self.count).then_some(ValueKey::I64(index as i64)))
    }

    fn index_of(
        &self,
        revision: VirtualRevision,
        axis: VirtualAxis,
        key: &ValueKey,
    ) -> Result<Option<usize>, VirtualAdapterError> {
        if revision != self.version {
            return Err(VirtualAdapterError::StaleRevision);
        }
        Ok(match (axis, key) {
            (VirtualAxis::Row, ValueKey::I64(index)) => usize::try_from(*index)
                .ok()
                .filter(|&index| index < self.count),
            _ => None,
        })
    }
}

fn snapshot(rows: usize, visible: Range<usize>, revision: u64) -> VirtualWindowSnapshot {
    let version = VirtualRevision {
        generation: 1,
        revision,
    };
    let band =
        visible.start.saturating_sub(WINDOW_OVERSCAN)..(visible.end + WINDOW_OVERSCAN).min(rows);
    assert!(band.len() <= WINDOW_CAPACITY);
    VirtualWindowSnapshot::new(
        version,
        Arc::new(RowKeys {
            count: rows,
            version,
        }),
        VirtualAxisWindow {
            count: rows,
            visible,
            sticky: vec![],
            pinned: vec![],
            sizes: VirtualAxisSize::Fixed(ROW_HEIGHT),
        },
        None,
        band.map(|index| VirtualWindowItem {
            row: index,
            column: None,
            value: UiValue::Object(Arc::new(
                [
                    ("label".into(), row_label(index).into()),
                    ("index".into(), UiValue::I64(index as i64)),
                ]
                .into(),
            )),
            fields: vec![],
        }),
    )
    .expect("sparse row snapshot")
}

#[derive(Debug)]
pub struct WindowedList {
    pub tree: UiTree,
    pub root: NodeId,
    pub viewport: NodeId,
    pub content: NodeId,
    pub rows: usize,
    pub visible: Range<usize>,
    store: DataStore,
    mount: MountedBlueprint,
    revision: u64,
}

impl WindowedList {
    pub fn new(rows: usize, size: [u32; 2]) -> Self {
        let total_height = rows as f32 * ROW_HEIGHT;
        let source = format!(
            r#"@fret(1)
export struct BenchRow {{
    label: String,
    index: Int,
}}
extern readonly rows: VirtualAdapter<BenchRow>
export component Main() {{
    scroll_view &viewport(
        key: "viewport",
        axis: .y,
        w: 100vw,
        h: 100vh,
    ) {{
        stack &content(
            key: "content",
            w: 100%,
            h: {total_height}px,
        ) {{
            for row in @virtual(rows, extent: {ROW_HEIGHT}px, capacity: 48, overscan: 2) {{
                text(
                    row.label,
                    anchor: .top_start,
                    offset_y: row.index * {ROW_HEIGHT}px,
                    w: 100%,
                    h: {ROW_HEIGHT}px,
                    font_size: 12px,
                    color: #ffffff,
                    bg: #23324b,
                )
            }}
        }}
    }}
}}"#
        );
        let program = compile(&source, &[]);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let visible = row_window(0.0, size[1] as f32, rows);
        let mut adapters = VirtualAdapters::default();
        adapters
            .insert(ADAPTER, snapshot(rows, visible.clone(), 1))
            .unwrap();
        let mount = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                adapters,
            )
            .unwrap();
        let root = mount.root();
        let viewport = tree
            .find_by_key(root, "viewport")
            .expect("authored viewport");
        let content = tree.find_by_key(root, "content").expect("authored content");
        Self {
            tree,
            root,
            viewport,
            content,
            rows,
            visible,
            store,
            mount,
            revision: 1,
        }
    }

    pub fn offset(&self) -> f32 {
        self.tree.scroll_offset(self.viewport)[1]
    }

    pub fn update_window(&mut self, height: u32) {
        let visible = row_window(self.offset(), height as f32, self.rows);
        if self.visible != visible {
            self.revision += 1;
            self.mount
                .set_virtual_adapter(ADAPTER, snapshot(self.rows, visible.clone(), self.revision))
                .unwrap();
            self.mount
                .flush(&mut self.tree, &mut self.store)
                .expect("virtual window publication");
            self.visible = visible;
        }
    }

    pub fn row_at(&self, index: usize) -> Option<NodeId> {
        self.tree.children(self.content).iter().copied().find(|&node| {
            matches!(self.mount.virtual_item_key(&self.tree, node), Some(fret_data::patch::VirtualItemKey::Row(ValueKey::I64(key))) if *key == index as i64)
        })
    }

    pub fn retained_nodes(&self) -> usize {
        self.tree.len()
    }

    pub fn check_visible(&self, frame: &FrameOutput) {
        assert!(self.retained_nodes() <= WINDOW_CAPACITY + 3);
        let row = self
            .row_at(self.visible.start)
            .expect("first visible authored row");
        let bounds = self.tree.visual_bounds(row).expect("positioned row");
        assert!(bounds.y < 1.0 && bounds.y >= -ROW_HEIGHT);
        assert!(!frame.list.commands().is_empty());
    }
}

pub fn set_path(store: &mut DataStore, name: &str, value: impl Into<UiValue>) {
    let path = store.path(name);
    assert!(store.set(path, value.into()));
}

pub fn retained_grid(tree: &mut UiTree) -> (NodeId, NodeId) {
    use crate::fixtures::GRID_FILL;

    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.flex_direction = FlexDirection::Column;
        }),
    );
    let cell = NodeStyle::default().with(|style| {
        style.width = Length::Px(9.0);
        style.height = Length::Px(7.0);
        style.flex_shrink = 0.0;
        style.background = Color::from_srgb8(GRID_FILL[0], GRID_FILL[1], GRID_FILL[2], 255);
    });
    let mut last = root;
    for _ in 0..99 {
        let row = spawn_child(tree, root, NodeKind::Box, NodeStyle::default());
        for _ in 0..100 {
            last = spawn_child(tree, row, NodeKind::Box, cell.clone());
        }
    }
    (root, last)
}
