use fret_core::input::AuthoredEventInput;
use fret_core::{
    ChangeReason, ChangeSource, CoreEditProposal, EventKind, NodeId, UiTree, WriteBinding,
};
use fret_data::{
    DataStore, PathId, PathOrigin, PathPrivacy, UiValue, WriterAuthority,
    patch::{EventRoute, MountedBlueprint},
    store::BindingExpr,
};

use crate::{ControlId, ControlPortSpec};

/// The instance-owned value slot for a control's primary port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalSlotId(pub(crate) ControlId);

/// Source supplying the accepted value of an authored port.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadPort {
    /// The mount supplies the authored property without a read binding.
    Literal,
    /// The mount evaluates this expression for the port's value.
    Binding(BindingExpr),
}

impl ReadPort {
    /// Returns the path for a direct binding. A computed expression or literal returns `None`.
    pub fn path(&self) -> Option<PathId> {
        match self {
            Self::Literal => None,
            Self::Binding(binding) => binding.direct_path(),
        }
    }
}

/// Resolved value source and edit routing mode for a mounted control.
///
/// Inspect this through [`crate::ControlState::port`] or [`crate::ControlledPort::port`].
#[derive(Debug, Clone, PartialEq)]
pub enum ValuePort {
    /// The control owns its accepted value in a local slot.
    Local(LocalSlotId),
    /// The authored source supplies the value and has no live request route.
    Controlled {
        /// Source of the accepted value.
        read: ReadPort,
    },
    /// The authored source owns the value and admits edit requests.
    AuthoredControlled {
        /// Source of the accepted value.
        read: ReadPort,
        /// Authored event that receives the edit proposal.
        request: &'static str,
        /// Generation of the event route at the time it was resolved.
        generation: u64,
    },
    /// Edits use an authored write binding, whose destination may be local or host-owned.
    TwoWay {
        /// Source used to observe the accepted value.
        read: ReadPort,
        /// Binding that receives edits.
        write: WriteBinding,
    },
}

/// Ownership mode of a value port, independent of its current binding address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortMode {
    /// The controller stores its own accepted value.
    Local,
    /// An external source supplies the value, optionally accepting requests.
    Controlled,
    /// An authored write binding supplies the write route.
    TwoWay,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum WriteRoute {
    Local,
    LocalPath(PathId),
    HostPath(PathId),
    AuthoredRequest {
        event: &'static str,
        generation: u64,
    },
}

impl ValuePort {
    /// Returns the ownership mode, grouping both controlled routes together.
    pub fn mode(&self) -> PortMode {
        match self {
            Self::Local(_) => PortMode::Local,
            Self::Controlled { .. } | Self::AuthoredControlled { .. } => PortMode::Controlled,
            Self::TwoWay { .. } => PortMode::TwoWay,
        }
    }

    /// Returns the direct path for reading the value, if the port has one.
    pub fn read_path(&self) -> Option<PathId> {
        match self {
            Self::Local(_) => None,
            Self::Controlled { read, .. }
            | Self::AuthoredControlled { read, .. }
            | Self::TwoWay { read, .. } => read.path(),
        }
    }

    pub(crate) fn writable(&self) -> bool {
        !matches!(self, Self::Controlled { .. })
    }

    pub(crate) fn writes_locally(&self, store: &DataStore) -> bool {
        matches!(self, Self::TwoWay { write, .. } if store.origin(write.path) == Some(PathOrigin::Local))
    }

    pub(crate) fn writer_authority(&self, store: &DataStore) -> WriterAuthority {
        if !self.writable() || self.is_secret(store) {
            return WriterAuthority::ReadOnly;
        }
        match *self {
            Self::Local(_) => WriterAuthority::LocalSlot,
            Self::TwoWay { write, .. } => store.writer_authority(write.path),
            _ => WriterAuthority::ControlledRequest,
        }
    }

    pub(crate) fn route_for(&self, authority: WriterAuthority) -> Option<WriteRoute> {
        match authority {
            WriterAuthority::LocalSlot => Some(WriteRoute::Local),
            WriterAuthority::MountedLocalPath(path) => Some(WriteRoute::LocalPath(path)),
            WriterAuthority::ProjectedHostPath { local, .. } | WriterAuthority::HostPath(local) => {
                Some(WriteRoute::HostPath(local))
            }
            WriterAuthority::ControlledRequest => self.request_route(),
            WriterAuthority::ReadOnly => None,
        }
    }

    pub(crate) fn is_secret(&self, store: &DataStore) -> bool {
        self.read_path().is_some_and(|path| {
            let base = store.vector_projection(path).map_or(path, |(base, _)| base);
            store.privacy(base) == Some(PathPrivacy::Secret)
        })
    }

