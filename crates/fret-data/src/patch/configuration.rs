use fret_core::behaviors::{Layer, LayerKind, Placement, PlacementAlign, PlacementSide};
use fret_core::{ActionId, EventKind, NodeId, UiTree};

use super::reconcile::ActiveProps;
use super::semantics::LinkIndex;
use super::style::find_prop;
use super::{CompiledModule, EventActions, Property};
use crate::blueprint::{SourceSpan, SpanCheck, invalid};
use crate::sandbox::Checked;
use crate::{DataStore, UiValue};

#[derive(Debug, Default, PartialEq)]
pub(super) struct EventConfig {
    pub(super) actions: EventActions,
    pub(super) confirmation: bool,
    pub(super) argument: Option<UiValue>,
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
        for Property(name, value, _, span) in props {
            if !event_property(name) {
                continue;
            }
            let value = value.evaluate(store, limit);
            if let Some(event) = name.strip_prefix("on-") {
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
                config.argument = (value != UiValue::Null).then_some(value);
            }
        }
        Ok(config)
    }
}

impl CompiledModule {
    fn resolve_action(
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

pub(super) fn layer_property(name: &str) -> bool {
    matches!(
        name,
        "layer"
            | "anchor"
            | "placement"
            | "open"
            | "dismiss-on-escape"
            | "dismiss-on-backdrop"
            | "dismiss-on-blur"
            | "click-through-dismiss"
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
    ) -> Option<Self> {
        let value = |name| find_prop(values, name);
        let kind = match value("layer")?.as_str()? {
            "persistent" => LayerKind::Persistent,
            "popover" => LayerKind::Popover,
            "menu" => LayerKind::Menu,
            "modal" => LayerKind::Modal,
            "tooltip" => LayerKind::Tooltip,
            _ => return None,
        };
        if value("open").is_some_and(|value| *value != UiValue::Bool(true)) {
            return Some(Self::Parked);
        }
        let anchor = links.and_then(|index| index.resolve(tree, id, value("anchor")));
        if anchor.is_none() && value("anchor").is_some_and(|value| value.as_str().is_some()) {
            return Some(Self::Parked);
        }
        let placement = value("placement")
            .and_then(UiValue::as_str)
            .and_then(parse_placement);
        let flag =
            |name, default| value(name).map_or(default, |value| *value == UiValue::Bool(true));
        let light = matches!(kind, LayerKind::Popover | LayerKind::Menu);
        let parent_layer = (kind == LayerKind::Menu)
            .then(|| {
                let anchor = anchor?;
                std::iter::successors(tree.parent(anchor), |&node| tree.parent(node)).find(
                    |&parent| {
                        tree.surface_layers(surface)
                            .any(|layer| layer.root == parent && layer.kind == LayerKind::Menu)
                    },
                )
            })
            .flatten();
        Some(Self::Open(
            surface,
            Layer::new(id, kind).with(|layer| {
                layer.anchor = anchor;
                layer.parent_layer = parent_layer;
                layer.placement = anchor.map(|_| placement.unwrap_or_default());
                layer.dismiss_on_escape =
                    flag("dismiss-on-escape", light || kind == LayerKind::Modal);
                layer.dismiss_on_backdrop =
                    flag("dismiss-on-backdrop", light || kind == LayerKind::Modal);
                layer.dismiss_on_blur = flag("dismiss-on-blur", light);
                layer.click_through_dismiss = flag("click-through-dismiss", false);
            }),
        ))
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
