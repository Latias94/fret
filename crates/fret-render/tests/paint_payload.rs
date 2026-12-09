use std::mem::{align_of, offset_of, size_of};

use fret_render::{
    BgImageRomTemplate, DrawCmd, DrawList, GpuBgImagePayload, GpuGradientPayload,
    GradientRomTemplate, PaintInkRef, PaintPayloadBuffer, PaintTemplateId, PaintThemeContextId,
    Rect, clamp_nine_slice_insets, premultiply_linear_rgba,
};

const TEMPLATE: PaintTemplateId = PaintTemplateId(0);
const LIGHT: PaintThemeContextId = PaintThemeContextId(1);
const DARK: PaintThemeContextId = PaintThemeContextId(2);

fn gradient_template() -> GradientRomTemplate {
    GradientRomTemplate {
        kind: 2,
        stop_count: 2,
        flags: 1,
        angle_or_from_rad: -0.5,
        center: [0.25, 0.75],
        stops_ink: [PaintInkRef(7); 8],
        stops_pos: [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    }
}

fn image_template() -> BgImageRomTemplate {
    BgImageRomTemplate {
        asset_id: 42,
        tint: PaintInkRef(9),
        fit: 3,
        repeat: 2,
        sampling: 1,
        flags: 0,
        slice_insets: [3.0, 5.0, 2.0, 4.0],
    }
}

fn white(_: PaintThemeContextId, _: PaintInkRef) -> [f32; 4] {
    [1.0; 4]
}

fn cached_ink(_: PaintThemeContextId, _: PaintInkRef) -> [f32; 4] {
    panic!("cache hit resolved an ink");
}

fn gradients(buffer: &PaintPayloadBuffer) -> &[GpuGradientPayload] {
    bytemuck::cast_slice(buffer.gradient_ssbo_bytes())
}

fn images(buffer: &PaintPayloadBuffer) -> &[GpuBgImagePayload] {
    bytemuck::cast_slice(buffer.bg_image_ssbo_bytes())
}

#[test]
fn payloads_match_storage_buffer_layout() {
    assert_eq!(size_of::<GpuGradientPayload>(), 176);
    assert_eq!(align_of::<GpuGradientPayload>(), 4);
    assert_eq!(offset_of!(GpuGradientPayload, header_packed), 0);
    assert_eq!(offset_of!(GpuGradientPayload, angle_or_from_rad), 4);
    assert_eq!(offset_of!(GpuGradientPayload, center_x), 8);
    assert_eq!(offset_of!(GpuGradientPayload, center_y), 12);
    assert_eq!(offset_of!(GpuGradientPayload, stop_colors), 16);
    assert_eq!(offset_of!(GpuGradientPayload, stop_positions), 144);
    assert_eq!(size_of::<GpuBgImagePayload>(), 48);
    assert_eq!(align_of::<GpuBgImagePayload>(), 4);
    assert_eq!(offset_of!(GpuBgImagePayload, asset_id), 0);
    assert_eq!(offset_of!(GpuBgImagePayload, modes_packed), 4);
    assert_eq!(offset_of!(GpuBgImagePayload, reserved), 8);
    assert_eq!(offset_of!(GpuBgImagePayload, tint_rgba), 16);
    assert_eq!(offset_of!(GpuBgImagePayload, slice_insets), 32);

    let gradient_rows = [GpuGradientPayload::default(); 2];
    let image_rows = [GpuBgImagePayload::default(); 2];
    let gradient_bytes: &[u8] = bytemuck::cast_slice(&gradient_rows);
    let image_bytes: &[u8] = bytemuck::cast_slice(&image_rows);
    assert_eq!(gradient_bytes.len(), 352);
    assert_eq!(image_bytes.len(), 96);
    assert_eq!(gradient_bytes.as_ptr().cast(), gradient_rows.as_ptr());
    assert_eq!(image_bytes.as_ptr().cast(), image_rows.as_ptr());
    assert!(
        gradient_bytes
            .as_ptr()
            .cast::<GpuGradientPayload>()
            .is_aligned()
    );
    assert!(
        image_bytes
            .as_ptr()
            .cast::<GpuBgImagePayload>()
            .is_aligned()
    );
}

#[test]
fn same_template_has_independent_payloads_for_lexical_themes() {
    let mut buffer = PaintPayloadBuffer::new();
    let gradient = gradient_template();
    let image = image_template();
    let resolve = |theme, ink| {
        assert!(matches!(ink, PaintInkRef(7 | 9)));
        match theme {
            LIGHT => [1.0, 0.5, 0.0, 0.5],
            DARK => [0.0, 0.25, 1.0, 0.25],
            _ => panic!("unexpected theme context"),
        }
    };
    let light_gradient = buffer
        .resolve_gradient(TEMPLATE, LIGHT, &gradient, resolve)
        .unwrap();
    let dark_gradient = buffer
        .resolve_gradient(TEMPLATE, DARK, &gradient, resolve)
        .unwrap();
    let light_image = buffer
        .resolve_bg_image(TEMPLATE, LIGHT, &image, resolve)
        .unwrap();
    let dark_image = buffer
        .resolve_bg_image(TEMPLATE, DARK, &image, resolve)
        .unwrap();
    assert_ne!(light_gradient, dark_gradient);
    assert_ne!(light_image, dark_image);
    let light_rgba = [0.5, 0.25, 0.0, 0.5];
    let dark_rgba = [0.0, 0.0625, 0.25, 0.25];
    assert_eq!(
        gradients(&buffer)[light_gradient.0 as usize].stop_colors[0],
        light_rgba
    );
    assert_eq!(
        gradients(&buffer)[dark_gradient.0 as usize].stop_colors[0],
        dark_rgba
    );
    assert_eq!(
        images(&buffer)[light_image.0 as usize].tint_rgba,
        light_rgba
    );
    assert_eq!(images(&buffer)[dark_image.0 as usize].tint_rgba, dark_rgba);
    assert!(buffer.take_dirty());

    buffer.begin_frame();
    buffer.invalidate_theme(DARK);
    assert_eq!(
        buffer.resolve_gradient(TEMPLATE, LIGHT, &gradient, cached_ink),
        Some(light_gradient)
    );
    assert_eq!(
        buffer.resolve_bg_image(TEMPLATE, LIGHT, &image, cached_ink),
        Some(light_image)
    );
    assert!(!buffer.take_dirty());

    let resolve = |theme, _| {
        assert_eq!(theme, DARK);
        [0.25, 2.0, 1.0, 0.5]
    };
    assert_eq!(
        buffer.resolve_gradient(TEMPLATE, DARK, &gradient, resolve),
        Some(dark_gradient)
    );
    assert_eq!(
        buffer.resolve_bg_image(TEMPLATE, DARK, &image, resolve),
        Some(dark_image)
    );
    assert_eq!(gradients(&buffer).len(), 2);
    assert_eq!(images(&buffer).len(), 2);
    assert_eq!(
        gradients(&buffer)[light_gradient.0 as usize].stop_colors[0],
        light_rgba
    );
    assert_eq!(
        images(&buffer)[light_image.0 as usize].tint_rgba,
        light_rgba
    );
    assert_eq!(
        gradients(&buffer)[dark_gradient.0 as usize].stop_colors[0],
        [0.125, 1.0, 0.5, 0.5]
    );
    assert_eq!(
        images(&buffer)[dark_image.0 as usize].tint_rgba,
        [0.125, 1.0, 0.5, 0.5]
    );
    assert!(buffer.take_dirty());
}

#[test]
fn hot_reload_updates_only_the_selected_template_and_payload_kind() {
    let mut buffer = PaintPayloadBuffer::new();
    let mut gradient = gradient_template();
    let mut image = image_template();
    let other_template = PaintTemplateId(1);
    let light = buffer
        .resolve_gradient(TEMPLATE, LIGHT, &gradient, white)
        .unwrap();
    let dark = buffer
        .resolve_gradient(TEMPLATE, DARK, &gradient, white)
        .unwrap();
    let other = buffer
        .resolve_gradient(other_template, LIGHT, &gradient, white)
        .unwrap();
    let background = buffer
        .resolve_bg_image(TEMPLATE, LIGHT, &image, white)
        .unwrap();
    let other_background = buffer
        .resolve_bg_image(other_template, LIGHT, &image, white)
        .unwrap();
    assert!(buffer.take_dirty());

    buffer.invalidate_template_gradient(TEMPLATE);
    gradient.angle_or_from_rad = 0.5;
    assert_eq!(
        buffer.resolve_gradient(TEMPLATE, LIGHT, &gradient, white),
        Some(light)
    );
    assert_eq!(
        buffer.resolve_gradient(TEMPLATE, DARK, &gradient, white),
        Some(dark)
    );
    assert_eq!(
        buffer.resolve_gradient(other_template, LIGHT, &gradient, cached_ink),
        Some(other)
    );
    assert_eq!(
        buffer.resolve_bg_image(TEMPLATE, LIGHT, &image, cached_ink),
        Some(background)
    );
    assert_eq!(gradients(&buffer)[light.0 as usize].angle_or_from_rad, 0.5);
    assert_eq!(gradients(&buffer)[dark.0 as usize].angle_or_from_rad, 0.5);
    assert_eq!(gradients(&buffer)[other.0 as usize].angle_or_from_rad, -0.5);
    assert_eq!(gradients(&buffer).len(), 3);
    assert!(buffer.take_dirty());

    buffer.invalidate_template_bg_image(TEMPLATE);
    image.asset_id = 99;
    assert_eq!(
        buffer.resolve_bg_image(TEMPLATE, LIGHT, &image, white),
        Some(background)
    );
    assert_eq!(
        buffer.resolve_bg_image(other_template, LIGHT, &image, cached_ink),
        Some(other_background)
    );
    assert_eq!(
        buffer.resolve_gradient(TEMPLATE, LIGHT, &gradient, cached_ink),
        Some(light)
    );
    assert_eq!(images(&buffer)[background.0 as usize].asset_id, 99);
    assert_eq!(images(&buffer)[other_background.0 as usize].asset_id, 42);
    assert_eq!(images(&buffer).len(), 2);
    assert!(buffer.take_dirty());
}

#[test]
fn warmed_frames_reuse_dynamic_slots_and_skip_unchanged_uploads() {
    let mut buffer = PaintPayloadBuffer::new();
    let gradient = gradient_template();
    let static_index = buffer
        .resolve_gradient(TEMPLATE, LIGHT, &gradient, white)
        .unwrap();
    let dynamic = GpuGradientPayload {
        angle_or_from_rad: 1.0,
        ..gradients(&buffer)[static_index.0 as usize]
    };
    let dynamic_index = buffer.push_dynamic_gradient(dynamic).unwrap();
    assert_ne!(dynamic_index, static_index);
    assert!(buffer.take_dirty());
    let storage = buffer.gradient_ssbo_bytes().as_ptr();

    for _ in 0..8 {
        buffer.begin_frame();
        assert_eq!(gradients(&buffer).len(), 1);
        assert_eq!(
            buffer.resolve_gradient(TEMPLATE, LIGHT, &gradient, cached_ink),
            Some(static_index)
        );
        assert_eq!(buffer.push_dynamic_gradient(dynamic), Some(dynamic_index));
        assert_eq!(buffer.gradient_ssbo_bytes().as_ptr(), storage);
        assert!(!buffer.take_dirty());
    }

    buffer.begin_frame();
    let changed = GpuGradientPayload {
        angle_or_from_rad: 2.0,
        ..dynamic
    };
    assert_eq!(buffer.push_dynamic_gradient(changed), Some(dynamic_index));
    assert_eq!(gradients(&buffer)[dynamic_index.0 as usize], changed);
    assert!(buffer.take_dirty());
    buffer.begin_frame();
    assert_eq!(gradients(&buffer).len(), 1);
    assert!(buffer.take_dirty());
    assert!(!buffer.take_dirty());
}

#[test]
fn a_static_miss_after_dynamic_emission_keeps_both_indices_valid() {
    let mut buffer = PaintPayloadBuffer::new();
    let dynamic = GpuGradientPayload {
        angle_or_from_rad: 1.0,
        ..GpuGradientPayload::default()
    };
    let dynamic_index = buffer.push_dynamic_gradient(dynamic).unwrap();
    let gradient = gradient_template();
    let static_index = buffer
        .resolve_gradient(TEMPLATE, LIGHT, &gradient, white)
        .unwrap();
    assert_ne!(static_index, dynamic_index);
    assert_eq!(gradients(&buffer)[dynamic_index.0 as usize], dynamic);
    assert_eq!(
        gradients(&buffer)[static_index.0 as usize].angle_or_from_rad,
        -0.5
    );
    assert!(buffer.take_dirty());

    buffer.begin_frame();
    assert_eq!(buffer.push_dynamic_gradient(dynamic), Some(dynamic_index));
    assert_eq!(
        buffer.resolve_gradient(TEMPLATE, LIGHT, &gradient, cached_ink),
        Some(static_index)
    );
    assert!(!buffer.take_dirty());

    buffer.begin_frame();
    let next_static = buffer
        .resolve_gradient(PaintTemplateId(1), LIGHT, &gradient, white)
        .unwrap();
    assert_eq!(next_static, dynamic_index);
    assert_eq!(gradients(&buffer).len(), 2);
    assert!(buffer.take_dirty());
}

#[test]
fn packing_sanitizes_gradient_stops_and_image_tint() {
    let mut buffer = PaintPayloadBuffer::new();
    let gradient = GradientRomTemplate {
        stop_count: 7,
        angle_or_from_rad: f32::NAN,
        center: [f32::INFINITY, -0.25],
        stops_pos: [
            f32::NAN,
            -1.0,
            0.75,
            0.25,
            f32::INFINITY,
            f32::NEG_INFINITY,
            2.0,
            1.0,
        ],
        ..gradient_template()
    };
    let mut calls = 0;
    buffer
        .resolve_gradient(TEMPLATE, LIGHT, &gradient, |_, _| {
            calls += 1;
            [f32::NAN, f32::INFINITY, 2.0, 0.25]
        })
        .unwrap();
    let row = gradients(&buffer)[0];
    assert_eq!(row.header_packed, 0x0001_0702);
    assert_eq!(
        [row.angle_or_from_rad, row.center_x, row.center_y],
        [0.0, 0.0, -0.25]
    );
    assert_eq!(calls, 7);
    assert_eq!(
        row.stop_positions,
        [0.0, 0.0, 0.75, 0.75, 0.75, 0.75, 1.0, 0.0]
    );
    assert_eq!(row.stop_colors[..7], [[0.0, 0.0, 0.5, 0.25]; 7]);
    assert_eq!(row.stop_colors[7], [0.0; 4]);

    let image = BgImageRomTemplate {
        flags: 0x80,
        slice_insets: [f32::INFINITY, -1.0, f32::NAN, 4.0],
        ..image_template()
    };
    buffer
        .resolve_bg_image(TEMPLATE, DARK, &image, |theme, ink| {
            assert_eq!((theme, ink), (DARK, image.tint));
            [f32::NEG_INFINITY, -1.0, 2.0, 3.0]
        })
        .unwrap();
    let row = images(&buffer)[0];
    assert_eq!(row.asset_id, 42);
    assert_eq!(row.modes_packed, 0x8001_0203);
    assert_eq!(row.reserved, [0; 2]);
    assert_eq!(row.tint_rgba, [0.0, 0.0, 2.0, 1.0]);
    assert_eq!(row.slice_insets, [0.0, 0.0, 0.0, 4.0]);
}

#[test]
fn invalid_stop_counts_leave_the_slot_available_for_a_valid_template() {
    let mut buffer = PaintPayloadBuffer::new();
    let mut gradient = gradient_template();
    for count in [0, 1, 9, u8::MAX] {
        gradient.stop_count = count;
        assert_eq!(
            buffer.resolve_gradient(TEMPLATE, LIGHT, &gradient, cached_ink),
            None
        );
    }
    assert!(gradients(&buffer).is_empty());
    assert!(!buffer.take_dirty());
    assert!(
        buffer
            .resolve_gradient(TEMPLATE, LIGHT, &gradient_template(), white)
            .is_some()
    );
}

#[test]
fn premultiplication_preserves_finite_hdr_and_sanitizes_alpha() {
    assert_eq!(
        premultiply_linear_rgba([f32::MAX, 8.0, 1.0, 0.5]),
        [f32::MAX * 0.5, 4.0, 0.5, 0.5]
    );
    for alpha in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, -0.0] {
        assert_eq!(
            premultiply_linear_rgba([1.0, 2.0, 3.0, alpha]).map(f32::to_bits),
            [0; 4]
        );
    }
}

