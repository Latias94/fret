use std::{collections::BTreeMap, iter::successors, ops::Range, sync::Arc};

use fret_core::layout::{EdgeInsets, Length, Position};
use fret_core::text::TextStyle;
use fret_core::{InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PathId, UiTree, UiValue};
use fret_data::patch::MountedBlueprint;
use fret_host::session::HostedSurface;
use fret_render::Color;
use fret_widgets::virtual_list::{
    BandInsert, NodePool, PoolChange, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis,
};

use super::model::{GROUP_SIZE, SceneObject};
use super::{Result, set_label, token_color};

pub(super) const NODES_PER_TREE_ROW: usize = 4;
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
        mut bind: impl FnMut(&mut UiTree, NodeId, usize),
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
            self.pool
                .reconcile(&mut ui.tree, plan.window.clone(), |tree, change| {
                    let (node, key) = match change {
                        PoolChange::Bind { node, key, .. } => (node, Some(*key)),
                        PoolChange::Remove { node, .. } => (node, None),
                    };
                    if let Some(key) = key {
                        tree.append_child(panel, node).expect("virtual row parent");
                        bind(tree, node, key);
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
    warning: Color,
    error: Color,
    success: Color,
}

impl RowColors {
    fn new(ui: &HostedSurface, mount: &MountedBlueprint) -> Result<Self> {
        let color = |name| token_color(&ui.store, mount, name);
        Ok(Self {
            text: color("$text.primary")?,
            warning: color("$status.warning")?,
            error: color("$status.danger")?,
            success: color("$status.success")?,
        })
    }
}

pub(super) struct Hierarchy {
    pub outline: NodeId,
    pub panel: NodeId,
    content: NodeId,
    fixed_nodes: usize,
}

impl Hierarchy {
    pub fn model_rows(objects: &[SceneObject]) -> UiValue {
        const PARENTS: [Option<usize>; GROUP_SIZE] = [
            None,
            Some(0),
            Some(1),
            Some(2),
            Some(2),
            Some(1),
            Some(5),
            Some(5),
            Some(0),
            Some(8),
        ];
        UiValue::List(
            objects
                .iter()
                .map(|object| {
                    let slot = object.id % GROUP_SIZE;
                    let start = object.id - slot;
                    let parent = PARENTS[slot]
                        .map(|parent| (start + parent).to_string().as_str().into())
                        .unwrap_or_default();
                    UiValue::Object(Arc::new(BTreeMap::from([
                        ("id".into(), object.id.to_string().as_str().into()),
                        ("label".into(), object.name.as_str().into()),
                        ("parent".into(), parent),
                        (
                            "expanded".into(),
                            UiValue::Bool(PARENTS.contains(&Some(slot))),
                        ),
                    ])))
                })
                .collect(),
        )
    }

    pub fn new(
        ui: &HostedSurface,
        outline: NodeId,
        panel: NodeId,
        fixed_nodes: usize,
    ) -> Result<Self> {
        let first = ui
            .widgets
            .tree_row(outline, "0")
            .ok_or("initial outliner row")?;
        let content = ui.tree.parent(first).ok_or("virtual outliner content")?;
        Ok(Self {
            outline,
            panel,
            content,
            fixed_nodes,
        })
    }

    pub fn row(&self, ui: &HostedSurface, id: usize) -> Option<NodeId> {
        ui.widgets.tree_row(self.outline, &id.to_string())
    }

    pub fn resident<'a>(&self, ui: &'a HostedSurface) -> &'a [NodeId] {
        ui.tree.children(self.content)
    }

    pub fn node_budget(&self, ui: &HostedSurface) -> usize {
        self.fixed_nodes + self.resident(ui).len() * NODES_PER_TREE_ROW
    }
}

pub(super) struct Console {
    pub rows: VirtualRows,
    pub count: usize,
    pub variable: bool,
    colors: RowColors,
    filter_paths: [PathId; 5],
    filter: LogFilter,
    indices: Option<Vec<usize>>,
}

#[derive(PartialEq, Eq)]
struct LogFilter {
    query: String,
    levels: [bool; 4],
}

impl Default for LogFilter {
    fn default() -> Self {
        Self {
            query: String::new(),
            levels: [true; 4],
        }
    }
}

