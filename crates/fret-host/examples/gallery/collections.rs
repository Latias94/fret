use fret_base::{RowKey, UiSurfaceRuntime};
use fret_core::{
    InputEvent, InputResponse, NodeId, PathId, PseudoState, UiTree, UiValue, layout::Length,
    semantics::SemanticActionRequest, text::TextVerticalAlign,
};
use fret_data::{
    BlueprintError, DataStore,
    frame::SurfaceFrameInput,
    patch::{MountDelta, MountedBlueprint},
};
use fret_grid::{DATA_GRID_TAG, GridItem, GridMounts, GridSection, GridSlot, PoolChange};
use fret_render::Color;
use fret_table::{
    ColumnDef, DATA_TABLE_TAG, Row, TableNodeChange, TableWindow, Tables, WindowRequest,
};

use super::{Result, text};

pub(super) const EXPORTS: [(&str, &str, &str); 2] = [
    ("review", "Review.png", "Ready"),
    ("draft", "Draft.jpeg", "Saved"),
];
const OLDER_EXPORTS: [(&str, &str, &str); 2] = [
    ("cover", "Cover.png", "Archived"),
    ("contact-sheet", "Contact sheet.jpeg", "Saved"),
];
pub(super) const PREVIEWS: [(&str, &str); 2] =
    [("hero-preview", "HERO"), ("detail-preview", "DETAIL")];
pub(super) const EXPORT_COLUMNS: [(u64, &str); 2] = [(1, "Export"), (2, "State")];

#[derive(Default)]
pub(super) struct GalleryCollections {
    tables: Tables,
    grids: GridMounts,
    table_node: Option<NodeId>,
    grid_node: Option<NodeId>,
    table_window: Option<TableWindow>,
    page_path: Option<PathId>,
    page: usize,
    bound_page: Option<usize>,
    grid_seeded: bool,
    input: Option<SurfaceFrameInput>,
    geometry: Option<[[f32; 2]; 2]>,
    palette: Option<Palette>,
    rtl: bool,
    layout_pending: bool,
    dirty: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Palette {
    row: Color,
    tile: Color,
    selected: Color,
    line: Color,
    focus: Color,
    ink: Color,
}

impl Palette {
    fn read(tree: &UiTree, mount: &MountedBlueprint) -> Result<Self> {
        let style = |name| {
            mount
                .named_node(name)
                .and_then(|node| tree.style(node))
                .ok_or_else(|| format!("missing collection style {name}"))
        };
        let row = style("collection_row_style")?;
        let tile = style("collection_tile_style")?;
        let selected = style("collection_selected_style")?;
        Ok(Self {
            row: row.background,
            tile: tile.background,
            selected: selected.background,
            line: row.border_color,
            focus: selected.border_color,
            ink: row.text_color,
        })
    }
}

impl GalleryCollections {
    pub(super) fn frame(&mut self, input: SurfaceFrameInput) {
        self.layout_pending |= self.input.is_none_or(|old| old.viewport != input.viewport);
        self.input = Some(input);
    }

    pub(super) fn frame_input(&self) -> Option<SurfaceFrameInput> {
        self.input
    }

    pub(super) fn apply_delta(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        delta: &MountDelta,
    ) -> std::result::Result<(), BlueprintError> {
        self.tables
            .apply_delta(tree, store, Some(mount), delta, |_, _| {});
        let problems = self
            .grids
            .apply_delta(tree, store, Some(mount), delta, |_, _| {});
        if self
            .table_node
            .is_some_and(|id| self.tables.get(id).is_none())
        {
            self.table_node = None;
            self.table_window = None;
            self.bound_page = None;
        }
        if self
            .grid_node
            .is_some_and(|id| self.grids.get(id).is_none())
        {
            self.grid_node = None;
            self.grid_seeded = false;
        }
        for &node in delta.spawned.iter().chain(&delta.props_changed) {
            match (mount.tag(node), tree.key(node)) {
                (_, Some("collections_page")) => {
                    self.page_path = mount.module_local_path(store, node, "export_page");
                }
                (Some(tag), Some("data_table_viewport")) if tag == DATA_TABLE_TAG.tag => {
                    self.table_node = Some(node);
                    self.layout_pending = true;
                    self.dirty = true;
                }
                (Some(tag), Some("data_grid_viewport")) if tag == DATA_GRID_TAG.tag => {
                    self.grid_node = Some(node);
                    self.layout_pending = true;
                    self.dirty = true;
                }
                _ => {}
            }
        }
        problems
            .into_iter()
            .next()
            .map_or(Ok(()), |(node, problem)| {
                Err(BlueprintError::new(
                    mount.source_span(node).unwrap_or_default(),
                    problem.to_string(),
                ))
            })
    }

