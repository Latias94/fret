use std::{collections::BTreeMap, iter::successors, ops::Range, sync::Arc};

use fret_base::{BandInsert, ReadingAnchor, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis};
use fret_core::behaviors::Interaction;
use fret_core::layout::{AxisSizing, Length, OverflowAnchor, Position};
use fret_core::{InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PathId, UiTree, UiValue};
use fret_data::{DataStore, VirtualRowPool, patch::MountedBlueprint};
use fret_host::session::HostedSurface;

use super::{Result, STUDIO_REGISTRY, package, set_label, set_value};

pub(super) const LOG_COUNT: usize = 100_000;
const ROW_HEIGHT: f64 = 24.0;
const DETAIL_HEIGHT: f64 = 16.0;
const ROW_CAPACITY: usize = 512;
const ROW_FIELDS: [&str; 5] = ["time", "level", "message", "repeats", "detail"];
const ROW_SOURCE: &str = include_str!("console_row.fret");
const LEVEL_NAMES: [&str; 4] = ["info", "warning", "error", "success"];
const COUNT_PATH: &str = "editor.log_count";
const SEVERITY_COUNTS_PATH: &str = "editor.log_severity_counts";
const NEW_COUNT_PATH: &str = "editor.log_new_count";
const SEARCH_PATH: &str = "editor.log_search";
const LEVEL_PATHS: [&str; 4] = [
    "editor.log_show_info",
    "editor.log_show_warning",
    "editor.log_show_error",
    "editor.log_show_success",
];
const COLLAPSE_PATH: &str = "editor.log_collapse";

pub(super) struct Console {
    pub rows: ConsoleRows,
    pub count: usize,
    pub variable: bool,
    paths: FilterPaths,
    filter: LogFilter,
    view: LogView,
    seen: usize,
    new_count: usize,
    counts_dirty: bool,
}

impl Console {
    pub fn seed(store: &mut DataStore) {
        set_value(store, NEW_COUNT_PATH, 0_i64.into());
        set_label(store, SEARCH_PATH, "");
        for path in LEVEL_PATHS {
            set_value(store, path, true.into());
        }
        set_value(store, COLLAPSE_PATH, false.into());
    }

    pub fn new(ui: &HostedSurface, mount: &MountedBlueprint, content: NodeId) -> Result<Self> {
        let Some(panel) = successors(ui.tree.parent(content), |&node| ui.tree.parent(node))
            .find(|&parent| mount.is_host_container(content) && ui.tree.scroll_axes(parent)[1])
        else {
            return Err("LogConsole requires a vertically scrolling host slot".into());
        };
        let paths = FilterPaths::new(&ui.store)?;
        let row_height = ROW_HEIGHT;
        let filter = paths.filter(&ui.store);
        let view = LogView::new(LOG_COUNT, &filter);
        let variable = true;
        let axis = view.axis(row_height, variable);
        let rows = ConsoleRows {
            panel,
            content,
            offset: axis.total_size(),
            axis,
            pool: VirtualRowPool::new(
                package::compile(
                    "console_row.fret",
                    &[("console_row.fret", ROW_SOURCE)],
                    STUDIO_REGISTRY,
                )?
                .compile(fret_base::CONTROL_TAGS)?,
                "ConsolePoolRow",
                ROW_CAPACITY,
                ROW_FIELDS,
            ),
            window: 0..0,
            pinned: Vec::new(),
            canvas: None,
            native_offset: 0.0,
            scrolled_by_input: false,
            viewport_height: 0.0,
            row_height,
            dirty: true,
        };
        Ok(Self {
            rows,
            count: LOG_COUNT,
            variable,
            paths,
            filter,
            view,
            seen: LOG_COUNT,
            new_count: 0,
            counts_dirty: true,
        })
    }

    pub fn input(
        &mut self,
        ui: &HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) {
        self.rows.scroll(&ui.tree, event, response);
        if response.consumed && self.rows.at_end() {
            self.latest();
        }
    }

    pub fn latest(&mut self) {
        self.rows.offset = self.rows.limit();
        self.seen = self.count;
        self.new_count = 0;
    }

    pub fn append(&mut self, ui: &mut HostedSurface) {
        let index = self.count;
        let follow = self.rows.at_end();
        let old_visible_raw = self.view.visible_raw;
        let new_row = self.view.push(index, &self.filter);
        self.count += 1;
        if new_row {
            let row = self.view.entries.last().expect("appended log row");
            let size = [row.height(self.rows.row_height, self.variable)];
            self.rows
                .axis
                .append(if self.variable {
                    BandInsert::Variable(&size)
                } else {
                    BandInsert::Uniform(1)
                })
                .expect("valid log row geometry");
        } else if self.view.visible_raw != old_visible_raw
            && let Some(row) = self.view.entries.last()
        {
            self.rows.dirty |= self.rows.pool.row_mount(&row.first).is_some();
        }
        if follow {
            self.latest();
        } else {
            self.new_count += self.view.visible_raw - old_visible_raw;
        }
        self.counts_dirty = true;
        self.publish(ui);
    }

