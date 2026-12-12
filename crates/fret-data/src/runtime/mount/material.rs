//! Host-registered `@material` projections.

use std::sync::Arc;

use fret_core::{MaterialPaintLease, NodeId, NodeKind, UiTree};
use fret_loader::{NominalTypeKind, TY_COLOR_ID, TY_INT_ID, TY_NUMBER_ID, TY_U64_ID, blake3_64};
use fret_render::MaterialId;
use smol_str::SmolStr;

use crate::{
    DataStore, PathId, PathOrigin, PathPrivacy, UiValue,
    asset::material::MaterialLayoutDigest,
    schema::{
        DescriptorError, UniformDescriptor, UniformSemantic, UniformType, material::UniformField,
    },
};

use super::{Binding, BundleError, FretBundle, mount_error, style, tree_error, vm};

/// Maps an App material name to a host registration path and its GPU reflection.
#[derive(Debug, Clone)]
pub struct BundleMaterialBinding {
    pub(super) name: SmolStr,
    path: PathId,
    layout: MaterialLayoutDigest,
    uniforms: Arc<[UniformDescriptor]>,
    byte_size: usize,
}

impl BundleMaterialBinding {
    /// Validates the GPU reflection. Publish the live generation at `path` with
    /// [`DataStore::set_registered_material`]. The corresponding `@material`
    /// parameter record must supply the reflected fields by name.
    pub fn new(
        name: impl Into<SmolStr>,
        path: PathId,
        uniforms: &[UniformDescriptor],
    ) -> Result<Self, DescriptorError> {
        let layout = MaterialLayoutDigest::from_uniforms(uniforms)?;
        let byte_size = uniforms
            .iter()
            .map(|field| UniformField::from_descriptor(field).end())
            .max()
            .unwrap_or_default()
            .next_multiple_of(16);
        let mut uniforms = uniforms.to_vec();
        uniforms.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        Ok(Self {
            name: name.into(),
            path,
            layout,
            uniforms: uniforms.into(),
            byte_size,
        })
    }

    /// Returns the reflection digest to use for renderer registrations at this path.
    pub fn layout(&self) -> &MaterialLayoutDigest {
        &self.layout
    }

    pub(super) fn path(&self) -> PathId {
        self.path
    }

    pub(super) fn check_source(&self, store: &DataStore) -> Result<(), BundleError> {
        if self.name.is_empty()
            || store.origin(self.path) != Some(PathOrigin::Host)
            || store.privacy(self.path) != Some(PathPrivacy::Public)
        {
            return Err(mount_error(
                "E410",
                "material binding requires a named public host path",
            ));
        }
        Ok(())
    }

    fn project(
        &self,
        input: &style::Inputs<'_>,
        params: Option<Binding>,
        tree: &mut UiTree,
    ) -> Option<Projection> {
        let value = input.store().public_value(self.path)?;
        let lease = input
            .store()
            .resolve_material(value, Some(self.path), &self.layout)
            .ok()??;
        let UiValue::I64(id) = value else { return None };
        let mut bytes = [0; 64];
        if let Some(params) = params {
            let (bundle, _) = input.image();
            let packed = vm::evaluate_with(bundle, params.dag, input, tree, |result, _| {
                let value = result.value();
                if bundle.nominal_kind(value.ty()) != Some(NominalTypeKind::Struct)
                    || value.len() != Some(self.uniforms.len())
                {
                    return None;
                }
                for (ordinal, descriptor) in self.uniforms.iter().enumerate() {
                    // Mod images have no HostBus or source names. The shader grant
                    // supplies the record field order, which is lexical in v1.
                    let index = if input.layer.is_some() {
                        ordinal
                    } else {
                        input
                            .mount
                            .record_fields
                            .get(&value.ty())?
                            .iter()
                            .position(|name| name.as_str() == descriptor.name)?
                    };
                    let uniform = uniform_value(bundle, value.field(index)?, descriptor)?;
                    let field = UniformField::from_descriptor(descriptor);
                    if !field.accepts(&uniform) {
                        return None;
                    }
                    field.pack(&uniform, &mut bytes);
                }
                Some(())
            })
            .ok()
            .flatten();
            packed?;
        } else if !self.uniforms.is_empty() {
            return None;
        }
        Some(Projection {
            id: MaterialId(u32::try_from(*id).ok()?),
            lease,
            bytes,
            byte_size: self.byte_size,
        })
    }
}

