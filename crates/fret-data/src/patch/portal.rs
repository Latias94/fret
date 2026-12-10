use fret_core::{
    NodeId, SeatStamp, UiTree, UiValue,
    behaviors::{DomainHit, Layer, LayerKind, PortalClip, PortalHost, PortalModal},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use super::{
    CompiledModule, Desired, configuration::LayerRequest, reconcile::ActiveProps, style::find_prop,
};
use crate::{
    BlueprintNode, SourceSpan,
    blueprint::{Parsed, SpanCheck, invalid},
};

pub(super) fn metadata(field: &str) -> bool {
    matches!(
        field,
        "@portal-target"
            | "@portal-opener"
            | "@portal-host-space"
            | "@portal-host-clip"
            | "@portal-host-modal"
    )
}

#[derive(Debug, Clone, Copy)]
struct Host {
    clip: PortalClip,
    modal: PortalModal,
}

#[derive(Debug, Clone)]
enum Opener {
    Node(SmolStr),
    DomainHit(SmolStr),
    Missing,
}

#[derive(Debug)]
pub(super) struct Endpoint {
    scopes: SmallVec<[usize; 2]>,
    name: Option<SmolStr>,
    host: Option<Host>,
    target: Option<SmolStr>,
    opener: Option<Opener>,
    span: SourceSpan,
}

impl Endpoint {
    pub(super) fn is_portal(&self) -> bool {
        self.target.is_some()
    }

    pub(super) fn read(
        program: &CompiledModule,
        node: &BlueprintNode,
        scope: usize,
        opener: Option<UiValue>,
    ) -> Parsed<Option<Box<Self>>> {
        let name = node.text("@handle").map(SmolStr::new);
        let host = if let Some(space) = node.prop("@portal-host-space") {
            space.span.ensure(
                space.as_str() == Some("local"),
                "portal host requires local space",
            )?;
            node.span
                .ensure(name.is_some(), "a portal host requires a node handle")?;
            let clip = match node.text("@portal-host-clip") {
                Some("panel") => PortalClip::Panel,
                Some("surface") => PortalClip::Surface,
                _ => return Err(invalid(node.span, "invalid portal host clip")),
            };
            let modal = match node.text("@portal-host-modal") {
                Some("local") => PortalModal::Local,
                Some("surface") => PortalModal::Surface,
                _ => return Err(invalid(node.span, "invalid portal host modal extent")),
            };
            Some(Host { clip, modal })
        } else {
            None
        };
        let target = node.text("@portal-target").map(SmolStr::new);
        if let Some(key) = host
            .map(|_| "portal-host")
            .or_else(|| target.as_ref().map(|_| "portal"))
        {
            admits(program, node, key)?;
        }
        if host.is_some() && target.is_some() {
            admits(program, node, "portal")?;
        }
        let opener = if target.is_some() && node.flag("@portal-opener") {
            opener
                .map(|value| match value.as_str() {
                    Some(name) if name.starts_with('#') => Opener::Node(name[1..].into()),
                    Some(name) if !name.is_empty() => Opener::DomainHit(name.into()),
                    _ => Opener::Missing,
                })
                .or(Some(Opener::Missing))
        } else {
            None
        };
        Ok((name.is_some() || target.is_some()).then(|| {
            Box::new(Self {
                scopes: SmallVec::from_elem(scope, 1),
                name,
                host,
                target,
                opener,
                span: node.span,
            })
        }))
    }

    /// Adds enclosing lexical scopes, nearest first, for references from keyed rows and slots.
    pub(super) fn inherit_scopes(&mut self, scopes: impl IntoIterator<Item = usize>) {
        for scope in scopes {
            if !self.scopes.contains(&scope) {
                self.scopes.push(scope);
            }
        }
    }
}

fn admits(program: &CompiledModule, node: &BlueprintNode, key: &str) -> Parsed<()> {
    let builtin = crate::schema::builtin_tag(&node.tag).is_some()
        && !matches!(node.tag.as_str(), "host_slot" | "render-slot" | "custom");
    let registered = program
        .custom_tag(&node.tag)
        .and_then(|tag| tag.authoring_descriptor())
        .is_some_and(|descriptor| {
            descriptor
                .directives
                .iter()
                .any(|directive| directive.key == key && directive.owners.contains("root"))
        });
    if builtin || registered {
        Ok(())
    } else {
        Err(invalid(
            node.span,
            format!("descriptor does not admit @{key} on this node"),
        ))
    }
}

type Handles<'a, Id> = FxHashMap<(usize, &'a str), Option<Id>>;

