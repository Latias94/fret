use allocation_counter::measure;
use fret_core::{
    ModFrameUsage, NodeKind, NodeStyle, TreeError, UiTree,
    behaviors::{Layer, LayerKind},
    omega::{ModRuntimeState, ModRuntimeUsage},
};

#[test]
fn frame_quarantine_rolls_back_only_breaching_mods_in_registration_order() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let limits = ModFrameUsage {
        resources: ModRuntimeUsage {
            offscreen_layers: 2,
            dynamic_ink_slots: 4,
            dynamic_gradient_slots: 8,
            dynamic_clamp_calc_slots: 16,
            total_anim_tracks: 32,
            ..ModRuntimeUsage::default()
        },
        blur_radius_dp: 128.0,
    };
    let [a, b, c] = std::array::from_fn(|_| tree.register_mod_runtime(limits));
    let [first, second, last] = std::array::from_fn(|_| {
        tree.spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap()
    });
    assert!(tree.mount_mod_runtime(a, first));
    assert!(!tree.mount_mod_runtime(b, surface));
    assert!(tree.mount_mod_runtime(b, second));
    assert!(tree.mount_mod_runtime(c, last));

    assert_eq!(
        tree.record_mod_runtime_usage(
            c,
            ModFrameUsage {
                blur_radius_dp: 64.0,
                ..limits
            }
        ),
        Some(ModRuntimeState::Active)
    );
    assert_eq!(
        tree.record_mod_runtime_usage(
            b,
            ModFrameUsage {
                blur_radius_dp: 64.25,
                ..limits
            }
        ),
        Some(ModRuntimeState::Quarantined)
    );
    let burst = ModFrameUsage {
        resources: ModRuntimeUsage {
            dynamic_gradient_slots: 9,
            ..limits.resources
        },
        blur_radius_dp: 0.0,
    };
    assert_eq!(
        tree.record_mod_runtime_usage(a, burst),
        Some(ModRuntimeState::Quarantined)
    );
    assert_eq!(
        tree.record_mod_runtime_usage(a, ModFrameUsage::default()),
        Some(ModRuntimeState::Quarantined)
    );
    assert!(tree.kind(first).is_some());
    assert!(tree.kind(second).is_some());
    tree.begin_omega_frame();
    let [first_warning, blur_warning] = tree.last_mod_frame_diagnostics() else {
        panic!("expected two rollbacks")
    };
    assert_eq!(first_warning.mod_id, a);
    assert_eq!(first_warning.diagnostic.code, "W603");
    assert_eq!(first_warning.diagnostic.usage, burst.resources);
    assert_eq!(blur_warning.mod_id, b);
    assert_eq!(blur_warning.diagnostic.code, "W603");
    let blur = blur_warning.blur.unwrap();
    assert_eq!((blur.radius_dp, blur.limit_dp), (64.25, 64.0));
    assert!(tree.kind(first).is_none());
    assert!(tree.kind(second).is_none());
    assert!(tree.kind(last).is_some());
    assert_eq!(tree.mod_runtime_state(a), Some(ModRuntimeState::RolledBack));
    let allocation = measure(|| {
        for _ in 0..120 {
            tree.begin_omega_frame();
            assert!(tree.last_mod_frame_diagnostics().is_empty());
        }
    });
    assert_eq!(allocation.count_total, 0);
    assert!(tree.rollback_mod_runtime(c));
    assert!(tree.kind(last).is_none());
    assert!(!tree.rollback_mod_runtime(c));
}

#[test]
fn tightening_the_blur_ceiling_can_only_reduce_admission() {
    use fret_core::omega::ModRuntimeLedger;

    let resources = ModRuntimeUsage::default();
    for radius in [0.0, 3.0, 8.0, 40.0, 64.0, 64.001, f32::INFINITY, f32::NAN] {
        let mut admitted = false;
        for limit in [0.0, 3.0, 8.0, 64.0, 100.0] {
            let mut ledger = ModRuntimeLedger::new(resources);
            let state = ledger.record_usage_with_blur(resources, radius, limit);
            let active = state == ModRuntimeState::Active;
            assert!(!admitted || active);
            assert_eq!(active, (0.0..=limit.min(64.0)).contains(&radius));
            admitted = active;
        }
    }
}

#[test]
fn rollback_ownership_uses_lexical_ancestry_across_layers_and_reparenting() {
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let [first, wrapper] = std::array::from_fn(|_| {
        tree.spawn_child(surface, NodeKind::Box, NodeStyle::default())
            .unwrap()
    });
    let overlay = tree
        .spawn_child(first, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let second = tree
        .spawn_child(wrapper, NodeKind::Box, NodeStyle::default())
        .unwrap();
    let [a, b] = std::array::from_fn(|_| tree.register_mod_runtime(ModFrameUsage::default()));

    assert!(tree.mount_mod_runtime(a, first));
    tree.open_layer(surface, Layer::new(overlay, LayerKind::Persistent))
        .unwrap();
    assert_eq!(tree.parent(overlay), Some(first));
    assert!(!tree.mount_mod_runtime(b, overlay));
    assert!(tree.mount_mod_runtime(b, second));
    for (parent, child) in [(overlay, second), (overlay, wrapper), (second, overlay)] {
        assert!(matches!(
            tree.append_child(parent, child),
            Err(TreeError::ModOwnershipConflict)
        ));
    }
    assert_eq!(tree.parent(second), Some(wrapper));
    assert_eq!(tree.parent(wrapper), Some(surface));
    assert_eq!(tree.parent(overlay), Some(first));

    let breach = ModFrameUsage {
        resources: ModRuntimeUsage {
            offscreen_layers: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        tree.record_mod_runtime_usage(a, breach),
        Some(ModRuntimeState::Quarantined)
    );
    let [warning] = tree.check_mod_frame_quotas() else {
        panic!("expected one rollback");
    };
    assert_eq!(warning.mod_id, a);
    assert_eq!(warning.diagnostic.code, "W603");
    assert!(tree.kind(first).is_none());
    assert!(tree.kind(overlay).is_none());
    assert!(tree.kind(second).is_some());
    assert_eq!(tree.mod_runtime_state(b), Some(ModRuntimeState::Active));
}
