use std::cell::Cell;

use taffy::prelude::TaffyFitContent;
use taffy::style::{
    GridTemplateComponent, GridTemplateRepetition, LengthPercentage, MaxTrackSizingFunction,
    MinTrackSizingFunction, TrackSizingFunction,
};

use crate::UiValue;

use super::{Direction, Length, UnitFlags, ViewportMetrics};

pub use taffy::style::RepetitionCount;

const AUTHORED_TRACK_LIMIT: usize = 1024;

/// Smallest size of a grid track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridMin {
    Length(Length),
    MinContent,
    MaxContent,
}

/// Largest size of a grid track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridMax {
    Length(Length),
    Fraction(f32),
    MinContent,
    MaxContent,
    FitContent(Length),
}

/// A single column or row's sizing rule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackSize {
    pub min: GridMin,
    pub max: GridMax,
}

/// One size or a repeated sequence in a grid template.
#[derive(Debug, Clone, PartialEq)]
pub enum GridTrack {
    Single(TrackSize),
    Repeat {
        count: RepetitionCount,
        tracks: Vec<TrackSize>,
        line_names: Vec<Vec<String>>,
    },
}

type Context<'a> = (ViewportMetrics, Direction, &'a Cell<UnitFlags>);

impl GridTrack {
    pub const fn length(length: Length) -> Self {
        Self::Single(TrackSize {
            min: GridMin::Length(length),
            max: GridMax::Length(length),
        })
    }

    pub const fn fr(weight: f32) -> Self {
        Self::Single(TrackSize {
            min: GridMin::Length(Length::Auto),
            max: GridMax::Fraction(weight),
        })
    }

    pub(super) fn resolve(&self, context: Context<'_>) -> GridTemplateComponent<String> {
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
}

impl TrackSize {
    fn resolve(self, context: Context<'_>) -> TrackSizingFunction {
        use GridMax as Max;
        use GridMin as Min;
        let min = match self.min {
            Min::Length(value) => value.to_taffy(context, MinTrackSizingFunction::auto()),
            Min::MinContent => MinTrackSizingFunction::min_content(),
            Min::MaxContent => MinTrackSizingFunction::max_content(),
        };
        let max = match self.max {
            Max::Length(value) => value.to_taffy(context, MaxTrackSizingFunction::auto()),
            Max::Fraction(value) => MaxTrackSizingFunction::fr(value),
            Max::MinContent => MaxTrackSizingFunction::min_content(),
            Max::MaxContent => MaxTrackSizingFunction::max_content(),
            Max::FitContent(value) => MaxTrackSizingFunction::fit_content(
                value.to_taffy(context, LengthPercentage::length(0.0)),
            ),
        };
        TrackSizingFunction { min, max }
    }
}

pub(crate) fn parse_grid_tracks(value: &UiValue) -> Option<Vec<GridTrack>> {
    if *value == UiValue::Null {
        return Some(Vec::new());
    }
    if let Some(text) = value.as_str() {
        if text.trim() == "none" {
            return Some(Vec::new());
        }
        let mut remaining = AUTHORED_TRACK_LIMIT;
        grid_terms(text)
            .map(|term| grid_track(term, &mut remaining))
            .collect()
    } else {
        Some(vec![GridTrack::length(value.length()?)])
    }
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

fn grid_track(term: &str, remaining: &mut usize) -> Option<GridTrack> {
    if let Some(args) = grid_function(term, "repeat") {
        let (count, tracks) = args.split_once(',')?;
        let count = count
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|count| *count > 0)?;
        let count_size = usize::from(count);
        let mut sizes = Vec::new();
        for term in grid_terms(tracks) {
            *remaining = remaining.checked_sub(count_size)?;
            sizes.push(track_size(term)?);
        }
        return (!sizes.is_empty()).then_some(GridTrack::Repeat {
            count: RepetitionCount::Count(count),
            tracks: sizes,
            line_names: Vec::new(),
        });
    }
    *remaining = remaining.checked_sub(1)?;
    track_size(term).map(GridTrack::Single)
}

fn grid_function<'a>(term: &'a str, name: &str) -> Option<&'a str> {
    term.strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

fn track_size(term: &str) -> Option<TrackSize> {
    let automatic = GridMin::Length(Length::Auto);
    if let Some(args) = grid_function(term, "minmax") {
        let (min, max) = args.split_once(',')?;
        return Some(TrackSize {
            min: minimum(track_breadth(min.trim())?)?,
            max: track_breadth(max.trim())?,
        });
    }
    let max = if let Some(arg) = grid_function(term, "fit-content") {
        GridMax::FitContent(track_length(arg.trim())?)
    } else {
        track_breadth(term)?
    };
    Some(TrackSize {
        min: minimum(max).unwrap_or(automatic),
        max,
    })
}

fn minimum(max: GridMax) -> Option<GridMin> {
    Some(match max {
        GridMax::Length(value) => GridMin::Length(value),
        GridMax::MinContent => GridMin::MinContent,
        GridMax::MaxContent => GridMin::MaxContent,
        GridMax::Fraction(_) | GridMax::FitContent(_) => return None,
    })
}

fn track_breadth(term: &str) -> Option<GridMax> {
    Some(match term {
        "auto" => GridMax::Length(Length::Auto),
        "min-content" => GridMax::MinContent,
        "max-content" => GridMax::MaxContent,
        _ if let Some(weight) = term.strip_suffix("fr") => GridMax::Fraction(track_number(weight)?),
        _ => GridMax::Length(track_length(term)?),
    })
}

fn track_length(term: &str) -> Option<Length> {
    let split = term
        .find(|ch: char| !matches!(ch, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'))
        .unwrap_or(term.len());
    let (number, unit) = term.split_at(split);
    let number = track_number(number)?;
    Some(match unit {
        "" | "px" => Length::Px(number),
        "%" => Length::Percent(number),
        "vw" => Length::Vw(number),
        "vh" => Length::Vh(number),
        "vmin" => Length::Vmin(number),
        "vmax" => Length::Vmax(number),
        "rem" => Length::Rem(number),
        _ => return None,
    })
}

fn track_number(text: &str) -> Option<f32> {
    text.parse::<f32>()
        .ok()
        .filter(|number| number.is_finite() && *number >= 0.0)
}
