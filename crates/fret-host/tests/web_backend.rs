#![cfg(all(target_arch = "wasm32", feature = "backend-cpu"))]

use fret_host::{BrowserPresenter, HostBackend};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

// Called by support/web_backend.cjs through the generated Node bindings.
#[wasm_bindgen]
pub async fn start_browser_presenter(
    canvas: HtmlCanvasElement,
    backend: &str,
) -> Result<bool, JsValue> {
    let backend = match backend {
        "auto" => HostBackend::Auto,
        "cpu" => HostBackend::Cpu,
        "wgpu" => HostBackend::Wgpu,
        _ => panic!("invalid test backend"),
    };
    let presenter = BrowserPresenter::new(canvas, backend)
        .await
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
    Ok(matches!(presenter, BrowserPresenter::Wgpu { .. }))
}
