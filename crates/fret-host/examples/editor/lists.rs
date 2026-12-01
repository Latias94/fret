use std::{iter::successors, ops::Range};

use fret_core::behaviors::SelectionMode;
use fret_core::layout::{AlignItems, Display, EdgeInsets, Length, Position};
use fret_core::text::TextStyle;
use fret_core::{InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PseudoState, UiTree};
use fret_data::patch::MountedBlueprint;
use fret_host::session::HostedSurface;
use fret_render::Color;
use fret_widgets::primitives::{Primitive, TreeItem, TreeView, Widgets};
use fret_widgets::virtual_list::{
    BandInsert, NodePool, PoolChange, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis,
};

use super::model::{GROUP_SIZE, GROUPS, SceneObject};
use super::{Result, set_label, token_color};

const TREE_ROW: f64 = 25.0;
const LOG_ROW: f64 = 23.0;
pub(super) const LOG_COUNT: usize = 100_000;

pub(super) struct VirtualRows {
    pub panel: NodeId,
    pub axis: VirtualAxis,
    pub pool: NodePool<usize>,
    pub offset: f64,
    pub height: f64,
    pub window: Range<usize>,
}

impl VirtualRows {
    fn new(panel: NodeId, axis: VirtualAxis) -> Self {
        Self {
            panel,
            axis,
            pool: NodePool::default(),
            offset: 0.0,
            height: 0.0,
            window: 0..0,
        }
    }

    pub fn limit(&self) -> f64 {
        (self.axis.total_size() - self.height).max(0.0)
    }

    fn input(&mut self, tree: &UiTree, event: Option<&InputEvent>, response: &mut InputResponse) {
        if let (Some([_, dy]), Some(target)) =
            (event.and_then(InputEvent::scroll_delta), response.target)
            && dy != 0.0
            && successors(Some(target), |&node| tree.parent(node)).any(|node| node == self.panel)
        {
            self.offset = (self.offset + f64::from(dy)).clamp(0.0, self.limit());
            response.consumed = true;
        }
    }

    fn sync(
        &mut self,
        ui: &mut HostedSurface,
        anchor: ScrollAnchor,
        overscan: usize,
        mut bind: impl FnMut(&mut UiTree, &mut Widgets, NodeId, usize),
    ) {
        let height = ui
            .tree
            .bounds(self.panel)
            .map_or(0.0, |rect| f64::from(rect.height));
        let follow = anchor == ScrollAnchor::End && self.offset >= self.limit();
        self.height = height;
        if follow {
            self.offset = self.limit();
        }
        let scroll = self.axis.begin_frame(self.offset, self.height, anchor);
        let plan = self.axis.plan(&scroll, overscan, &[], &[]);
        self.offset = plan.scroll_offset;

        if self.window != plan.window {
            let panel = self.panel;
            let widgets = &mut ui.widgets;
            self.pool
                .reconcile(&mut ui.tree, plan.window.clone(), |tree, change| {
                    let (node, key) = match change {
                        PoolChange::Bind { node, key, .. } => (node, Some(*key)),
                        PoolChange::Remove { node, .. } => (node, None),
                    };
                    // Hierarchy slots own one registered TreeView subtree.
                    if let Some(&child) = tree.children(node).first() {
                        let _ = widgets.remove(tree, child);
                    }
                    if let Some(key) = key {
                        tree.append_child(panel, node).expect("virtual row parent");
                        bind(tree, widgets, node, key);
                    }
                });
            self.window = plan.window;
        }

        for key in self.window.clone() {
            let node = self.pool.get(&key).expect("planned row");
            let start = self.axis.prefix(key);
            let top = Length::Px((start - self.offset) as f32);
            let height = Length::Px((self.axis.prefix(key + 1) - start) as f32);
            let style = ui.tree.style(node).expect("pooled row style");
            if style.inset.top != top || style.height != height {
                let style = style.clone().with(|style| {
                    style.position = Position::Absolute;
                    style.width = Length::Percent(100.0);
                    style.height = height;
                    style.inset = EdgeInsets {
                        top,
                        start: Length::Px(0.0),
                        ..EdgeInsets::default()
                    };
                });
                ui.tree
                    .node_mut(node)
                    .and_then(|mut node| node.set_style(style))
                    .expect("pooled row layout");
            }
        }
    }
}

