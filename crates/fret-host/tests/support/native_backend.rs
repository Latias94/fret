use fret_core::{NodeKind, NodeStyle};

use super::*;

fn primary() -> HostedSurface {
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    HostedSurface::new(tree, Default::default(), Default::default(), root)
}

#[test]
#[cfg(feature = "backend-wgpu")]
fn explicit_cpu_starts_without_a_gpu_instance() {
    assert_eq!(HostConfig::default().backend, HostBackend::Wgpu);
    let config = HostConfig {
        backend: HostBackend::Cpu,
        ..HostConfig::default()
    };
    let mut host = HostSession::new(config, primary());
    host.ensure_gpu(None).unwrap();
    assert!(host.rendering.instance.is_none());
    assert!(host.rendering.gpu.is_none());
    assert!(host.lost_gpu().is_none());

    #[cfg(not(feature = "backend-cpu"))]
    {
        struct App;
        impl HostApp for App {}
        assert!(matches!(host.run(App), Err(HostError::CpuBackendDisabled)));
    }
}

#[test]
#[cfg(feature = "backend-wgpu")]
fn hardware_preference_applies_to_owned_gpu_in_auto_mode() {
    let config = HostConfig {
        backend: HostBackend::Auto,
        ..HostConfig::default()
    };
    let owned = HostSession::with_instance(
        config.clone(),
        primary(),
        FontPolicy::BundledOnly,
        GpuOwnership::Owned(Default::default()),
    );
    assert_eq!(owned.prefers_hardware_gpu(), cfg!(feature = "backend-cpu"));

    let shared = HostSession::with_instance(
        config,
        primary(),
        FontPolicy::BundledOnly,
        GpuOwnership::External {
            requirements: Default::default(),
            startup: None,
        },
    );
    assert!(!shared.prefers_hardware_gpu());
}

#[cfg(not(feature = "backend-wgpu"))]
#[test]
fn explicit_gpu_without_the_feature_fails_before_starting_the_event_loop() {
    struct App;
    impl HostApp for App {}

    let config = HostConfig {
        backend: HostBackend::Wgpu,
        ..HostConfig::default()
    };
    assert!(matches!(
        HostSession::new(config, primary()).run(App),
        Err(HostError::GpuBackendDisabled)
    ));
    #[cfg(feature = "backend-cpu")]
    assert_eq!(HostConfig::default().backend, HostBackend::Cpu);
}
