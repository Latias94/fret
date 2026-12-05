mod accessibility;

use std::{collections::HashMap, fmt};

use fret_base::BaseRuntime;
use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{AvailableSpace, Direction, Display, LayoutDirection, Length},
    semantics::{SemanticsFlags as Flags, SemanticsRole},
    text::{TextBoxTrim, TextContent, TextLayoutCache, TextOverflow},
};
use fret_data::{DataStore, patch::MountedBlueprint};
use fret_render::Rect;
use serde::Serialize;

use super::{PIXEL_PHASE, Phase, PreviewReport, RUNTIME_PHASES, Status};

pub(super) use accessibility::{NameBindings, SemanticNode, collect_accessibility};

const TOLERANCE: f32 = 0.01;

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

struct Visit {
    node: NodeId,
    path: String,
    clip_depth: usize,
    intentional_zero: [bool; 2],
    direction: Direction,
    inspect_geometry: bool,
}

struct Clip {
    bounds: Rect,
    axes: [bool; 2],
    intentional: [bool; 2],
    path: String,
}

pub(super) fn collect_layout(
    report: &mut PreviewReport,
    tree: &UiTree,
    store: &DataStore,
    mounted: &MountedBlueprint,
    base: &BaseRuntime,
    text: &mut TextLayoutCache,
    root_font_size: f32,
) -> HashMap<NodeId, NodeLocation> {
    let root = mounted.root();
    let visit = |node, path| Visit {
        node,
        path,
        clip_depth: 0,
        intentional_zero: [false; 2],
        direction: tree.root_direction(),
        inspect_geometry: true,
    };
    let mut pending: Vec<_> = tree
        .surface_layers(root)
        .enumerate()
        .map(|(index, layer)| visit(layer.root, format!("/layer/{index}")))
        .collect();
    pending.reverse();
    pending.push(visit(root, String::new()));
    let mut locations = HashMap::new();
    let mut clips = Vec::new();
    report.phases.layout = Status::Passed;
    while let Some(Visit {
        node,
        path,
        clip_depth,
        intentional_zero,
        direction,
        inspect_geometry,
    }) = pending.pop()
    {
        clips.truncate(clip_depth);
        let flags = tree.semantic_flags(node);
        if flags.intersects(Flags::AGENT_HIDDEN | Flags::DEBUG_OVERLAY)
            || !tree.eligibility(node).is_painted()
        {
            continue;
        }
        let Some(style) = tree.style(node) else {
            continue;
        };
        let direction = match style.direction {
            LayoutDirection::Inherit => direction,
            LayoutDirection::Ltr => Direction::Ltr,
            LayoutDirection::Rtl => Direction::Rtl,
        };
        let revealed = [style.reveal_width, style.reveal_height];
        let inspect_geometry =
            inspect_geometry && style.opacity > 0.0 && !revealed.contains(&Some(0.0));
        let rect = tree.visual_bounds(node).or_else(|| tree.bounds(node));
        let key = public_key(tree, node, flags).map(str::to_owned);
        let location = NodeLocation { path, key, rect };
        let tag = mounted.tag(node);
        host_limits(report, tree, store, mounted, base, node, &location);
        let mut zero_axes = intentional_zero;
        if inspect_geometry && style.display != Display::Contents {
            if let Some(rect) = rect.filter(|rect| valid_rect(*rect)) {
                let local = tree.local_bounds(node).unwrap_or(rect);
                let zero = [local.width == 0.0, local.height == 0.0];
                let dimensions = [style.width, style.height];
                let expects_size = !matches!(tree.kind(node), Some(NodeKind::Box))
                    || tag.is_some_and(|tag| tag != "host_slot" && !tree.children(node).is_empty());
                for (axis, kind) in ["zero_width", "zero_height"].into_iter().enumerate() {
                    zero_axes[axis] =
                        zero[axis] && (intentional_zero[axis] || explicit_zero(dimensions[axis]));
                    if expects_size && zero[axis] && !zero_axes[axis] {
                        report.fail(
                            Phase::Layout,
                            kind,
                            "the node has no layout extent on this axis",
                            Some(location.clone()),
                        );
                    }
                }
                if !zero.contains(&true) {
                    if let Some(clip) = clipping_ancestor(rect, &clips) {
                        report.fail(
                            Phase::Layout,
                            "clipped_child",
                            format!("node exceeds the clipping box at {:?}", clip.path),
                            Some(location.clone()),
                        );
                    }
                    if !revealed.into_iter().flatten().any(|ratio| ratio < 1.0)
                        && !flags.contains(Flags::SECRET)
                        && text_truncates(
                            tree,
                            store,
                            mounted,
                            text,
                            node,
                            direction,
                            (root_font_size, report.fixture.scale),
                        )
                    {
                        report.fail(
                            Phase::Layout,
                            "truncated_text",
                            "shaped text exceeds the content box or line limit",
                            Some(location.clone()),
                        );
                    }
                }
            } else {
                report.fail(
                    Phase::Layout,
                    "invalid_rect",
                    "the node has missing or invalid geometry",
                    Some(location.clone()),
                );
            }
        }
        let axes = tree.clip_axes(node);
        let scroll_axes = tree.scroll_axes(node);
        let intentional = std::array::from_fn(|axis| scroll_axes[axis] || revealed[axis].is_some());
        if axes.contains(&true)
            && let Some(boxes) = tree.box_model(node)
        {
            clips.push(Clip {
                bounds: boxes.padding,
                axes,
                intentional,
                path: location.path.clone(),
            });
        }
        locations.insert(node, location.clone());
        let children = tree
            .children(node)
            .iter()
            .copied()
            .filter(|&child| !tree.layers().is_layer_root(child));
        let mut occurrences = HashMap::new();
        let child_visits = children.enumerate().map(|(index, child)| {
            let flags = tree.semantic_flags(child);
            let path = match public_key(tree, child, flags) {
                Some(key) => {
                    let count = occurrences.entry(key).or_insert(0);
                    let key = key.replace('~', "~0").replace('/', "~1");
                    let path = format!("{}/key/{key}/{}", location.path, *count);
                    *count += 1;
                    path
                }
                None => format!("{}/index/{index}", location.path),
            };
            Visit {
                node: child,
                path,
                clip_depth: clips.len(),
                intentional_zero: zero_axes,
                direction,
                inspect_geometry: inspect_geometry
                    && !(0..2).any(|axis| axes[axis] && zero_axes[axis]),
            }
        });
        let first = pending.len();
        pending.extend(child_visits);
        pending[first..].reverse();
        report.layout.insert(
            location.path.clone(),
            LayoutNode {
                location,
                tag: tag.map(str::to_owned),
            },
        );
    }
    locations
}