impl Console {
    pub fn new(ui: &HostedSurface, mount: &MountedBlueprint, panel: NodeId) -> Result<Self> {
        let mut rows = VirtualRows::new(panel, log_axis(0..LOG_COUNT, true));
        rows.offset = rows.limit();
        let instance = ui
            .tree
            .find_by_key(ui.root, "search")
            .and_then(|node| mount.instance(node))
            .ok_or("LogConsole stateful instance")?;
        let filter_path = |name| {
            mount
                .local_path_for("LogConsole", instance, name)
                .ok_or("LogConsole filter binding")
        };
        Ok(Self {
            rows,
            count: LOG_COUNT,
            variable: true,
            colors: RowColors::new(ui, mount)?,
            filter_paths: [
                filter_path("search")?,
                filter_path("info")?,
                filter_path("warning")?,
                filter_path("error")?,
                filter_path("success")?,
            ],
            filter: LogFilter::default(),
            indices: None,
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
        let index = self.count;
        self.count += 1;
        if self.matches_filter(index) {
            if let Some(indices) = &mut self.indices {
                indices.push(index);
            }
            self.append_row(index);
        }
        self.update_count(ui);
    }

    fn append_row(&mut self, index: usize) {
        let rows = &mut self.rows;
        let frame = rows
            .axis
            .begin_frame(rows.offset, rows.height, ScrollAnchor::End);
        let sizes = [log_height(index)];
        rows.axis
            .append(if self.variable {
                BandInsert::Variable(&sizes)
            } else {
                BandInsert::Uniform(1)
            })
            .expect("log append");
        rows.offset = rows.axis.plan(&frame, 0, &[], &[]).scroll_offset;
    }

    fn update_count(&self, ui: &mut HostedSurface) {
        let count = self.indices.as_ref().map_or(self.count, Vec::len);
        set_label(
            &mut ui.store,
            "editor.log_count",
            format!("{count} entries"),
        );
    }

    pub fn clear(&mut self, ui: &mut HostedSurface) {
        self.count = 0;
        self.rebuild_filter(ui);
    }

    fn matches_filter(&self, index: usize) -> bool {
        let (level, _, search) = log_entry(index);
        self.filter.levels[level] && search.contains(&self.filter.query)
    }

    fn rebuild_filter(&mut self, ui: &mut HostedSurface) {
        let rows = &mut self.rows;
        rows.pool.reconcile(&mut ui.tree, [], |_, _| {});
        rows.window = 0..0;
        self.indices = (self.filter != LogFilter::default()).then(|| {
            (0..self.count)
                .filter(|&index| self.matches_filter(index))
                .collect()
        });
        self.rows.axis = self.axis();
        self.latest();
        self.update_count(ui);
    }

    fn axis(&self) -> VirtualAxis {
        if let Some(indices) = &self.indices {
            log_axis(indices.iter().copied(), self.variable)
        } else {
            log_axis(0..self.count, self.variable)
        }
    }

    pub fn toggle_mode(&mut self, ui: &mut HostedSurface) {
        self.variable = !self.variable;
        let axis = self.axis();
        let rows = &mut self.rows;
        let follow = rows.offset >= rows.limit();
        let key = rows.axis.lookup(rows.offset);
        let within = rows.offset - rows.axis.prefix(key);
        rows.axis = axis;
        rows.offset = if follow {
            rows.limit()
        } else {
            let start = rows.axis.prefix(key);
            let band = rows.axis.prefix(key + 1) - start;
            (start + within.min((band - 1.0).max(0.0))).min(rows.limit())
        };
        for key in rows.window.clone() {
            let node = rows.pool.get(&key).expect("mounted log row");
            let index = self.indices.as_ref().map_or(key, |indices| indices[key]);
            log_label(&mut ui.tree, node, index, self.variable, self.colors);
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
        let [search, info, warning, error, success] = self.filter_paths;
        let filter = LogFilter {
            query: ui
                .store
                .get(search)
                .and_then(UiValue::as_str)
                .unwrap_or_default()
                .trim()
                .to_lowercase(),
            levels: [info, warning, error, success].map(|path| {
                ui.store
                    .get(path)
                    .and_then(UiValue::as_bool)
                    .unwrap_or(true)
            }),
        };
        if filter != self.filter {
            self.filter = filter;
            self.rebuild_filter(ui);
        }
        let (variable, colors) = (self.variable, self.colors);
        let indices = self.indices.as_ref();
        self.rows.sync(ui, ScrollAnchor::End, 3, |tree, node, key| {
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
            let index = indices.map_or(key, |indices| indices[key]);
            log_label(tree, node, index, variable, colors);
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

fn log_axis(indices: impl ExactSizeIterator<Item = usize>, variable: bool) -> VirtualAxis {
    let count = indices.len();
    let sizes = if variable {
        SizeModel::Variable(
            SegmentTree::new(indices.map(log_height).collect()).expect("log row heights"),
        )
    } else {
        SizeModel::Uniform(LOG_ROW)
    };
    VirtualAxis::new(count, 1, sizes).expect("log axis")
}

fn log_entry(key: usize) -> (usize, &'static str, &'static str) {
    if key.is_multiple_of(13) {
        (1, "WARN  Asset upload retried", "asset upload retried")
    } else if key.is_multiple_of(11) {
        (2, "ERROR  Texture missing", "texture missing")
    } else if key.is_multiple_of(3) {
        (3, "SUCCESS  Scene chunk ready", "scene chunk ready")
    } else {
        (
            0,
            "INFO  Render submission completed",
            "render submission completed",
        )
    }
}

fn log_label(tree: &mut UiTree, node: NodeId, key: usize, variable: bool, colors: RowColors) {
    let (level, message, _) = log_entry(key);
    let color = [colors.text, colors.warning, colors.error, colors.success][level];
    let detail = if level == 1 && variable {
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
    let mut rows = VirtualRows::new(panel, log_axis(0..9, false));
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
