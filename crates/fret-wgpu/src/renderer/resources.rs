//! Device-shared bind group layouts and external texture registrations.

use std::{
    any::Any,
    borrow::Cow,
    num::NonZeroU64,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use fret_render::{
    AlphaMode, ColorTransfer,
    capacity::{CapacityWindow, trim_target},
};

use super::{
    RenderError, UiPassState,
    clip::GpuClip,
    instances::{MaterialInstance, ScrollGroup, UploadCache},
    uniforms::{Globals, binding_size},
};

pub(super) fn frame_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let entry = |binding, ty, size, has_dynamic_offset| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset,
            min_binding_size: NonZeroU64::new(size as u64),
        },
        count: None,
    };
    let storage = wgpu::BufferBindingType::Storage { read_only: true };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Fret frame layout"),
        entries: &[
            entry(
                0,
                wgpu::BufferBindingType::Uniform,
                size_of::<Globals>(),
                true,
            ),
            entry(1, storage, size_of::<MaterialInstance>(), false),
            entry(2, storage, size_of::<GpuClip>(), false),
        ],
    })
}

#[derive(Debug)]
pub(super) struct FrameBuffers {
    pub instances: wgpu::Buffer,
    pub clips: wgpu::Buffer,
    pub uploads: UploadCache,
    pub scroll_groups: Vec<ScrollGroup>,
    window: CapacityWindow<2>,
    usage: [usize; 2],
    trim_peak: Option<[usize; 2]>,
    retained: CapacityWindow<13>,
}

impl FrameBuffers {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            instances: storage_buffer(
                device,
                size_of::<MaterialInstance>() as u64,
                "Fret instances",
            ),
            clips: storage_buffer(device, size_of::<GpuClip>() as u64, "Fret clips"),
            uploads: UploadCache::default(),
            scroll_groups: Vec::new(),
            window: CapacityWindow::default(),
            usage: [0; 2],
            trim_peak: None,
            retained: CapacityWindow::default(),
        }
    }

    pub fn observe_reuse(&mut self) {
        if let Some(peak) = self.window.observe(self.usage) {
            self.trim_peak = Some(peak);
        }
    }

    pub fn grow(
        &mut self,
        device: &wgpu::Device,
        instance_bytes: u64,
        clip_bytes: u64,
        limit: u64,
    ) -> [bool; 2] {
        self.usage = [instance_bytes as usize, clip_bytes as usize];
        self.observe_reuse();
        // Reclaim storage when publishing new data. A prepare-signature hit can keep
        // its existing buffers and bind groups without recollecting or uploading.
        let trim_peak = self.trim_peak.take();
        let mut resized = [false; 2];
        for (index, (buffer, bytes, minimum, label)) in [
            (
                &mut self.instances,
                instance_bytes,
                size_of::<MaterialInstance>(),
                "Fret instances",
            ),
            (
                &mut self.clips,
                clip_bytes,
                size_of::<GpuClip>(),
                "Fret clips",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let current = buffer.size();
            let capacity = if bytes > current {
                bytes.next_power_of_two().min(limit)
            } else if let Some(target) = trim_peak.and_then(|peak| {
                trim_target(
                    current as usize,
                    peak[index].max(bytes as usize).max(minimum),
                )
            }) {
                (target.next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT as usize) as u64).min(current)
            } else {
                current
            };
            if capacity != current {
                *buffer = storage_buffer(device, capacity, label);
                resized[index] = true;
            }
        }
        resized
    }

    pub fn bind_group(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fret frame binding"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: globals,
                        offset: 0,
                        size: Some(binding_size()),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.instances.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.clips.as_entire_binding(),
                },
            ],
        })
    }
}

