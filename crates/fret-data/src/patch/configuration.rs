use std::sync::Weak;

use fret_core::behaviors::{
    FocusScope, Layer, LayerKind, NavNeighbors, NavTarget, NavTrap, OutsidePressPolicy, Placement,
    PlacementAlign, PlacementSide, PlacementSize, PlacementTarget,
};
use fret_core::input::{DragEffect, DragKindId, DragPayload, DragPreview, DropTarget, DropZones};
use fret_core::layout::Length;
use fret_core::{ActionId, EventKind, NodeId, NodeKind, TextureResource, UiTree};
use fret_render::Color;
use smol_str::SmolStr;

use super::reconcile::ActiveProps;
use super::semantics::LinkIndex;
use super::style::find_prop;
use super::{CompiledModule, EventActions, MountedNode, Property};
use crate::asset::{texture_id, texture_resolution};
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
    let resolution = node
        .asset_binding(store, "texture")
        .map(|_| texture_resolution(changes.prop(id, "texture")));
    let resource = TextureResource {
        resolution,
        fallback_texture: changes.prop(id, "fallback-texture").and_then(texture_id),
        fallback_color: changes.prop(id, "fallback-color").and_then(resource_color),
    };
    let _ = tree.set_texture_resource(id, resource);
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

#[derive(Debug, Default, PartialEq)]
pub(super) struct EventConfig {
    pub(super) actions: EventActions,
    pub(super) confirmation: bool,
    pub(super) argument: Option<UiValue>,
    pub(super) invalid_argument: bool,
}

impl EventConfig {
    pub(super) fn read(
        program: &CompiledModule,
        store: &mut DataStore,
        props: &[Property],
        limit: Option<usize>,
        strict: bool,
    ) -> Checked<Self> {
        let mut config = Self::default();
        for Property(name, value, span) in props {
            if !event_property(name) {
                continue;
            }
            if let Some(event) = name.strip_prefix("on-") {
                let value = value.evaluate(store, limit);
                let event = EventKind::named(event);
                config.actions.retain(|(old, _)| *old != event);
                match program.resolve_action(store, &value, span.unwrap_or_default()) {
                    Ok(Some((id, required))) => {
                        config.actions.push((event, id));
                        config.confirmation |= required;
                    }
                    Err(error) if strict => return Err(error),
                    _ => {}
                }
            } else {
                match value.try_evaluate(store, limit) {
                    Ok(value) => config.argument = Some(value),
                    Err(_) => config.invalid_argument = true,
                }
            }
        }
        Ok(config)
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

pub(super) fn event_property(name: &str) -> bool {
    name == "arg" || name.starts_with("on-")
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

#[derive(Debug, Default, PartialEq)]
pub(super) struct FocusConfig {
    scope: Option<(bool, bool)>,
    return_focus: Option<NodeId>,
    trap: NavTrap,
    neighbors: Option<NavNeighbors>,
    forward: Option<NavTarget>,
    clear_text: Option<NodeId>,
}

impl FocusConfig {
    fn scope(values: &[(SmolStr, UiValue)]) -> Option<(bool, bool)> {
        let trap_pointer = find_prop(values, "trap-pointer")
            .and_then(UiValue::as_bool)
            .unwrap_or_default();
        let trap = match find_prop(values, "focus-scope") {
            Some(UiValue::Bool(true)) => Some(false),
            Some(value) if matches!(value.as_str(), Some("group" | "remember")) => Some(false),
            Some(value) if value.as_str() == Some("trap") => Some(true),
            _ => None,
        };
        (trap.is_some()
            || trap_pointer
            || find_prop(values, "return-focus")
                .and_then(UiValue::as_str)
                .is_some())
        .then_some((trap.unwrap_or_default(), trap_pointer))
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
        if scope != old {
            tree.set_focus_scope(
                id,
                scope.map(|(trap, trap_pointer)| FocusScope {
                    trap,
                    trap_pointer,
                    return_focus: previous.and_then(|config| config.return_focus),
                    remember_last: true,
                    ..FocusScope::default()
                }),
            );
        }
        scope.is_some() != old.is_some()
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
        Self {
            scope: Self::scope(values),
            return_focus: links.and_then(|links| links.resolve(tree, id, prop("return-focus"))),
            trap,
            neighbors,
            forward,
            clear_text: links.and_then(|links| links.resolve(tree, id, prop("clear-text"))),
        }
    }

    pub(super) fn apply(&self, tree: &mut UiTree, id: NodeId, previous: &Self) {
        if self.return_focus != previous.return_focus
            && let Some((trap, trap_pointer)) = self.scope
        {
            tree.set_focus_scope(
                id,
                Some(FocusScope {
                    trap,
                    trap_pointer,
                    return_focus: self.return_focus,
                    remember_last: true,
                    ..FocusScope::default()
                }),
            );
        }
        if self.trap != previous.trap {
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
