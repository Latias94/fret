#![cfg(not(target_arch = "wasm32"))]

#[path = "../examples/phantom_hud/art.rs"]
mod art;
#[cfg(target_os = "macos")]
#[path = "../examples/phantom_hud/gpu.rs"]
mod gpu;
#[path = "../examples/phantom_hud/hud.rs"]
mod hud;
#[cfg(target_os = "macos")]
#[path = "../examples/phantom_hud/mesh.rs"]
mod mesh;

use std::time::{Duration, Instant};

use fret_a11y::{Accessibility, GraftTarget};
use fret_core::{
    InputEvent, KeyCode, KeyStroke, NodeId, PointerButton, PointerId, PseudoState, SeatId,
    input::{GamepadAxis, HapticKind, PointerPhase},
};
use fret_render::{
    AxisStretchMode, BlendMode, ColorMatrix, DrawCmd, GlyphRunSource, PositionedGlyph, UiSurface,
};
use hud::{Hud, SIZE, SLOT};

const SURFACE: UiSurface = UiSurface::Offscreen {
    width: SIZE[0] as f32,
    height: SIZE[1] as f32,
    scale_factor: 1.0,
};

fn step(hud: &mut Hud, ms: u64) {
    hud.advance(SURFACE, Duration::from_millis(ms)).unwrap();
}

fn hold_frames(hud: &mut Hud, mut ms: u64) {
    // The hold controller counts at most 50 ms of input time per frame.
    while ms > 0 {
        let frame = ms.min(50);
        step(hud, frame);
        ms -= frame;
    }
}

fn key(hud: &mut Hud, key: KeyCode, pressed: bool) {
    let stroke = KeyStroke::logical(key, Default::default());
    let event = if pressed {
        InputEvent::KeyDown {
            stroke,
            repeat: false,
        }
    } else {
        InputEvent::KeyUp { stroke }
    };
    hud.dispatch(event).unwrap();
}

fn center(hud: &Hud, id: NodeId) -> [f32; 2] {
    let rect = hud.tree.local_bounds(id).unwrap();
    hud.tree
        .world_homography(id)
        .unwrap()
        .point([rect.width * 0.5, rect.height * 0.5])
        .unwrap()
}

fn pointer(hud: &mut Hud, point: [f32; 2], phase: PointerPhase) -> fret_core::InputResponse {
    hud.dispatch(phase.at(PointerId::Mouse, point)).unwrap()
}

fn click(hud: &mut Hud, name: &str) {
    let id = hud.node(name).unwrap();
    let position = center(hud, id);
    let hit = pointer(hud, position, PointerPhase::Down(PointerButton::Primary));
    assert_eq!(hit.target, Some(id), "{name}");
    assert!(hit.consumed);
    pointer(hud, position, PointerPhase::Up(PointerButton::Primary));
}

fn axis(hud: &mut Hud, axis: GamepadAxis, value: f32) {
    hud.dispatch(InputEvent::GamepadAxis {
        seat: SeatId::PRIMARY,
        axis,
        value,
    })
    .unwrap();
}

fn text<'a>(hud: &'a Hud, name: &str) -> &'a str {
    let id = hud.node(name).unwrap();
    hud.tree
        .text_content(id)
        .unwrap_or_else(|| panic!("expected text: {name}"))
        .as_str()
}

fn dialogue_glyphs(hud: &Hud) -> &[PositionedGlyph] {
    let (start, count) = hud
        .list
        .commands()
        .iter()
        .find_map(|draw| match draw {
            DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start, count },
                offset,
                ..
            } if *offset == [0.0, 2.0] => Some((*start, *count)),
            _ => None,
        })
        .unwrap();
    &hud.list.glyphs()[start as usize..(start + count) as usize]
}

