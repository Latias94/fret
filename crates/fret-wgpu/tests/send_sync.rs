#[cfg(not(target_arch = "wasm32"))]
#[test]
fn retained_runtime_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<fret_wgpu::WgpuUiRenderer>();
    assert_send_sync::<fret_wgpu::UiPassState>();
}
