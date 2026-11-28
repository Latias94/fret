use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use fret_core::{
    ActiveInputDevice, ChangeSource, NavDirection, NodeId, NodeKind, PseudoState, UiAction,
};
use fret_render::{MaterialId, UiSurface};
use fret_wgpu::FrameStats;

use super::gpu::{Gpu, adapter};
use super::hud::{self, ATLAS, BLUEPRINT, Hud, Pad, SHADER};
use super::{Live, Paths, Result};

const SIZE: wgpu::Extent3d = wgpu::Extent3d {
    width: 768,
    height: 512,
    depth_or_array_layers: 1,
};
const SURFACE: UiSurface = UiSurface::Offscreen {
    width: SIZE.width as f32,
    height: SIZE.height as f32,
    scale_factor: 1.0,
};
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const RELOAD_BUDGET: Duration = Duration::from_millis(16);

pub(super) fn input_only(paths: &Paths) -> Result<()> {
    let (mut source, mut resources) = paths.watch(|| {})?;
    let mut hud = Hud::new(
        hud::blueprint(&mut source)?,
        hud::fonts(&mut resources)?,
        MaterialId::default(),
        hud::atlas(&mut resources)?.0,
    )?;
    navigate(&mut hud, Instant::now())?;
    println!("Gamepad navigation passed for all four HUD actions without a window or GPU.");
    Ok(())
}

fn navigate(hud: &mut Hud, now: Instant) -> Result<NodeId> {
    hud.extract(SURFACE, now)?;
    let device = ActiveInputDevice::Gamepad;
    for (direction, key, action_name) in [
        (NavDirection::Down, "shield", "hud.shield"),
        (NavDirection::Right, "pulse", "hud.pulse"),
        (NavDirection::Down, "scan", "hud.scan"),
        (NavDirection::Left, "repair", "hud.repair"),
    ] {
        hud.input(Pad::Move(direction), device, now)?;
        let focused = hud.tree.focused().ok_or("gamepad navigation lost focus")?;
        if hud.tree.key(focused) != Some(key)
            || !hud
                .tree
                .pseudo_state(focused)
                .contains(PseudoState::FOCUS_VISIBLE)
        {
            return Err(format!("gamepad failed to make `{key}` focus-visible").into());
        }
        match hud.input(Pad::Confirm, device, now)? {
            Some(UiAction::Trigger {
                source,
                action,
                source_kind: ChangeSource::Gamepad,
            }) if source == focused
                && hud.store.action_interner().resolve(action) == Some(action_name) => {}
            action => {
                return Err(format!(
                    "gamepad confirm expected `{action_name}`, received {action:?}"
                )
                .into());
            }
        }
    }
    hud.input(Pad::Move(NavDirection::Up), device, now)?;
    let shield = hud.node("shield").ok_or("no shield skill")?;
    if hud.tree.focused() != Some(shield) {
        return Err("gamepad up failed to return focus to shield".into());
    }
    Ok(shield)
}