    pub(super) fn sync(
        &mut self,
        runtime: &mut UiSurfaceRuntime<'_>,
        mount: &MountedBlueprint,
    ) -> Result<()> {
        let (Some(table_id), Some(grid_id), Some(input)) =
            (self.table_node, self.grid_node, self.input)
        else {
            return Ok(());
        };
        let page = usize::from(
            self.page_path
                .and_then(|path| runtime.frame.store.get(path))
                .and_then(UiValue::as_i64)
                == Some(2),
        );
        self.dirty |= self.page != page;
        self.page = page;
        let tree = &mut *runtime.frame.tree;
        let rtl = tree.root_direction() == fret_core::layout::Direction::Rtl;
        let palette = Palette::read(tree, mount)?;
        let viewport = |tree: &UiTree| {
            [table_id, grid_id].map(|id| {
                tree.content_bounds(id)
                    .map_or([0.0; 2], |bounds| [bounds.width, bounds.height])
            })
        };
        if self.layout_pending {
            input.layout(tree, runtime.frame.text);
            self.layout_pending = false;
            if let Some(table) = self.tables.get_mut(table_id) {
                table.settle_focus(tree);
            }
            if let Some(grid) = self.grids.get_mut(grid_id) {
                grid.settle_focus(tree);
            }
        }
        let geometry = viewport(tree);
        if !self.dirty
            && self.geometry == Some(geometry)
            && self.palette == Some(palette)
            && self.rtl == rtl
        {
            if let Some(table) = self.tables.get_mut(table_id) {
                table.settle_focus(tree);
            }
            if let Some(grid) = self.grids.get_mut(grid_id) {
                grid.settle_focus(tree);
            }
            return Ok(());
        }
        if geometry
            .iter()
            .any(|[width, height]| *width <= 0.0 || *height <= 0.0)
        {
            return Ok(());
        }
        let [table_extent, grid_extent] = geometry;
        let table = self
            .tables
            .get_mut(table_id)
            .ok_or("missing gallery table")?;
        let exports = if self.page == 0 {
            &EXPORTS
        } else {
            &OLDER_EXPORTS
        };
        let [name_key, state_key] = EXPORT_COLUMNS.map(|(id, _)| RowKey::Uint(id).focus_key());
        if self.bound_page != Some(self.page) {
            table.table.set_rows(
                exports
                    .iter()
                    .copied()
                    .map(|(id, name, status)| {
                        let mut row = Row::new(id);
                        row.cells.extend([
                            (name_key.as_str().into(), text(name)),
                            (state_key.as_str().into(), text(status)),
                        ]);
                        row
                    })
                    .collect(),
            )?;
            let _ = table.table.select_row(exports[0].0, false, false);
            self.table_window = None;
            self.bound_page = Some(self.page);
        }
        if self.geometry.is_none_or(|old| old[0][0] != table_extent[0])
            || table.table.columns().is_empty()
            || self.rtl != rtl
        {
            let column_width = table_extent[0] * 0.5;
            let mut columns = [name_key.as_str(), state_key.as_str()];
            if rtl {
                columns.reverse();
            }
            table
                .table
                .set_columns(columns.map(|key| ColumnDef::new(key, column_width)).into())?;
        }
        let mut scroll = self
            .table_window
            .as_ref()
            .map_or([0.0; 2], |window| window.scroll);
        if let Some(y) = table.take_scroll_request() {
            scroll[1] = y;
        }
        let window = table.table.window(WindowRequest {
            viewport: table_extent.map(f64::from),
            scroll,
            ..Default::default()
        });
        table.reconcile_nodes(tree, &window, |tree, change| {
            if let TableNodeChange::Cell(PoolChange::Bind { key, node, .. }) = change
                && let Some((_, name, status)) =
                    exports.iter().find(|(id, _, _)| *id == key.row.as_str())
            {
                let caption = if key.column.as_str() == name_key {
                    name
                } else {
                    status
                };
                let _ = tree
                    .node_mut(node)
                    .and_then(|mut node| node.set_text(*caption));
            }
        })?;
        for row in &window.rows {
            let Some(node) = table.row_node(&row.row.key) else {
                continue;
            };
            let selected = tree.pseudo_state(node).contains(PseudoState::SELECTED);
            tree.set_control_activation(node, true);
            let mut row_node = tree.node_mut(node)?;
            row_node.set_background(if selected {
                palette.selected
            } else {
                palette.row
            })?;
            let _ = row_node.apply_property("border-color", &UiValue::Color(palette.line));
            let _ = row_node.apply_property(
                "border-bottom-width",
                &UiValue::I64(i64::from(row.index + 1 != exports.len())),
            );
        }
        // Text styling follows the active palette, including already resident pooled cells.
        for row in &window.rows {
            let fret_table::TableRowKey::Data(key) = &row.row.key else {
                continue;
            };
            for column in &window.columns {
                if let Some(node) = table.cell_node(&fret_table::CellKey {
                    row: key.clone(),
                    column: column.key.clone(),
                }) {
                    style_caption(tree, node, palette.ink, false)?;
                }
            }
        }
        self.table_window = Some(window);

        let grid = self.grids.get_mut(grid_id).ok_or("missing gallery grid")?;
        if !self.grid_seeded {
            grid.set_sections(vec![GridSection {
                items: PREVIEWS
                    .into_iter()
                    .map(|(id, label)| GridItem {
                        key: id.into(),
                        value: text(label),
                    })
                    .collect(),
                ..Default::default()
            }])?;
            self.grid_seeded = true;
        }
        grid.set_viewport(grid_extent.map(f64::from))?;
        let plan = grid.sync_nodes(tree, grid_id, &[], |tree, change| {
            if let PoolChange::Bind {
                key: GridSlot::Item(key),
                node,
                ..
            } = change
                && let Some((id, caption)) =
                    PREVIEWS.iter().find(|(id, _)| Some(*id) == key.as_str())
            {
                let _ = tree.node_mut(node).and_then(|mut node| {
                    node.set_key(*id)?;
                    node.set_text(*caption)
                });
            }
        })?;
        for tile in &plan.tiles {
            if let Some(id) = grid.node(&tile.slot) {
                let selected = tree.pseudo_state(id).contains(PseudoState::SELECTED);
                style_caption(tree, id, palette.ink, true)?;
                let mut node = tree.node_mut(id)?;
                node.set_background(if selected {
                    palette.selected
                } else {
                    palette.tile
                })?;
                node.set_border(
                    1.0,
                    if selected {
                        palette.focus
                    } else {
                        palette.line
                    },
                )?;
                let _ = node.apply_property("radius", &8.into());
            }
        }
        input.layout(tree, runtime.frame.text);
        if let Some(table) = self.tables.get_mut(table_id) {
            table.settle_focus(tree);
        }
        if let Some(grid) = self.grids.get_mut(grid_id) {
            grid.settle_focus(tree);
        }
        self.geometry = Some(geometry);
        self.palette = Some(palette);
        self.rtl = rtl;
        self.dirty = false;
        Ok(())
    }

