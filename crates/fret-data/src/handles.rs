use core::marker::PhantomData;
use fret_core::NodeId;

use crate::patch::MountedBlueprint;
use crate::{DataStore, InstanceId, PathId, UiValue, UiValueCodec, expr::VectorChannel};

mod channel_scalar {
    pub trait Sealed {}
    impl Sealed for f32 {}
    impl Sealed for f64 {}
}

/// A scalar supported by vector component handles. Vector storage uses `f32` components.
pub trait ChannelScalar: UiValueCodec + channel_scalar::Sealed {}
impl ChannelScalar for f32 {}
impl ChannelScalar for f64 {}

/// A typed lookup of one component of a vector stored at `path`.
#[derive(Debug)]
pub struct ReadChannelPath<T: ChannelScalar = f32> {
    path: PathId,
    channel: VectorChannel,
    value: PhantomData<fn() -> T>,
}

impl<T: ChannelScalar> Copy for ReadChannelPath<T> {}
impl<T: ChannelScalar> Clone for ReadChannelPath<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ChannelScalar> ReadChannelPath<T> {
    /// Creates a typed read handle for one channel of an interned path.
    pub const fn new(path: PathId, channel: VectorChannel) -> Self {
        Self {
            path,
            channel,
            value: PhantomData,
        }
    }

    /// Returns the interned path of the whole vector or color.
    pub const fn path(self) -> PathId {
        self.path
    }

    /// Returns the selected channel.
    pub const fn channel(self) -> VectorChannel {
        self.channel
    }

    /// Reads the selected channel if its value matches `T`.
    pub fn get(self, store: &DataStore) -> Option<T> {
        T::decode(&self.channel.project(store.get(self.path)?)?)
    }
}

/// An editable vector component. Writes merge into the current vector value.
#[derive(Debug)]
pub struct ChannelPath<T: ChannelScalar = f32>(ReadChannelPath<T>);

impl<T: ChannelScalar> Copy for ChannelPath<T> {}
impl<T: ChannelScalar> Clone for ChannelPath<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ChannelScalar> ChannelPath<T> {
    /// Creates a typed write handle for one channel of an interned path.
    pub const fn new(path: PathId, channel: VectorChannel) -> Self {
        Self(ReadChannelPath::new(path, channel))
    }

    /// Returns the interned path of the whole vector or color.
    pub const fn path(self) -> PathId {
        self.0.path()
    }

    /// Returns the selected channel.
    pub const fn channel(self) -> VectorChannel {
        self.0.channel()
    }

    /// Reads the selected channel if its value matches `T`.
    pub fn get(self, store: &DataStore) -> Option<T> {
        self.0.get(store)
    }

    #[must_use]
    /// Updates one channel against the latest whole value.
    pub fn set(self, store: &mut DataStore, value: T) -> bool {
        value
            .encode()
            .and_then(|value| self.0.channel.merge(store.get(self.0.path)?, &value))
            .is_some_and(|value| store.set(self.0.path, value))
    }
}

/// A `state` declaration accessed through a live instance of its template.
#[derive(Debug, Clone, Copy)]
pub struct UntypedLocalPath {
    template: &'static str,
    name: &'static str,
}

impl UntypedLocalPath {
    /// Creates a handle to a named state path in a template instance.
    pub const fn new(template: &'static str, name: &'static str) -> Self {
        Self { template, name }
    }

    /// Resolves the handle in the specified live template instance.
    pub fn path(self, mounted: &MountedBlueprint, instance: InstanceId) -> Option<PathId> {
        mounted.local_path_for(self.template, instance, self.name)
    }

    /// Reads state from the specified live template instance.
    pub fn get<'a>(
        self,
        mounted: &MountedBlueprint,
        store: &'a DataStore,
        instance: InstanceId,
    ) -> Option<&'a UiValue> {
        mounted.get_local_for(store, self.template, instance, self.name)
    }

    #[must_use]
    /// Writes state in the specified live template instance.
    pub fn set(
        self,
        mounted: &MountedBlueprint,
        store: &mut DataStore,
        instance: InstanceId,
        value: UiValue,
    ) -> bool {
        mounted.set_local_for(store, self.template, instance, self.name, value)
    }
}

/// A typed `state` declaration accessed through a live instance of its template.
#[derive(Debug)]
pub struct LocalPath<T>(UntypedLocalPath, PhantomData<fn() -> T>);

impl<T> Copy for LocalPath<T> {}
impl<T> Clone for LocalPath<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> LocalPath<T> {
    /// Creates a typed handle to a scalar path in a template instance.
    pub const fn new(template: &'static str, name: &'static str) -> Self {
        Self(UntypedLocalPath::new(template, name), PhantomData)
    }

    /// Resolves the handle in the specified live template instance.
    pub fn path(self, mounted: &MountedBlueprint, instance: InstanceId) -> Option<PathId> {
        self.0.path(mounted, instance)
    }

    /// Reads scalar state when the path and value kind match.
    pub fn get(
        self,
        mounted: &MountedBlueprint,
        store: &DataStore,
        instance: InstanceId,
    ) -> Option<T>
    where
        T: UiValueCodec,
    {
        T::decode(self.0.get(mounted, store, instance)?)
    }