pub(super) fn run(repository: &Paths) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let paths = Paths {
        source: scratch.path().join("source"),
        resources: scratch.path().join("resources"),
    };
    fs::create_dir(&paths.source)?;
    fs::create_dir(&paths.resources)?;
    for source in [BLUEPRINT, SHADER] {
        fs::copy(repository.source.join(source), paths.source.join(source))?;
    }
    for resource in [ATLAS, "hud_atlas.png"] {
        fs::copy(
            repository.resources.join(resource),
            paths.resources.join(resource),
        )?;
    }

    let instance = wgpu::Instance::default();
    let adapter = adapter(&instance, None)?;
    let gpu = Gpu::new(&adapter, FORMAT)?;
    println!(
        "HUD offscreen adapter {} ({:?})",
        adapter.get_info().name,
        adapter.get_info().backend
    );
    let (send, wake) = mpsc::channel();
    let mut live = Live::new(gpu, &paths, move || {
        let _ = send.send(());
    })?;
    let now = Instant::now();
    let focus = navigate(&mut live.hud, now)?;
    let now = now + Duration::from_millis(1500);
    let output = Offscreen::new(&live.gpu.device);
    let stats = output.draw(&mut live, now)?;
    if stats.custom_materials != 1 || stats.sprite_instances != 1 || stats.glyph_instances == 0 {
        return Err(
            format!("missing HUD material, nine-slice sprite, or text in {stats:?}").into(),
        );
    }
    let before = output.pixels(&live.gpu)?;

    let blueprint_file = paths.source.join(BLUEPRINT);
    let shader_file = paths.source.join(SHADER);
    let blueprint = fs::read_to_string(&blueprint_file)?;
    let shader = fs::read_to_string(&shader_file)?;
    let edited_blueprint = blueprint.replace("Field operations", "Field operations LIVE");
    let edited_shader = shader.replace("0.08, 0.90, 0.62", "0.90, 0.18, 0.64");
    if edited_blueprint == blueprint || edited_shader == shader {
        return Err("headless acceptance needs the examples' original title and glow color".into());
    }

    let (_, rejected) = edit(
        &mut live,
        &wake,
        &blueprint_file,
        b"template \"DifferentHud\" {}\n",
    )?;
    reject(rejected, "blueprint missing PlayerHud")?;
    output.draw(&mut live, now)?;
    if output.pixels(&live.gpu)? != before {
        return Err("invalid blueprint changed the live frame".into());
    }

    let mut max = [Duration::ZERO; 2];
    let mut apply = |live: &mut Live, file: &Path, bytes: &[u8]| -> Result<()> {
        let (start, applied) = edit(live, &wake, file, bytes)?;
        let processing = applied?;
        let committed = start.elapsed();
        output.draw(live, now)?;
        let submitted = start.elapsed();
        max[0] = max[0].max(committed);
        max[1] = max[1].max(submitted);
        println!(
            "{} save to commit {:.2} ms, save to GPU submit {:.2} ms, processing {:.2} ms",
            file.file_name().unwrap_or_default().to_string_lossy(),
            committed.as_secs_f64() * 1000.0,
            submitted.as_secs_f64() * 1000.0,
            processing.as_secs_f64() * 1000.0,
        );
        Ok(())
    };
    apply(&mut live, &blueprint_file, edited_blueprint.as_bytes())?;
    let updated = output.pixels(&live.gpu)?;
    let title = live.hud.node("title").ok_or("no title after reload")?;
    if updated == before
        || !matches!(live.hud.tree.kind(title), Some(NodeKind::Text(text)) if text == "Field operations LIVE")
    {
        return Err("valid blueprint reload did not update the retained title and frame".into());
    }

    let (_, rejected) = edit(&mut live, &wake, &shader_file, b"fn invalid_shader(")?;
    reject(rejected, "invalid WGSL")?;
    let (_, rejected) = edit(&mut live, &wake, &blueprint_file, blueprint.as_bytes())?;
    reject(rejected, "valid blueprint while a shader edit is invalid")?;
    let replacement = Offscreen::new(&live.gpu.device);
    replacement.draw(&mut live, now)?;
    if replacement.pixels(&live.gpu)? != updated {
        return Err("invalid WGSL or its pending blueprint edit changed the live frame".into());
    }

    apply(&mut live, &shader_file, edited_shader.as_bytes())?;
    if !matches!(live.hud.tree.kind(title), Some(NodeKind::Text(text)) if text == "Field operations")
    {
        return Err("fixed shader did not commit the pending blueprint in place".into());
    }
    let changed_shader_frame = output.pixels(&live.gpu)?;
    if changed_shader_frame == before {
        return Err("updated shader did not change the rendered cooldown ring".into());
    }

    for (index, color) in ["0.32, 0.50, 0.98", "0.96, 0.45, 0.10", "0.54, 0.90, 0.20"]
        .into_iter()
        .enumerate()
    {
        let title = format!("Field operations {}", index + 1);
        let blueprint_variant = blueprint.replace("Field operations", &title);
        let shader_variant = shader.replace("0.08, 0.90, 0.62", color);
        apply(&mut live, &blueprint_file, blueprint_variant.as_bytes())?;
        apply(&mut live, &shader_file, shader_variant.as_bytes())?;
    }
    let status = live
        .hud
        .store
        .find_path("hud.status")
        .and_then(|id| live.hud.store.get(id));
    if live.hud.tree.focused() != Some(focus)
        || live.hud.node("shield") != Some(focus)
        || status.and_then(fret_data::UiValue::as_str) != Some("Repair engaged")
    {
        return Err("reload lost the focused node or active HUD status".into());
    }
    println!(
        "Native reload max {:.2} ms to commit and {:.2} ms to GPU submit (16 ms budget).",
        max[0].as_secs_f64() * 1000.0,
        max[1].as_secs_f64() * 1000.0,
    );
    println!(
        "HUD gamepad navigation, live title and shader edits, and invalid-edit pixel rollback passed."
    );
    if max[1] >= RELOAD_BUDGET {
        return Err(format!(
            "native reload exceeded the 16 ms budget ({:.2} ms to GPU submit)",
            max[1].as_secs_f64() * 1000.0
        )
        .into());
    }
    Ok(())
}

fn edit(
    live: &mut Live,
    wake: &Receiver<()>,
    file: &Path,
    bytes: &[u8],
) -> Result<(Instant, Result<Duration>)> {
    let start = Instant::now();
    let mut temp = tempfile::NamedTempFile::new_in(file.parent().ok_or("missing edit directory")?)?;
    temp.write_all(bytes)?;
    temp.persist(file)?;
    let deadline = start + Duration::from_secs(5);
    loop {
        match live.reload() {
            Ok(Some(elapsed)) => return Ok((start, Ok(elapsed))),
            Err(error) => return Ok((start, Err(error))),
            Ok(None) => wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))?,
        }
    }
}

fn reject(result: Result<Duration>, label: &str) -> Result<()> {
    match result {
        Ok(_) => Err(format!("HUD accepted {label}").into()),
        Err(error) => {
            println!("HUD rejected {label} ({error})");
            Ok(())
        }
    }
}

struct Offscreen {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl Offscreen {
    fn new(device: &wgpu::Device) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("HUD acceptance target"),
            size: SIZE,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        Self { texture, view }
    }

    fn draw(&self, live: &mut Live, now: Instant) -> Result<FrameStats> {
        live.gpu.draw(&mut live.hud, &self.view, SURFACE, now)
    }

    fn pixels(&self, gpu: &Gpu) -> Result<Vec<u8>> {
        let row = SIZE.width * 4;
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("HUD acceptance readback"),
            size: u64::from(row * SIZE.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            SIZE,
        );
        let submission = gpu.queue.submit([encoder.finish()]);
        let (send, recv) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = send.send(result);
        });
        gpu.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(Duration::from_secs(5)),
        })?;
        recv.recv_timeout(Duration::from_secs(5))??;
        Ok(buffer.get_mapped_range(..)?.to_vec())
    }
}
