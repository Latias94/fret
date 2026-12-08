use fret_core::NodeId;
use fret_data::{
    ContainerAxisProof,
    patch::{PatchImpactReport, ReloadDecision},
};
use fret_render::{
    AlphaHitMask, BatchBreakReason, Color, DamageRegion, DrawCmd, DrawList, Homography2d, Rect,
};

use crate::BatchTrace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameOverlayKind {
    Damage,
    BatchBreak {
        reason: BatchBreakReason,
        instance_start: u32,
    },
    IsolatedLayer,
    Container(ContainerAxisProof),
    AlphaHit,
    NodeBytes(u32),
    Survivor(ReloadDecision),
}

impl FrameOverlayKind {
    pub(super) fn color(self) -> Color {
        let [r, g, b] = match self {
            Self::Damage => [242, 93, 98],
            Self::BatchBreak { .. } => [250, 193, 77],
            Self::IsolatedLayer => [185, 144, 251],
            Self::Container(_) => [74, 212, 237],
            Self::AlphaHit => [92, 216, 154],
            Self::NodeBytes(_) => [240, 133, 216],
            Self::Survivor(ReloadDecision::Preserve) => [148, 219, 110],
            Self::Survivor(_) => [245, 150, 88],
        };
        Color::from_srgb8(r, g, b, 230)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct FrameOverlay {
    pub bounds: Rect,
    /// Opaque diagnostic identity. Zero marks a surface-level event.
    pub node: u64,
    pub kind: FrameOverlayKind,
}

const EMPTY_MARK: FrameOverlay = FrameOverlay {
    bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
    node: 0,
    kind: FrameOverlayKind::Damage,
};

/// Fixed-capacity, owned post-Phase-B values in the subject's logical surface coordinates.
/// The producer copies visible regions after layout/paint or after collecting renderer batches.
#[repr(C)]
pub struct InspectorSnapshot {
    frame: u64,
    viewport: Rect,
    len: u32,
    truncated: bool,
    marks: [FrameOverlay; Self::CAPACITY],
}

impl fmt::Debug for InspectorSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InspectorSnapshot")
            .field("frame", &self.frame)
            .field("viewport", &self.viewport)
            .field("truncated", &self.truncated)
            .field("marks", &self.marks())
            .finish()
    }
}

impl InspectorSnapshot {
    pub const CAPACITY: usize = 512;

    pub fn new(frame: u64, viewport: Rect) -> Self {
        Self {
            frame,
            viewport,
            len: 0,
            truncated: false,
            marks: [EMPTY_MARK; Self::CAPACITY],
        }
    }

    pub fn frame(&self) -> u64 {
        self.frame
    }
    pub fn viewport(&self) -> Rect {
        self.viewport
    }
    pub fn truncated(&self) -> bool {
        self.truncated
    }
    pub fn marks(&self) -> &[FrameOverlay] {
        &self.marks[..self.len as usize]
    }

    fn record(&mut self, node: u64, bounds: Rect, kind: FrameOverlayKind) {
        let Some(bounds) = bounds
            .intersection(self.viewport)
            .filter(|&rect| crate::valid_rect(rect))
        else {
            return;
        };
        if let Some(next) = self.marks.get_mut(self.len as usize) {
            *next = FrameOverlay { bounds, node, kind };
            self.len += 1;
        } else {
            self.truncated = true;
        }
    }

    pub fn record_damage(&mut self, damage: DamageRegion) {
        for bounds in damage.clip_to_bounds(self.viewport).iter() {
            self.record(0, bounds, FrameOverlayKind::Damage);
        }
    }

    pub fn record_batches(&mut self, batches: impl IntoIterator<Item = BatchTrace>) {
        for batch in batches {
            self.record(
                0,
                batch.rect,
                FrameOverlayKind::BatchBreak {
                    reason: batch.reason,
                    instance_start: batch.instance_start,
                },
            );
        }
    }

    /// Projects authored layer sizing hints through the settled command transforms.
    /// Use `record_layer_bounds` for final extents available from the renderer.
    pub fn record_isolation(&mut self, draw: &DrawList) {
        let mut saved = Vec::new();
        let mut transform = Homography2d::IDENTITY;
        for command in draw.commands() {
            match *command {
                DrawCmd::PushTransform(id) => {
                    saved.push(transform);
                    if let Some(matrix) = draw.transform(id) {
                        transform = transform.compose(Homography2d::from_mat4_z0(*matrix));
                    }
                }
                DrawCmd::PopTransform => transform = saved.pop().unwrap_or(Homography2d::IDENTITY),
                DrawCmd::PushLayer { bounds, .. } => {
                    if let Some(bounds) = transform.bounds(bounds) {
                        self.record_layer_bounds(bounds);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn record_layer_bounds(&mut self, bounds: Rect) {
        self.record(0, bounds, FrameOverlayKind::IsolatedLayer);
    }

    pub fn record_container(&mut self, node: u64, bounds: Rect, axes: ContainerAxisProof) {
        self.record(node, bounds, FrameOverlayKind::Container(axes));
    }

    pub fn record_node_bytes(&mut self, node: u64, bounds: Rect, bytes: u32) {
        self.record(node, bounds, FrameOverlayKind::NodeBytes(bytes));
    }

    /// Records merged horizontal texel runs for a mask stretched across `bounds`.
    /// For atlas, clipped, or transformed sprites, pass projected runs with `record_alpha_bounds`.
    pub fn record_alpha_mask(&mut self, node: u64, bounds: Rect, mask: &AlphaHitMask) {
        if bounds.intersection(self.viewport).is_none() {
            return;
        }
        let [columns, rows] = mask.size();
        let [width, height] = [columns as f64, rows as f64];
        for row in 0..rows {
            let mut start = None;
            let v = ((f64::from(row) + 0.5) / height) as f32;
            for column in 0..=columns {
                let u = ((f64::from(column) + 0.5) / width) as f32;
                if column < columns && mask.hit_uv([u, v]) {
                    start.get_or_insert(column);
                } else if let Some(first) = start.take() {
                    let bounds = Rect::new(
                        bounds.x + (f64::from(first) / width) as f32 * bounds.width,
                        bounds.y + (f64::from(row) / height) as f32 * bounds.height,
                        (f64::from(column - first) / width) as f32 * bounds.width,
                        (1.0 / height) as f32 * bounds.height,
                    );
                    self.record_alpha_bounds(node, bounds);
                    if self.truncated {
                        return;
                    }
                }
            }
        }
    }

    pub fn record_alpha_bounds(&mut self, node: u64, bounds: Rect) {
        self.record(node, bounds, FrameOverlayKind::AlphaHit);
    }

    /// Copies current survivor IDs and geometry while the report is owned by the producer.
    pub fn record_survivors(
        &mut self,
        report: &PatchImpactReport,
        mut bounds: impl FnMut(NodeId) -> Option<Rect>,
    ) {
        for survivor in &report.survivors {
            if let Some(node) = survivor.current
                && let Some(bounds) = bounds(node)
            {
                self.record(
                    node.semantics_id(),
                    bounds,
                    FrameOverlayKind::Survivor(survivor.decision),
                );
            }
        }
    }
}
use std::fmt;
