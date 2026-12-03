use fret_base::{BaseRuntime, NodePool, UiSurfaceRuntime, VirtualAxis};

#[test]
fn retained_runtime_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<BaseRuntime>();
    assert_send_sync::<UiSurfaceRuntime<'_>>();
    assert_send_sync::<VirtualAxis>();
    assert_send_sync::<NodePool<usize>>();
}