impl UiPassState {
    pub(super) fn observe_retained_capacity(&mut self, device: &wgpu::Device) {
        let geometry = &mut self.geometry;
        macro_rules! observe {
            ($($column:expr),+ $(,)?) => {
                if let Some(peak) = self.frame_buffers.retained.observe([$($column.len()),+]) {
                    let mut peak = peak.into_iter();
                    $(if let Some(target) = trim_target($column.capacity(), peak.next().unwrap()) {
                        $column.shrink_to(target);
                    })+
                }
            };
        }
        observe!(
            self.resources,
            geometry.clips,
            geometry.clip_records,
            geometry.polygon_planes,
            geometry.transform_stack,
            geometry.transforms,
            geometry.transform_ids,
            geometry.backdrops,
            geometry.render_slots,
            geometry.gpu_clips,
            self.revisions.textures,
            self.revisions.materials,
            self.frame_buffers.scroll_groups,
        );
        self.frame_buffers.uploads.observe();
        self.uniforms
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .observe_prepare(device);
    }
}

pub(super) fn storage_buffer(device: &wgpu::Device, size: u64, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod retained_capacity_tests {
    use super::*;
    use crate::{PassTargetKey, WgpuUiRenderer};
    use fret_core::{
        NodeKind, NodeStyle, UiTree,
        paint::{PaintCache, extract_draw_list},
        text::TextLayoutCache,
    };
    use fret_render::{Color, DrawList, Rect, UiSurface};

    #[test]
    fn repeated_subtree_mounts_reuse_small_pass_storage_after_a_large_frame() {
        let (adapter, device, queue) = super::super::noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let target = PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
        renderer
            .pipelines
            .insert(target, renderer.shaders.pipelines(&device, target));
        let mut pass = renderer.create_pass_state();
        let surface = UiSurface::Offscreen {
            width: 128.0,
            height: 128.0,
            scale_factor: 1.0,
        };
        let mut list = DrawList::new();
        for index in 0..1024 {
            list.push_quad(
                Rect::new(
                    (index % 32) as f32 * 4.0,
                    (index / 32) as f32 * 4.0,
                    4.0,
                    4.0,
                ),
                Color::WHITE,
                Default::default(),
                1.0,
                Default::default(),
            );
        }
        let large = renderer
            .prepare(&mut pass, &queue, &list, target, surface)
            .unwrap();
        let oversized = pass.frame_buffers.instances.size();
        assert!(oversized >= large.instance_upload_bytes - size_of::<GpuClip>() as u64);
        let mut tree = UiTree::new();
        let mut text = TextLayoutCache::new();
        let mut paint = PaintCache::new();
        let mut first_small = None;
        let mut trimmed = None;
        for cycle in 0..100 {
            let root = tree.spawn(
                NodeKind::Box,
                NodeStyle::default().with(|style| style.background = Color::WHITE),
            );
            let _ = tree
                .node_mut(root)
                .unwrap()
                .set_bounds(Rect::new(0.0, 0.0, 8.0, 8.0));
            extract_draw_list(&tree, root, &mut text, &mut paint, 1.0, &mut list);
            let updated = renderer
                .prepare(&mut pass, &queue, &list, target, surface)
                .unwrap();
            assert_eq!(updated.draw_calls, 1);
            let small = *first_small.get_or_insert(updated.instance_upload_bytes);
            assert_eq!(updated.instance_upload_bytes, small);
            for _ in 0..6 {
                assert_eq!(
                    renderer
                        .prepare(&mut pass, &queue, &list, target, surface)
                        .unwrap()
                        .instance_upload_bytes,
                    0
                );
            }
            let capacity = pass.frame_buffers.instances.size();
            if cycle >= 86 {
                assert!(capacity < oversized / 32);
                assert_eq!(capacity, *trimmed.get_or_insert(capacity));
            }
            assert!(tree.remove_subtree(root));
            text.prune_removed(&tree);
            queue.submit([]);
        }
        println!(
            "GPU instance buffer: {oversized} B after spike, {} B after 100 mount/drop cycles",
            trimmed.unwrap()
        );
    }
}

pub(super) fn texture_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    sampled_texture_layout(device, wgpu::TextureViewDimension::D2)
}

pub(super) fn sampled_texture_layout(
    device: &wgpu::Device,
    dimension: wgpu::TextureViewDimension,
) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Fret texture layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: dimension,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

pub(crate) fn texture_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Fret texture binding"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