fn gamepad_focus(hud: &mut Hud) {
    let strike = hud.node("strike").unwrap();
    assert!(hud.tree.set_focus_in(hud.root(), strike));
    axis(hud, GamepadAxis::LeftStickX, 0.82);
    step(hud, 16);
    assert_eq!(hud.tree.focused(), hud.node("relay"));
    axis(hud, GamepadAxis::LeftStickX, 0.0);
    axis(hud, GamepadAxis::LeftStickY, 0.82);
    step(hud, 16);
    axis(hud, GamepadAxis::LeftStickY, 0.0);
    let pause = hud.node("pause").unwrap();
    assert_eq!(hud.tree.focused(), Some(pause));
    assert!(
        hud.tree
            .pseudo_state(pause)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    assert!(text(hud, "input-prompt").starts_with("LS MOVE"));
    assert!(text(hud, "charge-prompt").starts_with("HOLD  A"));
}

fn check_filter(hud: &Hud, expected: ColorMatrix) {
    assert!(
        hud.list.commands().iter().any(|draw| match draw {
            DrawCmd::PushLayer {
                color_matrix: Some(id),
                ..
            } => hud.list.color_matrix(*id) == Some(&expected),
            _ => false,
        }),
        "expected color matrix {expected:?}"
    );
}

#[test]
fn deterministic_smoke() {
    let mut hud = Hud::new().unwrap();
    assert_eq!(hud.sprites[0].id, art::CREST);
    assert_eq!(hud.tree.key(hud.arena), Some("arena"));
    step(&mut hud, 0);
    let draws = hud.list.commands();
    let slot = draws
        .iter()
        .position(|draw| matches!(draw, DrawCmd::RenderSlot { id: SLOT, .. }))
        .unwrap();
    assert!(
        draws[..slot]
            .iter()
            .any(|draw| matches!(draw, DrawCmd::SdfQuad { .. }))
    );
    assert!(
        draws[slot..].iter().any(
            |draw| matches!(draw, DrawCmd::GlyphRun { stroke_width, .. } if *stroke_width > 0.0)
        )
    );
    assert!(
        hud.tree
            .sprite_radial_fill(hud.node("cooldown").unwrap())
            .unwrap()
            .amount
            > 0.7
    );

    let strike = hud.node("strike").unwrap();
    let center = center(&hud, strike);
    let bounds = hud.tree.visual_bounds(strike).unwrap();
    assert_eq!(Some(bounds), hud.tree.bounds(strike));
    assert_eq!(hud.tree.hit_test(hud.root(), center), Some(strike));
    for node in hud
        .tree
        .snapshot(fret_core::observe::SnapshotMode::Public)
        .nodes
    {
        if let Some(value) = hud.tree.text_content(node.id)
            && let Some(runs) = hud.text.semantic_runs(&hud.tree, node.id)
        {
            assert!(
                runs.iter()
                    .all(|run| value.as_str().get(run.bytes.clone()).is_some()),
                "text geometry does not match node {:?} key {:?} kind {:?}: {:?}",
                node.id,
                hud.tree.key(node.id),
                hud.tree.kind(node.id),
                runs
            );
        }
    }
    let mut a11y = Accessibility::default();
    a11y.set_active(true);
    let updates = a11y.update(
        &hud.tree,
        hud.root(),
        &mut hud.text,
        GraftTarget {
            tree_id: accesskit::TreeId::ROOT,
            scale: 1.0,
        },
    );
    let strike_id = a11y.published_id(strike).unwrap();
    let [update]: [_; 1] = updates.try_into().expect("one window projection");
    let consumer = accesskit_consumer::Tree::new(update, true);
    let a11y_strike = consumer
        .state()
        .node_by_tree_local_id(strike_id, accesskit::TreeId::ROOT)
        .unwrap();
    assert_eq!(a11y_strike.role(), accesskit::Role::Button);
    let a11y_bounds = a11y_strike.bounding_box().unwrap();
    assert!((a11y_bounds.x0 - f64::from(bounds.x)).abs() < 0.1);
    assert!((a11y_bounds.y1 - f64::from(bounds.y + bounds.height)).abs() < 0.1);
    hud.accessibility_action(
        &a11y,
        accesskit::ActionRequest {
            action: accesskit::Action::Focus,
            target_tree: accesskit::TreeId::ROOT,
            target_node: strike_id,
            data: None,
        },
    )
    .unwrap();
    assert_eq!(hud.tree.focused(), Some(strike));

    click(&mut hud, "strike");
    step(&mut hud, 60);
    assert!(
        hud.tree
            .sprite_radial_fill(hud.node("cooldown").unwrap())
            .unwrap()
            .amount
            < 0.1
    );
    click(&mut hud, "relay");
    step(&mut hud, 580);
    let copy = hud.node("dialogue-copy").unwrap();
    let copy_bounds = hud.tree.bounds(copy).unwrap();
    let moving = dialogue_glyphs(&hud).to_vec();
    assert!(moving.len() > 10 && moving.len() < 30);
    step(&mut hud, 18);
    assert_ne!(
        &dialogue_glyphs(&hud)[..moving.len().min(12)],
        &moving[..moving.len().min(12)]
    );
    hud.set_reduced_motion(true);
    let yaw = hud.yaw;
    step(&mut hud, 0);
    let still = dialogue_glyphs(&hud).to_vec();
    assert!(still.len() > moving.len() * 2);
    assert_eq!(copy_bounds, hud.tree.bounds(copy).unwrap());
    for (animated, stable) in moving.iter().zip(&still) {
        assert_eq!(animated.key, stable.key);
        assert!((animated.x - stable.x).abs() < 0.01);
        assert!((animated.y - stable.y).abs() < 1.0);
    }
    step(&mut hud, 120);
    assert_eq!(still, dialogue_glyphs(&hud));
    assert_eq!(yaw, hud.yaw);
    hud.set_reduced_motion(false);
    step(&mut hud, 0);
    assert_eq!(dialogue_glyphs(&hud).len(), still.len());
    assert!(hud.list.commands().iter().any(|draw| match draw {
        DrawCmd::Sprite {
            texture,
            paint: Some(id),
            ..
        } if *texture == art::FRAME => hud.list.texture_paint(*id).is_some_and(|paint| {
            paint.nine_slice.is_some()
                && paint.nine_slice_style.omit_center
                && paint.nine_slice_style.horizontal_stretch == AxisStretchMode::Tile
                && paint.nine_slice_style.vertical_stretch == AxisStretchMode::Tile
        }),
        _ => false,
    }));

    // Aim northeast with the right stick and commit through the real Base radial control.
    axis(&mut hud, GamepadAxis::RightStickX, 0.03);
    assert!(hud.node("wheel").is_none());
    axis(&mut hud, GamepadAxis::RightStickX, 0.8);
    axis(&mut hud, GamepadAxis::RightStickY, -0.8);
    step(&mut hud, 16);
    let trace = hud.node("trace-skill").unwrap();
    assert!(hud.tree.pseudo_state(trace).contains(PseudoState::SELECTED));
    key(&mut hud, KeyCode::GamepadSouth, true);
    key(&mut hud, KeyCode::GamepadSouth, false);
    step(&mut hud, 16);
    assert_eq!(
        hud.last_skill.as_ref().and_then(fret_core::UiValue::as_str),
        Some("TRACE")
    );
    assert!(hud.node("wheel").is_none());

    // A tap cancels; only a caller-clocked hold reaching 700 ms confirms.
    let trigger = hud.node("ult-trigger").unwrap();
    assert!(hud.tree.set_focus_in(hud.root(), trigger));
    key(&mut hud, KeyCode::GamepadSouth, true);
    hold_frames(&mut hud, 450);
    let progress: f64 = hud
        .tree
        .state_attr(trigger, "data-progress")
        .unwrap()
        .parse()
        .unwrap();
    assert!((progress - 450.0 / 700.0).abs() < 0.001);
    key(&mut hud, KeyCode::GamepadSouth, false);
    step(&mut hud, 450);
    assert_eq!(hud.ultimates, 0);
    key(&mut hud, KeyCode::GamepadSouth, true);
    hold_frames(&mut hud, 699);
    assert_eq!(hud.ultimates, 0);
    step(&mut hud, 1);
    assert_eq!(hud.ultimates, 1);
    key(&mut hud, KeyCode::GamepadSouth, false);
    assert!(hud.node("cutin").is_some());
    step(&mut hud, 16);
    let cutin = hud.node("cutin").unwrap();
    let opacity = hud.tree.style(cutin).unwrap().opacity;
    assert!(
        opacity > 0.0 && opacity < 1.0,
        "entrance opacity was {opacity}"
    );
    assert!(
        hud.list
            .commands()
            .iter()
            .any(|draw| matches!(draw, DrawCmd::BackdropBlur { .. }))
    );
    assert!(hud.list.commands().iter().any(|draw| matches!(
        draw,
        DrawCmd::PushLayer {
            blend_mode: BlendMode::DstIn,
            ..
        }
    )));
    step(&mut hud, 160);
    let title = hud.node("cutin-title").unwrap();
    assert_eq!(hud.tree.visual_bounds(cutin).unwrap().y, 195.0);
    assert_eq!(hud.tree.visual_bounds(title).unwrap().y, 281.0);
    assert_eq!(hud.tree.style(cutin).unwrap().opacity, 1.0);
    let cues: Vec<_> = hud.tree.drain_cues().collect();
    assert!(cues.iter().any(|cue| cue.cue.0 == "phantom/ultimate"
        && cue.haptic == HapticKind::Heavy
        && cue.source_kind == fret_core::ChangeSource::Gamepad
        && cue.seat == SeatId::PRIMARY));
    assert!(hud.tree.pending_actions().is_empty());

    step(&mut hud, 1500);
    let crest = hud.node("crest").unwrap();
    let corner = hud
        .tree
        .world_homography(crest)
        .unwrap()
        .point([1.0, 1.0])
        .unwrap();
    assert_eq!(hud.tree.hit_test(hud.root(), corner), Some(crest));
    let hit = pointer(&mut hud, corner, PointerPhase::Down(PointerButton::Primary));
    assert!(!hit.consumed);
    assert_eq!(hud.arena_presses, 1);
    let yaw = hud.yaw;
    pointer(
        &mut hud,
        [corner[0] + 14.0, corner[1]],
        PointerPhase::Move([14.0, 0.0]),
    );
    assert_ne!(hud.yaw, yaw);
    pointer(&mut hud, corner, PointerPhase::Up(PointerButton::Primary));
    click(&mut hud, "crest");
    step(&mut hud, 0);
    assert!(hud.node("dialogue-copy").is_none());
    assert_eq!(hud.arena_presses, 1);
    assert!(text(&hud, "input-prompt").starts_with("ARROWS"));

    gamepad_focus(&mut hud);
    click(&mut hud, "strike");
    step(&mut hud, 16);
    check_filter(&hud, ColorMatrix::saturate(0.25));
    click(&mut hud, "pause");
    step(&mut hud, 16);
    assert!(hud.node("pause-banner").is_some());
    check_filter(&hud, ColorMatrix::grayscale(1.0));
    click(&mut hud, "pause");
    click(&mut hud, "strike");
    step(&mut hud, 16);
    assert!(hud.node("pause-banner").is_none());
    check_filter(&hud, ColorMatrix::grayscale(1.0));
}

#[test]
fn warmed_frame_has_no_heap_allocations() {
    let mut hud = Hud::new().unwrap();
    for _ in 0..24 {
        step(&mut hud, 1);
    }
    measure_frames(&mut hud, "combat cooldown", 1);
    // Start a fresh cooldown so both animations continue throughout the measured frames.
    click(&mut hud, "strike");
    click(&mut hud, "relay");
    for _ in 0..24 {
        step(&mut hud, 8);
    }
    let before = dialogue_glyphs(&hud).len();
    measure_frames(&mut hud, "dialogue reveal", 8);
    assert!(dialogue_glyphs(&hud).len() > before);
}

fn measure_frames(hud: &mut Hud, label: &str, ms: u64) {
    const FRAMES: u32 = 128;
    let start = Instant::now();
    let memory = allocation_counter::measure(|| {
        for _ in 0..FRAMES {
            step(hud, ms);
            std::hint::black_box(&hud.list);
        }
    });
    let average = start.elapsed() / FRAMES;
    eprintln!(
        "Phantom {label}: {average:?}/frame, {} allocations in {FRAMES} extract/update frames",
        memory.count_total
    );
    assert_eq!(memory.count_total, 0, "{memory:?}");
    let budget = if cfg!(debug_assertions) {
        Duration::from_millis(3)
    } else {
        Duration::from_micros(500)
    };
    assert!(average < budget, "mean {average:?} exceeds {budget:?}");
}

#[test]
fn arena_shader_validates_without_an_adapter() {
    use wgpu::naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let source = include_str!("../examples/phantom_hud/arena.wgsl");
    let shader =
        wgsl::parse_str(source).unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
    Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(&shader)
        .unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn metal_offscreen_capture() -> hud::Result<()> {
    use std::{fs, path::Path, sync::mpsc};

    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        eprintln!("Skipping Phantom HUD PNG captures: Metal adapter unavailable");
        return Ok(());
    };
    assert_eq!(adapter.get_info().backend, wgpu::Backend::Metal);
    let mut hud = Hud::new()?;
    let mut gpu = gpu::Gpu::new(&adapter, FORMAT, &hud)?;
    let [width, height] = SIZE;
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Phantom HUD PNG target"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let pitch = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Phantom HUD PNG readback"),
        size: u64::from(pitch) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let folder = std::env::var_os("FRET_PHANTOM_HUD_CAPTURE_DIR");
    let mut capture = |hud: &mut Hud, name: &str| -> hud::Result<Vec<u8>> {
        gpu.draw(hud, &view, SURFACE)?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: None,
                },
            },
            size,
        );
        let submission = gpu.queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = send.send(result);
        });
        let timeout = Duration::from_secs(10);
        gpu.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(timeout),
        })?;
        receive.recv_timeout(timeout)??;
        let pixels: Vec<u8> = buffer
            .get_mapped_range(..)?
            .chunks_exact(pitch as usize)
            .flat_map(|row| row[..(width * 4) as usize].iter().copied())
            .collect();
        buffer.unmap();
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        assert!(
            region(&pixels, [32, 38, 410, 108], |[r, g, b, a]| r > 215
                && g > 190
                && b > 130
                && a == 255)
                > 450,
            "{name}: title pixels"
        );
        if let Some(folder) = &folder {
            let folder = Path::new(folder);
            fs::create_dir_all(folder)?;
            let mut encoder = png::Encoder::new(
                fs::File::create(folder.join(format!("{name}.png")))?,
                width,
                height,
            );
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
            encoder.write_header()?.write_image_data(&pixels)?;
        }
        Ok(pixels)
    };

    step(&mut hud, 0);
    let combat = capture(&mut hud, "combat")?;
    let amber = |[r, g, b, _]: [u8; 4]| r > 210 && g > 103 && r > b.saturating_add(75);
    assert!(
        region(&combat, [526, 225, 665, 421], amber) > 3000,
        "reverse-Z blade surface"
    );
    assert!(
        region(&combat, [925, 58, 1075, 110], |[r, g, b, _]| r > 190
            && g < 100
            && b < 150)
            > 90,
        "projected HP strip"
    );

    click(&mut hud, "relay");
    step(&mut hud, 690);
    let dialogue = capture(&mut hud, "dialogue_typewriter")?;
    let cream = |[r, g, b, _]: [u8; 4]| r > 215 && g > 200 && b > 145;
    assert!(
        region(&dialogue, [426, 548, 750, 590], cream) > 120,
        "revealed dialogue glyphs"
    );
    assert!(
        region(&dialogue, [426, 607, 750, 627], cream) < 75,
        "unrevealed dialogue stays empty"
    );
    key(&mut hud, KeyCode::Character("r".into()), true);
    step(&mut hud, 0);

    axis(&mut hud, GamepadAxis::RightStickX, 0.86);
    axis(&mut hud, GamepadAxis::RightStickY, -0.84);
    step(&mut hud, 16);
    let wheel = capture(&mut hud, "radial_wheel")?;
    assert!(
        region(&wheel, [636, 263, 706, 290], amber) > 900,
        "aimed sector highlight"
    );
    key(&mut hud, KeyCode::GamepadSouth, true);
    key(&mut hud, KeyCode::GamepadSouth, false);
    step(&mut hud, 0);
    assert_eq!(
        hud.last_skill.as_ref().and_then(fret_core::UiValue::as_str),
        Some("TRACE")
    );
    assert!(hud.node("wheel").is_none());
    let control = hud.node("ult-trigger").unwrap();
    assert!(hud.tree.set_focus_in(hud.root(), control));
    key(&mut hud, KeyCode::GamepadSouth, true);
    hold_frames(&mut hud, 700);
    assert_eq!(hud.ultimates, 1);
    key(&mut hud, KeyCode::GamepadSouth, false);
    // Capture after the authored 160 ms entrance has reached full opacity.
    step(&mut hud, 160);
    let cutin = capture(&mut hud, "cutin_mask")?;
    assert!(
        region(&cutin, [145, 298, 575, 357], amber) > 700,
        "masked amber cut-in lettering"
    );
    let red =
        |[r, g, b, _]: [u8; 4]| r > 150 && r > g.saturating_add(64) && r > b.saturating_add(45);
    assert!(
        region(&cutin, [700, 280, 963, 338], red) > 2300,
        "masked portrait and speed lines"
    );
    assert!(
        region(&cutin, [920, 360, 1120, 440], red) < 100,
        "transparent mask and clipped edge preserve the arena"
    );

    step(&mut hud, 1600);
    gamepad_focus(&mut hud);
    let focus = capture(&mut hud, "gamepad_focus")?;
    let bounds = hud.tree.visual_bounds(hud.node("pause").unwrap()).unwrap();
    let region_focus = [
        (bounds.x + 15.0) as u32,
        (bounds.y + 9.0) as u32,
        (bounds.x + bounds.width - 15.0) as u32,
        (bounds.y + bounds.height - 9.0) as u32,
    ];
    assert!(
        region(&focus, region_focus, amber) > 540,
        "projected gamepad focus fill"
    );
    assert!(
        region(&combat, region_focus, amber) < 80,
        "unfocused combat button"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn region(
    pixels: &[u8],
    [left, top, right, bottom]: [u32; 4],
    matches: impl Fn([u8; 4]) -> bool,
) -> usize {
    let [width, height] = SIZE;
    assert!(right <= width && bottom <= height);
    (top..bottom)
        .flat_map(|y| (left..right).map(move |x| (y * width + x) as usize * 4))
        .filter(|&i| matches(pixels[i..i + 4].try_into().unwrap()))
        .count()
}
