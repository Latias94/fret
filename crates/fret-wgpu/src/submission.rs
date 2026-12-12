//! Validation for caller-owned command-buffer submissions.

/// Submits one encoder and awaits any wgpu errors before acknowledging the work.
/// On error, abort the associated staging, prepass, and readback candidates.
/// For commands recorded under an earlier error scope, check that scope as well.
/// This checks submission acceptance, without waiting for GPU execution.
pub async fn submit_checked(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: wgpu::CommandEncoder,
) -> Result<wgpu::SubmissionIndex, wgpu::Error> {
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let index = queue.submit([encoder.finish()]);
    let validation = validation.pop();
    let memory = memory.pop();
    let internal = internal.pop();
    if let Some(error) = memory.await.or(validation.await).or(internal.await) {
        Err(error)
    } else {
        Ok(index)
    }
}
