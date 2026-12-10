//! Read-only projections for authored canvases and their companion controls.

use std::{
    collections::BTreeMap,
    sync::{Mutex, PoisonError},
};

use fret_base::{ControlProjector, MountedParts, Projection};
use fret_core::{
    NodeEligibility, NodeId, PseudoState, TransactionSink, UiTree,
    semantics::{LiveRegion, SemanticsFlags, SemanticsRole},
};
use fret_data::{
    DataStore, PathId, PathOrigin, UiValue,
    patch::{CustomTagSpec, InstanceId, MountDelta, MountedBlueprint},
    schema::ProjectionSpec,
    store::StoreId,
};
use smol_str::{SmolStr, format_smolstr};

use crate::{
    ConnectionPreview, ConnectionTarget, GraphController, GraphHit, GraphLodTier, GraphNodeId,
    GraphTransaction, PortRef,
};

const ROOT_PROJECTION: &[ProjectionSpec] = &[ProjectionSpec {
    part: None,
    role: SemanticsRole::Group,
    pseudo_states: PseudoState::empty(),
    state_attrs: &[
        "data-graph-lod",
        "data-graph-selection",
        "data-graph-port-hover",
        "data-graph-connection",
        "data-graph-active-descendant",
        "data-graph-active-port",
    ],
}];

/// Register alongside `fret_base::CONTROL_TAGS` before compiling and attaching a mount.
pub const GRAPH_CANVAS_TAG: CustomTagSpec = CustomTagSpec::new("graph_canvas", &[])
    .with_parts(&[])
    .with_control_metadata(&[], ROOT_PROJECTION)
    .with_projected_contract("fret-graph", 1);

#[derive(Debug, Clone, PartialEq)]
pub struct GraphProjection {
    pub lod: GraphLodTier,
    pub zoom: f64,
    pub selection_count: usize,
    pub active_node: Option<GraphNodeId>,
    pub active_node_name: Option<SmolStr>,
    pub active_port: Option<PortRef>,
    pub active_port_name: Option<SmolStr>,
    pub hovered_port: Option<PortRef>,
    pub preview: Option<ConnectionPreview>,
}

impl GraphProjection {
    pub fn read(graph: &GraphController) -> Self {
        let active_node = graph.active_node();
        let active_port = graph.active_port();
        Self {
            lod: graph.lod(),
            zoom: graph.view().zoom(),
            selection_count: graph.selection().len(),
            active_node: active_node.map(|node| node.id),
            active_node_name: active_node.map(|node| node.title.clone()),
            active_port,
            active_port_name: active_port
                .and_then(|port| graph.snapshot().port(port))
                .map(|port| port.label.clone()),
            hovered_port: match graph.hover() {
                GraphHit::Port(port) => Some(port),
                _ => None,
            },
            preview: graph.connection_preview().cloned(),
        }
    }

    /// One store value keeps all fields in the same publication revision.
    pub fn to_value(&self) -> UiValue {
        let preview = self.preview.as_ref().map_or(UiValue::Null, |preview| {
            let target = preview.target.as_ref();
            let reason = match target {
                Some(ConnectionTarget::Rejected { reason, .. }) => {
                    UiValue::from(reason.to_string())
                }
                _ => UiValue::Null,
            };
            object([
                ("state", connection_state(preview).into()),
                ("fixed", port_value(preview.fixed)),
                (
                    "target",
                    target.map_or(UiValue::Null, |target| port_value(target.port())),
                ),
                (
                    "replacing",
                    preview
                        .replacing
                        .map_or(UiValue::Null, |edge| UiValue::U64(edge.0)),
                ),
                ("reason", reason),
                (
                    "cubic",
                    UiValue::List(
                        preview
                            .cubic
                            .map(|point| {
                                UiValue::List(
                                    point.map(|axis| UiValue::F64(f64::from(axis))).into(),
                                )
                            })
                            .into(),
                    ),
                ),
            ])
        });
        object([
            ("lod", self.lod.as_str().into()),
            ("zoom", UiValue::F64(self.zoom)),
            ("selection_count", UiValue::U64(self.selection_count as u64)),
            (
                "active_descendant",
                self.active_node
                    .map_or(UiValue::Null, |node| UiValue::U64(node.0)),
            ),
            (
                "active_descendant_name",
                self.active_node_name
                    .as_ref()
                    .map_or(UiValue::Null, |name| UiValue::from(name.as_str())),
            ),
            (
                "active_port",
                self.active_port.map_or(UiValue::Null, port_value),
            ),
            (
                "active_port_name",
                self.active_port_name
                    .as_ref()
                    .map_or(UiValue::Null, |name| UiValue::from(name.as_str())),
            ),
            (
                "hovered_port",
                self.hovered_port.map_or(UiValue::Null, port_value),
            ),
            ("preview", preview),
        ])
    }