    pub fn clear(&mut self, ui: &mut HostedSurface) {
        self.count = 0;
        self.rebuild(self.filter.clone(), self.rows.row_height);
        self.latest();
        self.publish(ui);
    }

    pub fn toggle_mode(&mut self, ui: &mut HostedSurface) {
        let anchor = self.rows.anchor(&self.view.entries);
        self.variable = !self.variable;
        self.rows.replace_axis(&self.view, self.variable, anchor);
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

    pub fn sync(&mut self, ui: &mut HostedSurface) -> Result<()> {
        if !std::mem::take(&mut self.rows.scrolled_by_input) && self.rows.pinned.is_empty() {
            self.rows.read_native_offset(&ui.tree);
        }
        let row_height = self
            .rows
            .projected_row_height(&ui.tree)
            .unwrap_or(self.rows.row_height);
        let filter = self.paths.filter(&ui.store);
        if filter != self.filter {
            self.rebuild(filter, row_height);
        } else if row_height != self.rows.row_height {
            let anchor = self.rows.anchor(&self.view.entries);
            self.rows.row_height = row_height;
            self.rows.replace_axis(&self.view, self.variable, anchor);
        }
        self.rows.sync(ui, &self.view.entries, self.variable)?;
        if self.rows.at_end() {
            self.latest();
        }
        self.publish(ui);
        Ok(())
    }

    fn rebuild(&mut self, filter: LogFilter, row_height: f64) {
        let anchor = self.rows.anchor(&self.view.entries);
        self.view = LogView::new(self.count, &filter);
        self.filter = filter;
        self.rows.row_height = row_height;
        self.rows.replace_axis(&self.view, self.variable, anchor);
        self.new_count = self.view.newer_than(self.seen);
        self.counts_dirty = true;
    }

    fn publish(&mut self, ui: &mut HostedSurface) {
        if self.counts_dirty {
            set_label(
                &mut ui.store,
                COUNT_PATH,
                format!("{} entries", self.view.visible_raw),
            );
            set_value(
                &mut ui.store,
                SEVERITY_COUNTS_PATH,
                self.view.severity_counts(),
            );
            self.counts_dirty = false;
        }
        set_value(
            &mut ui.store,
            NEW_COUNT_PATH,
            (self.new_count as i64).into(),
        );
    }
}

pub(super) struct ConsoleRows {
    pub panel: NodeId,
    content: NodeId,
    pub axis: VirtualAxis,
    pub pool: VirtualRowPool<usize>,
    pub offset: f64,
    pub window: Range<usize>,
    pinned: Vec<usize>,
    canvas: Option<NodeId>,
    native_offset: f32,
    scrolled_by_input: bool,
    viewport_height: f64,
    row_height: f64,
    dirty: bool,
}

impl ConsoleRows {
    fn projected_row_height(&self, tree: &UiTree) -> Option<f64> {
        let root = *tree.children(self.canvas?).first()?;
        let time = tree.find_by_key(root, "time")?;
        let height = match tree.style(time)?.h {
            Some(
                AxisSizing::Fixed(Length::Px(height)) | AxisSizing::Length(Length::Px(height)),
            ) => height,
            _ => tree.bounds(time)?.height,
        };
        (height.is_finite() && height > 0.0).then_some(f64::from(height))
    }

    pub fn limit(&self) -> f64 {
        self.axis.scroll_limit(self.viewport_height)
    }

    fn at_end(&self) -> bool {
        self.offset >= self.limit()
    }

    fn anchor(&self, entries: &[LogRow]) -> Option<ReadingAnchor<usize>> {
        let band = self.axis.lookup(self.offset);
        Some(ReadingAnchor::capture(
            &self.axis,
            self.offset,
            self.viewport_height,
            ScrollAnchor::End,
            band,
            entries.get(band)?.first,
        ))
    }

    fn replace_axis(
        &mut self,
        view: &LogView,
        variable: bool,
        anchor: Option<ReadingAnchor<usize>>,
    ) {
        self.axis = view.axis(self.row_height, variable);
        self.offset = anchor.map_or_else(
            || self.limit(),
            |anchor| {
                let band = view.entries.partition_point(|row| row.end() <= anchor.key);
                let resolved = match (
                    band.checked_sub(1)
                        .and_then(|index| view.entries.get(index)),
                    view.entries.get(band),
                ) {
                    (Some(previous), Some(next))
                        if anchor.key.saturating_sub(previous.end().saturating_sub(1))
                            < next.first.saturating_sub(anchor.key) =>
                    {
                        Some(band - 1)
                    }
                    (_, Some(_)) => Some(band),
                    (Some(_), None) => Some(band - 1),
                    _ => None,
                };
                anchor.restore(&self.axis, self.viewport_height, resolved)
            },
        );
        self.dirty = true;
    }

