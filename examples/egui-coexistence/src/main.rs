mod replay;

use anyhow::{Context as _, Result};
use fret_core::{
    FocusMode, NodeId, NodeKind, NodeStyle, UiTree,
    layout::{EdgeInsets, LayoutPass, Length, RootSizing, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{Color, ColorTransfer, DrawList, UiSurface};
use fret_wgpu::{PassTargetKey, UiRenderPass, WgpuUiRenderer};
use pollster::FutureExt;

const SIZE: [u32; 2] = [512, 128];
const LOGICAL: [f32; 2] = [SIZE[0] as f32, SIZE[1] as f32];
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn hud() -> Result<(UiTree, NodeId, NodeId)> {
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(224.0);
            style.padding = EdgeInsets::all(Length::Px(12.0));
            style.background = Color::from_srgb8(24, 51, 68, 255);
        }),
    );
    let field = tree.spawn_child(
        root,
        NodeKind::Text("".into()),
        NodeStyle::default().with(|style| {
            style.focus_mode = FocusMode::All;
            style.flex_grow = 1.0;
            style.height = Length::Px(28.0);
            style.padding = EdgeInsets::all(Length::Px(4.0));
            style.background = Color::from_srgb8(16, 30, 41, 255);
            style.text_color = Color::WHITE;
        }),
    )?;
    tree.set_text_input(field, Some(Default::default()));
    Ok((tree, root, field))
}

fn layout(tree: &mut UiTree, root: NodeId, fonts: &mut TextLayoutCache) {
    tree.layout(
        LayoutPass::new(ViewportMetrics::new(LOGICAL))
            .for_root(root, RootSizing::Pane)
            .with_text(fonts, 1.0),
    );
}

fn main() -> Result<()> {
    let adapter = wgpu::Instance::default()
        .request_adapter(&Default::default())
        .block_on()
        .context("A headless wgpu graphics adapter is required")?;
    let (device, queue) = adapter.request_device(&Default::default()).block_on()?;
    let mut fret = WgpuUiRenderer::new(&device, &adapter)?;
    let mut inspector =
        egui_wgpu::Renderer::new(&device, FORMAT, egui_wgpu::RendererOptions::PREDICTABLE);
    let (mut tree, root, field) = hud()?;
    let mut fonts = TextLayoutCache::with_bundled_fonts();
    layout(&mut tree, root, &mut fonts);
    let egui = egui::Context::default();
    let mut output = replay::run(&mut tree, root, field, &egui);
    for (id, deltas) in output.textures_delta.set.drain() {
        for delta in deltas {
            inspector.update_texture(&device, &queue, id, &delta);
        }
    }
    let retired_textures = std::mem::take(&mut output.textures_delta.free);
    layout(&mut tree, root, &mut fonts);
    let mut list = DrawList::new();
    extract_draw_list(
        &tree,
        root,
        &mut fonts,
        &mut PaintCache::default(),
        1.0,
        &mut list,
    );

    let mut state = fret.create_pass_state();
    state.set_target_encoding(ColorTransfer::Srgb);
    let surface = UiSurface::Offscreen {
        width: LOGICAL[0],
        height: LOGICAL[1],
        scale_factor: 1.0,
    };
    let stats = fret.prepare_with_resolver(
        &mut state,
        &queue,
        &list,
        PassTargetKey::new(FORMAT),
        surface,
        &fonts,
    )?;

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Shared UI target"),
        size: wgpu::Extent3d {
            width: SIZE[0],
            height: SIZE[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    let screen = egui_wgpu::ScreenDescriptor {
        size_in_pixels: SIZE,
        pixels_per_point: output.pixels_per_point,
    };
    let jobs = egui.tessellate(output.shapes, screen.pixels_per_point);
    anyhow::ensure!(
        stats.draw_calls > 0 && !jobs.is_empty(),
        "Both UIs must draw"
    );
    let prep = inspector.update_buffers(&device, &queue, &mut encoder, &jobs, &screen);
    {
        let mut pass = encoder
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        fret.render_screen(&state, &mut UiRenderPass::new(&mut pass, SIZE))?;
        inspector.render(&mut pass, &jobs, &screen);
    }
    queue.submit(prep.into_iter().chain([encoder.finish()]));
    device.poll(wgpu::PollType::wait_indefinitely())?;
    for id in retired_textures {
        inspector.free_texture(&id);
    }
    println!("Input replay passed and Fret + egui submitted one render pass.");
    Ok(())
}