    fn attributes(&self) -> GraphAttributes {
        GraphAttributes {
            lod: self.lod,
            selected: self.selection_count != 0,
            port_hovered: self.hovered_port.is_some(),
            connection: self.preview.as_ref().map(connection_state),
            active_descendant: self.active_node,
            active_port: self.active_port,
        }
    }

    fn active_description(&self) -> Option<SmolStr> {
        match (&self.active_node_name, &self.active_port_name) {
            (Some(node), Some(port)) => {
                Some(format_smolstr!("Active node: {node}. Active port: {port}"))
            }
            (Some(node), None) => Some(format_smolstr!("Active node: {node}")),
            (None, Some(port)) => Some(format_smolstr!("Active port: {port}")),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GraphAttributes {
    lod: GraphLodTier,
    selected: bool,
    port_hovered: bool,
    connection: Option<&'static str>,
    active_descendant: Option<GraphNodeId>,
    active_port: Option<PortRef>,
}

impl GraphAttributes {
    fn projection(self, description: Option<SmolStr>) -> Projection {
        let mut projection = Projection::default();
        projection.semantics.description = description;
        projection.attr("data-graph-lod", self.lod.as_str());
        if self.selected {
            projection.attr("data-graph-selection", "true");
        }
        if self.port_hovered {
            projection.attr("data-graph-port-hover", "true");
        }
        if let Some(connection) = self.connection {
            projection.attr("data-graph-connection", connection);
        }
        if let Some(active_descendant) = self.active_descendant {
            projection.attr(
                "data-graph-active-descendant",
                active_descendant.0.to_string(),
            );
        }
        if let Some(port) = self.active_port {
            projection.attr(
                "data-graph-active-port",
                format_smolstr!("{}:{}", port.node.0, port.port.0),
            );
        }
        projection
    }
}

#[derive(Debug)]
struct Publication {
    state: GraphProjection,
    store_revision: u64,
}

/// Attaches graph state to a live `graph_canvas` in a change-tracked Base mount.
#[derive(Debug)]
pub struct GraphMount {
    parts: MountedParts,
    projector: ControlProjector,
    mount: InstanceId,
    store: StoreId,
    path: PathId,
    last: Mutex<Option<Publication>>,
}

impl GraphMount {
    /// `path` is a host source for the graph view state. Attach the authored mount to
    /// `BaseRuntime` as usual so companion controls and bindings share the same frame.
    pub fn bind(
        tree: &mut UiTree,
        store: &DataStore,
        mounted: &MountedBlueprint,
        node: NodeId,
        path: PathId,
    ) -> Option<Self> {
        if !mounted.tracks_changes(store)
            || store.origin(path) != Some(PathOrigin::Host)
            || store.public_value(path).is_none()
            || !mounted
                .module()
                .custom_tags()
                .iter()
                .any(|tag| tag.is_compatible_with(&GRAPH_CANVAS_TAG))
        {
            return None;
        }
        let parts = MountedParts::new(tree, mounted, node, &GRAPH_CANVAS_TAG);
        parts.owns(tree, node).then(|| Self {
            parts,
            projector: ControlProjector::with_channel(tree, "fret.graph"),
            mount: mounted.root_instance(),
            store: store.id(),
            path,
            last: Mutex::default(),
        })
    }

    /// Publishes state before the next `BaseRuntime::flush`. Returns whether the mount accepted it.
    pub fn publish(
        &self,
        graph: &GraphController,
        tree: &mut UiTree,
        store: &mut DataStore,
        mounted: &MountedBlueprint,
    ) -> bool {
        let root = self.parts.root();
        if store.id() != self.store
            || mounted.root_instance() != self.mount
            || !mounted.tracks_changes(store)
            || !self.parts.owns(tree, root)
            || !mounted.is_live_node(root)
            || mounted.tag(root) != Some(GRAPH_CANVAS_TAG.tag)
        {
            return false;
        }
        let state = GraphProjection::read(graph);
        let (Some(current), Some(revision)) =
            (store.public_value(self.path), store.revision(self.path))
        else {
            return false;
        };
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last
            .as_ref()
            .is_some_and(|last| last.store_revision == revision && last.state == state)
        {
            return true;
        }
        let value = state.to_value();
        if current != &value && !store.set(self.path, value) {
            return false;
        }
        let active_changed = last.as_ref().is_none_or(|last| {
            last.state.active_node != state.active_node
                || last.state.active_node_name != state.active_node_name
                || last.state.active_port != state.active_port
                || last.state.active_port_name != state.active_port_name
        });
        let attrs = state.attributes();
        if (active_changed
            || last.as_ref().is_none_or(|last| {
                last.store_revision != revision || last.state.attributes() != attrs
            }))
            && !self.projector.project_part(
                tree,
                &self.parts,
                ROOT_PROJECTION,
                root,
                None,
                attrs.projection(state.active_description()),
            )
        {
            return false;
        }
        let flags = tree.semantic_flags(root);
        if active_changed
            && NodeEligibility::projects_semantics(flags)
            && !flags.contains(SemanticsFlags::SECRET)
        {
            let announcement = state
                .active_port_name
                .as_ref()
                .map(|name| ("port", name))
                .or_else(|| state.active_node_name.as_ref().map(|name| ("node", name)));
            if let Some((kind, name)) = announcement {
                tree.announce(
                    tree.interaction_root(root),
                    format!("Active {kind}: {name}"),
                    LiveRegion::Polite,
                );
            }
        }
        *last = store.revision(self.path).map(|store_revision| Publication {
            state,
            store_revision,
        });
        true
    }

    /// Consumes the deltas delivered by `BaseRuntime::flush_with_mount_deltas`. A retired or
    /// reset canvas releases its captured gesture before rebinding the descriptor.
    pub fn sync<S: TransactionSink<GraphTransaction> + ?Sized>(
        &mut self,
        graph: &mut GraphController,
        tree: &mut UiTree,
        mounted: &MountedBlueprint,
        delta: &MountDelta,
        sink: &mut S,
    ) -> Result<bool, S::Rejection> {
        if mounted.root_instance() != self.mount || mounted.tree_id() != tree.id() {
            return Ok(false);
        }
        let root = self.parts.root();
        let outcome = if delta.sessions_reset.contains(&root)
            || !mounted.is_live_node(root)
            || mounted.tag(root) != Some(GRAPH_CANVAS_TAG.tag)
        {
            graph.cancel_gesture(sink)
        } else {
            Ok(false)
        };
        let changed = self.parts.sync(tree, mounted, delta, &self.projector);
        if changed {
            *self.last.get_mut().unwrap_or_else(PoisonError::into_inner) = None;
        }
        outcome.map(|_| changed)
    }
}

fn connection_state(preview: &ConnectionPreview) -> &'static str {
    match preview.target {
        Some(ConnectionTarget::Valid { .. }) => "valid",
        Some(ConnectionTarget::Rejected { .. }) => "rejected",
        None => "dragging",
    }
}

fn object<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
    UiValue::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect::<BTreeMap<_, _>>()
            .into(),
    )
}

fn port_value(port: PortRef) -> UiValue {
    object([
        ("node", UiValue::U64(port.node.0)),
        ("port", UiValue::U64(port.port.0)),
    ])
}