    fn scroll(&mut self, tree: &UiTree, event: Option<&InputEvent>, response: &mut InputResponse) {
        if let (Some([_, dy]), Some(target)) =
            (event.and_then(InputEvent::scroll_delta), response.target)
            && dy.is_finite()
            && dy != 0.0
            && successors(Some(target), |&node| tree.parent(node)).any(|node| node == self.panel)
        {
            self.offset = (self.offset + f64::from(dy)).clamp(0.0, self.limit());
            // The input has already reached the native viewport. Count the wheel delta once.
            self.native_offset = tree.scroll_offset(self.panel)[1];
            self.scrolled_by_input = true;
            response.consumed = true;
        }
    }

    fn read_native_offset(&mut self, tree: &UiTree) {
        let native = tree.scroll_offset(self.panel)[1];
        let native_limit = tree.scroll_limit(self.panel)[1];
        let previous = self.native_offset.min(native_limit);
        if native != previous {
            let limit = self.limit();
            self.offset = if native == native_limit && native_limit == limit as f32 {
                limit
            } else {
                (self.offset + f64::from(native) - f64::from(previous)).clamp(0.0, limit)
            };
        }
        self.native_offset = native;
    }

    fn sync(&mut self, ui: &mut HostedSurface, entries: &[LogRow], variable: bool) -> Result<()> {
        let follow = self.at_end();
        self.viewport_height = ui
            .tree
            .scroll_viewport_rect(self.panel)
            .map_or(0.0, |rect| f64::from(rect.height));
        if follow {
            self.offset = self.limit();
        }
        let frame = self
            .axis
            .begin_frame(self.offset, self.viewport_height, ScrollAnchor::End);
        let pins = self.selection_pins(ui, entries);
        let plan = self
            .axis
            .plan_budgeted(&frame, 3, &[], &pins, ROW_CAPACITY)
            .map_err(|required| format!("Log viewport requires {required} row slots"))?;
        self.offset = plan.scroll_offset;

        let extent = Length::Px(self.axis.total_size() as f32);
        let canvas = if let Some(canvas) = self.canvas {
            if ui
                .tree
                .style(canvas)
                .is_some_and(|style| style.height != extent)
            {
                ui.tree
                    .node_mut(canvas)?
                    .edit_style(|style| style.height = extent)?;
            }
            canvas
        } else {
            let canvas = ui.tree.spawn_child(
                self.content,
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Percent(100.0);
                    style.height = extent;
                    style.flex_shrink = 0.0;
                    style.overflow_anchor = OverflowAnchor::None;
                }),
            )?;
            self.canvas = Some(canvas);
            canvas
        };
        let requested = self.offset as f32;
        if ui.tree.scroll_offset(self.panel)[1] != requested {
            let _ = ui.tree.set_scroll_offset(self.panel, [0.0, requested]);
        }
        self.native_offset = ui.tree.scroll_offset(self.panel)[1];
        // The native scroll limit may still describe the previous layout after an extent change.
        let adjustment = f64::from(self.native_offset) - self.offset;