fn public_key(tree: &UiTree, node: NodeId, flags: Flags) -> Option<&str> {
    (!flags.intersects(Flags::SECRET | Flags::AGENT_HIDDEN))
        .then(|| tree.key(node))
        .flatten()
}

fn valid_rect(rect: Rect) -> bool {
    [rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(f32::is_finite)
        && rect.width >= 0.0
        && rect.height >= 0.0
}

fn explicit_zero(length: Length) -> bool {
    match length {
        Length::Px(value)
        | Length::Percent(value)
        | Length::Rem(value)
        | Length::Vw(value)
        | Length::Vh(value)
        | Length::Vmin(value)
        | Length::Vmax(value) => value == 0.0,
        _ => false,
    }
}

fn clipping_ancestor(rect: Rect, clips: &[Clip]) -> Option<&Clip> {
    let edges = |r: Rect| [[r.x, r.x + r.width], [r.y, r.y + r.height]];
    let mut visible = edges(rect);
    for clip in clips.iter().rev() {
        let bounds = edges(clip.bounds);
        for axis in 0..2 {
            if clip.axes[axis] && clip.intentional[axis] {
                visible[axis][0] = visible[axis][0].max(bounds[axis][0]);
                visible[axis][1] = visible[axis][1].min(bounds[axis][1]);
                if visible[axis][0] >= visible[axis][1] {
                    return None;
                }
            }
        }
        if (0..2).any(|axis| {
            clip.axes[axis]
                && !clip.intentional[axis]
                && (visible[axis][0] < bounds[axis][0] - TOLERANCE
                    || visible[axis][1] > bounds[axis][1] + TOLERANCE)
        }) {
            return Some(clip);
        }
    }
    None
}

fn text_truncates(
    tree: &UiTree,
    store: &DataStore,
    mounted: &MountedBlueprint,
    text: &mut TextLayoutCache,
    node: NodeId,
    direction: Direction,
    (root_font_size, scale): (f32, f32),
) -> bool {
    let Some(content) = tree.kind(node).and_then(NodeKind::text_content) else {
        return false;
    };
    let source = match content {
        TextContent::Plain(text) => text,
        TextContent::Rich(rich) => &rich.text,
    };
    if source.trim().is_empty()
        || tree
            .text_edit(node)
            .is_some_and(|edit| edit.config().is_some() || edit.is_editing())
    {
        return false;
    }
    let default = Default::default();
    let style = tree.text_style(node).unwrap_or(&default);
    let overflow = mounted.active_prop(store, node, "text-overflow");
    if style.text_overflow != TextOverflow::Clip
        || matches!(
            overflow.as_ref().and_then(|value| value.as_str()),
            Some("clip")
        )
    {
        return false;
    }
    let Some(bounds) = tree.content_bounds(node) else {
        return false;
    };
    let optical_button = style.text_box_trim == TextBoxTrim::Auto
        && tree.children(node).is_empty()
        && tree
            .authored_semantics(node)
            .is_some_and(|semantics| semantics.role == SemanticsRole::Button);
    let locale = tree.root_locale().map(Into::into);
    let mut style = style.resolve(direction, locale.as_ref(), root_font_size);
    let max_lines = style.max_lines.take();
    if optical_button || max_lines.is_some() {
        let lines = text.semantic_lines(tree, node).count();
        if max_lines.is_some_and(|limit| lines > limit.get() as usize) {
            return true;
        }
        if optical_button && lines == 1 {
            style.text_box_trim = TextBoxTrim::CapAlphabetic;
        }
    }
    // The text engine measures the display block, including its optical cap trim.
    let (width, height) = text.measure_intrinsic(
        (tree.id(), node),
        content,
        style,
        AvailableSpace::Definite(bounds.width),
        scale,
    );
    width > bounds.width + TOLERANCE || height > bounds.height + TOLERANCE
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