/// Addressing and filtering for a registered 2D texture view.
/// Defaults to clamp-to-edge and nearest filtering. `ClampToBorder` requires the
/// corresponding optional wgpu device feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureSamplerDesc {
    /// Addressing outside the view along the U axis.
    pub address_mode_u: wgpu::AddressMode,
    /// Addressing outside the view along the V axis.
    pub address_mode_v: wgpu::AddressMode,
    /// Texel filter for magnification.
    pub mag_filter: wgpu::FilterMode,
    /// Texel filter for minification.
    pub min_filter: wgpu::FilterMode,
    /// Filter for sampling between mip levels.
    pub mipmap_filter: wgpu::MipmapFilterMode,
    /// Values above one require linear minification, magnification, and mip filtering.
    /// Requests are clamped to `1..=16` and fall back to one when unsupported.
    pub anisotropy_clamp: u16,
}

impl Default for TextureSamplerDesc {
    fn default() -> Self {
        Self {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Self::LINEAR
        }
    }
}

impl TextureSamplerDesc {
    /// Clamp-to-edge with bilinear sampling and nearest mip selection.
    pub const LINEAR: Self = Self {
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        anisotropy_clamp: 1,
    };

    pub(super) fn normalized(mut self, anisotropic_filtering: bool) -> Self {
        self.anisotropy_clamp = if anisotropic_filtering
            && self.mag_filter == wgpu::FilterMode::Linear
            && self.min_filter == wgpu::FilterMode::Linear
            && self.mipmap_filter == wgpu::MipmapFilterMode::Linear
        {
            self.anisotropy_clamp.clamp(1, 16)
        } else {
            1
        };
        self
    }

    pub(super) fn create(self, device: &wgpu::Device) -> wgpu::Sampler {
        device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Fret texture sampler"),
            address_mode_u: self.address_mode_u,
            address_mode_v: self.address_mode_v,
            mag_filter: self.mag_filter,
            min_filter: self.min_filter,
            mipmap_filter: self.mipmap_filter,
            anisotropy_clamp: self.anisotropy_clamp,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod sampler_tests {
    use super::TextureSamplerDesc;

    #[test]
    fn anisotropy_is_clamped_without_changing_filters() {
        let trilinear = TextureSamplerDesc {
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..TextureSamplerDesc::LINEAR
        };
        for (requested, expected) in [(0, 1), (1, 1), (8, 8), (u16::MAX, 16)] {
            let sampler = TextureSamplerDesc {
                anisotropy_clamp: requested,
                ..trilinear
            };
            assert_eq!(
                sampler.normalized(true),
                TextureSamplerDesc {
                    anisotropy_clamp: expected,
                    ..trilinear
                }
            );
            assert_eq!(sampler.normalized(false), trilinear);
        }
        assert_eq!(TextureSamplerDesc::default().anisotropy_clamp, 1);
        for sampler in [
            TextureSamplerDesc::LINEAR,
            TextureSamplerDesc {
                min_filter: wgpu::FilterMode::Nearest,
                ..trilinear
            },
            TextureSamplerDesc {
                mag_filter: wgpu::FilterMode::Nearest,
                ..trilinear
            },
        ] {
            assert_eq!(
                TextureSamplerDesc {
                    anisotropy_clamp: 8,
                    ..sampler
                }
                .normalized(true),
                sampler
            );
        }
    }
}

/// A filterable 2D view or a recipe for creating one during texture registration.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExternalTextureDesc {
    source: TextureSource,
    view_format: Option<wgpu::TextureFormat>,
    /// Transfer of RGB values returned by sampling the view.
    pub transfer: ColorTransfer,
    /// Whether the sampled RGB is premultiplied by alpha.
    pub alpha: AlphaMode,
    /// Addressing and filtering for the sampled view.
    pub sampler: TextureSamplerDesc,
    /// Optional lease on the caller's backing resource, for example a pooled render target.
    pub owner: Option<TextureLease>,
}

#[derive(Debug, Clone)]
enum TextureSource {
    View(wgpu::TextureView),
    Descriptor {
        texture: wgpu::Texture,
        view: wgpu::wgt::TextureViewDescriptor<Option<String>>,
    },
}

/// A thread-safe caller-owned lease retained through GPU completion on all targets.
pub type TextureLease = Arc<dyn Any + Send + Sync>;

impl ExternalTextureDesc {
    /// Wraps a view whose samples are already linear, including hardware-decoded sRGB.
    /// For [`ColorTransfer::Srgb`], use [`Self::from_texture`] or [`Self::from_texture_view`]
    /// so registration can verify the view format. wgpu exposes only the backing format here.
    pub fn new(
        view: wgpu::TextureView,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self {
            source: TextureSource::View(view),
            view_format: None,
            transfer,
            alpha,
            sampler,
            owner: None,
        }
    }

