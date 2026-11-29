use std::cell::Cell;

use taffy::prelude::TaffyFitContent;
use taffy::style::{
    GridTemplateComponent, GridTemplateRepetition, LengthPercentage, MaxTrackSizingFunction,
    MinTrackSizingFunction, TrackSizingFunction,
};

use super::{Direction, Length, UnitFlags, ViewportMetrics};

pub use taffy::style::RepetitionCount;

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

    pub(super) fn flags(&self, context: Context<'_>) {
        match self {
            Self::Single(track) => {
                track.resolve(context);
            }
            Self::Repeat { tracks, .. } => {
                for track in tracks {
                    track.resolve(context);
                }
            }
        }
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