#[derive(Clone, Copy)]
struct RowColors {
    text: Color,
    muted: Color,
    accent: Color,
    selected: Color,
    warning: Color,
}

impl RowColors {
    fn new(ui: &HostedSurface, mount: &MountedBlueprint) -> Result<Self> {
        let color = |name| token_color(&ui.store, mount, name);
        Ok(Self {
            text: color("$text.primary")?,
            muted: color("$text.muted")?,
            accent: color("$accent.primary")?,
            selected: color("$accent.subtle")?,
            warning: color("$status.warning")?,
        })
    }
}

pub(super) struct Hierarchy {
    pub rows: VirtualRows,
    pub open: Vec<bool>,
    colors: RowColors,
}

impl Hierarchy {
    pub fn new(ui: &HostedSurface, mount: &MountedBlueprint, panel: NodeId) -> Result<Self> {
        let sizes =
            SegmentTree::new(vec![TREE_ROW * GROUP_SIZE as f64; GROUPS]).expect("sector heights");
        let axis = VirtualAxis::new(GROUPS, 1, SizeModel::Variable(sizes)).expect("sector axis");
        Ok(Self {
            rows: VirtualRows::new(panel, axis),
            open: vec![true; GROUPS],
            colors: RowColors::new(ui, mount)?,
        })
    }

    pub fn row(&self, ui: &HostedSurface, id: usize) -> Option<NodeId> {
        let group = self.rows.pool.get(&(id / GROUP_SIZE))?;
        ui.widgets
            .tree_row(*ui.tree.children(group).first()?, &id.to_string())
    }

    pub fn input(
        &mut self,
        ui: &HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) -> Option<usize> {
        event?;
        self.rows.input(&ui.tree, event, response);
        let node = ui.tree.input_activation()?;
        let key = ui.tree.key(node)?;
        let id = key.parse::<usize>().ok()?;
        let group = self.rows.pool.get(&(id / GROUP_SIZE))?;
        let outline = *ui.tree.children(group).first()?;
        (ui.widgets.tree_row(outline, key) == Some(node)
            && ui.widgets.tree_selection(outline)?.contains(key))
        .then_some(id)
    }

    pub fn select(&self, ui: &mut HostedSurface, previous: usize, selected: usize) {
        for (id, is_selected) in [(previous, false), (selected, true)] {
            if let Some(row) = self.row(ui, id) {
                set_selected(&mut ui.tree, row, is_selected, self.colors.selected);
            }
        }
    }

