mod accessibility;

use std::{collections::HashMap, fmt};

use fret_base::BaseRuntime;
use fret_core::{NodeId, NodeKind, UiTree, text::TextLayoutCache};
use fret_data::{DataStore, UiBlueprint, patch::MountedBlueprint};
use fret_render::{Color, Rect};
use fret_tooling::oracle::{
    LayoutInput, LayoutIssueKind, LayoutPolicy, LayoutPosition, LayoutSource, OracleVerdict,
    TextContrastInput, inspect_layout, inspect_layout_in_viewport, inspect_text_contrast,
    public_key,
};
use serde::Serialize;

use super::{PIXEL_PHASE, Phase, PreviewReport, RUNTIME_PHASES, Status};

pub(super) use accessibility::{NameBindings, SemanticNode, collect_accessibility};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct NodeLocation {
    path: String,
    key: Option<String>,
    rect: Option<Rect>,
}

impl fmt::Display for NodeLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(key) = &self.key {
            write!(f, "key={key:?} ")?;
        }
        write!(f, "path={:?}", self.path)?;
        if let Some(Rect {
            x,
            y,
            width,
            height,
        }) = self.rect
        {
            write!(f, " rect=[{x}, {y}, {width}, {height}]")?;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub(super) struct LayoutNode {
    #[serde(flatten)]
    location: NodeLocation,
    tag: Option<String>,
}

pub(super) struct LayoutFixture<'a> {
    pub blueprint: &'a UiBlueprint,
    pub root_font_size: f32,
    pub text_scale: f32,
    pub audit_bounds: Option<Rect>,
    pub high_contrast: bool,
}

pub(super) fn collect_layout(
    report: &mut PreviewReport,
    tree: &UiTree,
    store: &DataStore,
    mounted: &MountedBlueprint,
    base: &BaseRuntime,
    text: &mut TextLayoutCache,
    fixture: LayoutFixture<'_>,
) -> HashMap<NodeId, NodeLocation> {
    let source = LayoutSource {
        store,
        mount: mounted,
        blueprint: Some(fixture.blueprint),
        uri: &report.uri,
    };
    let layout = LayoutInput {
        tree,
        root: mounted.root(),
        source: Some(source),
        text,
        root_font_size: fixture.root_font_size,
        scale_factor: report.fixture.scale,
        text_scale: fixture.text_scale,
        policy: LayoutPolicy::Preview,
    };
    let inspection = match fixture.audit_bounds {
        Some(bounds) => inspect_layout_in_viewport(layout, bounds),
        None => inspect_layout(layout),
    };
    let contrast = fixture.audit_bounds.map(|viewport| {
        inspection
            .nodes
            .iter()
            .filter_map(|node| {
                inspect_text_contrast(TextContrastInput {
                    tree,
                    node: node.node,
                    source: Some(source),
                    viewport,
                    backdrop: Color::TRANSPARENT,
                    root_font_size: fixture.root_font_size,
                    high_contrast: fixture.high_contrast,
                })
            })
            .collect::<Vec<_>>()
    });
    report.phases.layout = Status::Passed;
    let mut locations = HashMap::new();
    let mut paths = HashMap::new();
    for inspected in inspection.nodes {
        let node = inspected.node;
        let path = match inspected.position {
            LayoutPosition::Root => String::new(),
            LayoutPosition::Layer(index) => format!("/layer/{index}"),
            LayoutPosition::Child { .. } => paths.remove(&node).expect("child path from parent"),
        };
        let mut occurrences = HashMap::new();
        for (index, child) in tree
            .children(node)
            .iter()
            .copied()
            .filter(|&id| !tree.layers().is_layer_root(id))
            .enumerate()
        {
            let path = if let Some(key) = public_key(tree, child) {
                let count = occurrences.entry(key).or_insert(0);
                let escaped = key.replace('~', "~0").replace('/', "~1");
                let path = format!("{path}/key/{escaped}/{count}");
                *count += 1;
                path
            } else {
                format!("{path}/index/{index}")
            };
            paths.insert(child, path);
        }
        let location = NodeLocation {
            path,
            key: public_key(tree, node).map(str::to_owned),
            rect: inspected.bounds,
        };
        host_limits(report, tree, store, mounted, base, node, &location);
        report.layout.insert(
            location.path.clone(),
            LayoutNode {
                location: location.clone(),
                tag: mounted.tag(node).map(str::to_owned),
            },
        );
        locations.insert(node, location);
    }
    for issue in inspection.issues {
        use LayoutIssueKind::*;
        let kind = match issue.kind {
            InvalidRect => Some("invalid_rect"),
            ZeroWidth => Some("zero_width"),
            ZeroHeight => Some("zero_height"),
            ChildOverflow { .. } => Some("clipped_child"),
            TextTruncation => Some("truncated_text"),
            ConcentricRadius { .. } => None,
        };
        if let Some(kind) = kind
            && issue.finding.verdict == OracleVerdict::Fail
        {
            let message = match issue.kind {
                ChildOverflow { container } => locations.get(&container).map_or_else(
                    || issue.finding.message.clone(),
                    |location| format!("{} at {:?}", issue.finding.message, location.path),
                ),
                _ => issue.finding.message.clone(),
            };
            report.fail_oracle(
                Phase::Layout,
                kind,
                message,
                locations.get(&issue.node).cloned(),
                issue.finding,
            );
        } else {
            report.record_oracle(issue.finding);
        }
    }
    if let Some(finding) = inspection.text_scale {
        report.record_oracle(finding);
    }
    for finding in contrast.into_iter().flatten() {
        report.record_oracle(finding);
    }
    locations
}

