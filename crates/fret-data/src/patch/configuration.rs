use std::sync::Weak;

use fret_core::behaviors::{
    FocusScope, Interaction, Layer, LayerKind, NavNeighbors, NavTarget, NavTrap,
    OutsidePressPolicy, Placement, PlacementAlign, PlacementSide, PlacementSize, PlacementTarget,
};
use fret_core::input::{DragEffect, DragKindId, DragPayload, DragPreview, DropTarget, DropZones};
use fret_core::layout::Length;
use fret_core::{ActionId, NodeId, NodeKind, OccupantId, SeatId, TextureResource, UiTree};
use fret_render::Color;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::reconcile::ActiveProps;
use super::semantics::LinkIndex;
use super::style::find_prop;
use super::{CompiledModule, MountedNode};
use crate::asset::{binding_uri, texture_id, texture_resolution};
use crate::blueprint::{SourceSpan, SpanCheck, invalid};
use crate::sandbox::Checked;
use crate::store::MountToken;
use crate::{DataStore, UiValue};

pub(super) fn sync_texture_resource(
    tree: &mut UiTree,
    store: &DataStore,
    id: NodeId,
    node: &MountedNode,
    mount: MountToken,
) {
    if !matches!(
        tree.kind(id),
        Some(NodeKind::Sprite { .. } | NodeKind::Viewport { .. })
    ) {
        return;
    }
    let Some(changes) = store.mount_changes(mount) else {
        return;
    };
    let asset = node.asset_binding(store, "texture");
    let uri = asset.and_then(|path| binding_uri(store.resolve_path(path)?));
    let resolution = asset.map(|_| texture_resolution(changes.prop(id, "texture")));
    let resource = TextureResource {
        resolution,
        fallback_texture: changes.prop(id, "fallback-texture").and_then(texture_id),
        fallback_color: changes.prop(id, "fallback-color").and_then(resource_color),
    };
    let _ = tree.set_texture_asset_resource(id, uri, resource);
}

pub(super) fn patch_texture_resource_binding(
    tree: &mut UiTree,
    id: NodeId,
    name: &str,
    value: &UiValue,
) -> Option<bool> {
    if !matches!(name, "texture" | "fallback-texture" | "fallback-color")
        || !matches!(
            tree.kind(id),
            Some(NodeKind::Sprite { .. } | NodeKind::Viewport { .. })
        )
    {
        return None;
    }
    let mut resource = tree.texture_resource(id).copied().unwrap_or_default();
    match name {
        "texture" if resource.resolution.is_some() => {
            resource.resolution = Some(texture_resolution(Some(value)));
        }
        "fallback-texture" => resource.fallback_texture = texture_id(value),
        "fallback-color" => resource.fallback_color = resource_color(value),
        _ => return None,
    }
    let kind_changed = name == "texture"
        && tree
            .node_mut(id)
            .is_ok_and(|mut node| node.apply_property(name, value));
    let resource_changed = tree.set_texture_resource(id, resource).unwrap_or(false);
    Some(kind_changed || resource_changed)
}

fn resource_color(value: &UiValue) -> Option<Color> {
    match *value {
        UiValue::Color(color) => Some(color),
        _ => None,
    }
}

impl CompiledModule {
    pub(super) fn resolve_action(
        &self,
        store: &mut DataStore,
        value: &UiValue,
        span: SourceSpan,
    ) -> Checked<Option<(ActionId, bool)>> {
        if *value == UiValue::Null {
            return Ok(None);
        }
        let name = value
            .as_str()
            .ok_or_else(|| invalid(span, "expected an action name"))?;
        if name.is_empty() {
            return Ok(None);
        }
        span.ensure(
            self.actions.is_empty() || self.actions.contains(name),
            "action is not declared",
        )?;
        let (action, confirmation) = if let Some(sandbox) = &self.sandbox {
            let action = sandbox.action(name, span)?;
            let confirmation = sandbox.confirmation(&action).is_some();
            (store.action_interner_mut().intern(&action), confirmation)
        } else {
            (store.action_interner_mut().intern(name), false)
        };
        Ok(Some((action, confirmation)))
    }
}

