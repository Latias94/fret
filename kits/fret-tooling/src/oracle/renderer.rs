use fret_render::{Affine2d, BackgroundClip, BorderStyle, DrawCmd, DrawList, PixelSnap, QuadPaint};

use super::{Measurements, OracleFinding, OracleStatus, OracleVerdict};

const MIN_FS_SIMPLE_RATIO: f64 = 0.98;

#[derive(Debug, Clone, Copy, Default)]
pub struct RestingQuads {
    eligible: usize,
    total: usize,
}

impl RestingQuads {
    pub fn ratio(self) -> Option<f64> {
        (self.total != 0).then(|| self.eligible as f64 / self.total as f64)
    }

    pub fn finding(self) -> Option<OracleFinding> {
        let ratio = self.ratio()?;
        let verdict = if ratio < MIN_FS_SIMPLE_RATIO {
            OracleVerdict::NeedsReview
        } else {
            OracleVerdict::Pass
        };
        Some(OracleFinding::new(
            "fs_simple_ratio",
            verdict,
            OracleStatus::Measured,
            format!(
                "{} of {} emitted resting quads are eligible for fs_simple (target 98%)",
                self.eligible, self.total,
            ),
            Measurements::QuadFastPath {
                eligible_quads: self.eligible,
                total_quads: self.total,
                ratio,
                min: MIN_FS_SIMPLE_RATIO,
            },
        ))
    }
}

/// Samples flat-quad shader eligibility on the public resting draw stream, before GPU culling.
pub fn inspect_resting_quads(draw: &DrawList, dpi: f32) -> RestingQuads {
    let mut sample = RestingQuads::default();
    let mut transforms = Vec::new();
    let identity = Affine2d::IDENTITY.matrix();
    let mut world = identity;
    let snap = PixelSnap::new(dpi, Affine2d::IDENTITY);
    for command in draw.commands() {
        match *command {
            DrawCmd::PushTransform(id) => {
                if let Some(local) = draw.transform(id) {
                    transforms.push(world);
                    if *local != identity {
                        world = local.map(|column| {
                            std::array::from_fn(|row| {
                                world[0][row] * column[0]
                                    + world[1][row] * column[1]
                                    + world[2][row] * column[2]
                                    + world[3][row] * column[3]
                            })
                        });
                    }
                }
            }
            DrawCmd::PopTransform => world = transforms.pop().unwrap_or(identity),
            DrawCmd::SdfQuad {
                bounds,
                border_width,
                paint,
                opacity,
                ..
            } if bounds.width > 0.0 && bounds.height > 0.0 && opacity > 0.0 => {
                sample.total += 1;
                // Match fret-wgpu's quad_style packing after screen-space border snapping.
                if world == identity
                    && !snap
                        .map_or(border_width, |snap| snap.border(border_width))
                        .0
                        .into_iter()
                        .any(positive_length)
                    && paint.is_none_or(|id| {
                        draw.quad_paint(id)
                            .is_some_and(|paint| simple_paint(draw, paint))
                    })
                {
                    sample.eligible += 1;
                }
            }
            _ => {}
        }
    }
    sample
}

fn simple_paint(draw: &DrawList, paint: &QuadPaint) -> bool {
    let corners = paint.corners;
    ![
        corners.top_left,
        corners.top_right,
        corners.bottom_right,
        corners.bottom_left,
    ]
    .into_iter()
    .any(positive_length)
        && paint.decoration.is_none_or(|id| {
            draw.decoration(id).is_some_and(|decoration| {
                !(positive_length(decoration.ring_width) && decoration.ring_color.a > 0.0)
                    && decoration.shadows.is_empty()
                    && decoration
                        .gradient
                        .is_none_or(|gradient| gradient.stops().is_empty())
                    && decoration.border_style != BorderStyle::Dashed
                    && decoration.background_clip != BackgroundClip::PaddingBox
            })
        })
}

fn positive_length(value: f32) -> bool {
    value > 0.0 && (12.0 * value).is_finite()
}

pub fn warmed_upload_finding(instance_bytes: u64, atlas_bytes: u64) -> OracleFinding {
    let verdict = if instance_bytes == 0 && atlas_bytes == 0 {
        OracleVerdict::Pass
    } else {
        OracleVerdict::Fail
    };
    OracleFinding::new(
        "warmed_upload_bytes",
        verdict,
        OracleStatus::Enforced,
        format!(
            "The repeated frame uploaded {instance_bytes} instance/clip bytes and {atlas_bytes} atlas bytes"
        ),
        Measurements::RendererUpload {
            instance_bytes,
            atlas_bytes,
        },
    )
}
