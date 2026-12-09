use taffy::geometry::Line as SolverLine;
use taffy::prelude::{TaffyFitContent, TaffyGridLine};
use taffy::style::{
    GridPlacement as SolverPlacement, GridTemplateComponent, GridTemplateRepetition,
    LengthPercentage, MaxTrackSizingFunction, MinTrackSizingFunction, TrackSizingFunction,
};

use crate::UiValue;

use super::{CalcLengths, Length, LengthContext, Line, calc::numeric_length};

/// Repetition of a group of explicit grid tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepetitionCount {
    /// Repeat a fixed number of times.
    Count(u16),
    /// Fill the available space with as many tracks as fit.
    AutoFill,
    /// Fill the available space, collapsing unoccupied repeated tracks.
    AutoFit,
}

/// A grid item's placement at one end of an axis.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum GridPlacement<S = String> {
    /// Use automatic placement.
    #[default]
    Auto,
    /// One-based line number. Negative indices count back from the end.
    Line(i16),
    /// Choose the given occurrence of a named line.
    NamedLine(S, i16),
    /// Span the given number of tracks.
    Span(u16),
    /// Span to the given occurrence of a named line.
    NamedSpan(S, u16),
}

impl<S> GridPlacement<S> {
    /// Places the item at a one-based grid line.
    pub const fn from_line_index(index: i16) -> Self {
        Self::Line(index)
    }
}

impl<S> Line<GridPlacement<S>> {
    /// Starts at a one-based grid line with an automatic end.
    pub const fn from_line_index(index: i16) -> Self {
        Self {
            start: GridPlacement::Line(index),
            end: GridPlacement::Auto,
        }
    }
}

impl Line<GridPlacement<String>> {
    pub(super) fn to_taffy(&self) -> SolverLine<SolverPlacement<String>> {
        let placement = |source: &GridPlacement<String>| match source {
            GridPlacement::Auto => SolverPlacement::Auto,
            GridPlacement::Line(index) => SolverPlacement::from_line_index(*index),
            GridPlacement::NamedLine(name, index) => {
                SolverPlacement::NamedLine(name.clone(), *index)
            }
            GridPlacement::Span(count) => SolverPlacement::Span(*count),
            GridPlacement::NamedSpan(name, count) => {
                SolverPlacement::NamedSpan(name.clone(), *count)
            }
        };
        SolverLine {
            start: placement(&self.start),
            end: placement(&self.end),
        }
    }
}

const AUTHORED_TRACK_LIMIT: usize = 1024;

/// Smallest size of a grid track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridMin {
    /// Resolves a fixed, relative, or automatic minimum.
    Length(Length),
    /// Uses the content's smallest intrinsic contribution.
    MinContent,
    /// Uses the content's largest intrinsic contribution.
    MaxContent,
}

/// Largest size of a grid track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridMax {
    /// Resolves a fixed, relative, or automatic maximum.
    Length(Length),
    /// Takes a weighted fraction of remaining track space.
    Fraction(f32),
    /// Caps the track at its min-content contribution.
    MinContent,
    /// Caps the track at its max-content contribution.
    MaxContent,
    /// Fits max-content up to a limit, with an automatic minimum.
    FitContent(Length),
}

/// A single column or row's sizing rule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackSize {
    /// Minimum sizing function for the track.
    pub min: GridMin,
    /// Maximum sizing function for the track.
    pub max: GridMax,
}

/// One size or a repeated sequence in a grid template.
#[derive(Debug, Clone, PartialEq)]
pub enum GridTrack {
    /// A single track with its own minimum and maximum.
    Single(TrackSize),
    /// Repeats a group of track sizes and grid line names.
    Repeat {
        /// Explicit count or automatic repetition rule.
        count: RepetitionCount,
        /// Track sizes in one repetition, in template order.
        tracks: Vec<TrackSize>,
        /// Names for all boundaries of the repeated group, including its first and last lines.
        line_names: Vec<Vec<String>>,
    },
}

