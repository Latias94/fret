//! Browser input and accessibility state shared by Canvas2D and WebGPU hosts.
//!
//! The browser calls the adapter synchronously from DOM event handlers. Geometry is in CSS
//! pixels. The host feeds projection changes to its DOM and drives presentation separately.

mod aria;
mod clipboard;
#[cfg(all(
    target_arch = "wasm32",
    any(feature = "backend-cpu", feature = "backend-wgpu")
))]
mod dom;
mod ime;
#[cfg(all(
    target_arch = "wasm32",
    any(feature = "backend-cpu", feature = "backend-wgpu")
))]
mod presenter;

pub use aria::{AriaId, AriaNode, AriaProjection, AriaProjector};
pub use clipboard::{ClipboardEventData, dispatch_activated_clipboard, native_clipboard};
#[cfg(all(
    target_arch = "wasm32",
    any(feature = "backend-cpu", feature = "backend-wgpu")
))]
pub use dom::BrowserDom;
pub use ime::{
    BrowserInputPhase, BrowserKeyDown, BrowserTextEdit, BrowserTextResult, ImeProxy,
    ImeProxySnapshot, SurroundingText,
};
#[cfg(all(
    target_arch = "wasm32",
    any(feature = "backend-cpu", feature = "backend-wgpu")
))]
pub use presenter::{BrowserPresentError, BrowserPresenter};

use fret_core::{KeyCode, KeyStroke, input::ShortcutPlatform};
use fret_render::Rect;

/// CSS coordinates for the canvas content and `visualViewport` within the layout viewport.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct BrowserCoordinates {
    /// Canvas content origin in layout-viewport CSS pixels.
    pub canvas_origin: [f32; 2],
    /// Visual viewport origin in layout-viewport CSS pixels.
    pub visual_viewport_offset: [f32; 2],
}

impl BrowserCoordinates {
    /// Places a logical Fret rectangle relative to the visual viewport.
    pub fn css_rect(self, rect: Rect) -> Rect {
        rect.translated(std::array::from_fn(|axis| {
            self.canvas_origin[axis] - self.visual_viewport_offset[axis]
        }))
    }
}

/// Per-canvas input state. Feed Tab and assistive entry here before reconciling projections.
#[derive(Debug, Default)]
pub struct BrowserInput {
    /// Composition and text input state for this canvas.
    pub ime: ImeProxy,
    /// Assistive projection state for this canvas.
    pub aria: AriaProjector,
}

impl BrowserInput {
    /// Activates accessibility on a non-composing Tab press and routes the key through the IME.
    pub fn key_down(
        &mut self,
        stroke: KeyStroke,
        repeat: bool,
        dom_composing: bool,
        monotonic_ns: u64,
        shortcuts: ShortcutPlatform,
    ) -> BrowserKeyDown {
        if stroke.key == KeyCode::Tab && !dom_composing {
            self.aria.activate();
        }
        self.ime
            .key_down(stroke, repeat, dom_composing, monotonic_ns, shortcuts)
    }
}