#[test]
fn nine_slice_clamps_each_axis_proportionally_and_handles_invalid_extents() {
    assert_eq!(
        clamp_nine_slice_insets([6.0, 2.0, 2.0, 4.0], 10.0, 4.0),
        [3.0, 1.0, 2.0, 4.0]
    );
    assert_eq!(
        clamp_nine_slice_insets([6.0, 2.0, 2.0, 4.0], 3.0, 0.0),
        [0.0, 0.0, 1.0, 2.0]
    );
    assert_eq!(
        clamp_nine_slice_insets([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -2.0], 0.0, 0.0),
        [0.0; 4]
    );
    assert_eq!(
        clamp_nine_slice_insets([1.0; 4], f32::INFINITY, -1.0),
        [0.0; 4]
    );
    assert_eq!(
        clamp_nine_slice_insets([1.0; 4], f32::NAN, f32::NEG_INFINITY),
        [0.0; 4]
    );
    assert_eq!(
        clamp_nine_slice_insets([f32::MAX, f32::MAX, 0.0, 0.0], 0.0, 8.0),
        [4.0, 4.0, 0.0, 0.0]
    );
}

#[test]
fn cloned_and_recycled_draw_lists_keep_their_payloads_and_track_ink_changes() {
    let mut list = DrawList::new();
    let emit = |list: &mut DrawList, revision, color| {
        let bounds = Rect::new(0.0, 0.0, 24.0, 8.0);
        let payloads = list.paint_payloads_mut();
        let gradient = payloads
            .resolve_gradient_at_revision(
                TEMPLATE,
                LIGHT,
                &gradient_template(),
                revision,
                |_, _| color,
            )
            .unwrap();
        let background = payloads
            .resolve_bg_image(TEMPLATE, LIGHT, &image_template(), white)
            .unwrap();
        list.push_gradient_quad(
            bounds,
            gradient,
            Default::default(),
            1.0,
            Default::default(),
        );
        assert!(list.push_bg_image(bounds, background, Default::default(), 1.0, false));
        list.paint_payloads().unwrap().cache_key()
    };
    let key = emit(&mut list, 0, [1.0; 4]);
    let fingerprint = list.fingerprint();
    let clone = list.clone();
    assert_eq!(clone.fingerprint(), fingerprint);
    assert_ne!(clone.paint_payloads().unwrap().cache_key().id, key.id);
    let [
        DrawCmd::SdfQuad {
            paint: Some(quad), ..
        },
        DrawCmd::Sprite {
            paint: Some(image), ..
        },
    ] = *clone.commands()
    else {
        panic!("expected two indexed commands")
    };
    assert!(clone.quad_gradient(quad).is_some());
    assert!(clone.texture_bg_image(image).is_some());

    list.clear();
    assert!(list.paint_payloads().is_none());
    assert_eq!(emit(&mut list, 1, [1.0; 4]), key);
    assert_eq!(list.fingerprint(), fingerprint);

    list.clear();
    let changed = emit(&mut list, 2, [0.5, 0.0, 1.0, 1.0]);
    assert_ne!(changed.revisions[0], key.revisions[0]);
    assert_eq!(changed.revisions[1], key.revisions[1]);
    assert_ne!(list.fingerprint(), fingerprint);
}