    /// Returns the caller-supplied view, if one was supplied at construction.
    pub fn view(&self) -> Option<&wgpu::TextureView> {
        match &self.source {
            TextureSource::View(view) => Some(view),
            TextureSource::Descriptor { .. } => None,
        }
    }

    /// Returns the backing texture for either source.
    pub fn texture(&self) -> &wgpu::Texture {
        match &self.source {
            TextureSource::View(view) => view.texture(),
            TextureSource::Descriptor { texture, .. } => texture,
        }
    }

    /// Attaches a lease on the caller's backing resource.
    pub fn with_owner(mut self, owner: TextureLease) -> Self {
        self.owner = Some(owner);
        self
    }

    /// Edits the sampling options or owner before registration.
    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    /// Retains the texture and creates its default sampling view during registration.
    pub fn from_texture(
        texture: wgpu::Texture,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self::described(texture, &Default::default(), transfer, alpha, sampler)
    }

    /// Copies the descriptor for view creation inside the registration's error scopes.
    /// Reinterpretations must be listed in the backing texture's `view_formats`.
    pub fn from_texture_view(
        texture: &wgpu::Texture,
        view: &wgpu::TextureViewDescriptor<'_>,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self::described(texture.clone(), view, transfer, alpha, sampler)
    }

    fn described(
        texture: wgpu::Texture,
        view: &wgpu::TextureViewDescriptor<'_>,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        let view_format = view
            .format
            .or_else(|| texture.format().aspect_specific_format(view.aspect));
        Self {
            source: TextureSource::Descriptor {
                texture,
                view: view.map_label(|label| label.map(str::to_owned)),
            },
            view_format,
            transfer,
            alpha,
            sampler,
            owner: None,
        }
    }

    #[cfg(feature = "vello")]
    pub(crate) fn from_default_view(
        view: wgpu::TextureView,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self {
            view_format: Some(view.texture().format()),
            ..Self::new(view, transfer, alpha, sampler)
        }
    }

    pub(super) fn resolve_view(&self) -> Cow<'_, wgpu::TextureView> {
        match &self.source {
            TextureSource::View(view) => Cow::Borrowed(view),
            TextureSource::Descriptor { texture, view } => {
                Cow::Owned(texture.create_view(&view.map_label(Option::as_deref)))
            }
        }
    }

    pub(super) fn view_format(&self) -> Option<wgpu::TextureFormat> {
        self.view_format
    }

    pub(super) fn sample_flags(&self) -> u32 {
        u32::from(self.alpha == AlphaMode::Premultiplied)
            | (u32::from(self.transfer == ColorTransfer::Srgb) << 1)
    }
}

#[derive(Debug, Clone)]
pub(super) struct TextureBinding {
    pub group: wgpu::BindGroup,
    pub owner: Option<TextureLease>,
}

#[derive(Debug)]
pub(super) struct TextureSlot {
    pub geometry_revision: u64,
    pub flags: u32,
    content_revision: AtomicU64,
    binding: SlotBinding,
}

type PublishedBinding = Arc<Mutex<TextureBinding>>;

#[derive(Debug)]
enum SlotBinding {
    Published(PublishedBinding),
    Candidate(Mutex<CandidateBinding>),
}

#[derive(Debug)]
pub(super) enum CandidateBinding {
    Pending(TextureBinding),
    // After commit, passes prepared before and during a same-mode swap share this binding.
    Published(PublishedBinding),
    Invalidated,
}

