#[test]
fn retained_runtime_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<fret_data::DataStore>();
    assert_send_sync::<fret_data::patch::MountedBlueprint>();
    assert_send_sync::<fret_data::frame::SurfaceFrame<'_>>();
}
