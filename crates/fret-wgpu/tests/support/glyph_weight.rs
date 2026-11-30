use fret_render::{Color, DrawList, Rect, font_resolver};
use fret_wgpu::{ColorTransfer, GammaParams, UiPassState, WgpuUiRenderer};

use super::{
    SIDE, SURFACE, TARGET, assert_no_upload, at, headless_gpu, positioned_glyph, projection, quad,
    regular_font, render_pixels,
};

const HALF: u32 = SIDE / 2;

fn ink(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 2] {
    [255 - at(pixels, x, y)[0], at(pixels, x + HALF, y)[0]]
}

#[test]
fn srgb_glyphs_preserve_optical_weight_and_crisp_twelve_pixel_stems() {
    let (device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device);
    let mut hardware = renderer.create_pass_state();
    let mut software = renderer.create_pass_state();
    let srgb = TARGET.with_color_format(wgpu::TextureFormat::Rgba8UnormSrgb);
    software.set_target_encoding(ColorTransfer::Srgb);

    let font = ttf_noto_sans::REGULAR;
    let glyphs = [('T', 8.25), ('E', 20.25), ('O', 32.25)]
        .map(|(ch, x)| positioned_glyph(font, ch, 12, x, 24.0));
    let mut list = DrawList::new();
    for (x, paper, foreground) in [
        (0.0, Color::WHITE, Color::BLACK),
        (HALF as f32, Color::BLACK, Color::WHITE),
    ] {
        list.push(quad(Rect::new(x, 0.0, HALF as f32, 32.0), paper));
        list.push_glyph_run_at(&glyphs, foreground, (x, 0.0));
    }

    for (state, target) in [(&mut hardware, srgb), (&mut software, TARGET)] {
        let stats = renderer
            .prepare_with_resolver(
                state,
                &queue,
                &list,
                target,
                SURFACE,
                &font_resolver(|_| Some(regular_font(font))),
            )
            .unwrap();
        assert_eq!(stats.glyph_instances, 6);
    }
    let capture = |renderer: &WgpuUiRenderer, state: &UiPassState, target| {
        render_pixels(
            &device,
            &queue,
            renderer,
            state,
            [projection()],
            (target, None),
        )
    };
    let reference = capture(&renderer, &software, TARGET);
    let baseline = capture(&renderer, &hardware, srgb);
    let (edge_x, edge_y) = (0..32)
        .flat_map(|y| (0..HALF).map(move |x| (x, y)))
        .find(|&(x, y)| (64..192).contains(&ink(&reference, x, y)[0]))
        .expect("12px outlines have partially covered edges");
    for y in 0..32 {
        for x in 0..HALF {
            let [dark, light] = ink(&baseline, x, y);
            let expected = ink(&reference, x, y)[0];
            assert!(
                dark.abs_diff(expected) <= 2 && light.abs_diff(expected) <= 2,
                "pixel ({x}, {y}): dark ink {dark}, light ink {light}, reference {expected}"
            );
        }
    }

    // Sample the horizontal arms of T, clear of its vertical stroke.
    for x in [10, 13] {
        assert_eq!(ink(&baseline, x, 14), [0; 2]);
        assert!(ink(&baseline, x, 15).into_iter().all(|ink| ink >= 250));
        assert!(ink(&baseline, x, 16).into_iter().all(|ink| ink <= 8));
        assert_eq!(ink(&baseline, x, 17), [0; 2]);
    }

    renderer.set_gamma(GammaParams {
        gamma: 1.0,
        contrast: 0.5,
    });
    let contrasted = capture(&renderer, &hardware, srgb);
    let [base_dark, base_light] = ink(&baseline, edge_x, edge_y);
    let [dark, light] = ink(&contrasted, edge_x, edge_y);
    assert!(
        dark > base_dark + 16,
        "contrast strengthens dark text edges"
    );
    assert!(
        light.abs_diff(base_light) <= 1,
        "white edges retain their coverage"
    );

    renderer.set_gamma(GammaParams {
        gamma: 1.8,
        contrast: 0.5,
    });
    let corrected = capture(&renderer, &hardware, srgb);
    let [corrected_dark, corrected_light] = ink(&corrected, edge_x, edge_y);
    assert!(
        corrected_dark > dark && corrected_light > light,
        "gamma adjusts both foregrounds"
    );
    assert_no_upload(
        renderer
            .prepare(&mut hardware, &queue, &list, srgb, SURFACE)
            .unwrap(),
    );
}