    fn resolve(
        mount: &MountedBlueprint,
        store: &DataStore,
        root: NodeId,
        control: ControlId,
        spec: ControlPortSpec,
    ) -> Self {
        let write = mount.write_binding(root, spec.name);
        let read = mount
            .read_binding(root, spec.name)
            .cloned()
            .or_else(|| write.map(|binding| BindingExpr::Direct(binding.path)))
            .or_else(|| mount.binding_path(root, spec.name).map(BindingExpr::Direct))
            .map_or(ReadPort::Literal, ReadPort::Binding);
        if let Some(write) = write {
            Self::TwoWay { read, write }
        } else if mount.property_source(root, spec.name).is_some()
            || mount.active_prop(store, root, spec.name).is_some()
        {
            Self::Controlled { read }
        } else {
            Self::Local(LocalSlotId(control))
        }
    }

    pub(crate) fn resolve_live(
        tree: &UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        root: NodeId,
        control: ControlId,
        spec: ControlPortSpec,
    ) -> Self {
        let port = Self::resolve(mount, store, root, control, spec);
        if let Self::Controlled { read, .. } = &port
            && let Some(request) = spec.request_action
            && let Some(EventRoute::Authored(generation)) =
                mount.request_route(tree, store, root, &EventKind::named(request))
        {
            return Self::AuthoredControlled {
                read: read.clone(),
                request,
                generation,
            };
        }
        port
    }

    pub(crate) fn resolve_live_mount(
        tree: &UiTree,
        store: &DataStore,
        mount: crate::runtime::ControlMount<'_>,
        root: NodeId,
        control: ControlId,
        spec: ControlPortSpec,
    ) -> Self {
        match mount {
            crate::runtime::ControlMount::Source(source) => {
                Self::resolve_live(tree, store, source, root, control, spec)
            }
            crate::runtime::ControlMount::Bundle(bundle) => {
                if let Some(write) = bundle.node_write_binding(root, spec.name) {
                    Self::TwoWay {
                        read: ReadPort::Binding(BindingExpr::Direct(write.path)),
                        write,
                    }
                } else if bundle.has_active_property(root, spec.name) {
                    let has_input = bundle.active_property(store, root, spec.name).is_some();
                    let request = spec
                        .request_action
                        .filter(|_| has_input)
                        .and_then(|request| {
                            let event = EventKind::named(request);
                            store
                                .has_deliverable_event(tree, root, &event)
                                .then_some(())?;
                            Some((request, tree.authored_handler(root, &event)?))
                        });
                    match request {
                        Some((request, generation)) => Self::AuthoredControlled {
                            read: ReadPort::Literal,
                            request,
                            generation,
                        },
                        None => Self::Controlled {
                            read: ReadPort::Literal,
                        },
                    }
                } else {
                    Self::Local(LocalSlotId(control))
                }
            }
        }
    }

    pub(crate) fn request_route(&self) -> Option<WriteRoute> {
        match *self {
            Self::AuthoredControlled {
                request,
                generation,
                ..
            } => Some(WriteRoute::AuthoredRequest {
                event: request,
                generation,
            }),
            _ => None,
        }
    }

    pub(crate) fn revision(&self, store: &DataStore) -> Option<u64> {
        let path = self.read_path()?;
        store.revision(store.vector_projection(path).map_or(path, |(base, _)| base))
    }
}

impl WriteRoute {
    pub(crate) fn dispatch_proposal(
        self,
        tree: &mut UiTree,
        root: NodeId,
        input: AuthoredEventInput,
        proposal: CoreEditProposal,
    ) -> bool {
        match self {
            Self::AuthoredRequest { event, generation } => EventRoute::Authored(generation)
                .dispatch_proposal(tree, root, root, &EventKind::named(event), input, proposal),
            _ => false,
        }
    }

    pub(crate) fn dispatch_request(
        self,
        tree: &mut UiTree,
        root: NodeId,
        input: AuthoredEventInput,
    ) -> bool {
        match self {
            Self::AuthoredRequest { event, generation } => EventRoute::Authored(generation)
                .dispatch(tree, root, root, &EventKind::named(event), input),
            _ => false,
        }
    }
}

/// A binding or accepted-value change reported by [`crate::BaseRuntime::take_delta`].
#[derive(Debug, Clone, PartialEq)]
pub enum PortDelta {
    /// The port changed between local, controlled, and two-way ownership.
    ModeChanged {
        /// Control whose port was rebound.
        control: ControlId,
        /// Name of the port in its control specification.
        port: &'static str,
        /// Ownership mode before rebinding.
        previous: PortMode,
        /// Ownership mode after rebinding.
        current: PortMode,
    },
    /// The resolved binding or request route changed within the same ownership mode.
    PathChanged {
        /// Control whose port was rebound.
        control: ControlId,
        /// Name of the port in its control specification.
        port: &'static str,
        /// Binding that was replaced.
        previous: ValuePort,
        /// Binding now used by the control.
        current: ValuePort,
    },
    /// The accepted value changed through a write or an external update.
    ValueChanged {
        /// Control that observed the change.
        control: ControlId,
        /// Name of the port in its control specification.
        port: &'static str,
        /// Last accepted value before this update.
        previous: UiValue,
        /// Value accepted for this update.
        current: UiValue,
        /// Revision associated with `current`.
        revision: u64,
        /// Input or programmatic source attributed to the update.
        source: ChangeSource,
        /// Reason attributed to the update.
        reason: ChangeReason,
    },
}
