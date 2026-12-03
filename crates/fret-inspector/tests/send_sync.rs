use fret_inspector::InspectorController;

#[test]
fn retained_runtime_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<InspectorController>();
}
