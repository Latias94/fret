use taffy::geometry::Line;
use taffy::prelude::{TaffyFitContent, TaffyGridLine};
use taffy::style::{
    GridPlacement, GridTemplateComponent, GridTemplateRepetition, LengthPercentage,
    MaxTrackSizingFunction, MinTrackSizingFunction, TrackSizingFunction,
};

use crate::UiValue;

use super::{CalcLengths, Length, LengthContext, calc::numeric_length};

pub use taffy::style::RepetitionCount;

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

    pub(super) fn resolve(&self, context: LengthContext<'_>) -> GridTemplateComponent<String> {
        match self {
            Self::Single(track) => GridTemplateComponent::Single(track.resolve(context)),
            Self::Repeat {
                count,
                tracks,
                line_names,
            } => GridTemplateComponent::Repeat(GridTemplateRepetition {
                count: *count,
                tracks: tracks.iter().map(|track| track.resolve(context)).collect(),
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
}

impl TrackSize {
    pub(super) fn resolve(self, context: LengthContext<'_>) -> TrackSizingFunction {
        use GridMax as Max;
        use GridMin as Min;
        let min = match self.min {
            Min::Length(value) => MinTrackSizingFunction::from(value.dimension(context)),
            Min::MinContent => MinTrackSizingFunction::min_content(),
            Min::MaxContent => MinTrackSizingFunction::max_content(),
        };
        let max = match self.max {
            Max::Length(value) => MaxTrackSizingFunction::from(value.dimension(context)),
            Max::Fraction(value) => MaxTrackSizingFunction::fr(value),
            Max::MinContent => MaxTrackSizingFunction::min_content(),
            Max::MaxContent => MaxTrackSizingFunction::max_content(),
            Max::FitContent(value) => MaxTrackSizingFunction::fit_content(
                value.to_taffy(context, LengthPercentage::length(0.0)),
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
