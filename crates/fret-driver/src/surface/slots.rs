//! Host-side bindings for native GPU draws at retained render slots.

use std::{cell::Cell, collections::HashMap, fmt};

use fret_render::{DrawCmd, DrawList, DrawListCacheKey, Rect};
use fret_wgpu::{PassTargetKey, RenderSlotCall};

use crate::SurfaceId;

/// Stable 32-bit FNV-1a of the name's UTF-8 bytes.
/// Use this number for the retained slot's `id` and the same name when binding.
pub const fn render_slot_id(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut hash = 0x811c_9dc5_u32;
    let mut index = 0;
    while index < bytes.len() {
        hash = (hash ^ bytes[index] as u32).wrapping_mul(0x0100_0193);
        index += 1;
    }
    hash
}

/// Geometry and renderer resources supplied when recording one slot.
#[derive(Debug, Clone, Copy)]
pub struct RenderSlotContext<'a> {
    pub surface: SurfaceId,
    pub id: u32,
    /// Local logical bounds from the draw command.
    pub bounds: Rect,
    /// Physical `[x, y, width, height]` already set on the pass, coarse for shaped clips.
    pub scissor_px: [u32; 4],
    /// Paper-white multiplier applied by the host to the UI on this target.
    pub hdr_white_scale: f32,
    /// Attachment formats and sample count for pipeline creation.
    pub target: PassTargetKey,
    /// This invocation draws into the depthless backdrop capture, not the main pass.
    pub backdrop_prefix: bool,
    /// The current device, including after device recovery.
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
}

type SlotCallback = dyn for<'pass> FnMut(RenderSlotContext<'_>, &mut wgpu::RenderPass<'pass>);

/// Window placement for content presented by a host compositor plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompositorLayerPlacement {
    pub surface: SurfaceId,
    pub id: u32,
    /// Original slot bounds in draw-list coordinates.
    pub bounds: Rect,
    /// Window-physical `[x, y, width, height]` after coarse clipping.
    pub visible_bounds_px: [u32; 4],
}

#[derive(Debug, Default)]
pub struct CompositorFrame {
    pub placements: Vec<CompositorLayerPlacement>,
    live: bool,
}

impl CompositorFrame {
    pub fn publish(&mut self, deliver: impl FnOnce(&[CompositorLayerPlacement])) {
        let has_placements = !self.placements.is_empty();
        if self.live || has_placements {
            deliver(&self.placements);
        }
        self.live = has_placements;
    }
}

enum SlotBinding {
    SamePass {
        callback: Box<SlotCallback>,
        backdrop_replay: bool,
    },
    CompositorPlane,
}

/// Host bindings for retained slots. Each binding selects a presentation path.
#[derive(Default)]
pub struct RenderSlots {
    bindings: HashMap<u32, SlotBinding>,
    active: Cell<Option<(DrawListCacheKey, bool)>>,
}

impl fmt::Debug for RenderSlots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderSlots")
            .field("bindings", &self.bindings.len())
            .finish()
    }
}

impl RenderSlots {
    /// Binds a callback and returns the numeric ID for the retained slot.
    /// Named and explicit numeric IDs share the same namespace. Binding the same ID
    /// again replaces its callback, including when two names hash to the same ID.
    pub fn bind(
        &mut self,
        name: &str,
        callback: impl for<'pass> FnMut(RenderSlotContext<'_>, &mut wgpu::RenderPass<'pass>) + 'static,
    ) -> u32 {
        let id = render_slot_id(name);
        self.bind_id(id, callback);
        id
    }

    /// Binds a callback to an existing numeric `DrawCmd::RenderSlot` ID.
    /// Set a compatible pipeline and draw state inside the callback. This binding
    /// is invoked only in the main pass.
    pub fn bind_id(
        &mut self,
        id: u32,
        callback: impl for<'pass> FnMut(RenderSlotContext<'_>, &mut wgpu::RenderPass<'pass>) + 'static,
    ) {
        self.insert_same_pass(id, Box::new(callback), false);
    }

    /// Opts a slot into backdrop replay. The callback must be safe to invoke again
    /// with a depthless, single-sample target and the capture's attachment format.
    pub fn bind_replayable_same_pass(
        &mut self,
        id: u32,
        callback: impl for<'pass> FnMut(RenderSlotContext<'_>, &mut wgpu::RenderPass<'pass>) + 'static,
    ) {
        self.insert_same_pass(id, Box::new(callback), true);
    }

    fn insert_same_pass(&mut self, id: u32, callback: Box<SlotCallback>, backdrop_replay: bool) {
        self.bindings.insert(
            id,
            SlotBinding::SamePass {
                callback,
                backdrop_replay,
            },
        );
        self.active.set(None);
    }

    /// Routes this slot's geometry to the host compositor for presentation
    /// by an application-owned native compositor plane.
    pub fn bind_compositor_plane(&mut self, id: u32) {
        self.bindings.insert(id, SlotBinding::CompositorPlane);
        self.active.set(None);
    }

