use super::*;

#[test]
fn glyph_shadow_and_stroke_share_the_atlas_batch_and_paint_in_pass_order() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let font = font_test_data::AHEM;
    let glyph = positioned_glyph(font, 'A', 28, 24.0, 55.0);
    let mut list = DrawList::new();
    let source = list.append_glyphs_at(&[glyph], [0.0; 2]);
    list.push_glyph_shadow_pass(source, BLUE, [40.0, 9.5]);
    list.push_glyph_pass(source, GREEN, [0.0; 2], 6.0);
    list.push_glyph_pass(source, RED, [0.0; 2], 0.0);
    assert_eq!(list.glyphs(), &[glyph]);

    let prepare = |renderer: &mut WgpuUiRenderer, state: &mut UiPassState| {
        renderer
            .prepare_with_resolver(
                state,
                &queue,
                &list,
                TARGET,
                SURFACE,
                &font_resolver(|_| Some(regular_font(font))),
            )
            .unwrap()
    };
    let frame = prepare(&mut renderer, &mut state);
    assert_eq!(frame.glyph_instances, 3);
    assert_eq!(
        frame.atlas_rasterizations, 2,
        "the shadow and fill share a mask"
    );
    assert_eq!(frame.draw_calls, 1);
    assert_eq!(renderer.glyph_atlas_page_count(), 1);
    assert_no_upload(prepare(&mut renderer, &mut state));

    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(
        at(&pixels, 36, 44),
        [255, 0, 0, 255],
        "fill covers the interior"
    );
    assert_eq!(
        at(&pixels, 22, 44),
        [0, 255, 0, 255],
        "stroke extends past the fill"
    );
    assert_eq!(at(&pixels, 76, 53), [0, 0, 255, 255], "offset shadow");
    assert_eq!(at(&pixels, 19, 44), [0; 4]);
}

#[test]
fn color_emoji_shadow_pass_renders_tinted_silhouette_instead_of_full_color_copy() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let emoji = font_test_data::CBDT;
    let glyph = positioned_glyph(emoji, '😀', 32, 16.0, 48.0);
    let mut list = DrawList::new();
    let source = list.append_glyphs_at(&[glyph], [0.0; 2]);
    list.push_glyph_shadow_pass(source, BLUE, [44.0, 0.0]);
    list.push_glyph_pass(source, Color::WHITE, [0.0; 2], 0.0);

    renderer
        .prepare_with_resolver(
            &mut state,
            &queue,
            &list,
            TARGET,
            SURFACE,
            &font_resolver(|_| Some(regular_font(emoji))),
        )
        .unwrap();
    let pixels = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    let mut colored_emoji_pixels = 0usize;
    let mut tinted_shadow_pixels = 0usize;
    for y in 0..SIDE {
        for x in 0..SIDE {
            let [r, g, b, a] = at(&pixels, x, y);
            if a < 128 {
                continue;
            }
            if x < 54 && r > 120 && g > 100 && b < 100 {
                colored_emoji_pixels += 1;
            }
            if x >= 56 {
                assert_eq!(
                    r, 0,
                    "shadow silhouette must not leak emoji red at ({x}, {y})"
                );
                assert_eq!(
                    g, 0,
                    "shadow silhouette must not leak emoji green at ({x}, {y})"
                );
                if b > 128 {
                    tinted_shadow_pixels += 1;
                }
            }
        }
    }
    assert!(colored_emoji_pixels > 20, "expected visible color emoji");
    assert!(
        tinted_shadow_pixels > 20,
        "expected tinted blue shadow silhouette"
    );
}
