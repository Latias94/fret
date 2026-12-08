//! Hostless node graph and state machine shell built over `fret-canvas` and `fret-base`.

#![forbid(unsafe_code)]
#![warn(unused_crate_dependencies)]

mod bridge;
pub mod geometry;
pub mod interaction;
pub mod layout;
pub mod lod;
pub mod minimap;
pub mod model;
pub mod mount;
mod placement;
pub mod render;
pub mod transaction;

pub use geometry::{GraphGeometry, GraphHit, PortAnchor, WireGeometry};
pub use interaction::{
    AutoPan, ConnectionPreview, ConnectionTarget, GraphConfig, GraphController, GraphInput,
    GraphSelection, SelectionOverlay, SelectionTool,
};
pub use layout::{GraphLayoutEdge, GraphLayoutNode, GraphLayoutSolver, LayeredLayoutSolver};
pub use lod::{GraphLodConfig, GraphLodTier};
pub use minimap::GraphMinimap;
pub use model::{
    EdgeId, EdgeStyle, GraphEdge, GraphGroup, GraphModelError, GraphNode, GraphNodeFlags,
    GraphNodeId, GraphPoint, GraphSelectId, GraphSnapshot, GroupId, PortDirection, PortId, PortRef,
    PortSide, PortSlot, PortSpec,
};
pub use mount::{GRAPH_CANVAS_TAG, GraphMount, GraphProjection};
pub use placement::{AlignmentGuide, ResizeGrip, ResizeHandle, ResizeTarget, SnapConfig};
pub use render::{
    GraphLabel, GraphLabelKind, GraphPaint, GraphRenderOutput, GraphWidgetLayer, GraphWirePaint,
    STROKE_SHADER_WGSL, build_graph_sandwich, build_graph_scene, record_graph_sandwich,
};
pub use transaction::{
    ConnectionRejectReason, EdgeDraft, EdgeEnd, GraphEdit, GraphTransaction, GraphValidator,
    NodePosition,
};

// Cargo exposes development dependencies to the library test target as well.
#[cfg(test)]
mod test_dependencies {
    use {
        fret_game as _, fret_test as _, fret_wgpu as _, pollster as _, ttf_noto_sans as _,
        wgpu as _,
    };
}