fn host_limits(
    report: &mut PreviewReport,
    tree: &UiTree,
    store: &DataStore,
    mounted: &MountedBlueprint,
    base: &BaseRuntime,
    node: NodeId,
    location: &NodeLocation,
) {
    if let Some(tag) = mounted.tag(node) {
        if tag == "host_slot" && tree.children(node).is_empty() {
            let name = location
                .key
                .as_deref()
                .or_else(|| mounted.part(node))
                .unwrap_or(tag);
            report.limit(RUNTIME_PHASES, "host_slot", name, Some(location.clone()));
        }
        if base.control(node).is_none()
            && mounted
                .module()
                .custom_tags()
                .iter()
                .any(|spec| spec.tag == tag)
        {
            report.limit(RUNTIME_PHASES, "controller", tag, Some(location.clone()));
        }
    }
    match tree.kind(node) {
        Some(NodeKind::RenderSlot { id }) => report.limit(
            PIXEL_PHASE,
            "render_slot",
            id.to_string(),
            Some(location.clone()),
        ),
        Some(NodeKind::Custom { material, .. }) => report.limit(
            PIXEL_PHASE,
            "material",
            material.0.to_string(),
            Some(location.clone()),
        ),
        Some(NodeKind::Sprite { texture, .. }) => {
            texture_limit(report, tree, store, mounted, node, location, Some(*texture))
        }
        Some(NodeKind::Viewport { texture, .. }) => {
            texture_limit(report, tree, store, mounted, node, location, *texture)
        }
        _ => {}
    }
}

fn texture_limit(
    report: &mut PreviewReport,
    tree: &UiTree,
    store: &DataStore,
    mounted: &MountedBlueprint,
    node: NodeId,
    location: &NodeLocation,
    texture: Option<fret_render::TextureId>,
) {
    let resource = tree.texture_resource(node);
    let texture = resource.map_or(texture, |resource| resource.effective_texture(texture));
    let name = mounted
        .asset_uri(store, node, "texture")
        .map(str::to_owned)
        .or_else(|| {
            texture
                .filter(|texture| texture.0 != 0)
                .map(|texture| texture.0.to_string())
        });
    if let Some(name) = name {
        report.limit(PIXEL_PHASE, "texture", name, Some(location.clone()));
    }
}
