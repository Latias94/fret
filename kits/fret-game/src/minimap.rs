//! Map rotation and radial clipping of semantic icon positions.

use fret_render::ClipPolygon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinimapOrientation {
    NorthLocked,
    CameraRotated,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MinimapBoundary {
    /// Radius in logical pixels around the viewport's center.
    Circle { radius: f32 },
    /// Renderer-validated boundary in the same logical coordinates as the center.
    ConvexPolygon(ClipPolygon),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimapIcon {
    pub position: [f32; 2],
    /// Local rotation to apply to an icon under the rotated map transform.
    pub counter_rotation_rad: f32,
    pub clamped: bool,
}

#[derive(Debug)]
pub struct MinimapViewport {
    center: [f32; 2],
    boundary: MinimapBoundary,
    orientation: MinimapOrientation,
}

impl MinimapViewport {
    /// The center must be finite and strictly inside a polygon boundary. A
    /// circle must have positive radius and finite logical bounds.
    pub fn new(
        center: [f32; 2],
        boundary: MinimapBoundary,
        orientation: MinimapOrientation,
    ) -> Option<Self> {
        if !center.into_iter().all(f32::is_finite) {
            return None;
        }
        let valid = match &boundary {
            MinimapBoundary::Circle { radius } => {
                *radius > 0.0 && center.into_iter().all(|c| (c.abs() + radius).is_finite())
            }
            MinimapBoundary::ConvexPolygon(polygon) => {
                polygon.contour().contains(center)
                    && polygon
                        .planes()
                        .iter()
                        .all(|&plane| plane_distance(plane, center.map(f64::from)) < 0.0)
            }
        };
        valid.then_some(Self {
            center,
            boundary,
            orientation,
        })
    }

    /// Positive angles are clockwise in logical coordinates (+X right, +Y down).
    /// North-locked maps use zero rotation and need no yaw sample.
    pub fn map_rotation_rad(&self, camera_yaw_rad: f32) -> Option<f32> {
        match self.orientation {
            MinimapOrientation::NorthLocked => Some(0.0),
            MinimapOrientation::CameraRotated => {
                camera_yaw_rad.is_finite().then_some(-camera_yaw_rad)
            }
        }
    }

    /// Projects a north-locked offset in logical pixels from the map center.
    /// Camera mode rotates the offset by `-yaw` and returns `+yaw` for the icon.
    /// Outside points pin to the first boundary on the ray from the center.
    pub fn project_icon(&self, offset: [f32; 2], camera_yaw_rad: f32) -> Option<MinimapIcon> {
        if !offset.into_iter().all(f32::is_finite) {
            return None;
        }
        let rotation = self.map_rotation_rad(camera_yaw_rad)?;
        let [x, y] = offset.map(f64::from);
        let (sin, cos) = f64::from(rotation).sin_cos();
        let direction = [cos * x - sin * y, sin * x + cos * y];
        let center = self.center.map(f64::from);
        let fraction = match &self.boundary {
            MinimapBoundary::Circle { radius } => {
                let radius = f64::from(*radius);
                let length = x.hypot(y);
                if length > radius {
                    radius / length
                } else {
                    1.0
                }
            }
            MinimapBoundary::ConvexPolygon(polygon) => {
                polygon.planes().iter().fold(1.0_f64, |fraction, &plane| {
                    let [nx, ny, _] = plane.map(f64::from);
                    let speed = nx * direction[0] + ny * direction[1];
                    if speed > 0.0 {
                        fraction.min(-plane_distance(plane, center) / speed)
                    } else {
                        fraction
                    }
                })
            }
        };
        let point_at =
            |fraction| std::array::from_fn(|i| (center[i] + direction[i] * fraction) as f32);
        let contains = |point: [f32; 2]| match &self.boundary {
            MinimapBoundary::Circle { radius } => {
                let [x, y] = point.map(f64::from);
                (x - center[0]).hypot(y - center[1]) <= f64::from(*radius)
            }
            MinimapBoundary::ConvexPolygon(polygon) => polygon.contour().contains(point),
        };
        let mut position = point_at(fraction);
        let rounded_outside = !contains(position);
        if rounded_outside {
            // Keep the rounded position on the clip's interior side of the ray intersection.
            let (mut lo, mut hi) = (0.0, fraction);
            position = self.center;
            for _ in 0..f32::MANTISSA_DIGITS {
                let mid = f64::midpoint(lo, hi);
                let point = point_at(mid);
                if contains(point) {
                    lo = mid;
                    position = point;
                } else {
                    hi = mid;
                }
            }
        }
        Some(MinimapIcon {
            position,
            counter_rotation_rad: -rotation,
            clamped: fraction < 1.0 || rounded_outside,
        })
    }
}

fn plane_distance(plane: [f32; 3], [x, y]: [f64; 2]) -> f64 {
    let [nx, ny, offset] = plane.map(f64::from);
    nx * x + ny * y + offset
}
