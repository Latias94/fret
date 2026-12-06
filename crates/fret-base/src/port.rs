use fret_core::input::AuthoredEventInput;
use fret_core::{
    ActionId, ChangeReason, ChangeSource, CoreEditProposal, EventKind, NodeId, UiTree, WriteBinding,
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

#[derive(Debug, Clone, PartialEq)]
pub enum ReadPort {
    Literal,
    Binding(BindingExpr),
}

impl ReadPort {
    pub fn path(&self) -> Option<PathId> {
        match self {
            Self::Literal => None,
            Self::Binding(binding) => binding.direct_path(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ValuePort {
    Local(LocalSlotId),
    Controlled {
        read: ReadPort,
        request: Option<ActionId>,
    },
    AuthoredControlled {
        read: ReadPort,
        request: &'static str,
        generation: u64,
    },
    TwoWay {
        read: ReadPort,
        write: WriteBinding,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortMode {
    Local,
    Controlled,
    TwoWay,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum WriteRoute {
    Local,
    LocalPath(PathId),
    HostPath(PathId),
    Request(ActionId),
    AuthoredRequest {
        event: &'static str,
        generation: u64,
    },
}

impl ValuePort {
    pub fn mode(&self) -> PortMode {
        match self {
            Self::Local(_) => PortMode::Local,
            Self::Controlled { .. } | Self::AuthoredControlled { .. } => PortMode::Controlled,
            Self::TwoWay { .. } => PortMode::TwoWay,
        }
    }

    pub fn read_path(&self) -> Option<PathId> {
        match self {
            Self::Local(_) => None,
            Self::Controlled { read, .. }
            | Self::AuthoredControlled { read, .. }
            | Self::TwoWay { read, .. } => read.path(),
        }
    }

    pub(crate) fn writable(&self) -> bool {
        !matches!(self, Self::Controlled { request: None, .. })
    }

    pub(crate) fn writes_locally(&self, store: &DataStore) -> bool {
        matches!(self, Self::TwoWay { write, .. } if store.origin(write.path) == Some(PathOrigin::Local))
    }

    pub(crate) fn write_route(
        &self,
        store: &DataStore,
        transactional_row_source: Option<PathId>,
    ) -> Option<WriteRoute> {
        self.route_for(self.writer_authority(store, transactional_row_source))
    }

    pub(crate) fn writer_authority(
        &self,
        store: &DataStore,
        transactional_row_source: Option<PathId>,
    ) -> WriterAuthority {
        if !self.writable() || self.is_secret(store) {
            return WriterAuthority::ReadOnly;
        }
        match *self {
            Self::Local(_) => WriterAuthority::LocalSlot,
            Self::TwoWay { write, .. } => {
                WriterAuthority::for_path(store, write.path, transactional_row_source)
            }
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

    pub fn resolve(
        mount: &MountedBlueprint,
        root: fret_core::NodeId,
        control: ControlId,
        spec: ControlPortSpec,
    ) -> Self {
        let read = mount
            .read_binding(root, spec.name)
            .cloned()
            .map_or(ReadPort::Literal, ReadPort::Binding);
        if let Some(write) = mount.write_binding(root, spec.name) {
            Self::TwoWay { read, write }
        } else if mount.property_source(root, spec.name).is_some() {
            Self::Controlled {
                read,
                request: None,
            }
        } else {
            Self::Local(LocalSlotId(control))
        }
    }

    pub(crate) fn resolve_live(
        tree: &UiTree,
        mount: &MountedBlueprint,
        root: NodeId,
        control: ControlId,
        spec: ControlPortSpec,
    ) -> Self {
        let port = Self::resolve(mount, root, control, spec);
        if let Self::Controlled { read, .. } = &port
            && let Some(request) = spec.request_action
            && let Some(EventRoute::Authored(generation)) =
                mount.event_route(tree, root, &EventKind::named(request))
        {
            return Self::AuthoredControlled {
                read: read.clone(),
                request,
                generation,
            };
        }
        port
    }

    pub(crate) fn request_route(&self) -> Option<WriteRoute> {
        match *self {
            Self::Controlled { request, .. } => request.map(WriteRoute::Request),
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
            _ => self.dispatch_request(tree, root, input),
        }
    }

    pub(crate) fn dispatch_request(
        self,
        tree: &mut UiTree,
        root: NodeId,
        input: AuthoredEventInput,
    ) -> bool {
        match self {
            Self::Request(action) => tree.try_emit_action(fret_core::UiAction::Trigger {
                source: root,
                action,
                payload: input.payload,
                source_kind: input.source_kind,
                seat: input.seat,
                surface: input.surface,
                tx: input.tx,
                point: input.point,
                command_context: input.command_context,
            }),
            Self::AuthoredRequest { event, generation } => EventRoute::Authored(generation)
                .dispatch(tree, root, root, &EventKind::named(event), input),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PortDelta {
    ModeChanged {
        control: ControlId,
        port: &'static str,
        previous: PortMode,
        current: PortMode,
    },
    PathChanged {
        control: ControlId,
        port: &'static str,
        previous: ValuePort,
        current: ValuePort,
    },
    ValueChanged {
        control: ControlId,
        port: &'static str,
        previous: UiValue,
        current: UiValue,
        revision: u64,
        source: ChangeSource,
        reason: ChangeReason,
    },
}