    pub(super) fn input_before(&mut self, tree: &mut UiTree, event: &InputEvent) -> bool {
        let handled = self
            .table_node
            .and_then(|id| self.tables.get_mut(id))
            .zip(self.table_window.as_ref())
            .is_some_and(|(table, window)| table.handle_row_key(tree, window, event));
        self.dirty |= handled;
        handled
    }

    pub(super) fn input_after(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        event: &InputEvent,
        response: &mut InputResponse,
    ) {
        if let Some(grid) = self.grid_node.and_then(|id| self.grids.get_mut(id)) {
            self.dirty |= grid.handle_selection_input(tree, event, response);
        }
        if let Some(table) = self.table_node.and_then(|id| self.tables.get_mut(id)) {
            self.dirty |= table.handle_input(tree, event, response);
        }
        if matches!(
            event,
            InputEvent::PointerUp {
                button: fret_core::PointerButton::Primary,
                ..
            }
        ) && let Some(target) = tree.input_activation()
            && let Some(table) = self.table_node.and_then(|id| self.tables.get_mut(id))
            && let Some(row) = self
                .table_window
                .iter()
                .flat_map(|window| &window.rows)
                .find(|row| table.row_node(&row.row.key) == Some(target))
            && let fret_table::TableRowKey::Data(key) = &row.row.key
        {
            let modifiers = tree.input_modifiers();
            let primary = tree.shortcut_platform().is_primary(modifiers);
            self.dirty |= table.table.select_row(key, modifiers.shift, primary);
            response.consumed = true;
        }
        if self.dirty {
            tree.request_anim_frame(root);
        }
    }

    pub(super) fn semantic_action(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        request: SemanticActionRequest,
    ) -> bool {
        let handled = self
            .table_node
            .and_then(|id| self.tables.get_mut(id))
            .is_some_and(|table| table.handle_row_action(tree, root, request));
        self.dirty |= handled;
        handled
    }
}

fn style_caption(tree: &mut UiTree, id: NodeId, ink: Color, centered: bool) -> Result<()> {
    let mut node = tree.node_mut(id)?;
    node.set_text_color(ink)?;
    let _ = node.apply_property("font-size", &13.into());
    let _ = node.apply_property(
        "font-family",
        &"Inter Variable, Noto Sans, sans-serif".into(),
    );
    let _ = node.apply_property("font-variant-numeric", &"tabular".into());
    let _ = node.apply_property("wrap", &false.into());
    let _ = node.apply_property("text-overflow", &"ellipsis".into());
    if centered {
        let _ = node.apply_property("text-align", &"center".into());
    } else {
        let _ = node.apply_property("pointer-filter", &"ignore-tree".into());
        node.edit_style(|style| {
            style.padding.left = Some(Length::Px(12.0));
            style.padding.right = Some(Length::Px(12.0));
        })?;
    }
    let _ = tree.set_text_vertical_align(id, Some(TextVerticalAlign::Center));
    Ok(())
}