pub(super) fn drag_property(name: &str) -> bool {
    matches!(
        name,
        "draggable"
            | "drag-kind"
            | "drag-handle"
            | "drag-effect"
            | "drag-preview"
            | "drop-kinds"
            | "drop-zones"
            | "drop-allow-ui-descendant"
    )
}

pub(super) fn configuration_link(name: &str) -> bool {
    focus_link(name) || name == "drag-preview"
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct DragConfig {
    source: Option<DragPayload>,
    target: Option<DropTarget>,
    preview: Option<NodeId>,
}

impl DragConfig {
    pub(super) fn read(
        tree: &UiTree,
        id: NodeId,
        values: &[(SmolStr, UiValue)],
        links: Option<&LinkIndex>,
    ) -> Self {
        let value = |name| find_prop(values, name);
        let source = (value("draggable").and_then(UiValue::as_bool) == Some(true))
            .then(|| {
                let kind = value("drag-kind").and_then(drag_kind)?;
                if kind == DragKindId::EXTERNAL_FILES {
                    return None;
                }
                let handles = match value("drag-handle") {
                    Some(value) if *value != UiValue::Null => match value.as_list() {
                        Some(handles) => handles.iter().map(unsigned).collect::<Option<_>>()?,
                        None => [unsigned(value)?].into_iter().collect(),
                    },
                    _ => Default::default(),
                };
                let effect = match value("drag-effect").and_then(UiValue::as_str) {
                    Some("copy") => DragEffect::Copy,
                    Some("link") => DragEffect::Link,
                    _ => DragEffect::Move,
                };
                Some(DragPayload {
                    kind,
                    handles,
                    effect,
                    text: None,
                })
            })
            .flatten();
        let target = value("drop-kinds").and_then(|kinds| {
            let accepts = if let Some(kinds) = kinds.as_list() {
                kinds
                    .iter()
                    .map(drag_kind)
                    .collect::<Option<smallvec::SmallVec<_>>>()?
            } else if let Some(names) = kinds.as_str() {
                names
                    .split(',')
                    .map(str::trim)
                    .map(drag_kind_name)
                    .collect::<Option<_>>()?
            } else {
                [drag_kind(kinds)?].into_iter().collect()
            };
            let zones = match value("drop-zones").and_then(UiValue::as_str) {
                Some("horizontal") => DropZones::Horizontal,
                Some("vertical") => DropZones::Vertical,
                Some("vertical-split") => DropZones::VerticalSplit,
                Some("vertical-inset") => DropZones::VerticalInset,
                _ => DropZones::Inside,
            };
            let allow_ui_descendant = value("drop-allow-ui-descendant")
                .and_then(UiValue::as_bool)
                .unwrap_or_default();
            (!accepts.is_empty()).then_some(DropTarget {
                accepts,
                zones,
                allow_ui_descendant,
            })
        });
        let preview = source.as_ref().and_then(|_| {
            let reference = value("drag-preview");
            if reference.and_then(UiValue::as_str) == Some("self") {
                Some(id)
            } else {
                links?.resolve(tree, id, reference)
            }
        });
        Self {
            source,
            target,
            preview,
        }
    }

    pub(super) fn renew_source(&self, tree: &mut UiTree, id: NodeId, owner: Weak<()>) {
        if self.source.is_some() {
            tree.set_owned_drag_source(id, self.source.clone(), owner);
            let _ = tree.set_drag_preview(id, self.preview.map(DragPreview::subtree));
        }
    }

    pub(super) fn apply(&self, tree: &mut UiTree, id: NodeId, previous: &Self, owner: Weak<()>) {
        if self.source != previous.source {
            tree.set_owned_drag_source(id, self.source.clone(), owner.clone());
        }
        if self.source.is_some() && self.preview != previous.preview {
            let _ = tree.set_drag_preview(id, self.preview.map(DragPreview::subtree));
        }
        if self.target != previous.target {
            tree.set_owned_drop_target(id, self.target.clone(), owner);
        }
    }
}

fn unsigned(value: &UiValue) -> Option<u64> {
    value
        .as_i64()
        .and_then(|number| number.try_into().ok())
        .or_else(|| value.as_str()?.parse().ok())
}

fn drag_kind(value: &UiValue) -> Option<DragKindId> {
    if let Some(name) = value.as_str() {
        return drag_kind_name(name);
    }
    let kind = DragKindId(unsigned(value)?.try_into().ok()?);
    (kind != DragKindId::DOCK).then_some(kind)
}

fn drag_kind_name(name: &str) -> Option<DragKindId> {
    if name == "external-files" {
        return Some(DragKindId::EXTERNAL_FILES);
    }
    let kind = DragKindId(name.parse().ok()?);
    (kind != DragKindId::DOCK).then_some(kind)
}

pub(super) fn focus_link(name: &str) -> bool {
    matches!(
        name,
        "nav-up"
            | "nav-down"
            | "nav-left"
            | "nav-right"
            | "nav-up-left"
            | "nav-up-right"
            | "nav-down-left"
            | "nav-down-right"
            | "forward-focus"
            | "clear-text"
            | "return-focus"
    )
}

pub(super) fn focus_property(name: &str) -> bool {
    focus_link(name)
        || matches!(
            name,
            "focus-scope" | "nav-trap" | "trap-pointer" | "@focus-unavailable"
        )
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FocusRequest {
    pub(crate) surface: OccupantId,
    target: OccupantId,
    seat: SeatId,
    seat_generation: u64,
}

impl FocusRequest {
    pub(crate) fn capture(tree: &UiTree, id: NodeId, seat: SeatId) -> Option<Self> {
        Some(Self {
            surface: tree.occupant_id(tree.interaction_root(id))?,
            target: tree.occupant_id(id)?,
            seat,
            seat_generation: tree.input_seat_generation(seat),
        })
    }

    pub(crate) fn is_live(self, tree: &UiTree) -> bool {
        self.seat_generation == tree.input_seat_generation(self.seat)
            && self.surface.is_live_in(tree)
            && self.target.is_live_in(tree)
            && tree.interaction_root(self.target.node) == self.surface.node
    }
}

pub(crate) fn settle_focus(
    tree: &mut UiTree,
    requests: impl IntoIterator<Item = FocusRequest>,
) -> bool {
    let mut candidates: SmallVec<[_; 4]> = requests
        .into_iter()
        .filter(|request| {
            let id = request.target.node;
            request.is_live(tree)
                && !tree.is_exiting_subtree(id)
                && tree.focus_mode(id) != fret_core::FocusMode::None
                && tree.can_interact_for_seat(
                    request.surface.node,
                    request.seat,
                    id,
                    Interaction::Focus,
                )
        })
        .collect();
    if candidates.len() > 1 {
        // Index only the sibling lists on paths to the requesting nodes.
        let mut ordinals = FxHashMap::default();
        let mut indexed = FxHashSet::default();
        candidates.sort_by_cached_key(|request| {
            let mut path = SmallVec::<[usize; 8]>::new();
            let mut child = request.target.node;
            while let Some(parent) = tree.parent(child) {
                if indexed.insert(parent) {
                    ordinals.extend(tree.children(parent).iter().copied().zip(0..));
                }
                path.push(ordinals[&child]);
                child = parent;
            }
            path.reverse();
            (child, path)
        });
    }
    let mut focused = SmallVec::<[SeatId; 2]>::new();
    for FocusRequest {
        seat,
        target,
        surface,
        ..
    } in candidates.into_iter().rev()
    {
        if focused.contains(&seat) {
            continue;
        }
        let surface = surface.node;
        let previous = tree.focused_for_seat(seat);
        if tree.set_focus_for_seat(surface, seat, target.node) {
            focused.push(seat);
            if let Some(id) = tree
                .focused_for_seat(seat)
                .filter(|id| previous == Some(*id))
            {
                let _ = tree.scroll_into_view(surface, id);
            }
        }
    }
    !focused.is_empty()
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct FocusConfig {
    occupant: Option<OccupantId>,
    scope: Option<(crate::schema::FocusScopePolicy, bool)>,
    tab_order: Vec<NodeId>,
    return_focus: Option<NodeId>,
    trap: NavTrap,
    neighbors: Option<NavNeighbors>,
    forward: Option<NavTarget>,
    clear_text: Option<NodeId>,
}

impl FocusConfig {
    fn scope(values: &[(SmolStr, UiValue)]) -> Option<(crate::schema::FocusScopePolicy, bool)> {
        use crate::schema::FocusScopePolicy;
        let trap_pointer = find_prop(values, "trap-pointer")
            .and_then(UiValue::as_bool)
            .unwrap_or_default();
        let policy = match find_prop(values, "focus-scope") {
            Some(UiValue::Bool(true)) => Some(FocusScopePolicy::Remember),
            Some(value) => value.as_str().and_then(FocusScopePolicy::named),
            None => None,
        };
        (policy.is_some()
            || trap_pointer
            || find_prop(values, "return-focus")
                .and_then(UiValue::as_str)
                .is_some())
        .then_some((policy.unwrap_or(FocusScopePolicy::Remember), trap_pointer))
    }

    pub(super) fn is_roving(&self) -> bool {
        self.scope
            .is_some_and(|(policy, _)| policy == crate::schema::FocusScopePolicy::Roving)
    }

    fn core_scope(
        (policy, trap_pointer): (crate::schema::FocusScopePolicy, bool),
        return_focus: Option<NodeId>,
        tab_order: Vec<NodeId>,
    ) -> FocusScope {
        use crate::schema::FocusScopePolicy;
        FocusScope {
            trap: policy == FocusScopePolicy::Trap,
            trap_pointer,
            return_focus,
            remember_last: true,
            roving: policy == FocusScopePolicy::Roving,
            tab_order,
            last_focused: None,
        }
    }

    /// Installs scope boundaries before resolving navigation links. Returns whether membership changed.
    pub(super) fn apply_scope(
        tree: &mut UiTree,
        id: NodeId,
        values: &[(SmolStr, UiValue)],
        previous: Option<&Self>,
    ) -> bool {
        let scope = Self::scope(values);
        let old = previous.and_then(|config| config.scope);
        let current = previous.filter(|config| config.occupant == tree.occupant_id(id));
        let reinstall = scope.is_some() && current.is_none();
        if scope != old || reinstall {
            tree.set_focus_scope(
                id,
                scope.map(|scope| {
                    Self::core_scope(
                        scope,
                        current.and_then(|config| config.return_focus),
                        Vec::new(),
                    )
                }),
            );
        }
        scope.is_some() != old.is_some() || reinstall
    }

    pub(super) fn read(
        tree: &UiTree,
        id: NodeId,
        values: &[(SmolStr, UiValue)],
        links: Option<&LinkIndex>,
    ) -> Self {
        let prop = |name| find_prop(values, name);
        let scope = tree.navigation_scope(id);
        let block_unavailable = prop("@focus-unavailable").and_then(UiValue::as_bool) == Some(true);
        let resolve = |name| {
            let value = prop(name);
            match value.and_then(UiValue::as_str) {
                Some("block") => NavTarget::Block,
                _ => links
                    .and_then(|links| {
                        links.resolve_where(tree, id, value, |target| {
                            tree.is_in_navigation_scope(target, scope)
                        })
                    })
                    .map_or_else(
                        || {
                            if value.is_some()
                                && value.and_then(UiValue::as_str) != Some("auto")
                                && block_unavailable
                            {
                                NavTarget::Block
                            } else {
                                NavTarget::Auto
                            }
                        },
                        if block_unavailable {
                            NavTarget::NodeOrBlock
                        } else {
                            NavTarget::Node
                        },
                    ),
            }
        };
        let trap = match prop("nav-trap") {
            Some(UiValue::Bool(true)) => NavTrap::all(),
            Some(value) => match value.as_str() {
                Some("horizontal") => NavTrap::HORIZONTAL,
                Some("vertical") => NavTrap::VERTICAL,
                Some("both") => NavTrap::all(),
                _ => NavTrap::empty(),
            },
            _ => NavTrap::empty(),
        };
        let neighbors = NavNeighbors {
            up: resolve("nav-up"),
            down: resolve("nav-down"),
            left: resolve("nav-left"),
            right: resolve("nav-right"),
            up_left: resolve("nav-up-left"),
            up_right: resolve("nav-up-right"),
            down_left: resolve("nav-down-left"),
            down_right: resolve("nav-down-right"),
        };
        let neighbors = (neighbors != NavNeighbors::default()).then_some(neighbors);
        let forward = links
            .and_then(|links| {
                links.resolve_where(tree, id, prop("forward-focus"), |target| {
                    std::iter::successors(tree.parent(target), |&node| tree.parent(node))
                        .any(|node| node == id)
                })
            })
            .map(NavTarget::Node);
        let policy = Self::scope(values);
        let mut tab_order = Vec::new();
        if policy.is_some_and(|(policy, _)| policy == crate::schema::FocusScopePolicy::Roving) {
            let mut pending = Vec::new();
            pending.extend(tree.children(id).iter().rev().copied());
            while let Some(child) = pending.pop() {
                if tree.navigation_scope(child) == id {
                    tab_order.push(child);
                    pending.extend(tree.children(child).iter().rev().copied());
                }
            }
        }
        Self {
            occupant: tree.occupant_id(id),
            scope: policy,
            tab_order,
            return_focus: links.and_then(|links| links.resolve(tree, id, prop("return-focus"))),
            trap,
            neighbors,
            forward,
            clear_text: links.and_then(|links| links.resolve(tree, id, prop("clear-text"))),
        }
    }

    pub(super) fn apply(&self, tree: &mut UiTree, id: NodeId, previous: &Self) {
        let replaced = self.occupant != previous.occupant;
        if (self.scope != previous.scope
            || self.return_focus != previous.return_focus
            || self.tab_order != previous.tab_order
            || replaced)
            && let Some(scope) = self.scope
        {
            tree.set_focus_scope(
                id,
                Some(Self::core_scope(
                    scope,
                    self.return_focus,
                    self.tab_order.clone(),
                )),
            );
        }
        if self.trap != previous.trap || replaced && !self.trap.is_empty() {
            tree.set_nav_trap(id, self.trap);
        }
        if self.neighbors != previous.neighbors {
            tree.set_nav_neighbors(id, self.neighbors.clone());
        }
        if self.forward != previous.forward {
            tree.set_forward_focus(id, self.forward.clone());
        }
        if self.clear_text != previous.clear_text {
            tree.set_text_clear_target(id, self.clear_text);
        }
    }
}

pub(super) fn layer_property(name: &str) -> bool {
    matches!(
        name,
        "layer"
            | "anchor"
            | "placement"
            | "placement-size"
            | "placement-inset"
            | "placement-point"
            | "hide-when-detached"
            | "scrim-color"
            | "backdrop-blur"
            | "dismiss-on-escape"
            | "dismiss-on-backdrop"
            | "dismiss-on-blur"
            | "dismiss-on-wheel"
            | "sloppy-outside-press"
            | "click-through-dismiss"
            | "safe-corridor"
            | "interactive-tooltip"
            | "block-shortcuts"
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum LayerRequest {
    Parked,
    Open(NodeId, Layer),
}

impl LayerRequest {
    pub(super) fn read(
        tree: &UiTree,
        surface: NodeId,
        id: NodeId,
        values: &ActiveProps,
        links: Option<&LinkIndex>,
        presence: Option<&str>,
    ) -> Option<Self> {
        let value = |name| find_prop(values, name);
        let kind = match value("layer")?.as_str()? {
            "persistent" => LayerKind::Persistent,
            "popover" => LayerKind::Popover,
            "hover-card" => LayerKind::HoverCard,
            "menu" => LayerKind::Menu,
            "modal" => LayerKind::Modal,
            "tooltip" => LayerKind::Tooltip,
            _ => return None,
        };
        if presence
            .and_then(value)
            .is_some_and(|value| *value != UiValue::Bool(true))
        {
            return Some(Self::Parked);
        }
        let anchor = links.and_then(|index| index.resolve(tree, id, value("anchor")));
        if anchor.is_none() && value("anchor").is_some_and(|value| value.as_str().is_some()) {
            return Some(Self::Parked);
        }
        let placement = value("placement").and_then(UiValue::as_str);
        let placement_target = match placement {
            Some("viewport-center") => Some(PlacementTarget::ViewportCenter),
            Some("viewport-top") => Some(PlacementTarget::ViewportTop(
                value("placement-inset")
                    .and_then(pixels)
                    .unwrap_or_default(),
            )),
            Some("point" | "context-menu") => {
                let point = if placement == Some("context-menu") {
                    anchor.and_then(|anchor| tree.context_menu_point(surface, anchor))
                } else {
                    value("placement-point").and_then(UiValue::as_vec2)
                };
                let Some(point) = point else {
                    return Some(Self::Parked);
                };
                Some(PlacementTarget::Point(point))
            }
            _ => anchor.map(PlacementTarget::Anchor),
        };
        let flag =
            |name, default| value(name).map_or(default, |value| *value == UiValue::Bool(true));
        let light = matches!(
            kind,
            LayerKind::Popover | LayerKind::HoverCard | LayerKind::Menu
        );
        Some(Self::Open(
            surface,
            Layer::new(id, kind).with(|layer| {
                layer.anchor = anchor;
                layer.safe_corridor = flag("safe-corridor", false);
                if kind == LayerKind::Tooltip {
                    layer.occlude = flag("interactive-tooltip", false);
                }
                layer.placement_target = placement_target;
                layer.placement = placement
                    .and_then(parse_placement)
                    .filter(|_| placement_target.is_some());
                layer.placement_size = value("placement-size")
                    .and_then(UiValue::as_str)
                    .map_or_else(PlacementSize::empty, PlacementSize::from_names);
                layer.hide_when_detached =
                    flag("hide-when-detached", light || kind == LayerKind::Tooltip);
                if kind == LayerKind::Modal {
                    layer.scrim_color = value("scrim-color")
                        .and_then(UiValue::as_color)
                        .unwrap_or(Color::TRANSPARENT);
                    layer.backdrop_blur =
                        value("backdrop-blur").and_then(pixels).unwrap_or_default();
                }
                layer.dismiss_on_escape =
                    flag("dismiss-on-escape", light || kind == LayerKind::Modal);
                layer.dismiss_on_backdrop =
                    flag("dismiss-on-backdrop", light || kind == LayerKind::Modal);
                layer.dismiss_on_blur = flag("dismiss-on-blur", light);
                layer.dismiss_on_wheel = flag("dismiss-on-wheel", false);
                if flag("sloppy-outside-press", false) {
                    layer.outside_press = OutsidePressPolicy::Sloppy;
                }
                layer.block_shortcuts = flag("block-shortcuts", false);
                layer.click_through_dismiss = flag("click-through-dismiss", false);
            }),
        ))
    }
}

fn pixels(value: &UiValue) -> Option<f32> {
    match value.length()? {
        Length::Px(value) => Some(value),
        _ => None,
    }
}

fn parse_placement(text: &str) -> Option<Placement> {
    let (side, align) = text.split_once('-').unwrap_or((text, "start"));
    let side = match side {
        "above" => PlacementSide::Above,
        "below" => PlacementSide::Below,
        "left" => PlacementSide::Left,
        "right" => PlacementSide::Right,
        _ => return None,
    };
    let align = match align {
        "start" => PlacementAlign::Start,
        "center" => PlacementAlign::Center,
        "end" => PlacementAlign::End,
        _ => return None,
    };
    Some(Placement {
        side,
        align,
        ..Placement::default()
    })
}

#[cfg(test)]
mod tests {
    use fret_core::{
        AtlasRegion, NodeStyle, TextureResolution,
        layout::{LayoutPass, ViewportMetrics},
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{DrawCmd, DrawList, NineSliceInsets, Rect, TextureId, UvRect};

    use super::*;
    use crate::{
        BlueprintEntry, BlueprintNode, PropExpr, UiBlueprint, VirtualRowPool,
        asset::{AssetRef, AssetUri},
    };

    const IDLE: &str = "asset://sprites/idle";
    const HOVER: &str = "asset://sprites/hover";
    const PAGE: TextureResource = TextureResource {
        resolution: Some(TextureResolution::Ready(TextureId(42))),
        fallback_texture: None,
        fallback_color: None,
    };
    const REGION: AtlasRegion = AtlasRegion {
        uv: UvRect {
            u0: 0.25,
            v0: 0.0,
            u1: 0.5,
            v1: 0.25,
        },
        source_size: [32, 24],
        trim_offset: [4, 2],
        visible_size: [24, 20],
        rotated: false,
        nine_slice: Some(NineSliceInsets {
            left: 2.0,
            right: 2.0,
            top: 2.0,
            bottom: 2.0,
            inset_scale: 1.0,
        }),
    };

    #[test]
    fn changing_the_asset_withdraws_atlas_paint_on_the_same_page() {
        let mut tree = UiTree::new();
        let style = NodeStyle::default().with(|style| {
            style.width = Length::Px(32.0);
            style.height = Length::Px(24.0);
        });
        let id = tree.spawn(
            NodeKind::Sprite {
                texture: TextureId(42),
                uv: UvRect::FULL,
                nine_slice: None,
            },
            style,
        );
        assert!(
            tree.set_texture_asset_resource(id, Some(IDLE), PAGE)
                .unwrap()
        );
        let occupant = tree.occupant_id(id).unwrap();
        assert!(tree.set_atlas_region(id, Some(REGION)).unwrap());
        tree.layout(LayoutPass::new(ViewportMetrics::new([32.0, 24.0])));
        let mut list = DrawList::new();
        let mut text = TextLayoutCache::new();
        let mut paint = PaintCache::new();
        extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut list);
        let [
            DrawCmd::Sprite {
                texture: TextureId(42),
                bounds,
                uv,
                paint: Some(caps),
                ..
            },
        ] = list.commands()
        else {
            panic!("expected an atlas sprite with nine-slice insets");
        };
        assert_eq!(*uv, REGION.uv);
        assert_eq!(*bounds, Rect::new(4.0, 2.0, 24.0, 20.0));
        assert_eq!(
            list.texture_paint(*caps).unwrap().nine_slice,
            REGION.nine_slice
        );

        assert!(
            tree.set_texture_asset_resource(id, Some(HOVER), PAGE)
                .unwrap()
        );
        assert_eq!(tree.occupant_id(id), Some(occupant));
        assert_eq!(tree.texture_resource(id), Some(&PAGE));
        assert_eq!(tree.atlas_region(id), None);
        assert!(
            !tree
                .publish_sprite_atlas(occupant, Some(IDLE), PAGE, REGION)
                .unwrap()
        );
        extract_draw_list(&tree, id, &mut text, &mut paint, 1.0, &mut list);
        assert!(matches!(list.commands(),
            [DrawCmd::Sprite { texture: TextureId(42), bounds, uv: UvRect::FULL, paint: None, .. }]
                if *bounds == Rect::new(0.0, 0.0, 32.0, 24.0)));
    }

    #[test]
    fn a_recycled_sprite_needs_a_fresh_atlas_publication_for_the_same_asset() {
        let node =
            |tag: &str, name: Option<&str>, value, children: Vec<BlueprintNode>| BlueprintNode {
                tag: tag.into(),
                entries: [BlueprintEntry {
                    name: name.map(Into::into),
                    value,
                    annotation: None,
                    span: SourceSpan::default(),
                }]
                .into(),
                has_block: true,
                children,
                exported: false,
                span: SourceSpan::default(),
            };
        let sprite = node(
            "sprite",
            Some("texture"),
            PropExpr::Asset(AssetRef::new(IDLE).unwrap()),
            vec![],
        );
        let source = UiBlueprint {
            declarations: vec![node(
                "template",
                None,
                PropExpr::Literal("Row".into()),
                vec![sprite],
            )],
            ..Default::default()
        };
        let module = source.compile(&[]).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let uri = AssetUri::new(IDLE).unwrap();
        assert!(store.set_texture_resolution(&uri, PAGE.resolution.unwrap()));
        let parent = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut pool = VirtualRowPool::new(module, "Row", 1, std::iter::empty::<&str>());
        pool.reconcile(&mut tree, &mut store, parent, [(0, &[][..])])
            .unwrap();
        let root = pool.row_mount(&0).unwrap().root();
        let id = tree.children(root)[0];
        let old = tree.occupant_id(id).unwrap();
        assert!(
            tree.publish_sprite_atlas(old, Some(IDLE), PAGE, REGION)
                .unwrap()
        );

        let resource = TextureResource {
            resolution: Some(TextureResolution::Ready(TextureId(43))),
            ..PAGE
        };
        let repack = AtlasRegion {
            uv: UvRect::FULL,
            ..REGION
        };
        assert!(
            tree.publish_sprite_atlas(old, Some(IDLE), resource, repack)
                .unwrap()
        );
        assert_eq!(tree.texture_resource(id), Some(&resource));
        assert_eq!(tree.atlas_region(id), Some(&repack));
        assert!(
            !tree
                .publish_sprite_atlas(old, Some(IDLE), resource, repack)
                .unwrap()
        );

        assert!(store.set_texture_resolution(&uri, resource.resolution.unwrap()));
        pool.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.atlas_region(id), Some(&repack));
        pool.reconcile(&mut tree, &mut store, parent, [(1, &[][..])])
            .unwrap();
        let row = pool.row_mount(&1).unwrap();
        assert_eq!(row.root(), root);
        assert_eq!(tree.children(root), [id]);
        assert_eq!(row.asset_uri(&store, id, "texture"), Some(IDLE));
        assert_eq!(tree.texture_resource(id), Some(&resource));
        assert_eq!(tree.atlas_region(id), None);
        assert!(
            !tree
                .publish_sprite_atlas(old, Some(IDLE), PAGE, REGION)
                .unwrap()
        );
        assert_eq!(tree.texture_resource(id), Some(&resource));
        let current = tree.occupant_id(id).unwrap();
        assert!(
            tree.publish_sprite_atlas(current, Some(IDLE), resource, repack)
                .unwrap()
        );
        assert_eq!(tree.atlas_region(id), Some(&repack));

        assert!(store.set_texture_resolution(&uri, PAGE.resolution.unwrap()));
        pool.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.texture_resource(id), Some(&PAGE));
        assert_eq!(tree.atlas_region(id), None);
    }
}