    /// Removes the binding for an ID, returning whether it was bound.
    pub fn unbind(&mut self, id: u32) -> bool {
        let removed = self.bindings.remove(&id).is_some();
        if removed {
            self.active.set(None);
        }
        removed
    }

    /// Whether this retained draw list contains a bound slot with positive bounds.
    /// This is a scheduling hint. The backend resolves transforms and clipping at record time.
    pub fn has_active(&self, list: &DrawList) -> bool {
        if self.bindings.is_empty() {
            return false;
        }
        let key = list.cache_key();
        if let Some((cached, active)) = self.active.get()
            && cached == key
        {
            return active;
        }
        let active = list.commands().iter().any(|draw| {
            matches!(draw, DrawCmd::RenderSlot { id, bounds }
                if bounds.width > 0.0 && bounds.height > 0.0 && self.bindings.contains_key(id))
        });
        self.active.set(Some((key, active)));
        active
    }

    /// Adapts backend-resolved geometry to the host's same-pass callback.
    /// Pass the attachment's effective paper-white multiplier (1.0 for SDR).
    pub fn same_pass_callback<'a>(
        &'a mut self,
        mut placement: impl FnMut(u32) -> Option<(SurfaceId, u32)> + 'a,
        _target: PassTargetKey,
        hdr_white_scale: f32,
        (device, queue): (&'a wgpu::Device, &'a wgpu::Queue),
        placements: &'a mut Vec<CompositorLayerPlacement>,
        mut recorded: impl FnMut(SurfaceId) + 'a,
    ) -> impl for<'pass> FnMut(RenderSlotCall, &mut wgpu::RenderPass<'pass>) + 'a {
        move |slot, pass| {
            if let Some((surface, id)) = placement(slot.id)
                && let Some(binding) = self.bindings.get_mut(&id)
            {
                match binding {
                    SlotBinding::SamePass {
                        callback,
                        backdrop_replay,
                    } if !slot.backdrop_prefix || *backdrop_replay => callback(
                        RenderSlotContext {
                            surface,
                            id,
                            bounds: slot.bounds,
                            scissor_px: slot.scissor_px,
                            hdr_white_scale,
                            target: slot.target,
                            backdrop_prefix: slot.backdrop_prefix,
                            device,
                            queue,
                        },
                        pass,
                    ),
                    SlotBinding::CompositorPlane if !slot.backdrop_prefix => {
                        placements.push(CompositorLayerPlacement {
                            surface,
                            id,
                            bounds: slot.bounds,
                            visible_bounds_px: slot.scissor_px,
                        });
                    }
                    SlotBinding::SamePass { .. } | SlotBinding::CompositorPlane => {}
                }
                if !slot.backdrop_prefix {
                    recorded(surface);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_slots_follow_the_current_draw_list_and_bindings() {
        const NAME: &str = "hello";
        const ID: u32 = render_slot_id(NAME);
        assert_eq!(ID, 0x4f9f_2cab);

        let bounds = Rect::new(1.0, 2.0, 3.0, 4.0);
        let mut list = DrawList::new();
        list.push(DrawCmd::RenderSlot { id: ID, bounds });
        let mut other = DrawList::new();
        other.push(DrawCmd::RenderSlot { id: 7, bounds });
        assert_eq!(list.revision(), other.revision());

        let mut slots = RenderSlots::default();
        assert!(!slots.has_active(&list));
        assert_eq!(slots.bind(NAME, |_, _| {}), ID);
        assert!(slots.has_active(&list));
        assert!(!slots.has_active(&other));
        slots.bind_id(7, |_, _| {});
        assert!(slots.has_active(&other));
        assert!(slots.unbind(ID));
        assert!(!slots.unbind(ID));
        assert!(!slots.has_active(&list));

        list.commands_mut()[0] = DrawCmd::RenderSlot { id: 7, bounds };
        assert!(slots.has_active(&list));
        list.commands_mut()[0] = DrawCmd::RenderSlot {
            id: 7,
            bounds: Rect::default(),
        };
        assert!(!slots.has_active(&list));
    }

    #[test]
    fn compositor_frame_replaces_and_clears_window_placements() {
        let mut frame = CompositorFrame::default();
        frame.publish(|_| panic!("no layers have been presented"));
        let layer = CompositorLayerPlacement {
            surface: SurfaceId::ROOT,
            id: 1,
            bounds: Rect::new(1.0, 2.0, 10.0, 12.0),
            visible_bounds_px: [2, 4, 20, 24],
        };
        frame.placements.push(layer);
        frame.publish(|placements| assert_eq!(placements, &[layer]));
        frame.placements.clear();
        frame.publish(|placements| assert!(placements.is_empty()));
        frame.publish(|_| panic!("empty placements were already delivered"));
    }
}
