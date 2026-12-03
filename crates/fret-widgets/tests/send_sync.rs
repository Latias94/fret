#[test]
fn retained_runtime_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<fret_widgets::primitives::Widgets>();
    assert_send_sync::<fret_widgets::BuiltInspector>();
    #[cfg(feature = "devtools")]
    assert_send_sync::<fret_widgets::devtools::VisualInspector>();
    assert_send_sync::<fret_widgets::UiSurfaceRuntime<'_>>();
}
