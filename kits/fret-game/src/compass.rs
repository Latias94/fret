//! World heading and elevation projected onto a horizontal tape.

use crate::unit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompassEdge {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevation {
    Above,
    Level,
    Below,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompassProjection {
    /// A fraction of the tape width measured from its left edge.
    pub x: f32,
    pub delta_deg: f32,
    pub edge: Option<CompassEdge>,
    pub elevation: Elevation,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompassTape {
    horizontal_fov_deg: f32,
    level_tolerance_deg: f32,
}

impl CompassTape {
    /// The horizontal FOV is in `(0, 360]`. The level band is symmetric about zero.
    pub fn new(horizontal_fov_deg: f32, level_tolerance_deg: f32) -> Option<Self> {
        (horizontal_fov_deg > 0.0
            && horizontal_fov_deg <= 360.0
            && level_tolerance_deg.is_finite()
            && level_tolerance_deg >= 0.0)
            .then_some(Self {
                horizontal_fov_deg,
                level_tolerance_deg,
            })
    }

    /// Headings increase clockwise. Positive elevation is above the camera's sightline.
    pub fn project(
        &self,
        camera_heading_deg: f32,
        marker_heading_deg: f32,
        elevation_delta_deg: f32,
    ) -> Option<CompassProjection> {
        if ![camera_heading_deg, marker_heading_deg, elevation_delta_deg]
            .into_iter()
            .all(f32::is_finite)
        {
            return None;
        }
        let camera = camera_heading_deg.rem_euclid(360.0);
        let marker = marker_heading_deg.rem_euclid(360.0);
        let delta = (marker - camera).rem_euclid(360.0);
        // Resolve the antipode to the left for a deterministic seam.
        let delta_deg = if delta >= 180.0 { delta - 360.0 } else { delta };
        let offset = delta_deg / self.horizontal_fov_deg;
        let edge = if offset < -0.5 {
            Some(CompassEdge::Left)
        } else if offset > 0.5 {
            Some(CompassEdge::Right)
        } else {
            None
        };
        let elevation = if elevation_delta_deg > self.level_tolerance_deg {
            Elevation::Above
        } else if elevation_delta_deg < -self.level_tolerance_deg {
            Elevation::Below
        } else {
            Elevation::Level
        };
        Some(CompassProjection {
            x: unit(0.5 + offset),
            delta_deg,
            edge,
            elevation,
        })
    }
}