impl GridTrack {
    /// Creates a track using the same length for its minimum and maximum.
    pub const fn length(length: Length) -> Self {
        Self::Single(TrackSize {
            min: GridMin::Length(length),
            max: GridMax::Length(length),
        })
    }

    /// Creates a track with an automatic minimum and a fractional maximum.
    pub const fn fr(weight: f32) -> Self {
        Self::Single(TrackSize {
            min: GridMin::Length(Length::Auto),
            max: GridMax::Fraction(weight),
        })
    }

    pub(super) fn resolve(
        &self,
        context: LengthContext<'_>,
        omega: bool,
    ) -> GridTemplateComponent<String> {
        match self {
            Self::Single(track) => GridTemplateComponent::Single(track.resolve(context, omega)),
            Self::Repeat {
                count,
                tracks,
                line_names,
            } => GridTemplateComponent::Repeat(GridTemplateRepetition {
                count: match count {
                    RepetitionCount::Count(count) => taffy::style::RepetitionCount::Count(*count),
                    RepetitionCount::AutoFill => taffy::style::RepetitionCount::AutoFill,
                    RepetitionCount::AutoFit => taffy::style::RepetitionCount::AutoFit,
                },
                tracks: tracks
                    .iter()
                    .map(|track| track.resolve(context, omega))
                    .collect(),
                line_names: if line_names.len() == tracks.len() + 1 {
                    line_names.clone()
                } else {
                    Vec::new()
                },
            }),
        }
    }

    pub(crate) fn track_sizes(&self) -> &[TrackSize] {
        match self {
            Self::Single(track) => std::slice::from_ref(track),
            Self::Repeat { tracks, .. } => tracks,
        }
    }

    fn explicit_track_count(&self) -> Option<usize> {
        match self {
            Self::Single(_) => Some(1),
            Self::Repeat {
                tracks,
                count: RepetitionCount::Count(count),
                ..
            } => tracks
                .len()
                .checked_mul(usize::from(*count))
                .filter(|count| *count > 0),
            Self::Repeat { .. } => None,
        }
    }
}

impl TrackSize {
    fn omega_min(self) -> GridMin {
        match (self.min, self.max) {
            (GridMin::Length(Length::Auto), GridMax::Fraction(_)) => {
                GridMin::Length(Length::Px(0.0))
            }
            _ => self.min,
        }
    }

    pub(super) fn resolve(self, context: LengthContext<'_>, omega: bool) -> TrackSizingFunction {
        use GridMax as Max;
        use GridMin as Min;
        let min = match if omega { self.omega_min() } else { self.min } {
            Min::Length(value) => MinTrackSizingFunction::from(value.dimension(context)),
            Min::MinContent => MinTrackSizingFunction::min_content(),
            Min::MaxContent => MinTrackSizingFunction::max_content(),
        };
        let max = match self.max {
            Max::Length(value) => MaxTrackSizingFunction::from(value.dimension(context)),
            Max::Fraction(value) => {
                MaxTrackSizingFunction::fr(super::omega_node::solver_length(value, true))
            }
            Max::MinContent => MaxTrackSizingFunction::min_content(),
            Max::MaxContent => MaxTrackSizingFunction::max_content(),
            Max::FitContent(value) => MaxTrackSizingFunction::fit_content(
                value.to_taffy_non_negative(context, LengthPercentage::length(0.0)),
            ),
        };
        TrackSizingFunction { min, max }
    }

    pub(crate) fn lengths(self) -> impl Iterator<Item = Length> {
        [
            match self.min {
                GridMin::Length(value) => Some(value),
                _ => None,
            },
            match self.max {
                GridMax::Length(value) | GridMax::FitContent(value) => Some(value),
                _ => None,
            },
        ]
        .into_iter()
        .flatten()
    }
}

pub(super) fn omega_grid_tracks(tracks: &[GridTrack]) -> impl Iterator<Item = &GridTrack> {
    let mut remaining = 64_usize;
    tracks.iter().map_while(move |track| {
        remaining = remaining.checked_sub(track.explicit_track_count()?)?;
        Some(track)
    })
}

