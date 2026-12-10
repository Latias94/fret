#[test]
fn retained_runtime_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<fret_core::UiTree>();
    assert_send_sync::<fret_core::RemovalCursor>();
    assert_send_sync::<fret_core::text::TextLayoutCache>();
}