        let mut bands: Vec<_> = plan.indices().collect();
        bands.sort_unstable();
        if self.dirty || self.window != plan.window || self.pinned != plan.pinned_indices {
            self.bind_rows(
                ui,
                canvas,
                bands.iter().map(|&band| &entries[band]),
                variable,
            )?;
            self.window = plan.window;
            self.pinned = plan.pinned_indices;
            self.dirty = false;
        } else {
            self.pool.flush(&mut ui.tree, &mut ui.store)?;
        }
        for band in bands {
            let row = &entries[band];
            let mount = self
                .pool
                .row_mount(&row.first)
                .ok_or("visible log row mount")?;
            let root = mount.root();
            let _ = mount.take_delta(&mut ui.store);
            let start = self.axis.prefix(band);
            let top = Length::Px((start + adjustment) as f32);
            let height = Length::Px((self.axis.prefix(band + 1) - start) as f32);
            if ui.tree.style(root).is_some_and(|style| {
                style.position != Position::Absolute
                    || style.inset.top != top
                    || style.height != height
            }) {
                ui.tree.node_mut(root)?.edit_style(|style| {
                    style.position = Position::Absolute;
                    style.width = Length::Percent(100.0);
                    style.height = height;
                    style.inset.top = top;
                    style.inset.start = Length::Px(0.0);
                    style.overflow_anchor = OverflowAnchor::None;
                })?;
            }
        }
        Ok(())
    }

    fn selection_pins(&self, ui: &HostedSurface, entries: &[LogRow]) -> Vec<usize> {
        let tree = &ui.tree;
        let Some(canvas) = self.canvas.filter(|_| tree.window_has_focus(ui.root)) else {
            return Vec::new();
        };
        let captured = tree.eligible_pointer_captures().filter_map(|capture| {
            tree.is_text_selectable(capture.target)
                .then_some(capture.target)
        });
        let focused = tree.focused_seats().filter_map(|(seat, node)| {
            (tree.is_text_selectable(node)
                && tree.can_interact_for_seat(ui.root, seat, node, Interaction::Read)
                && tree
                    .text_edit(node)
                    .is_some_and(|edit| !edit.selection().is_empty()))
            .then_some(node)
        });
        let roots: Vec<_> = captured
            .chain(focused)
            .filter_map(|node| {
                successors(Some(node), |&node| tree.parent(node))
                    .find(|&node| tree.parent(node) == Some(canvas))
            })
            .collect();
        if roots.is_empty() {
            return Vec::new();
        }
        self.pool
            .slots()
            .filter_map(|(key, mount)| Some((*key?, mount.root())))
            .filter(|(_, root)| roots.contains(root))
            .filter_map(|(key, _)| entries.binary_search_by_key(&key, |row| row.first).ok())
            .collect()
    }

    fn bind_rows<'row>(
        &mut self,
        ui: &mut HostedSurface,
        canvas: NodeId,
        rows: impl Iterator<Item = &'row LogRow>,
        variable: bool,
    ) -> Result<()> {
        let values: Vec<_> = rows.map(|row| (row.first, row.values(variable))).collect();
        self.pool.reconcile(
            &mut ui.tree,
            &mut ui.store,
            canvas,
            values.iter().map(|(key, values)| (*key, values.as_slice())),
        )?;
        // A surviving row keeps its local state when collapse or row detail changes.
        for (key, values) in values {
            let token = self.pool.slot_token(&key).ok_or("visible log row token")?;
            for (field, value) in ROW_FIELDS.into_iter().zip(values) {
                let path = self.pool.row_path(&key, field).ok_or("log row field")?;
                if ui.store.get(path) != Some(&value) {
                    let _ = self
                        .pool
                        .set_guarded(&ui.tree, &mut ui.store, token, path, value);
                }
            }
        }
        self.pool.flush(&mut ui.tree, &mut ui.store)?;
        Ok(())
    }
}

struct FilterPaths {
    search: PathId,
    levels: [PathId; 4],
    collapse: PathId,
}

impl FilterPaths {
    fn new(store: &DataStore) -> Result<Self> {
        let path = |name| {
            store
                .find_path(name)
                .ok_or_else(|| format!("Missing log filter path `{name}`"))
        };
        let [info, warning, error, success] = LEVEL_PATHS.map(path);
        Ok(Self {
            search: path(SEARCH_PATH)?,
            levels: [info?, warning?, error?, success?],
            collapse: path(COLLAPSE_PATH)?,
        })
    }