pub(crate) fn parse_grid_tracks(
    value: &UiValue,
    calcs: &mut CalcLengths,
) -> Option<Vec<GridTrack>> {
    if *value == UiValue::Null {
        return Some(Vec::new());
    }
    if let Some(text) = value.as_str() {
        if text.trim() == "none" {
            return Some(Vec::new());
        }
        let mut remaining = AUTHORED_TRACK_LIMIT;
        let mut auto_repeat = false;
        grid_terms(text)
            .map(|term| grid_track(term, &mut remaining, &mut auto_repeat, calcs))
            .collect()
    } else {
        Some(vec![GridTrack::length(value.length()?)])
    }
}

pub(crate) fn parse_auto_tracks(
    value: &UiValue,
    calcs: &mut CalcLengths,
) -> Option<Vec<TrackSize>> {
    parse_grid_tracks(value, calcs)?
        .into_iter()
        .map(|track| match track {
            GridTrack::Single(size) => Some(size),
            GridTrack::Repeat { .. } => None,
        })
        .collect()
}

pub(crate) fn parse_grid_placement(value: &UiValue) -> Option<Line<GridPlacement<String>>> {
    let placement = |text: &str| {
        let mut terms = text.split_whitespace();
        let item = match terms.next()? {
            "auto" => GridPlacement::Auto,
            "span" => GridPlacement::Span(
                terms
                    .next()?
                    .parse::<u16>()
                    .ok()
                    .filter(|span| (1..=1024).contains(span))?,
            ),
            line => {
                let line = line
                    .parse::<i16>()
                    .ok()
                    .filter(|line| *line != 0 && line.unsigned_abs() <= 1024)?;
                GridPlacement::from_line_index(line)
            }
        };
        terms.next().is_none().then_some(item)
    };
    if let Some(text) = value.as_str() {
        let (start, end) = text.split_once('/').unwrap_or((text, "auto"));
        return Some(Line {
            start: placement(start)?,
            end: placement(end)?,
        });
    }
    let line = i16::try_from(value.as_i64()?).ok()?;
    (line != 0 && line.unsigned_abs() <= 1024).then(|| Line::from_line_index(line))
}

fn grid_terms(text: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0_usize;
    text.split(move |ch: char| match ch {
        '(' => {
            depth += 1;
            false
        }
        ')' => {
            depth = depth.saturating_sub(1);
            false
        }
        _ => depth == 0 && ch.is_ascii_whitespace(),
    })
    .filter(|term| !term.is_empty())
}

fn grid_track(
    term: &str,
    remaining: &mut usize,
    auto_repeat: &mut bool,
    calcs: &mut CalcLengths,
) -> Option<GridTrack> {
    if let Some(args) = grid_function(term, "repeat") {
        let (count, tracks) = args.split_once(',')?;
        let count = match count.trim() {
            "auto-fill" => RepetitionCount::AutoFill,
            "auto-fit" => RepetitionCount::AutoFit,
            count => RepetitionCount::Count(count.parse::<u16>().ok().filter(|count| *count > 0)?),
        };
        let count_size = match count {
            RepetitionCount::Count(count) => usize::from(count),
            _ if !std::mem::replace(auto_repeat, true) => 1,
            _ => return None,
        };
        let mut sizes = Vec::new();
        for term in grid_terms(tracks) {
            *remaining = remaining.checked_sub(count_size)?;
            let size = track_size(term, calcs)?;
            if !matches!(count, RepetitionCount::Count(_))
                && !matches!(size.min, GridMin::Length(value) if value != Length::Auto)
                && !matches!(size.max, GridMax::Length(value) if value != Length::Auto)
            {
                return None;
            }
            sizes.push(size);
        }
        return (!sizes.is_empty()).then_some(GridTrack::Repeat {
            count,
            tracks: sizes,
            line_names: Vec::new(),
        });
    }
    *remaining = remaining.checked_sub(1)?;
    track_size(term, calcs).map(GridTrack::Single)
}

fn grid_function<'a>(term: &'a str, name: &str) -> Option<&'a str> {
    term.strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

