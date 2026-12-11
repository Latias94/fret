use std::time::Duration;

use fret_base::UiSurfaceRuntime;
use fret_core::SurfaceMapping;
use fret_data::{
    BlueprintError, SurfaceEnvironment,
    frame::{SurfaceFrameInput, SurfaceFrameResult},
};
use fret_render::Rect;

/// Reflows a retained workbench for a keyboard animation or orientation update.
///
/// Pass the full surface mapping and the keyboard overlap in logical pixels in `environment`.
/// The environment describes the full surface. Layout and input use the unobscured content
/// rectangle, which keeps the scroll viewport above the keyboard. Use the same tree, mounts,
/// and editor across samples. The layout path reveals the focused editor without changing focus
/// or terminating its IME session.
pub fn mobile_frame(
    mut runtime: UiSurfaceRuntime<'_>,
    mut input: SurfaceFrameInput,
    mapping: SurfaceMapping,
    mut environment: SurfaceEnvironment,
    flush: impl FnOnce(&mut UiSurfaceRuntime<'_>) -> Result<(), BlueprintError>,
) -> Result<SurfaceFrameResult, BlueprintError> {
    let root_font_size = environment.viewport.root_font_size;
    environment.viewport = mapping.into();
    environment.viewport.root_font_size = root_font_size;
    environment.dpi = mapping.dpi();
    environment.scale = mapping.scale();
    input = input.with_mapping(unobscured_mapping(mapping, environment.keyboard_inset()));
    input.viewport.root_font_size = root_font_size;
    if let Some(clock) = input.clock() {
        runtime = runtime.with_clock(clock);
    }
    runtime.frame.tree.admit_anim_frame_requests(input.root);
    input.catch_up_motion(runtime.frame.tree);
    runtime.advance(Duration::try_from_secs_f32(input.delta_seconds).unwrap_or_default());
    // Publish the full environment in this split frame. Staging basic frame metrics would
    // replace the keyboard and pointer metrics with their defaults during the flush.
    runtime
        .frame
        .store
        .set_surface_environment(runtime.frame.tree, input.root, environment);
    flush(&mut runtime)?;
    Ok(runtime.finish_with_context(
        input,
        (),
        |(), input, tree, text| {
            input.layout(tree, text);
            tree.reveal_focused_text_input(input.root, text);
        },
        |()| None,
    ))
}

fn unobscured_mapping(mapping: SurfaceMapping, keyboard_inset: f32) -> SurfaceMapping {
    if keyboard_inset == 0.0 {
        return mapping;
    }
    let scale = mapping.scale();
    let (width, height) = mapping.render_surface().logical_size();
    let attachment = [width * scale, height * scale];
    let content = mapping.physical_content_rect();
    let [left, right, top, bottom] = mapping.logical_safe_insets().map(|inset| inset * scale);
    SurfaceMapping::new(
        attachment,
        Rect::new(
            content.x,
            content.y,
            content.width,
            content.height - keyboard_inset * scale,
        ),
        mapping.dpi(),
        scale,
        [
            content.x + left,
            attachment[0] - content.x - content.width + right,
            content.y + top,
            attachment[1] - content.y - content.height + bottom,
        ],
    )
}

#[test]
fn keyboard_occlusion_preserves_attachment_and_invertible_letterboxed_coordinates() {
    let full = SurfaceMapping::new(
        [800.0, 600.0],
        Rect::new(60.0, 20.0, 640.0, 560.0),
        2.0,
        2.0,
        [80.0, 0.0, 30.0, 34.0],
    );
    let usable = unobscured_mapping(full, 120.0);
    assert_eq!(usable.render_surface(), full.render_surface());
    assert_eq!(usable.logical_size(), [320.0, 160.0]);
    assert_eq!(usable.logical_safe_insets(), [10.0, 0.0, 5.0, 0.0]);
    assert_eq!(
        usable.hit_point(full.physical_point([10.0, 159.0])),
        Some([10.0, 159.0])
    );
    assert_eq!(usable.hit_point(full.physical_point([10.0, 160.0])), None);
}