fn index_handles<'a, Id: Copy>(nodes: impl Iterator<Item = (Id, &'a Endpoint)>) -> Handles<'a, Id> {
    let mut handles = Handles::default();
    for (id, node) in nodes {
        if let Some(name) = &node.name {
            handles
                .entry((node.scopes[0], name))
                .and_modify(|slot| *slot = None)
                .or_insert(Some(id));
        }
    }
    handles
}

fn resolve<Id: Copy>(handles: &Handles<'_, Id>, from: &Endpoint, name: &str) -> Parsed<Option<Id>> {
    match from
        .scopes
        .iter()
        .find_map(|&scope| handles.get(&(scope, name)))
    {
        Some(None) => Err(invalid(
            from.span,
            format!("ambiguous portal reference `&{name}`"),
        )),
        Some(&Some(id)) => Ok(Some(id)),
        None => Ok(None),
    }
}

/// Checks candidate presentation parents and logical openers independently before publication.
pub(super) fn validate_candidate(roots: &[Desired]) -> Parsed<()> {
    let mut nodes = Vec::new();
    let mut pending: Vec<_> = roots.iter().map(|root| (None, root)).collect();
    while let Some((parent, node)) = pending.pop() {
        let index = nodes.len();
        nodes.push((parent, node));
        pending.extend(node.children.iter().map(|child| (Some(index), child)));
    }
    let endpoints = || {
        nodes
            .iter()
            .enumerate()
            .filter_map(|(id, (_, node))| Some((id, node.portal_endpoint.as_deref()?)))
    };
    if !endpoints().any(|(_, endpoint)| endpoint.is_portal()) {
        return Ok(());
    }
    let handles = index_handles(endpoints());
    let mut presentation: Vec<_> = nodes.iter().map(|(parent, _)| *parent).collect();
    let mut logical = presentation.clone();
    for (id, node) in endpoints() {
        let Some(target) = &node.target else { continue };
        if let Some(host) = resolve(&handles, node, target)? {
            node.span.ensure(
                nodes[host]
                    .1
                    .portal_endpoint
                    .as_deref()
                    .is_some_and(|endpoint| endpoint.host.is_some()),
                "portal target must declare @portal-host",
            )?;
            presentation[id] = Some(host);
        }
        if let Some(Opener::Node(opener)) = &node.opener
            && let Some(opener) = resolve(&handles, node, opener)?
        {
            logical[id] = Some(opener);
        }
    }
    for (edges, error) in [
        (presentation, "cyclic portal presentation parents"),
        (logical, "cyclic portal logical openers"),
    ] {
        let mut visited = vec![None; edges.len()];
        for (start, (_, node)) in nodes.iter().enumerate() {
            let mut next = Some(start);
            while let Some(id) = next {
                if let Some(previous) = visited[id] {
                    node.node.span.ensure(previous != start, error)?;
                    break;
                }
                visited[id] = Some(start);
                next = edges[id];
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
struct Request {
    host: PortalHost,
    opener: Option<NodeId>,
    hit: Option<DomainHit>,
    layer: Layer,
    seat: SeatStamp,
}

#[derive(Debug, Default)]
pub(super) struct Runtime {
    endpoints: Vec<(NodeId, Box<Endpoint>)>,
    sources: FxHashSet<NodeId>,
    managed: FxHashSet<NodeId>,
    requests: FxHashMap<NodeId, Option<Layer>>,
    hits: FxHashMap<SmolStr, DomainHit>,
    active: FxHashMap<NodeId, Request>,
    retired_open: FxHashSet<NodeId>,
    resolved_seats: FxHashMap<NodeId, Option<SeatStamp>>,
    dirty: bool,
    route_surface: Option<NodeId>,
}

impl Runtime {
    pub(super) fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.managed.is_empty()
    }

    pub(super) fn begin_rebuild(&mut self) {
        self.endpoints.clear();
        self.sources.clear();
        self.dirty = true;
    }

    pub(super) fn register(&mut self, id: NodeId, endpoint: Option<Box<Endpoint>>) -> bool {
        let Some(endpoint) = endpoint else {
            return false;
        };
        let source = endpoint.is_portal();
        self.endpoints.push((id, endpoint));
        if source {
            self.sources.insert(id);
        }
        source
    }

    pub(super) fn is_portal(&self, id: NodeId) -> bool {
        self.sources.contains(&id)
    }

    /// Releases obsolete layer routing before any legacy layer configuration uses the node.
    pub(super) fn release_removed(
        &mut self,
        tree: &mut UiTree,
        exiting: &FxHashSet<NodeId>,
    ) -> bool {
        if !self.dirty {
            return false;
        }
        let mut changed = false;
        self.managed.retain(|&id| {
            if self.sources.contains(&id) {
                return true;
            }
            self.requests.remove(&id);
            self.active.remove(&id);
            self.retired_open.remove(&id);
            self.resolved_seats.remove(&id);
            if tree.kind(id).is_some() && !exiting.contains(&id) {
                tree.unregister_layer(id);
                changed = true;
            }
            false
        });
        changed
    }

    /// Supplies a descriptor Presence decision and optional explicit layer request.
    fn set_request(&mut self, id: NodeId, request: Option<Layer>) {
        if request.is_none() {
            self.retired_open.remove(&id);
        }
        if self.requests.get(&id) != Some(&request) {
            self.requests.insert(id, request);
            self.dirty = true;
        }
    }

    pub(super) fn configure(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        id: NodeId,
        values: &ActiveProps,
        presence: Option<&str>,
    ) {
        let open = presence
            .and_then(|name| find_prop(values, name))
            .is_none_or(|value| *value == UiValue::Bool(true));
        let request = if !open {
            None
        } else if find_prop(values, "layer").is_some() {
            let local = values
                .iter()
                .filter(|(name, _)| name != "anchor")
                .cloned()
                .collect();
            match LayerRequest::read(tree, surface, id, &local, None, presence) {
                Some(LayerRequest::Open(_, layer)) => Some(layer),
                _ => None,
            }
        } else {
            Some(Self::default_layer(id))
        };
        self.set_request(id, request);
    }

    pub(super) fn set_domain_hit(&mut self, name: SmolStr, hit: Option<DomainHit>) {
        if let Some(hit) = hit {
            self.hits.insert(name, hit);
        } else {
            self.hits.remove(&name);
        }
        self.dirty = true;
    }

    pub(super) fn sync(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        mount_root: NodeId,
        mut resolve_seat: impl FnMut(&UiTree, NodeId) -> Option<SeatStamp>,
    ) -> bool {
        let dirty = std::mem::take(&mut self.dirty);
        let surface_changed = self.route_surface.replace(surface) != Some(surface);
        let active_invalid = self.active.iter().any(|(&id, previous)| {
            !tree.is_seat_stamp_live(previous.seat) || tree.portal_host(id) != Some(previous.host)
        });
        let seats_changed = !dirty
            && !surface_changed
            && !active_invalid
            && (self.resolved_seats.len() != self.sources.len()
                || self.sources.iter().any(|&id| {
                    self.resolved_seats.get(&id).copied().flatten() != resolve_seat(tree, id)
                }));
        if !dirty && !surface_changed && !active_invalid && !seats_changed {
            return false;
        }
        let mut changed = false;
        for &id in self.sources.difference(&self.managed) {
            changed |= tree.park_layer(id).is_ok();
        }
        // Any portal whose owning seat generation retired while its open request stayed true
        // must remain closed until the open request clears, even if the seat ID is later reused.
        for (&id, previous) in &self.active {
            if !tree.is_seat_stamp_live(previous.seat)
                && self.requests.get(&id).is_some_and(Option::is_some)
            {
                self.retired_open.insert(id);
            }
        }
        let endpoints = || {
            self.endpoints
                .iter()
                .map(|(id, endpoint)| (*id, endpoint.as_ref()))
        };
        let hosts: FxHashMap<_, _> = endpoints()
            .filter_map(|(id, endpoint)| Some((id, endpoint.host?)))
            .collect();
        let handles = index_handles(endpoints());
        let mut next = FxHashMap::default();
        let mut order = Vec::new();
        self.resolved_seats.clear();
        for (id, endpoint) in endpoints() {
            let stamp = if endpoint.is_portal() {
                let resolved = resolve_seat(tree, id);
                self.resolved_seats.insert(id, resolved);
                resolved
            } else {
                None
            };
            let request = (|| {
                let target = endpoint.target.as_deref()?;
                if self.retired_open.contains(&id) {
                    return None;
                }
                let stamp = stamp?;
                let host_id = resolve(&handles, endpoint, target).ok()??;
                let host = hosts.get(&host_id)?;
                let (opener, hit) = match &endpoint.opener {
                    Some(Opener::Node(name)) => {
                        (Some(resolve(&handles, endpoint, name).ok()??), None)
                    }
                    Some(Opener::DomainHit(name)) => (None, Some(self.hits.get(name)?.clone())),
                    Some(Opener::Missing) => return None,
                    None => (None, None),
                };
                let layer = self
                    .requests
                    .get(&id)
                    .copied()
                    .unwrap_or_else(|| Some(Self::default_layer(id)))?;
                Some((host_id, *host, opener, hit, layer, stamp))
            })();
            if let Some(request) = request {
                next.insert(id, request);
                order.push(id);
            }
        }
        self.active.retain(|&id, previous| {
            if tree.is_seat_stamp_live(previous.seat)
                && next
                    .get(&id)
                    .is_some_and(|&(host_id, host, opener, ref hit, layer, stamp)| {
                        tree.capture_portal_host(surface, host_id, host.clip, host.modal)
                            == Some(previous.host)
                            && (opener, hit, layer)
                                == (previous.opener, &previous.hit, previous.layer)
                            && previous.seat == stamp
                            && tree.portal_host(id) == Some(previous.host)
                    })
            {
                return true;
            }
            if tree.kind(id).is_some() && tree.portal_host(id).is_some() {
                if next.contains_key(&id) {
                    changed |= tree.close_layer(id);
                } else {
                    changed |= tree.retire_layer(id);
                }
            }
            false
        });
        // Closing an opener or a presentation parent can also close its dependents.
        self.active
            .retain(|&id, previous| tree.portal_host(id) == Some(previous.host));
        order.retain(|id| !self.active.contains_key(id));
        while !order.is_empty() {
            let attempted = order.len();
            order.retain(|&id| {
                let (host_id, host, opener, hit, layer, stamp) = &next[&id];
                let Some(host) = tree.capture_portal_host(surface, *host_id, host.clip, host.modal)
                else {
                    return true;
                };
                if !tree.same_interaction_mount(mount_root, id)
                    || tree
                        .open_portal(host, *layer, *opener, hit.as_ref(), stamp.seat)
                        .is_err()
                {
                    return true;
                }
                self.active.insert(
                    id,
                    Request {
                        host,
                        opener: *opener,
                        hit: hit.clone(),
                        layer: *layer,
                        seat: *stamp,
                    },
                );
                changed = true;
                false
            });
            if attempted == order.len() {
                break;
            }
        }
        self.managed.clone_from(&self.sources);
        changed
    }

    fn default_layer(id: NodeId) -> Layer {
        Layer::new(id, LayerKind::Persistent)
    }
}