fn track_size(term: &str, calcs: &mut CalcLengths) -> Option<TrackSize> {
    let automatic = GridMin::Length(Length::Auto);
    if let Some(args) = grid_function(term, "minmax") {
        let (min, max) = top_level_comma(args)?;
        return Some(TrackSize {
            min: minimum(track_breadth(min.trim(), calcs)?)?,
            max: track_breadth(max.trim(), calcs)?,
        });
    }
    let max = if let Some(arg) = grid_function(term, "fit-content") {
        GridMax::FitContent(track_length(arg.trim(), calcs)?)
    } else {
        track_breadth(term, calcs)?
    };
    Some(TrackSize {
        min: minimum(max).unwrap_or(automatic),
        max,
    })
}

fn top_level_comma(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0_usize;
    let index = text.find(|ch| match ch {
        '(' => {
            depth += 1;
            false
        }
        ')' => {
            depth = depth.saturating_sub(1);
            false
        }
        ',' => depth == 0,
        _ => false,
    })?;
    Some((&text[..index], &text[index + 1..]))
}

fn minimum(max: GridMax) -> Option<GridMin> {
    Some(match max {
        GridMax::Length(value) => GridMin::Length(value),
        GridMax::MinContent => GridMin::MinContent,
        GridMax::MaxContent => GridMin::MaxContent,
        GridMax::Fraction(_) | GridMax::FitContent(_) => return None,
    })
}

fn track_breadth(term: &str, calcs: &mut CalcLengths) -> Option<GridMax> {
    Some(match term {
        "auto" => GridMax::Length(Length::Auto),
        "min-content" => GridMax::MinContent,
        "max-content" => GridMax::MaxContent,
        _ if let Some(weight) = term.strip_suffix("fr") => GridMax::Fraction(track_number(weight)?),
        _ => GridMax::Length(track_length(term, calcs)?),
    })
}

fn track_length(term: &str, calcs: &mut CalcLengths) -> Option<Length> {
    if let Some(length) = calcs.parse(term) {
        return Some(length);
    }
    let split = term
        .find(|ch: char| !matches!(ch, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'))
        .unwrap_or(term.len());
    let (number, unit) = term.split_at(split);
    let number = track_number(number)?;
    numeric_length(number, unit)
}

fn track_number(text: &str) -> Option<f32> {
    text.parse::<f32>()
        .ok()
        .filter(|number| number.is_finite() && *number >= 0.0)
}

// The trait borrows either the retained explicit template or one static cell track.
const fn solver_cell_track(track: TrackSize) -> [GridTemplateComponent<String>; 1] {
    let min = match track.min {
        GridMin::Length(Length::Px(value)) => MinTrackSizingFunction::length(value),
        _ => MinTrackSizingFunction::auto(),
    };
    let max = match track.max {
        GridMax::Fraction(value) => MaxTrackSizingFunction::fr(value),
        _ => MaxTrackSizingFunction::auto(),
    };
    [GridTemplateComponent::Single(TrackSizingFunction {
        min,
        max,
    })]
}

pub(super) fn cell_template(
    track: &'static [TrackSize],
) -> &'static [GridTemplateComponent<String>] {
    use crate::omega::{
        AUTO_TRACK_SLICE, CLAMPED_FIT_TRACK_SLICE, FR1_TRACK_SLICE, MINMAX_ZERO_FR1_TRACK_SLICE,
    };
    const HUG: &[GridTemplateComponent<String>] = &solver_cell_track(AUTO_TRACK_SLICE[0]);
    const CAPPED_HUG: &[GridTemplateComponent<String>] =
        &solver_cell_track(CLAMPED_FIT_TRACK_SLICE[0]);
    const FLEX: &[GridTemplateComponent<String>] = &solver_cell_track(FR1_TRACK_SLICE[0]);
    const ZERO_MIN_FLEX: &[GridTemplateComponent<String>] =
        &solver_cell_track(MINMAX_ZERO_FR1_TRACK_SLICE[0]);
    if track == AUTO_TRACK_SLICE {
        HUG
    } else if track == FR1_TRACK_SLICE {
        FLEX
    } else if track == MINMAX_ZERO_FR1_TRACK_SLICE {
        ZERO_MIN_FLEX
    } else {
        CAPPED_HUG
    }
}

use taffy::style::{BoxGenerationMode, Dimension, LengthPercentageAuto};
use taffy::{CoreStyle, GridContainerStyle, Point, Size, Style};

pub(super) struct GridStyleRef<'a> {
    pub(super) style: &'a Style,
    pub(super) cell: Option<[&'static [TrackSize]; 2]>,
}

impl CoreStyle for GridStyleRef<'_> {
    type CustomIdent = String;

    fn box_generation_mode(&self) -> BoxGenerationMode {
        self.style.box_generation_mode()
    }
    fn direction(&self) -> taffy::Direction {
        self.style.direction
    }
    fn overflow(&self) -> Point<taffy::Overflow> {
        self.style.overflow
    }
    fn scrollbar_width(&self) -> f32 {
        self.style.scrollbar_width
    }
    fn position(&self) -> taffy::Position {
        self.style.position
    }
    fn inset(&self) -> taffy::Rect<LengthPercentageAuto> {
        self.style.inset
    }
    fn size(&self) -> Size<Dimension> {
        self.style.size
    }
    fn min_size(&self) -> Size<LengthPercentageAuto> {
        self.style.min_size
    }
    fn max_size(&self) -> Size<LengthPercentageAuto> {
        self.style.max_size
    }
    fn aspect_ratio(&self) -> Option<f32> {
        self.style.aspect_ratio
    }
    fn margin(&self) -> taffy::Rect<LengthPercentageAuto> {
        self.style.margin
    }
    fn padding(&self) -> taffy::Rect<LengthPercentage> {
        self.style.padding
    }
    fn border(&self) -> taffy::Rect<LengthPercentage> {
        self.style.border
    }
    fn contain(&self) -> taffy::style::Contain {
        self.style.contain
    }
}

