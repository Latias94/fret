mod accessibility;

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
};

use fret_base::BaseRuntime;
use fret_core::{NodeId, NodeKind, UiTree, text::TextLayoutCache};
use fret_data::{DataStore, UiBlueprint, patch::MountedBlueprint, runtime::FretBundle};
use fret_render::{Color, DrawList, Rect};
use fret_tooling::catalog::ProjectCatalog;
use fret_tooling::oracle::{
    LayoutInput, LayoutIssueKind, LayoutPolicy, LayoutPosition, LayoutSource, OracleVerdict,
    TextContrastInput, TextContrastPaint, inspect_layout_with_file_uris, inspect_text_contrast,
    public_key,
};
use fret_tooling::syntax::{
    BuiltinDirective,
    ast::{self, AstNode as _},
    decode_string_literal,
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
    pub catalog: &'a ProjectCatalog,
    pub file_uris: &'a BTreeMap<u32, &'a str>,
    pub draw: &'a DrawList,
    pub bundle: Option<&'a FretBundle>,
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
        text_scale: fixture.text_scale,
        policy: LayoutPolicy::Preview,
    };
    let inspection = inspect_layout_with_file_uris(layout, fixture.audit_bounds, fixture.file_uris);
    let contrast = fixture.audit_bounds.map(|viewport| {
        let paint = TextContrastPaint::capture(
            tree,
            mounted.root(),
            text,
            fixture.draw,
            report.fixture.scale,
            viewport,
            Color::TRANSPARENT,
        );
        inspection
            .nodes
            .iter()
            .filter_map(|node| {
                inspect_text_contrast(TextContrastInput {
                    tree,
                    node: node.node,
                    source: Some(source),
                    file_uris: fixture.file_uris,
                    viewport,
                    paint: &paint,
                    root_font_size: fixture.root_font_size,
                    high_contrast: fixture.high_contrast,
                })
            })
            .collect::<Vec<_>>()
    });
    report.phases.layout = Status::Passed;
    let resources = Resources {
        bundle: fixture.bundle,
        materials: authored_materials(fixture.blueprint),
    };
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
        host_limits(
            report,
            tree,
            store,
            mounted,
            base,
            fixture.catalog,
            &resources,
            node,
            &location,
        );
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

struct Resources<'a> {
    bundle: Option<&'a FretBundle>,
    materials: HashMap<(u32, usize), String>,
}

fn authored_materials(blueprint: &UiBlueprint) -> HashMap<(u32, usize), String> {
    let mut materials = HashMap::new();
    for (file, snapshot) in blueprint.source_snapshots.iter().enumerate() {
        let Some(module) = std::str::from_utf8(snapshot.bytes())
            .ok()
            .and_then(super::source_module)
        else {
            continue;
        };
        for node in module.syntax().descendants().filter_map(ast::Node::cast) {
            let material = node.directives().find_map(|directive| {
                (directive.builtin()? == BuiltinDirective::Material).then_some(())?;
                let name = directive.payload()?.arguments().next()?.value()?;
                decode_string_literal(name.syntax().text())
            });
            if let Some(material) = material {
                materials.insert(
                    (file as u32, node.syntax().range().start as usize),
                    material,
                );
            }
        }
    }
    materials
}

#[allow(clippy::too_many_arguments)]
fn host_limits(
    report: &mut PreviewReport,
    tree: &UiTree,
    store: &DataStore,
    mounted: &MountedBlueprint,
    base: &BaseRuntime,
    catalog: &ProjectCatalog,
    resources: &Resources<'_>,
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
        if base.control(node).is_none() {
            let controller = if mounted
                .module()
                .custom_tags()
                .iter()
                .any(|spec| spec.tag == tag)
            {
                Some(tag)
            } else {
                mounted
                    .wrapped_controller(node)
                    .and_then(|name| catalog.controller_key_for(name))
                    .or_else(|| catalog.controller_key_for(tag))
            };
            if let Some(controller) = controller {
                report.limit(
                    RUNTIME_PHASES,
                    "controller",
                    controller,
                    Some(location.clone()),
                );
            }
        }
    }
    let asset_path = authored_texture_path(resources, mounted, store, node);
    if let Some(path) = asset_path {
        report.limit(PIXEL_PHASE, "texture", path, Some(location.clone()));
    }
    let kind = tree.kind(node);
    match kind {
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
        Some(NodeKind::Sprite { texture, .. }) if asset_path.is_none() => {
            texture_limit(report, tree, node, location, Some(*texture));
        }
        Some(NodeKind::Viewport { texture, .. }) => {
            texture_limit(report, tree, node, location, *texture);
        }
        Some(NodeKind::Box) => {
            if let Some(span) = mounted.source_span(node)
                && let Some(material) = resources.materials.get(&(span.file_id, span.start))
            {
                report.limit(PIXEL_PHASE, "material", material, Some(location.clone()));
            }
        }
        _ => {}
    }
}

fn authored_texture_path<'a>(
    resources: &Resources<'a>,
    mounted: &MountedBlueprint,
    store: &DataStore,
    node: NodeId,
) -> Option<&'a str> {
    let bundle = resources.bundle?;
    let properties: &[&str] = match mounted.tag(node)? {
        "image" => &["src", "image"],
        "icon" => &["icon"],
        _ => return None,
    };
    let id = properties
        .iter()
        .find_map(|name| mounted.active_prop(store, node, name)?.as_u64())?;
    bundle.string(bundle.asset(u32::try_from(id).ok()?)?.path_id)
}

fn texture_limit(
    report: &mut PreviewReport,
    tree: &UiTree,
    node: NodeId,
    location: &NodeLocation,
    texture: Option<fret_render::TextureId>,
) {
    let resource = tree.texture_resource(node);
    let texture = resource.map_or(texture, |resource| resource.effective_texture(texture));
    if let Some(texture) = texture.filter(|texture| texture.0 != 0) {
        report.limit(
            PIXEL_PHASE,
            "texture",
            texture.0.to_string(),
            Some(location.clone()),
        );
    }
}