    fn filter(&self, store: &DataStore) -> LogFilter {
        LogFilter {
            query: store
                .get(self.search)
                .and_then(UiValue::as_str)
                .unwrap_or_default()
                .trim()
                .into(),
            levels: self
                .levels
                .map(|path| store.get(path).and_then(UiValue::as_bool).unwrap_or(true)),
            collapse: store
                .get(self.collapse)
                .and_then(UiValue::as_bool)
                .unwrap_or(false),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct LogFilter {
    query: Arc<str>,
    levels: [bool; 4],
    collapse: bool,
}

#[derive(Clone, Copy)]
struct LogRow {
    first: usize,
    repeats: usize,
}

impl LogRow {
    fn end(self) -> usize {
        self.first + self.repeats
    }

    fn height(self, row_height: f64, variable: bool) -> f64 {
        let (_, detail) = LOG_MESSAGES[log_level(self.first)];
        if variable && !detail.is_empty() {
            row_height + DETAIL_HEIGHT
        } else {
            row_height
        }
    }

    fn values(self, variable: bool) -> [UiValue; ROW_FIELDS.len()] {
        let level = log_level(self.first);
        let (message, detail) = LOG_MESSAGES[level];
        [
            format!("{:06}", self.first + 1).as_str().into(),
            LEVEL_NAMES[level].into(),
            message.into(),
            (self.repeats as i64).into(),
            if variable { detail } else { "" }.into(),
        ]
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct SeverityCount {
    raw: usize,
    groups: usize,
}

struct LogView {
    entries: Vec<LogRow>,
    counts: [SeverityCount; 4],
    query_matches: [bool; 4],
    visible_raw: usize,
}

impl LogView {
    fn new(count: usize, filter: &LogFilter) -> Self {
        let query = filter.query.to_lowercase();
        let mut view = Self {
            entries: Vec::new(),
            counts: [SeverityCount::default(); 4],
            query_matches: std::array::from_fn(|level| {
                let (message, detail) = LOG_MESSAGES[level];
                let searchable =
                    format!("{} {message} {detail}", LEVEL_NAMES[level]).to_lowercase();
                query
                    .split_whitespace()
                    .all(|word| searchable.contains(word))
            }),
            visible_raw: 0,
        };
        for index in 0..count {
            view.push(index, filter);
        }
        view
    }

    fn push(&mut self, index: usize, filter: &LogFilter) -> bool {
        let level = log_level(index);
        if !self.query_matches[level] {
            return false;
        }
        let repeat = index > 0 && log_level(index - 1) == level;
        let count = &mut self.counts[level];
        count.raw += 1;
        count.groups += usize::from(!repeat);
        if !filter.levels[level] {
            return false;
        }
        self.visible_raw += 1;
        if filter.collapse && repeat {
            self.entries
                .last_mut()
                .expect("previous matching occurrence")
                .repeats += 1;
            return false;
        }
        self.entries.push(LogRow {
            first: index,
            repeats: 1,
        });
        true
    }

    fn newer_than(&self, seen: usize) -> usize {
        let first = self.entries.partition_point(|row| row.end() <= seen);
        self.entries[first..]
            .iter()
            .map(|row| row.end() - row.first.max(seen))
            .sum()
    }

    fn axis(&self, row_height: f64, variable: bool) -> VirtualAxis {
        let sizes = if variable {
            let sizes = self
                .entries
                .iter()
                .map(|row| row.height(row_height, true))
                .collect();
            SizeModel::Variable(SegmentTree::new(sizes).expect("valid log row heights"))
        } else {
            SizeModel::Uniform(row_height)
        };
        VirtualAxis::new(self.entries.len(), 1, sizes).expect("valid log axis")
    }

    fn severity_counts(&self) -> UiValue {
        UiValue::Object(Arc::new(
            LEVEL_NAMES
                .into_iter()
                .zip(self.counts)
                .map(|(level, count)| {
                    let counts = BTreeMap::from([
                        ("raw".into(), (count.raw as i64).into()),
                        ("groups".into(), (count.groups as i64).into()),
                    ]);
                    (level.into(), UiValue::Object(Arc::new(counts)))
                })
                .collect(),
        ))
    }
}

const LOG_MESSAGES: [(&str, &str); 4] = [
    ("Render submission completed", ""),
    ("Asset upload retried", "Recovered from the staging cache"),
    ("Texture missing", ""),
    ("Scene chunk ready", ""),
];

fn log_level(index: usize) -> usize {
    if index.is_multiple_of(13) {
        1
    } else if index.is_multiple_of(11) {
        2
    } else if index.is_multiple_of(3) {
        3
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use fret_core::{
        PointerButton, PointerId,
        input::{PointerPhase, ScrollPhase},
        layout::Direction,
        text::TextLayoutCache,
    };
    use fret_data::i18n::PseudoLocalizer;

    use super::super::{editor_fonts, find, mount_surface, route_editor_binding, screen};
    use super::*;

    const SOURCE: &str = r#"
        @fret(1)
        import { LogConsole, LogSeverityCounts } from "@fret_ui/studio/components/log_console.fret"

        extern readonly log_title: String = "editor.log_title"
        extern readonly log_count: String? = "editor.log_count"
        extern readonly log_severity_counts: LogSeverityCounts? = "editor.log_severity_counts"
        extern readonly log_new_count: Int? = "editor.log_new_count"
        extern query: String = "editor.log_search"
        extern info_enabled: Bool = "editor.log_show_info"
        extern warning_enabled: Bool = "editor.log_show_warning"
        extern error_enabled: Bool = "editor.log_show_error"
        extern success_enabled: Bool = "editor.log_show_success"
        extern collapse_enabled: Bool = "editor.log_collapse"
        action latest() = "editor.latest"

        export component Fixture() {
            col(w: 100vw, h: 100vh) {
                LogConsole(
                    collapsible: true,
                    label: log_title,
                    count: log_count,
                    severity_counts: log_severity_counts ?? {},
                    new_count: log_new_count ?? 0,
                    search <=> query,
                    info <=> info_enabled,
                    warning <=> warning_enabled,
                    error <=> error_enabled,
                    success <=> success_enabled,
                    collapse <=> collapse_enabled,
                    h: 1fr,
                    view_height: 1fr,
                ) {
                    on latest => emit latest()
                    fill rows(_, _, _, _, _, _) {
                        host_slot(key: "console_list", w: .fill)
                    }
                }
            }
        }
    "#;

    struct Fixture {
        console: Console,
        ui: HostedSurface,
        mount: MountedBlueprint,
        text: TextLayoutCache,
    }

    impl Fixture {
        fn new(count: usize) -> Result<Self> {
            let blueprint =
                package::compile("console.fret", &[("console.fret", SOURCE)], STUDIO_REGISTRY)?;
            let mut text = editor_fonts(false);
            let mut store = DataStore::new();
            Console::seed(&mut store);
            set_label(&mut store, "editor.log_title", "Log Console");
            let (mut ui, mount) = mount_surface(blueprint, "Fixture", store, &mut text)?;
            let mut console = Console::new(&ui, &mount, find(&ui, "console_list")?)?;
            console.clear(&mut ui);
            for _ in 0..count {
                console.append(&mut ui);
            }
            let mut fixture = Self {
                console,
                ui: *ui,
                mount,
                text,
            };
            fixture.sync()?;
            Ok(fixture)
        }

        fn sync(&mut self) -> Result<()> {
            self.mount.flush(&mut self.ui.tree, &mut self.ui.store)?;
            self.ui.layout(screen([640, 120]), &mut self.text);
            self.console.sync(&mut self.ui)?;
            self.mount.flush(&mut self.ui.tree, &mut self.ui.store)?;
            self.ui.layout(screen([640, 120]), &mut self.text);
            Ok(())
        }

        fn read(&self, name: &str) -> &UiValue {
            self.ui
                .store
                .get(self.ui.store.find_path(name).unwrap())
                .unwrap()
        }

        fn severity(&self, level: &str) -> [i64; 2] {
            let counts = self.read(SEVERITY_COUNTS_PATH).as_object().unwrap();
            let level = counts[level].as_object().unwrap();
            [
                level["raw"].as_i64().unwrap(),
                level["groups"].as_i64().unwrap(),
            ]
        }

        fn has_label(&self, label: &str) -> bool {
            self.ui.tree.node_ids().any(|node| {
                self.ui
                    .tree
                    .text_content(node)
                    .is_some_and(|text| text.as_str() == label)
            })
        }

        fn dispatch_widget(&mut self, event: InputEvent) -> Result<()> {
            let response = self.ui.controls.dispatch(
                &mut self.ui.tree,
                &mut self.ui.store,
                self.ui.root,
                event.clone(),
                Default::default(),
            );
            assert!(response.consumed, "{event:?}");
            let batch = self.ui.publish_with_mount_deltas(
                &mut self.text,
                [&mut self.mount],
                |_, _, _, _| {},
            )?;
            for item in batch.actions {
                route_editor_binding(&mut self.ui, item.action, None);
            }
            Ok(())
        }

        fn click(&mut self, node: NodeId) -> Result<()> {
            let bounds = self.ui.tree.visual_bounds(node).unwrap();
            let point = [
                bounds.x + bounds.width * 0.5,
                bounds.y + bounds.height * 0.5,
            ];
            for phase in [
                PointerPhase::Down(PointerButton::Primary),
                PointerPhase::Up(PointerButton::Primary),
            ] {
                self.dispatch_widget(phase.at(PointerId::Mouse, point))?;
            }
            Ok(())
        }

        fn wheel(&mut self, phase: PointerPhase) -> bool {
            let panel = self.console.rows.panel;
            let bounds = self.ui.tree.bounds(panel).unwrap();
            let viewport = self.ui.tree.scroll_viewport_rect(panel).unwrap();
            let event = phase.at(
                PointerId::Mouse,
                [
                    bounds.x + viewport.x + viewport.width * 0.5,
                    bounds.y + viewport.y + viewport.height * 0.5,
                ],
            );
            let mut response =
                self.ui
                    .tree
                    .dispatch(self.ui.root, event.clone(), Default::default());
            self.console.input(&self.ui, Some(&event), &mut response);
            response.consumed
        }
    }

    #[test]
    fn collapsed_log_updates_the_same_row_and_preserves_raw_counts() -> Result<()> {
        let mut fixture = Fixture::new(2)?;
        assert!(
            fixture
                .ui
                .store
                .set(fixture.console.paths.collapse, true.into())
        );
        fixture.sync()?;
        let root = fixture.console.rows.pool.row_mount(&1).unwrap().root();

        fixture.console.append(&mut fixture.ui);
        fixture.sync()?;
        assert_eq!(fixture.console.rows.axis.item_count(), 2);
        assert_eq!(
            fixture.console.rows.pool.row_mount(&1).unwrap().root(),
            root
        );
        let repeat = fixture.ui.tree.find_by_key(root, "repeats").unwrap();
        assert_eq!(fixture.ui.tree.text_content(repeat).unwrap().as_str(), "×2");
        assert_eq!(fixture.read(COUNT_PATH).as_str(), Some("3 entries"));
        assert_eq!(fixture.severity("info"), [2, 1]);
        assert_eq!(fixture.severity("warning"), [1, 1]);

        let search = find(&fixture.ui, "search")?;
        assert_eq!(
            fixture
                .mount
                .write_binding(search, "value")
                .map(|binding| binding.path),
            Some(fixture.console.paths.search)
        );
        fixture.click(search)?;
        assert_eq!(fixture.ui.tree.focused(), Some(search));
        fixture.dispatch_widget(InputEvent::TextCommit("STAGING cache".into()))?;
        assert_eq!(
            fixture.ui.tree.text_edit(search).unwrap().draft(),
            "STAGING cache"
        );
        fixture.sync()?;
        assert_eq!(fixture.read(SEARCH_PATH).as_str(), Some("STAGING cache"));
        assert_eq!(fixture.console.rows.axis.item_count(), 1);
        assert_eq!(fixture.console.rows.window.len(), 1);
        assert!(fixture.has_label("Asset upload retried"));
        assert_eq!(fixture.severity("info"), [0, 0]);
        assert_eq!(fixture.severity("warning"), [1, 1]);
        let warnings = fixture
            .ui
            .tree
            .node_ids()
            .find(|&node| {
                fixture.ui.tree.is_painted(node)
                    && fixture
                        .ui
                        .tree
                        .semantic_node(node)
                        .and_then(|item| item.label)
                        .as_deref()
                        == Some("Show Warnings")
            })
            .ok_or("missing warning filter")?;
        assert_eq!(fixture.read(LEVEL_PATHS[1]).as_bool(), Some(true));
        fixture.click(warnings)?;
        fixture.sync()?;
        assert_eq!(fixture.read(LEVEL_PATHS[1]).as_bool(), Some(false));
        assert_eq!(fixture.read(SEARCH_PATH).as_str(), Some("STAGING cache"));
        assert!(fixture.console.rows.window.is_empty());
        assert_eq!(fixture.read(COUNT_PATH).as_str(), Some("0 entries"));
        assert_eq!(fixture.severity("warning"), [1, 1]);
        Ok(())
    }

    #[test]
    fn log_preserves_the_reading_anchor_and_acknowledges_new_entries_at_the_end() -> Result<()> {
        let mut fixture = Fixture::new(18)?;
        let rows = &fixture.console.rows;
        let target = rows.axis.prefix(7);
        let delta = (target - rows.limit()) as f32;
        assert!(fixture.wheel(PointerPhase::Wheel([0.0, delta], Default::default())));
        assert!(fixture.wheel(PointerPhase::TrackpadScroll(
            [0.0, 3.5],
            Default::default(),
            ScrollPhase::Moved,
        )));
        fixture.sync()?;
        let reading = fixture.console.rows.offset;
        assert!((reading - (target + 3.5)).abs() < 0.001, "{reading}");

        fixture.console.append(&mut fixture.ui);
        fixture.console.append(&mut fixture.ui);
        fixture.sync()?;
        assert_eq!(fixture.console.rows.offset, reading);
        assert_eq!(fixture.read(NEW_COUNT_PATH).as_i64(), Some(2));
        assert!(fixture.has_label("2 new"));

        assert!(
            fixture
                .ui
                .store
                .set(fixture.console.paths.collapse, true.into())
        );
        fixture.sync()?;
        fixture.console.toggle_mode(&mut fixture.ui);
        fixture.sync()?;
        let anchor = fixture
            .console
            .rows
            .anchor(&fixture.console.view.entries)
            .ok_or("missing reading anchor")?;
        assert_eq!(anchor.key, 7);
        assert!((anchor.within_row_offset - 3.5).abs() < 0.001);
        assert_eq!(fixture.read(NEW_COUNT_PATH).as_i64(), Some(2));

        fixture.console.latest();
        fixture.sync()?;
        assert!(fixture.console.rows.at_end());
        assert_eq!(fixture.read(NEW_COUNT_PATH).as_i64(), Some(0));
        assert!(!fixture.has_label("2 new"));
        fixture.console.append(&mut fixture.ui);
        fixture.sync()?;
        assert!(fixture.console.rows.at_end());
        assert_eq!(fixture.read(NEW_COUNT_PATH).as_i64(), Some(0));
        Ok(())
    }

    #[test]
    fn log_scroll_clips_only_the_viewport_in_rtl() -> Result<()> {
        let mut fixture = Fixture::new(18)?;
        let rtl = Direction::Rtl;
        fixture.ui.store.set_system_locale(Some("ar-XB"), rtl);
        fixture.ui.tree.set_root_language(rtl, Some("ar-XB".into()));
        set_label(
            &mut fixture.ui.store,
            "editor.log_title",
            PseudoLocalizer::transform("Log Console", rtl),
        );
        assert!(fixture.wheel(PointerPhase::Wheel([0.0, -45.5], Default::default())));
        fixture.sync()?;
        let key = fixture.console.view.entries[fixture
            .console
            .rows
            .axis
            .lookup(fixture.console.rows.offset)]
        .first;
        let path = fixture.console.rows.pool.row_path(&key, "message").unwrap();
        let token = fixture.console.rows.pool.slot_token(&key).unwrap();
        let message =
            PseudoLocalizer::transform(fixture.ui.store.get(path).unwrap().as_str().unwrap(), rtl);
        assert!(fixture.console.rows.pool.set_guarded(
            &fixture.ui.tree,
            &mut fixture.ui.store,
            token,
            path,
            message.as_str().into()
        ));
        fixture.sync()?;
        let tree = &fixture.ui.tree;
        assert_eq!(tree.root_direction(), rtl);
        let viewport = fixture.console.rows.panel;
        let bounds = tree.scroll_viewport_rect(viewport).unwrap();
        let row = fixture.console.rows.pool.row_mount(&key).unwrap().root();
        let message = tree.find_by_key(row, "message").unwrap();
        let text = tree.visual_bounds(message).unwrap();
        assert!(text.width > 0.0 && text.height > 0.0);
        assert!(text.x >= bounds.x && text.x + text.width <= bounds.x + bounds.width);
        assert_eq!(tree.clip_axes(viewport), [false, true]);
        assert_eq!(tree.clip_axes(fixture.ui.root), [false, false]);
        Ok(())
    }

    #[test]
    fn log_pins_selected_text_until_focus_leaves_the_row() -> Result<()> {
        let mut fixture = Fixture::new(48)?;
        let rows = &fixture.console.rows;
        let band = rows.axis.lookup(rows.offset);
        let key = fixture.console.view.entries[band].first;
        let root = rows.pool.row_mount(&key).unwrap().root();
        let message = fixture.ui.tree.find_by_key(root, "message").unwrap();
        assert!(fixture.ui.tree.set_focus_in(fixture.ui.root, message));
        assert!(fixture.ui.tree.set_text_selection_utf16(message, [0, 3]));
        let selected = fixture
            .ui
            .tree
            .copy_selection(fixture.ui.root)
            .unwrap()
            .to_owned();
        assert!(fixture.wheel(PointerPhase::Wheel([0.0, -10_000.0], Default::default())));
        fixture.sync()?;
        assert!(!fixture.console.rows.window.contains(&band));
        assert_eq!(
            fixture.console.rows.pool.row_mount(&key).unwrap().root(),
            root
        );
        assert_eq!(
            fixture.ui.tree.copy_selection(fixture.ui.root),
            Some(selected.as_str())
        );

        fixture.ui.tree.set_focus(None);
        fixture.sync()?;
        let rows = &fixture.console.rows;
        assert!(
            rows.pool.row_mount(&key).is_none(),
            "band {band}, window {:?}, pins {:?}, focus {:?}",
            rows.window,
            rows.pinned,
            fixture.ui.tree.focused()
        );
        Ok(())
    }

    #[test]
    fn collapsed_log_refreshes_a_selected_offscreen_tail_row() -> Result<()> {
        let mut fixture = Fixture::new(50)?;
        assert!(
            fixture
                .ui
                .store
                .set(fixture.console.paths.collapse, true.into())
        );
        fixture.sync()?;
        let band = fixture.console.view.entries.len() - 1;
        let tail = fixture.console.view.entries[band].first;
        let repeats = fixture.console.view.entries[band].repeats;
        let node = fixture.console.rows.pool.row_mount(&tail).unwrap().root();
        let message = fixture.ui.tree.find_by_key(node, "message").unwrap();
        assert!(fixture.ui.tree.set_focus_in(fixture.ui.root, message));
        assert!(fixture.ui.tree.set_text_selection_utf16(message, [0, 3]));
        fixture.sync()?;
        assert!(fixture.wheel(PointerPhase::Wheel([0.0, -10_000.0], Default::default())));
        fixture.sync()?;
        assert!(
            !fixture.console.rows.window.contains(&band),
            "band {band} window {:?} offset {} limit {}",
            fixture.console.rows.window,
            fixture.console.rows.offset,
            fixture.console.rows.limit()
        );
        assert!(fixture.console.rows.pinned.contains(&band));
        fixture.console.append(&mut fixture.ui);
        fixture.sync()?;
        assert_eq!(
            fixture.console.rows.pool.row_mount(&tail).unwrap().root(),
            node
        );
        let badge = fixture.ui.tree.find_by_key(node, "repeats").unwrap();
        assert_eq!(
            fixture.ui.tree.text_content(badge).unwrap().as_str(),
            format!("×{}", repeats + 1)
        );
        assert_eq!(fixture.ui.tree.copy_selection(fixture.ui.root), Some("Ren"));
        Ok(())
    }
}