impl GridContainerStyle for GridStyleRef<'_> {
    type Repetition<'a>
        = <Style as GridContainerStyle>::Repetition<'a>
    where
        Self: 'a;
    type TemplateTrackList<'a>
        = <Style as GridContainerStyle>::TemplateTrackList<'a>
    where
        Self: 'a;
    type AutoTrackList<'a>
        = <Style as GridContainerStyle>::AutoTrackList<'a>
    where
        Self: 'a;
    type TemplateLineNames<'a>
        = <Style as GridContainerStyle>::TemplateLineNames<'a>
    where
        Self: 'a;
    type GridTemplateAreas<'a>
        = <Style as GridContainerStyle>::GridTemplateAreas<'a>
    where
        Self: 'a;

    fn grid_template_rows(&self) -> Option<Self::TemplateTrackList<'_>> {
        let tracks = self
            .cell
            .map_or(self.style.grid_template_rows.as_slice(), |cell| {
                cell_template(cell[1])
            });
        Some(tracks.iter().map(GridTemplateComponent::as_component_ref))
    }
    fn grid_template_columns(&self) -> Option<Self::TemplateTrackList<'_>> {
        let tracks = self
            .cell
            .map_or(self.style.grid_template_columns.as_slice(), |cell| {
                cell_template(cell[0])
            });
        Some(tracks.iter().map(GridTemplateComponent::as_component_ref))
    }
    fn grid_auto_rows(&self) -> Self::AutoTrackList<'_> {
        self.style.grid_auto_rows()
    }
    fn grid_auto_columns(&self) -> Self::AutoTrackList<'_> {
        self.style.grid_auto_columns()
    }
    fn grid_template_areas(&self) -> Option<Self::GridTemplateAreas<'_>> {
        self.style.grid_template_areas()
    }
    fn grid_template_column_names(&self) -> Option<Self::TemplateLineNames<'_>> {
        self.style.grid_template_column_names()
    }
    fn grid_template_row_names(&self) -> Option<Self::TemplateLineNames<'_>> {
        self.style.grid_template_row_names()
    }
    fn grid_auto_flow(&self) -> taffy::GridAutoFlow {
        self.style.grid_auto_flow
    }
    fn gap(&self) -> Size<LengthPercentage> {
        self.style.gap
    }
    fn align_content(&self) -> taffy::AlignContent {
        self.style.align_content
    }
    fn justify_content(&self) -> taffy::JustifyContent {
        self.style.justify_content
    }
    fn align_items(&self) -> taffy::AlignItems {
        self.style.align_items
    }
    fn justify_items(&self) -> taffy::JustifyItems {
        self.style.justify_items
    }
}

