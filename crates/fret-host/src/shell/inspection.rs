use std::iter::successors;

use fret_core::{NodeId, PathId, UiTree, UiValue};
use fret_data::runtime::{BundleError, MountedBundle};

use super::HostedSurface;

/// An active declaration from a verified bundle on a hosted surface.
#[derive(Debug)]
pub struct BundleStyleProperty<'a> {
    /// Canonical property name.
    pub name: &'a str,
    /// Published value, when available for public inspection.
    pub value: Option<&'a UiValue>,
    /// The cascade layer that provided the declaration.
    pub origin: &'static str,
    /// Store paths read by the declaration.
    pub dependencies: Vec<PathId>,
}

impl HostedSurface {
    /// Captures and reads the active declarations of one live bundle node on this surface.
    /// Pass `None` to release the capture. Private values are redacted by the bundle runtime.
    pub fn inspect_bundle_style<'a>(
        &'a mut self,
        mount: &'a mut MountedBundle,
        node: Option<NodeId>,
    ) -> Result<impl Iterator<Item = BundleStyleProperty<'a>> + 'a, BundleError> {
        if node.is_some_and(|node| !is_bundle_subject(&self.tree, self.root, mount, node)) {
            return Err(BundleError::Mount {
                code: "E609",
                message: "inspection requires a live bundle node on this surface",
            });
        }
        mount.inspect_style(&mut self.tree, &self.store, node)?;
        Ok(node
            .and_then(|node| mount.style_trace(&self.tree, &self.store, node))
            .into_iter()
            .flatten()
            .map(|(name, value, origin, dependencies)| BundleStyleProperty {
                name,
                value,
                origin,
                dependencies,
            }))
    }
}

pub(super) fn is_bundle_subject(
    tree: &UiTree,
    surface: NodeId,
    mount: &MountedBundle,
    node: NodeId,
) -> bool {
    mount.is_live_node(node)
        && tree.kind(node).is_some()
        && successors(Some(node), |&node| {
            tree.layer_surface(node).or_else(|| tree.parent(node))
        })
        .any(|ancestor| ancestor == surface)
}