pub(super) fn project(
    bindings: impl Iterator<Item = Binding>,
    input: &style::Inputs<'_>,
    tree: &mut UiTree,
) -> Option<Projection> {
    let (bundle, _) = input.image();
    let (mut name, mut params) = (None, None);
    for binding in bindings {
        match bundle.string(binding.name) {
            Some("@material:") => name = Some(binding),
            Some("@material:params") => params = Some(binding),
            _ => {}
        }
    }
    let binding = vm::evaluate_with(bundle, name?.dag, input, tree, |result, tree| {
        let name = result
            .value()
            .as_text()?
            .resolve(tree, bundle.text_bytes())?;
        if input.layer.is_none() {
            let layout = input
                .mount
                .bus
                .materials
                .iter()
                .find(|layout| layout.material_name_hash == blake3_64(name.as_bytes()))?;
            if (layout.param_schema_hash != 0) != params.is_some() {
                return None;
            }
        }
        input.mount.bus.material_bindings.get(name)
    })
    .ok()
    .flatten()?;
    binding.project(input, params, tree)
}

fn uniform_value(
    bundle: &FretBundle,
    value: vm::ValueRef<'_>,
    descriptor: &UniformDescriptor,
) -> Option<UiValue> {
    if descriptor.semantic == Some(UniformSemantic::LinearRgba) {
        return (value.ty() == TY_COLOR_ID).then(|| value.as_color().map(UiValue::Color))?;
    }
    let vector = |size| {
        if !matches!(
            bundle.nominal_kind(value.ty()),
            Some(NominalTypeKind::Tuple | NominalTypeKind::Struct)
        ) || value.len() != Some(size)
        {
            return None;
        }
        let mut lanes = [0.0; 4];
        for (index, lane) in lanes[..size].iter_mut().enumerate() {
            *lane = super::style::number(value.field(index)?)?;
        }
        Some(lanes)
    };
    Some(match (descriptor.kind, value.ty()) {
        (UniformType::Float, TY_NUMBER_ID | fret_loader::TY_RATIO_ID) => {
            UiValue::F64(value.as_f64()?)
        }
        (UniformType::Float, TY_INT_ID) => UiValue::F64(value.as_i64()? as f64),
        (UniformType::U32, TY_INT_ID) => UiValue::I64(value.as_i64()?),
        (UniformType::U32, TY_U64_ID) => UiValue::U64(value.as_u64()?),
        (UniformType::Vec2, _) => {
            let [x, y, ..] = vector(2)?;
            UiValue::Vec2([x, y])
        }
        (UniformType::Vec3, _) => {
            let [x, y, z, _] = vector(3)?;
            UiValue::Vec3([x, y, z])
        }
        (UniformType::Vec4, _) => UiValue::Vec4(vector(4)?),
        _ => return None,
    })
}

pub(super) struct Projection {
    id: MaterialId,
    lease: MaterialPaintLease,
    bytes: [u8; 64],
    byte_size: usize,
}

impl Projection {
    pub(super) fn publish(self, tree: &mut UiTree, node: NodeId) -> Result<(), BundleError> {
        let kind = NodeKind::custom(self.id);
        if tree.kind(node) != Some(&kind) {
            tree.node_mut(node)
                .map_err(tree_error)?
                .set_kind(kind)
                .map_err(tree_error)?;
        }
        tree.node_mut(node)
            .map_err(tree_error)?
            .set_material_parameters((self.byte_size != 0).then_some(&self.bytes[..self.byte_size]))
            .map_err(tree_error)?;
        tree.set_material_paint_lease(node, Some(self.lease))
            .map_err(tree_error)?;
        Ok(())
    }
}

pub(super) fn clear(
    tree: &mut UiTree,
    node: NodeId,
    defaults: &NodeKind,
) -> Result<(), BundleError> {
    if matches!(tree.kind(node), Some(NodeKind::Custom { .. }))
        && !matches!(defaults, NodeKind::Custom { .. })
    {
        let mut target = tree.node_mut(node).map_err(tree_error)?;
        target.set_material_parameters(None).map_err(tree_error)?;
        target.set_kind(defaults.clone()).map_err(tree_error)?;
        tree.set_material_paint_lease(node, None)
            .map_err(tree_error)?;
    }
    Ok(())
}