// Fully automatic, unit-span children fill a bounded explicit template without implicit tracks.
pub(super) fn auto_placement_fits(style: &Style, count: usize) -> bool {
    let track_count = |tracks: &[GridTemplateComponent<String>]| {
        tracks
            .iter()
            .map(|track| match track {
                GridTemplateComponent::Single(_) => 1,
                GridTemplateComponent::Repeat(repeat) => match repeat.count {
                    taffy::style::RepetitionCount::Count(count) => {
                        repeat.tracks.len() * usize::from(count)
                    }
                    _ => 0,
                },
            })
            .sum::<usize>()
    };
    count <= track_count(&style.grid_template_columns) * track_count(&style.grid_template_rows)
}

// A percentage basis is extrinsic when all tracks the child can occupy are extrinsic.
pub(super) fn supplied_axes(
    styles: &crate::tree::style::StyleColumns,
    parent: crate::NodeId,
    child: crate::NodeId,
    axes: [bool; 2],
    auto_fits: bool,
) -> [bool; 2] {
    let Some(grid) = styles.grid_style(parent) else {
        return [false; 2];
    };
    let definite =
        |tracks: &[GridTrack], placement: Option<&Line<GridPlacement<String>>>| {
            let line = |line: &GridPlacement<String>| match line {
                GridPlacement::Line(index) if *index > 0 => Some(*index as usize - 1),
                _ => None,
            };
            let span = |length| usize::from(length).max(1);
            let bounds = match placement {
                None
                | Some(Line {
                    start: GridPlacement::Auto,
                    end: GridPlacement::Auto,
                }) if auto_fits => None,
                Some(placement) => Some(match (line(&placement.start), line(&placement.end)) {
                    (Some(start), Some(end)) => {
                        (start.min(end), start.max(end).max(start.min(end) + 1))
                    }
                    (Some(start), None) => (
                        start,
                        start
                            + match placement.end {
                                GridPlacement::Span(n) => span(n),
                                _ => 1,
                            },
                    ),
                    (None, Some(end)) => {
                        let span = match placement.start {
                            GridPlacement::Span(n) => span(n),
                            _ => 1,
                        };
                        let Some(start) = end.checked_sub(span) else {
                            return false;
                        };
                        (start, end)
                    }
                    _ => return false,
                }),
                None => return false,
            };
            let (start, end) = bounds.unwrap_or((0, usize::MAX));
            let is_length = |length: Length| {
                !matches!(
                    length,
                    Length::Auto | Length::MinContent | Length::MaxContent
                )
            };
            let mut offset = 0;
            for entry in omega_grid_tracks(tracks) {
                let (sizes, count) = match entry {
                    GridTrack::Single(size) => (core::slice::from_ref(size), 1),
                    GridTrack::Repeat {
                        tracks,
                        count: RepetitionCount::Count(count),
                        ..
                    } => (tracks.as_slice(), usize::from(*count)),
                    GridTrack::Repeat { .. } => return false,
                };
                let limit = offset + sizes.len() * count;
                if !(start.max(offset)..end.min(limit)).all(|index| {
                    sizes.get((index - offset) % sizes.len()).is_some_and(|track| {
                    matches!(track.omega_min(), GridMin::Length(length) if is_length(length))
                        && match track.max {
                            GridMax::Length(length) => is_length(length),
                            GridMax::Fraction(_) => true,
                            _ => false,
                        }
                })
                }) {
                    return false;
                }
                if limit >= end {
                    return true;
                }
                offset = limit;
            }
            bounds.is_none() && offset > 0
        };
    [
        axes[0] && definite(&grid.grid_template_columns, styles.grid_column(child)),
        axes[1] && definite(&grid.grid_template_rows, styles.grid_row(child)),
    ]
}
