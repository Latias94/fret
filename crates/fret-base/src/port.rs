use fret_core::{ActionId, ChangeSource, EventKind, WriteBinding};
use fret_data::{
    DataStore, PathId, PathOrigin, PathPrivacy, UiValue, patch::MountedBlueprint,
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

impl ValuePort {
    pub fn mode(&self) -> PortMode {
        match self {
            Self::Local(_) => PortMode::Local,
            Self::Controlled { .. } => PortMode::Controlled,
            Self::TwoWay { .. } => PortMode::TwoWay,
        }
    }

    pub fn read_path(&self) -> Option<PathId> {
        match self {
            Self::Local(_) => None,
            Self::Controlled { read, .. } | Self::TwoWay { read, .. } => read.path(),
        }
    }

    pub(crate) fn writable(&self) -> bool {
        !matches!(self, Self::Controlled { request: None, .. })
    }

    pub(crate) fn writes_locally(&self, store: &DataStore) -> bool {
        matches!(self, Self::TwoWay { write, .. } if store.origin(write.path) == Some(PathOrigin::Local))
    }

    pub(crate) fn is_secret(&self, store: &DataStore) -> bool {
        self.read_path().is_some_and(|path| {
            let base = store.vector_projection(path).map_or(path, |(base, _)| base);
            store.privacy(base) == Some(PathPrivacy::Secret)
        })
    }

    pub(crate) fn resolve(
        mount: &MountedBlueprint,
        root: fret_core::NodeId,
        control: ControlId,
        spec: ControlPortSpec,
    ) -> Self {
        let read = || {
            mount
                .read_binding(root, spec.name)
                .map_or(ReadPort::Literal, |expr| ReadPort::Binding(expr.clone()))
        };
        if let Some(write) = mount.write_binding(root, spec.name) {
            Self::TwoWay {
                read: read(),
                write,
            }
        } else if mount.property_source(root, spec.name).is_some() {
            let request = spec
                .request_action
                .and_then(|name| mount.event_action(root, &EventKind::named(name)));
            Self::Controlled {
                read: read(),
                request,
            }
        } else {
            Self::Local(LocalSlotId(control))
        }
    }

    pub(crate) fn revision(&self, store: &DataStore) -> Option<u64> {
        let path = self.read_path()?;
        store.revision(store.vector_projection(path).map_or(path, |(base, _)| base))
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
    },
}