    pub fn sync(&mut self, ui: &mut HostedSurface, objects: &[SceneObject], selected: usize) {
        let frame =
            self.rows
                .axis
                .begin_frame(self.rows.offset, self.rows.height, ScrollAnchor::Start);
        for group in self.rows.window.clone() {
            let row = self
                .row(ui, group * GROUP_SIZE)
                .expect("mounted sector row");
            let branch = ui.tree.parent(row).expect("sector branch");
            let children = ui.tree.children(branch)[1];
            let expanded = ui
                .tree
                .style(children)
                .is_some_and(|style| style.display != Display::None);
            if self.open[group] != expanded {
                self.open[group] = expanded;
                let row_count = if expanded { GROUP_SIZE } else { 1 };
                self.rows
                    .axis
                    .resize(group, row_count as f64 * TREE_ROW)
                    .expect("sector band");
            }
        }
        self.rows.offset = self.rows.axis.plan(&frame, 0, &[], &[]).scroll_offset;

        let open = &self.open;
        let colors = self.colors;
        // Each resident band is a real expandable TreeView with ten scene nodes.
        self.rows
            .sync(ui, ScrollAnchor::Start, 1, |tree, widgets, slot, group| {
                let first = group * GROUP_SIZE;
                let item = |id: usize| TreeItem {
                    key: id.to_string().into(),
                    label: objects[id].name().into(),
                    expanded: id == first && open[group],
                    children: Vec::new(),
                };
                let outline = widgets
                    .spawn(
                        tree,
                        Some(slot),
                        Primitive::TreeView(TreeView::new(
                            vec![TreeItem {
                                children: (first + 1..first + GROUP_SIZE).map(item).collect(),
                                ..item(first)
                            }],
                            SelectionMode::Single,
                        )),
                        NodeStyle::default().with(|style| {
                            style.width = Length::Percent(100.0);
                        }),
                    )
                    .expect("sector outline");
                for id in first..first + GROUP_SIZE {
                    let row = widgets
                        .tree_row(outline, &id.to_string())
                        .expect("sector row");
                    let style = tree.style(row).expect("row style").with(|style| {
                        style.height = Length::Px(TREE_ROW as f32);
                        style.flex_shrink = 0.0;
                        style.align_items = AlignItems::CENTER;
                        style.gap = Length::Px(5.0);
                        style.padding = EdgeInsets {
                            start: Length::Px(if id == first { 8.0 } else { 23.0 }),
                            ..EdgeInsets::ZERO
                        };
                    });
                    tree.node_mut(row)
                        .and_then(|mut node| node.set_style(style))
                        .expect("sector row layout");
                    let fret_widgets::TreeRowParts { fold, label, .. } =
                        widgets.tree_row_parts(row).expect("sector row parts");
                    text_style(tree, fold.expect("sector fold"), 13.0, colors.accent);
                    text_style(
                        tree,
                        label.expect("sector label"),
                        13.0,
                        if id == first {
                            colors.text
                        } else {
                            colors.muted
                        },
                    );
                    set_selected(tree, row, id == selected, colors.selected);
                }
            });
    }
}

fn set_selected(tree: &mut UiTree, row: NodeId, selected: bool, color: Color) {
    tree.set_pseudo_state(row, PseudoState::SELECTED, selected);
    tree.node_mut(row)
        .and_then(|mut node| node.set_background(if selected { color } else { Color::TRANSPARENT }))
        .expect("sector row color");
}

pub(super) struct Console {
    pub rows: VirtualRows,
    pub count: usize,
    pub variable: bool,
    colors: RowColors,
}

impl Console {
    pub fn new(ui: &HostedSurface, mount: &MountedBlueprint, panel: NodeId) -> Result<Self> {
        let mut rows = VirtualRows::new(panel, log_axis(LOG_COUNT, true));
        rows.offset = rows.limit();
        Ok(Self {
            rows,
            count: LOG_COUNT,
            variable: true,
            colors: RowColors::new(ui, mount)?,
        })
    }

    pub fn input(
        &mut self,
        ui: &HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) {
        self.rows.input(&ui.tree, event, response);
    }

    pub fn latest(&mut self) {
        self.rows.offset = self.rows.limit();
    }

    pub fn append(&mut self, ui: &mut HostedSurface) {
        let rows = &mut self.rows;
        let frame = rows
            .axis
            .begin_frame(rows.offset, rows.height, ScrollAnchor::End);
        let sizes = [log_height(self.count)];
        rows.axis
            .append(if self.variable {
                BandInsert::Variable(&sizes)
            } else {
                BandInsert::Uniform(1)
            })
            .expect("log append");
        self.count += 1;
        rows.offset = rows.axis.plan(&frame, 0, &[], &[]).scroll_offset;
        set_label(
            &mut ui.store,
            "editor.log_count",
            format!("{} entries", self.count),
        );
    }

    pub fn toggle_mode(&mut self, ui: &mut HostedSurface) {
        let rows = &mut self.rows;
        let follow = rows.offset >= rows.limit();
        let key = rows.axis.lookup(rows.offset);
        let within = rows.offset - rows.axis.prefix(key);
        self.variable = !self.variable;
        rows.axis = log_axis(self.count, self.variable);
        rows.offset = if follow {
            rows.limit()
        } else {
            let start = rows.axis.prefix(key);
            let band = rows.axis.prefix(key + 1) - start;
            (start + within.min((band - 1.0).max(0.0))).min(rows.limit())
        };
        for key in rows.window.clone() {
            let node = rows.pool.get(&key).expect("mounted log row");
            log_label(&mut ui.tree, node, key, self.variable, self.colors);
        }
        set_label(
            &mut ui.store,
            "editor.row_mode",
            if self.variable {
                "Uniform rows"
            } else {
                "Variable rows"
            },
        );
    }