    #[must_use]
    /// Writes scalar state in the specified live template instance.
    pub fn set(
        self,
        mounted: &MountedBlueprint,
        store: &mut DataStore,
        instance: InstanceId,
        value: T,
    ) -> bool
    where
        T: UiValueCodec,
    {
        value
            .encode()
            .is_some_and(|value| self.0.set(mounted, store, instance, value))
    }
}

/// One component of a template instance's local vector state.
#[derive(Debug)]
pub struct LocalChannelPath<T: ChannelScalar = f32>(
    UntypedLocalPath,
    VectorChannel,
    PhantomData<fn() -> T>,
);

impl<T: ChannelScalar> Copy for LocalChannelPath<T> {}
impl<T: ChannelScalar> Clone for LocalChannelPath<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ChannelScalar> LocalChannelPath<T> {
    /// Creates a handle to one channel of template instance state.
    pub const fn new(template: &'static str, name: &'static str, channel: VectorChannel) -> Self {
        Self(UntypedLocalPath::new(template, name), channel, PhantomData)
    }

    /// Resolves the vector or color path for this live instance.
    pub fn path(self, mounted: &MountedBlueprint, instance: InstanceId) -> Option<PathId> {
        self.0.path(mounted, instance)
    }

    /// Returns the selected channel.
    pub const fn channel(self) -> VectorChannel {
        self.1
    }

    /// Reads one channel from the specified live template instance.
    pub fn get(
        self,
        mounted: &MountedBlueprint,
        store: &DataStore,
        instance: InstanceId,
    ) -> Option<T> {
        T::decode(&self.1.project(self.0.get(mounted, store, instance)?)?)
    }

    #[must_use]
    /// Writes one channel without replacing the other components.
    pub fn set(
        self,
        mounted: &MountedBlueprint,
        store: &mut DataStore,
        instance: InstanceId,
        value: T,
    ) -> bool {
        value
            .encode()
            .and_then(|value| self.1.merge(self.0.get(mounted, store, instance)?, &value))
            .is_some_and(|value| self.0.set(mounted, store, instance, value))
    }
}

#[derive(Debug, Clone, Copy)]
enum TokenScope {
    Environment,
    Theme { fallback: Option<&'static str> },
}

/// Reads a token from its presenting surface or the active lexical theme of a mounted node.
#[derive(Debug)]
pub struct ReadScopedPath<T = UiValue> {
    name: &'static str,
    scope: TokenScope,
    channel: Option<VectorChannel>,
    value: PhantomData<fn() -> T>,
}

impl<T> Copy for ReadScopedPath<T> {}
impl<T> Clone for ReadScopedPath<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> ReadScopedPath<T> {
    /// Creates a read handle for a host-injected environment value.
    pub const fn environment(name: &'static str) -> Self {
        Self {
            name,
            scope: TokenScope::Environment,
            channel: None,
            value: PhantomData,
        }
    }

    /// Creates a read handle for a scoped token with an optional fallback path.
    pub const fn token(name: &'static str, fallback: Option<&'static str>) -> Self {
        Self {
            name,
            scope: TokenScope::Theme { fallback },
            channel: None,
            value: PhantomData,
        }
    }

    /// Resolves the token for the mounted root.
    pub fn id(self, store: &DataStore, mounted: &MountedBlueprint) -> Option<PathId> {
        self.id_at(store, mounted, mounted.root())
    }

    /// Resolves the source for a node owned by this mount. For a vector component this is the base path.
    pub fn id_at(
        self,
        store: &DataStore,
        mounted: &MountedBlueprint,
        node: NodeId,
    ) -> Option<PathId> {
        match self.scope {
            TokenScope::Environment => mounted.surface_token_path(store, self.name),
            TokenScope::Theme { fallback } => {
                mounted.design_token_path(store, node, self.name, fallback)
            }
        }
    }
}

impl<T: ChannelScalar> ReadScopedPath<T> {
    /// Selects one channel of the value read through this handle.
    pub const fn with_channel(mut self, channel: VectorChannel) -> Self {
        self.channel = Some(channel);
        self
    }
}

impl ReadScopedPath {
    /// Reads the resolved value in the default scope of the mount.
    pub fn get<'a>(self, store: &'a DataStore, mounted: &MountedBlueprint) -> Option<&'a UiValue> {
        self.get_at(store, mounted, mounted.root())
    }

    /// Reads the resolved value in the scope of the supplied node.
    pub fn get_at<'a>(
        self,
        store: &'a DataStore,
        mounted: &MountedBlueprint,
        node: NodeId,
    ) -> Option<&'a UiValue> {
        store.get(self.id_at(store, mounted, node)?)
    }
}

impl<T: UiValueCodec> ReadScopedPath<T> {
    /// Reads a scalar in the default scope of the mount.
    pub fn get(self, store: &DataStore, mounted: &MountedBlueprint) -> Option<T> {
        self.get_at(store, mounted, mounted.root())
    }

    /// Reads a scalar in the scope of the supplied node.
    pub fn get_at(self, store: &DataStore, mounted: &MountedBlueprint, node: NodeId) -> Option<T> {
        let value = store.get(self.id_at(store, mounted, node)?)?;
        match self.channel {
            Some(channel) => T::decode(&channel.project(value)?),
            None => T::decode(value),
        }
    }
}
