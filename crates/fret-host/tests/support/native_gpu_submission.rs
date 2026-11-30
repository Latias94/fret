use std::sync::Arc;

use super::{DeviceErrorState, HostError, gpu_error, validate_submission};

#[test]
fn a_lost_device_does_not_wait_for_validation_or_present() {
    let errors = Arc::new(DeviceErrorState::default());
    errors.report_loss(wgpu::DeviceLostReason::Unknown, "lost before waiting");
    assert!(!validate_submission(&errors, || panic!("must not wait on a lost device")).unwrap());
}

#[test]
fn loss_during_validation_defers_presentation_to_recovery() {
    let errors = Arc::new(DeviceErrorState::default());
    assert!(
        !validate_submission(&errors, || {
            errors.report_loss(wgpu::DeviceLostReason::Unknown, "lost while waiting");
            Some(gpu_error("rejected submission from the lost device"))
        })
        .unwrap()
    );
}

#[test]
fn a_live_devices_validation_error_still_fails_the_frame() {
    let errors = DeviceErrorState::default();
    assert!(matches!(
        validate_submission(&errors, || Some(gpu_error("invalid command"))),
        Err(HostError::Gpu(error)) if error == "invalid command"
    ));
    assert!(validate_submission(&errors, || None).unwrap());
}