    pub fn sync(&mut self, ui: &mut HostedSurface) {
        let (variable, colors) = (self.variable, self.colors);
        self.rows
            .sync(ui, ScrollAnchor::End, 3, |tree, _, node, key| {
                tree.node_mut(node)
                    .and_then(|mut node| {
                        node.set_style(NodeStyle::default().with(|style| {
                            style.padding = EdgeInsets {
                                start: Length::Px(10.0),
                                top: Length::Px(3.0),
                                ..EdgeInsets::ZERO
                            };
                        }))
                    })
                    .expect("log row padding");
                log_label(tree, node, key, variable, colors);
            });
    }
}

fn log_height(index: usize) -> f64 {
    if index.is_multiple_of(13) {
        LOG_ROW + 16.0
    } else {
        LOG_ROW
    }
}

fn log_axis(count: usize, variable: bool) -> VirtualAxis {
    let sizes = if variable {
        SizeModel::Variable(
            SegmentTree::new((0..count).map(log_height).collect()).expect("log row heights"),
        )
    } else {
        SizeModel::Uniform(LOG_ROW)
    };
    VirtualAxis::new(count, 1, sizes).expect("log axis")
}

fn log_label(tree: &mut UiTree, node: NodeId, key: usize, variable: bool, colors: RowColors) {
    let warning = key.is_multiple_of(13);
    let (message, color) = if warning {
        ("WARN  Asset upload retried", colors.warning)
    } else if key.is_multiple_of(3) {
        ("INFO  Scene chunk ready", colors.text)
    } else {
        ("TRACE Render submission completed", colors.muted)
    };
    let detail = if warning && variable {
        "\n            Recovered from the staging cache"
    } else {
        ""
    };
    tree.node_mut(node)
        .and_then(|mut node| {
            node.set_kind(NodeKind::Text(
                format!("{:06}    {message}{detail}", key + 1).into(),
            ))
        })
        .expect("log row content");
    text_style(tree, node, 13.0, color);
}

fn text_style(tree: &mut UiTree, node: NodeId, size: f32, color: Color) {
    let _ = tree
        .node_mut(node)
        .is_ok_and(|mut node| node.apply_property("text-color", &fret_core::UiValue::Color(color)));
    tree.node_mut(node)
        .and_then(|mut node| {
            node.set_text_style(Some(TextStyle::default().with(|style| {
                style.font_size = Length::Px(size);
                style.wrap = false;
            })))
        })
        .expect("list text style");
}

#[cfg(test)]
#[test]
fn editor_virtual_rows_scroll_with_wheel_and_precise_trackpad_deltas() {
    use fret_core::PointerId;
    use fret_core::input::{PointerPhase, ScrollPhase};

    let mut tree = UiTree::new();
    let panel = tree.spawn(NodeKind::Box, NodeStyle::default());
    let row = tree
        .spawn_child(panel, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let mut rows = VirtualRows::new(panel, log_axis(9, false));
    rows.height = 80.0;
    let mut scroll = |phase: PointerPhase| {
        let event = phase.at(PointerId::Mouse, [5.0, 5.0]);
        let mut response = InputResponse {
            target: Some(row),
            ..Default::default()
        };
        rows.input(&tree, Some(&event), &mut response);
        (rows.offset, response.consumed)
    };
    let trackpad = |dy, phase| PointerPhase::TrackpadScroll([0.0, dy], Default::default(), phase);
    assert_eq!(
        scroll(PointerPhase::Wheel([0.0, 20.0], Default::default())),
        (20.0, true)
    );
    assert_eq!(scroll(trackpad(-3.5, ScrollPhase::Moved)), (16.5, true));
    assert_eq!(scroll(trackpad(0.0, ScrollPhase::Ended)), (16.5, false));
    assert_eq!(
        scroll(trackpad(10.0, ScrollPhase::Cancelled)),
        (16.5, false)
    );
}
