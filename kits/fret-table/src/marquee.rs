use std::ops::Range;

use fret_core::{
    SeatId,
    behaviors::{ItemEligibility, SelectionMode},
    layout::Direction,
};

use crate::{
    CellKey, CellSelection, RowKey, Table, TableRowKey, TableWindow, columns::overlapping_bands,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarqueeTarget {
    Rows,
    Cells,
}

/// A scroll-independent rectangle in the table's complete physical content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableMarquee {
    pub target: MarqueeTarget,
    pub start: [f64; 2],
    pub end: [f64; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MarqueeViewport {
    pub size: [f64; 2],
    pub scroll: [f64; 2],
    pub content_size: [f64; 2],
    pub center_clip: Range<f64>,
    pub center_content: Range<f64>,
    pub sticky_inset: f64,
    pub direction: Direction,
}

impl From<&TableWindow> for MarqueeViewport {
    fn from(window: &TableWindow) -> Self {
        Self {
            size: window.viewport,
            scroll: window.scroll,
            content_size: window.content_size,
            center_clip: window.center_clip.clone(),
            center_content: window.center_content.clone(),
            sticky_inset: window.sticky_inset,
            direction: window.direction,
        }
    }
}

impl TableWindow {
    /// Maps a body-viewport point to content pixels, including the scroll offsets and pin zones.
    pub fn content_point(&self, point: [f64; 2]) -> [f64; 2] {
        MarqueeViewport::from(self).content_point(point)
    }

    /// Signed edge proximity in `[-1, 1]` on each axis. The host can scale this by
    /// scroll speed and elapsed time, then request a fresh window.
    pub fn marquee_scroll_direction(&self, point: [f64; 2], margin: f64) -> [f64; 2] {
        MarqueeViewport::from(self).scroll_direction(point, margin)
    }
}

impl MarqueeViewport {
    pub fn content_point(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let clip = &self.center_clip;
        let x = x.clamp(0.0, self.size[0]);
        let content_x = if x < clip.start || clip.start >= self.size[0] {
            x
        } else if x >= clip.end && clip.end < self.size[0] {
            self.content_size[0] - self.size[0] + x
        } else {
            let offset = if self.direction.is_rtl() {
                self.center_content.end
                    - self.center_content.start
                    - (clip.end - clip.start)
                    - self.scroll[0]
            } else {
                self.scroll[0]
            };
            (x + offset).clamp(self.center_content.start, self.center_content.end)
        };
        [
            content_x.clamp(0.0, self.content_size[0]),
            (y.clamp(self.sticky_inset, self.size[1]) + self.scroll[1]).min(self.content_size[1]),
        ]
    }

    pub fn scroll_limit(&self) -> [f64; 2] {
        [
            ((self.center_content.end - self.center_content.start)
                - (self.center_clip.end - self.center_clip.start))
                .max(0.0),
            (self.content_size[1] - self.size[1]).max(0.0),
        ]
    }

    pub fn scroll_direction(&self, point: [f64; 2], margin: f64) -> [f64; 2] {
        let edge = |point: f64, clip: Range<f64>| {
            let margin = margin.min((clip.end - clip.start) * 0.5);
            if !point.is_finite() || !margin.is_finite() || margin <= 0.0 {
                return 0.0;
            }
            if point < clip.start + margin {
                ((point - clip.start) / margin - 1.0).clamp(-1.0, 0.0)
            } else if point > clip.end - margin {
                ((point - clip.end) / margin + 1.0).clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let mut direction = [
            edge(point[0], self.center_clip.clone()),
            edge(point[1], self.sticky_inset..self.size[1]),
        ];
        if self.direction.is_rtl() {
            direction[0] = -direction[0];
        }
        let limit = self.scroll_limit();
        for axis in 0..2 {
            if (direction[axis] < 0.0 && self.scroll[axis] <= 0.0)
                || (direction[axis] > 0.0 && self.scroll[axis] >= limit[axis])
            {
                direction[axis] = 0.0;
            }
        }
        direction
    }
}

impl Table {
    /// Selects a content rectangle immediately. Additive selection preserves existing keys.
    pub fn select_marquee(&mut self, marquee: TableMarquee, additive: bool) -> bool {
        if !valid(marquee) {
            return false;
        }
        if !additive {
            match marquee.target {
                MarqueeTarget::Rows => self.selected_rows.clear(&mut self.row_selection_delta),
                MarqueeTarget::Cells => self.selected_cells.clear(&mut self.cell_selection_delta),
            }
        }
        let seat = SeatId::PRIMARY;
        let changed = self.preview_marquee(seat, marquee);
        self.finish_marquee(seat, marquee.target);
        changed
    }

    /// Previews an additive rectangle for one seat. Moving or shrinking it retracts
    /// that seat's previous contribution, even if the affected cells are offscreen.
    pub fn preview_marquee(&mut self, seat: SeatId, marquee: TableMarquee) -> bool {
        self.preview_marquee_with(seat, marquee, |_| true, |_| true)
    }

    pub(crate) fn preview_marquee_with(
        &mut self,
        seat: SeatId,
        marquee: TableMarquee,
        row_eligible: impl Fn(&RowKey) -> bool,
        cell_eligible: impl Fn(&CellKey) -> bool,
    ) -> bool {
        if !valid(marquee) {
            return false;
        }
        self.prepare_rows();
        self.update_row_axis();
        let rows = overlapping_bands(
            self.row_axis.as_ref().expect("initialized row axis"),
            interval(marquee, 1),
            0,
        );
        let keys = self.order.rows[rows]
            .iter()
            .filter_map(|row| match &row.key {
                TableRowKey::Data(key) => Some(key),
                TableRowKey::Group { .. } => None,
            });
        match marquee.target {
            MarqueeTarget::Rows => {
                let topology = self.order.selection(&self.raw, row_eligible);
                self.selected_rows.apply_range_contribution(
                    seat,
                    keys,
                    &topology,
                    &mut self.row_selection_delta,
                );
                self.row_selection_delta.clear();
            }
            MarqueeTarget::Cells => {
                let columns = self
                    .columns
                    .overlapping(interval(marquee, 0), self.direction);
                self.cell_selection_keys.extend(keys.flat_map(|row| {
                    columns
                        .clone()
                        .into_iter()
                        .flat_map(|range| self.columns.keys(range))
                        .map(move |column| CellKey {
                            row: row.clone(),
                            column: column.clone(),
                        })
                }));
                let topology = CellSelection {
                    keys: &self.cell_selection_keys,
                    eligibility: |key: &CellKey| {
                        let mut flags = ItemEligibility::EXISTS | ItemEligibility::VISIBLE;
                        flags.set(
                            ItemEligibility::SELECTABLE,
                            row_eligible(&key.row) && cell_eligible(key),
                        );
                        flags
                    },
                };
                self.selected_cells.apply_range_contribution(
                    seat,
                    &self.cell_selection_keys,
                    &topology,
                    &mut self.cell_selection_delta,
                );
                self.cell_selection_keys.clear();
                self.cell_selection_delta.clear();
            }
        }
        true
    }

    pub fn finish_marquee(&mut self, seat: SeatId, target: MarqueeTarget) {
        match target {
            MarqueeTarget::Rows => self.selected_rows.finish_range_contribution(seat),
            MarqueeTarget::Cells => self.selected_cells.finish_range_contribution(seat),
        }
    }

    pub fn cancel_marquee(&mut self, seat: SeatId, target: MarqueeTarget) {
        // An empty range retracts only this seat's contribution.
        self.preview_marquee(
            seat,
            TableMarquee {
                target,
                start: [0.0; 2],
                end: [0.0; 2],
            },
        );
    }

    pub(crate) fn marquee_target(&self) -> Option<MarqueeTarget> {
        if self.selected_cells.mode() == SelectionMode::Multiple {
            Some(MarqueeTarget::Cells)
        } else if self.selected_rows.mode() == SelectionMode::Multiple {
            Some(MarqueeTarget::Rows)
        } else {
            None
        }
    }
}

fn valid(marquee: TableMarquee) -> bool {
    marquee
        .start
        .into_iter()
        .chain(marquee.end)
        .all(f64::is_finite)
}

fn interval(marquee: TableMarquee, axis: usize) -> Range<f64> {
    let start = marquee.start[axis].min(marquee.end[axis]);
    let end = marquee.start[axis].max(marquee.end[axis]);
    start..if axis == 1 && start == end && marquee.start != marquee.end {
        end.next_up()
    } else {
        end
    }
}