impl TextureSlot {
    pub(super) fn new(geometry_revision: u64, flags: u32, binding: TextureBinding) -> Self {
        Self {
            geometry_revision,
            flags,
            content_revision: AtomicU64::new(0),
            binding: SlotBinding::Published(Arc::new(Mutex::new(binding))),
        }
    }

    pub(super) fn staged(geometry_revision: u64, flags: u32, binding: TextureBinding) -> Self {
        Self {
            geometry_revision,
            flags,
            content_revision: AtomicU64::new(0),
            binding: SlotBinding::Candidate(Mutex::new(CandidateBinding::Pending(binding))),
        }
    }

    pub(super) fn mark_updated(&self) {
        self.content_revision.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn content_revision(&self) -> u64 {
        self.content_revision.load(Ordering::Relaxed)
    }

    fn published_binding(&self) -> Option<PublishedBinding> {
        match &self.binding {
            SlotBinding::Published(binding) => Some(Arc::clone(binding)),
            SlotBinding::Candidate(candidate) => {
                match &*candidate.lock().unwrap_or_else(PoisonError::into_inner) {
                    CandidateBinding::Published(binding) => Some(Arc::clone(binding)),
                    CandidateBinding::Pending(_) | CandidateBinding::Invalidated => None,
                }
            }
        }
    }

    pub(super) fn replace_binding(&self, binding: TextureBinding) {
        let published = self.published_binding().expect("committed texture binding");
        drop(replace_texture_binding(&published, binding));
    }

    pub(super) fn publish(&self, original: Option<&Self>) -> Option<TextureBinding> {
        let SlotBinding::Candidate(candidate) = &self.binding else {
            return None;
        };
        let mut candidate = candidate.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*candidate, CandidateBinding::Pending(_)) {
            return None;
        }
        let CandidateBinding::Pending(binding) =
            std::mem::replace(&mut *candidate, CandidateBinding::Invalidated)
        else {
            unreachable!("pending candidate checked above");
        };
        if let Some(shared) = original
            .filter(|slot| slot.geometry_revision == self.geometry_revision)
            .and_then(Self::published_binding)
        {
            let old = replace_texture_binding(&shared, binding);
            *candidate = CandidateBinding::Published(shared);
            drop(candidate);
            Some(old)
        } else {
            *candidate = CandidateBinding::Published(Arc::new(Mutex::new(binding)));
            None
        }
    }

    pub(super) fn invalidate(&self) -> Option<CandidateBinding> {
        if let SlotBinding::Candidate(candidate) = &self.binding {
            let old = std::mem::replace(
                &mut *candidate.lock().unwrap_or_else(PoisonError::into_inner),
                CandidateBinding::Invalidated,
            );
            Some(old)
        } else {
            None
        }
    }

    pub(super) fn is_invalidated(&self) -> bool {
        let SlotBinding::Candidate(candidate) = &self.binding else {
            return false;
        };
        matches!(
            *candidate.lock().unwrap_or_else(PoisonError::into_inner),
            CandidateBinding::Invalidated
        )
    }

    pub(super) fn current_binding(&self) -> Result<TextureBinding, RenderError> {
        let read = |binding: &PublishedBinding| {
            binding
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        };
        match &self.binding {
            SlotBinding::Published(binding) => Ok(read(binding)),
            SlotBinding::Candidate(candidate) => {
                match &*candidate.lock().unwrap_or_else(PoisonError::into_inner) {
                    CandidateBinding::Pending(binding) => Ok(binding.clone()),
                    CandidateBinding::Published(binding) => Ok(read(binding)),
                    CandidateBinding::Invalidated => Err(RenderError::InvalidatedTextureCandidate),
                }
            }
        }
    }
}

fn replace_texture_binding(
    published: &Mutex<TextureBinding>,
    binding: TextureBinding,
) -> TextureBinding {
    std::mem::replace(
        &mut *published.lock().unwrap_or_else(PoisonError::into_inner),
        binding,
    )
}
