use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use fret_core::input::{Modifiers, PointerPhase};
use fret_core::observe::SnapshotMode;
use fret_core::semantics::SemanticsFlags;
use fret_core::{
    ActiveInputDevice, ChangeSource, NavDirection, NodeId, NodeKind, PointerButton, PointerId,
    PseudoState, UiAction,
};
use fret_data::UiValue;
use fret_data::blueprint::{PropExpr, parse_blueprint};
use fret_host::hot_reload::FsAssetProvider;
use fret_host::session::NativeKey;
use fret_render::{Color, DrawCmd, MaterialId, UiSurface};
use fret_wgpu::FrameStats;
use winit::event::ElementState;
use winit::keyboard::{Key, NamedKey};

use super::gpu::{Gpu, ShaderChange, adapter};
use super::hud::{self, ATLAS, BLUEPRINT, FONT_FILES, Hud, Pad, SHADER, THEME};
use super::{Live, Reload, Result};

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

pub(super) fn input_only(root: &Path) -> Result<()> {
    let mut assets = FsAssetProvider::new(root)?;
    let mut hud = Hud::new(
        hud::blueprint(&mut assets)?,
        hud::fonts(&mut assets)?,
        MaterialId::default(),
        hud::atlas(&mut assets)?.0,
    )?;
    let now = Instant::now();
    navigate(&mut hud, now)?;
    verify_inspector(&mut hud, now, |hud| {
        hud.extract(SURFACE, now)?;
        hud.report_frame(Default::default());
        Ok(Default::default())
    })?;
    println!(
        "HUD gamepad navigation and Visual Inspector acceptance passed without a window or GPU."
    );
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
                ..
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

pub(super) fn run(repository: &Path) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let mut original = FsAssetProvider::new(repository)?;
    let blueprint = hud::blueprint(&mut original)?;
    let (_, atlas_page) = hud::atlas(&mut original)?;
    drop(original);
    for asset in blueprint
        .dependencies
        .iter()
        .map(|dep| dep.uri.as_str())
        .chain([SHADER, ATLAS, atlas_page.image.as_str()])
    {
        let destination = root.join(asset);
        fs::create_dir_all(destination.parent().ok_or("missing asset directory")?)?;
        fs::copy(repository.join(asset), destination)?;
    }
    for font in FONT_FILES {
        if repository.join(font).is_file() {
            fs::copy(repository.join(font), root.join(font))?;
        }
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
    let mut live = Live::new(gpu, root, move || {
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
    let original_glow = [0.08, 0.90, 0.62];
    verify_glow(&live.hud, &before, original_glow)?;

    let blueprint_file = root.join(BLUEPRINT);
    let shader_file = root.join(SHADER);
    let blueprint = fs::read_to_string(&blueprint_file)?;
    let shader = fs::read_to_string(&shader_file)?;
    let edited_blueprint = blueprint.replace("Field operations", "Field operations LIVE");
    let channels = |[r, g, b]: [f32; 3]| format!("{r:.2}, {g:.2}, {b:.2}");
    let original_channels = channels(original_glow);
    let recolor = |color| shader.replace(&original_channels, &channels(color));
    let edited_glow = [0.90, 0.18, 0.64];
    let edited_shader = recolor(edited_glow);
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
    let mut apply =
        |live: &mut Live, file: &Path, bytes: &[u8], glow: Option<[f32; 3]>| -> Result<()> {
            let (start, applied) = edit(live, &wake, file, bytes)?;
            let reload = applied?;
            let committed = start.elapsed();
            output.draw(live, now)?;
            let submitted = start.elapsed();
            let expected = glow.map(|_| ShaderChange::Parameters);
            if reload.shader != expected {
                return Err(format!(
                    "expected shader reload {expected:?}, got {:?}",
                    reload.shader
                )
                .into());
            }
            if let Some(glow) = glow {
                verify_glow(&live.hud, &output.pixels(&live.gpu)?, glow)?;
            }
            max[0] = max[0].max(committed);
            max[1] = max[1].max(submitted);
            println!(
                "{}{} save to commit {:.2} ms, save to GPU submit {:.2} ms, processing {:.2} ms",
                file.file_name().unwrap_or_default().to_string_lossy(),
                if glow.is_some() {
                    " (shader parameters)"
                } else {
                    ""
                },
                committed.as_secs_f64() * 1000.0,
                submitted.as_secs_f64() * 1000.0,
                reload.elapsed.as_secs_f64() * 1000.0,
            );
            Ok(())
        };
    apply(
        &mut live,
        &blueprint_file,
        edited_blueprint.as_bytes(),
        None,
    )?;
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

    apply(
        &mut live,
        &shader_file,
        edited_shader.as_bytes(),
        Some(edited_glow),
    )?;
    if !matches!(live.hud.tree.kind(title), Some(NodeKind::Text(text)) if text == "Field operations")
    {
        return Err("fixed shader did not commit the pending blueprint in place".into());
    }
    for (index, color) in [[0.32, 0.50, 0.98], [0.96, 0.45, 0.10], [0.54, 0.90, 0.20]]
        .into_iter()
        .enumerate()
    {
        let title = format!("Field operations {}", index + 1);
        let blueprint_variant = blueprint.replace("Field operations", &title);
        let shader_variant = recolor(color);
        apply(
            &mut live,
            &blueprint_file,
            blueprint_variant.as_bytes(),
            None,
        )?;
        apply(
            &mut live,
            &shader_file,
            shader_variant.as_bytes(),
            Some(color),
        )?;
    }
    let status = live
        .hud
        .store
        .find_path("hud.status")
        .and_then(|id| live.hud.store.get(id))
        .and_then(UiValue::as_str);
    let focused = live.hud.tree.focused();
    let shield = live.hud.node("shield");
    let cooldown = cooldown_progress(&live.hud);
    if focused != Some(focus)
        || shield != Some(focus)
        || status != Some("Repair engaged")
        || cooldown != Some(0.5)
    {
        return Err(format!(
            "reload expected shield {focus:?}, status Repair engaged, and cooldown 0.5; \
             got focus {focused:?}, shield {shield:?}, status {status:?}, cooldown {cooldown:?}"
        )
        .into());
    }

    press_named(&mut live.hud, NamedKey::F2, now)?;
    if live.hud.mounted_value("$accent")
        != Some(&UiValue::Color(Color::from_srgb8(255, 223, 144, 255)))
    {
        return Err("F2 did not activate the amber theme".into());
    }
    output.draw(&mut live, now)?;
    let log = live.hud.node("log").ok_or("no HUD log")?;
    let note = live.hud.node("note").ok_or("no HUD note")?;
    let point = center(&live.hud, log)?;
    live.hud.dispatch(
        PointerPhase::Wheel([0.0, 24.0], Default::default()).at(PointerId::Mouse, point),
        now,
    )?;
    let scroll = live.hud.tree.scroll_offset(log);
    if scroll[1] <= 0.0 {
        return Err("the HUD log did not scroll".into());
    }
    replace_text(&mut live.hud, note, "Unsent crew note", now)?;
    output.draw(&mut live, now)?;

    apply(&mut live, &blueprint_file, blueprint.as_bytes(), None)?;
    let theme_file = root.join(THEME);
    let theme = fs::read_to_string(&theme_file)?;
    let edited_theme = theme.replace("#ffdf90", "#ffae70");
    if edited_theme == theme {
        return Err("headless acceptance needs the original amber accent".into());
    }
    let previous = output.pixels(&live.gpu)?;
    apply(&mut live, &theme_file, edited_theme.as_bytes(), None)?;
    let theme_pixels = output.pixels(&live.gpu)?;
    if theme_pixels == previous
        || live.hud.tree.style(note).map(|style| style.border_color)
            != Some(Color::from_srgb8(255, 174, 112, 255))
    {
        return Err("theme import reload did not update the focused note and frame".into());
    }

    let atlas_file = root.join(ATLAS);
    let atlas = fs::read_to_string(&atlas_file)?;
    let edited_atlas = atlas.replace("\"left\": 18", "\"left\": 14");
    if atlas == edited_atlas {
        return Err("headless acceptance needs the original nine-slice insets".into());
    }
    apply(&mut live, &atlas_file, edited_atlas.as_bytes(), None)?;
    if !live.hud.list.commands().iter().any(|cmd| {
        matches!(cmd, DrawCmd::Sprite { paint: Some(id), .. } if live.hud.list.texture_paint(*id).and_then(|paint| paint.nine_slice).is_some_and(|insets| insets.left == 14.0))
    }) {
        return Err("atlas JSON reload did not update the drawn nine-slice".into());
    }
    let atlas_pixels = output.pixels(&live.gpu)?;
    let [width, height] = atlas_page.size;
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()?
            .write_image_data(&[31, 55, 84, 255].repeat((width * height) as usize))?;
    }
    apply(
        &mut live,
        &root.join(atlas_page.image.as_str()),
        &png_bytes,
        None,
    )?;
    if output.pixels(&live.gpu)? == atlas_pixels {
        return Err("atlas PNG reload did not change the rendered panel".into());
    }

    if live.hud.tree.focused() != Some(note)
        || live.hud.node("note") != Some(note)
        || live.hud.node("log") != Some(log)
        || live.hud.tree.scroll_offset(log) != scroll
        || live
            .hud
            .tree
            .text_edit(note)
            .filter(|edit| edit.is_editing())
            .map(|edit| (edit.draft(), edit.caret_utf16()))
            != Some(("Unsent crew note", 16))
        || live
            .hud
            .mounted_value("crew_note")
            .and_then(UiValue::as_str)
            != Some("Crew note")
        || value(&live.hud, "hud.status").and_then(UiValue::as_str) != Some("Repair engaged")
        || cooldown_progress(&live.hud) != Some(0.5)
    {
        return Err(
            "reload lost focus, scroll, the uncommitted draft or the active cooldown".into(),
        );
    }
    verify_shader_body(&mut live, &wake, &shader_file, &output, now)?;
    println!(
        "Native reload max {:.2} ms to commit and {:.2} ms to GPU submit (16 ms budget).",
        max[0].as_secs_f64() * 1000.0,
        max[1].as_secs_f64() * 1000.0,
    );
    println!(
        "HUD blueprint, theme, WGSL, and atlas reload passed with retained focus, scroll, draft, cooldown, and invalid-edit rollback."
    );
    if max[1] >= RELOAD_BUDGET {
        return Err(format!(
            "native reload exceeded the 16 ms budget ({:.2} ms to GPU submit)",
            max[1].as_secs_f64() * 1000.0
        )
        .into());
    }
    verify_inspector(&mut live.hud, now, |hud| {
        live.gpu
            .draw(hud, &output.view, SURFACE, now)
            .map(|stats| stats.batch_breaks)
    })?;
    println!(
        "Visual Inspector offscreen input, box layers, frame statistics, live patch, and KDL export passed."
    );
    let (_, rejected) = edit(&mut live, &wake, &shader_file, b"fn invalid_shader(")?;
    reject(rejected, "invalid WGSL before GPU recovery")?;
    output.draw(&mut live, now)?;
    let before = output.pixels(&live.gpu)?;
    let replacement_instance = wgpu::Instance::default();
    let replacement_adapter = super::gpu::adapter(&replacement_instance, None)?;
    live.gpu = live.gpu.rebuild(&replacement_adapter, FORMAT)?;
    let restored = Offscreen::new(&live.gpu.device);
    restored.draw(&mut live, now)?;
    if restored.pixels(&live.gpu)? != before {
        return Err("GPU recovery changed the frame from the last committed HUD assets".into());
    }
    println!(
        "GPU recovery reproduced the committed shader, glyphs, and premultiplied atlas pixels."
    );
    Ok(())
}

fn verify_inspector(
    hud: &mut Hud,
    now: Instant,
    mut frame: impl FnMut(&mut Hud) -> Result<fret_render::BatchBreakCounts>,
) -> Result<()> {
    press_named(hud, NamedKey::F12, now)?;
    let inspector = hud.inspector().ok_or("F12 did not open the inspector")?;
    let panel = inspector.root();
    let namespace = inspector.namespace().clone();
    use fret_render::BatchBreakReason::*;
    let counts = frame(hud)?;
    let [pipeline, texture, order, transform, barrier, scissor] = [
        PipelineKind,
        TextureOrAtlasPage,
        OverlapOrder,
        TransformChange,
        Barrier,
        HardwareScissor,
    ]
    .map(|reason| counts.count(reason));
    frame(hud)?;
    let stats = value(hud, &namespace.qualify("stats"))
        .and_then(UiValue::as_str)
        .unwrap_or_default();
    if !stats.starts_with(&format!("{} nodes", hud.tree.len()))
        || !stats.contains(&format!("pipeline {pipeline} · texture {texture} · order {order} · transform {transform} · barrier {barrier} · scissor {scissor}"))
    {
        return Err(format!("inspector did not report measured frame statistics: {stats:?}").into());
    }
    if hud
        .tree
        .snapshot(SnapshotMode::Public)
        .nodes
        .iter()
        .any(|node| node.id == panel)
    {
        return Err("inspector leaked into the public snapshot".into());
    }

    click_inspector(hud, "Pick", now)?;
    let target = hud.node("pulse").ok_or("no pulse skill to inspect")?;
    let point = center(hud, target)?;
    click_at(hud, point, None, now)?;
    if hud.inspector().and_then(|panel| panel.selected()) != Some(target) {
        return Err("inspector did not pick Pulse".into());
    }
    frame(hud)?;
    let boxes = hud
        .tree
        .box_model(target)
        .ok_or("Pulse has no box model")?
        .rects();
    let layers = hud
        .tree
        .surface_layers(hud.tree.interaction_root(target))
        .filter(|layer| layer.root != panel)
        .flat_map(|layer| hud.tree.children(layer.root));
    if !layers
        .map(|&node| hud.tree.visual_bounds(node))
        .eq(boxes.map(Some))
        || hud
            .list
            .commands()
            .iter()
            .filter(
                |cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if (fill.a - 0.08).abs() < 0.001),
            )
            .count()
            != 4
    {
        return Err("inspector did not draw all four box-model layers".into());
    }

    for (control, color) in [
        ("Hover", Color::from_srgb8(36, 65, 84, 255)),
        ("Active", Color::from_srgb8(14, 89, 79, 255)),
    ] {
        click_inspector(hud, control, now)?;
        if hud.tree.style(target).map(|style| style.background) != Some(color) {
            return Err(format!("inspector {control} preview did not restyle Pulse").into());
        }
        click_inspector(hud, "Reset", now)?;
    }
    click_inspector(hud, "Focus", now)?;
    let style = hud.tree.style(target).ok_or("Pulse has no style")?;
    if style.border_color == Color::from_srgb8(53, 79, 102, 255)
        || style.background == Color::from_srgb8(23, 44, 60, 255)
        || hud
            .tree
            .pseudo_state(target)
            .intersects(PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE)
    {
        return Err("inspector did not preview both focus selectors independently of input".into());
    }
    click_inspector(hud, "Reset", now)?;

    let property = inspector_control(hud, "property")?;
    let literal = inspector_control(hud, "literal")?;
    replace_text(hud, property, "bg", now)?;
    replace_text(hud, literal, "\"#f49660\"", now)?;
    click_inspector(hud, "Apply", now)?;
    frame(hud)?;
    let color = Color::from_srgb8(244, 150, 96, 255);
    if hud.node("pulse") != Some(target)
        || hud.tree.style(target).map(|style| style.background) != Some(color)
        || !hud
            .list
            .commands()
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::SdfQuad { fill, .. } if *fill == color))
    {
        return Err("inspector did not patch the retained Pulse skill".into());
    }
    click_inspector(hud, "Export diff", now)?;
    let export = value(hud, &namespace.qualify("export"))
        .and_then(UiValue::as_str)
        .ok_or("inspector export is missing")?;
    let diff = parse_blueprint(&format!("template \"Export\" {{\n{export}}}"))?;
    let [node] = diff.declarations[0].children.as_slice() else {
        return Err("inspector exported an unexpected number of nodes".into());
    };
    if node.tag != "button"
        || node.prop("id").and_then(|entry| entry.as_str()) != Some("pulse")
        || node.prop("background").map(|entry| &entry.value)
            != Some(&PropExpr::Literal(UiValue::Color(color)))
    {
        return Err("KDL export did not describe the retained Pulse edit".into());
    }
    press_named(hud, NamedKey::F12, now)?;
    if hud.inspector().is_some()
        || hud.tree.kind(panel).is_some()
        || hud.tree.layers().paint_order().next().is_some()
    {
        return Err("F12 did not close the inspector and remove its layers".into());
    }
    Ok(())
}

fn value<'a>(hud: &'a Hud, path: &str) -> Option<&'a UiValue> {
    hud.store.get(hud.store.find_path(path)?)
}

fn cooldown_progress(hud: &Hud) -> Option<f32> {
    hud.list.commands().iter().find_map(|cmd| match cmd {
        DrawCmd::CustomMaterial { payload, .. } => {
            let bytes = hud.list.material_payload(*payload)?;
            if matches!(bytes.len(), 4 | 20) {
                Some(f32::from_ne_bytes(bytes[..4].try_into().ok()?))
            } else {
                None
            }
        }
        _ => None,
    })
}

fn verify_shader_body(
    live: &mut Live,
    wake: &Receiver<()>,
    path: &Path,
    output: &Offscreen,
    now: Instant,
) -> Result<()> {
    let source = fs::read_to_string(path)?;
    let old = "glow_rgb, charged";
    let edited = source.replace(old, "glow_rgb.bgr, charged");
    if edited == source {
        return Err("headless acceptance needs the original cooldown blend".into());
    }
    let (start, reload) = edit(live, wake, path, edited.as_bytes())?;
    let reload = reload?;
    let committed = start.elapsed();
    output.draw(live, now)?;
    let submitted = start.elapsed();
    if reload.shader != Some(ShaderChange::Pipeline) {
        return Err("shader body edit did not install a pipeline".into());
    }
    verify_glow(&live.hud, &output.pixels(&live.gpu)?, [0.20, 0.90, 0.54])?;
    println!(
        "WGSL body edit save to commit {:.2} ms, save to GPU submit {:.2} ms, processing {:.2} ms",
        committed.as_secs_f64() * 1000.0,
        submitted.as_secs_f64() * 1000.0,
        reload.elapsed.as_secs_f64() * 1000.0,
    );
    Ok(())
}

fn verify_glow(hud: &Hud, pixels: &[u8], [r, g, b]: [f32; 3]) -> Result<()> {
    let bounds = hud
        .node("cooldown")
        .and_then(|id| hud.tree.visual_bounds(id))
        .ok_or("cooldown does not have visual bounds")?;
    // At three o'clock the half-charged ring is opaque and shows HOT_GLOW directly.
    let x = (bounds.x + bounds.width * (0.5 + 0.67 / 2.0)) as u32;
    let y = (bounds.y + bounds.height * 0.5) as u32;
    if x >= SIZE.width || y >= SIZE.height {
        return Err("cooldown sample is outside the offscreen target".into());
    }
    let offset = ((y * SIZE.width + x) * 4) as usize;
    let actual = Color::from_srgb8(
        pixels[offset],
        pixels[offset + 1],
        pixels[offset + 2],
        pixels[offset + 3],
    );
    let expected = [r, g, b, 1.0];
    if actual
        .to_array()
        .into_iter()
        .zip(expected)
        .any(|(a, b)| (a - b).abs() > 0.01)
    {
        return Err(
            format!("cooldown pixel ({x}, {y}) is {actual:?}, expected {expected:?}").into(),
        );
    }
    Ok(())
}

fn inspector_control(hud: &Hud, name: &str) -> Result<NodeId> {
    hud.tree
        .snapshot(SnapshotMode::Inspector)
        .nodes
        .into_iter()
        .find(|node| {
            node.semantics.flags.contains(SemanticsFlags::DEBUG_OVERLAY)
                && (node.key.as_deref() == Some(name)
                    || node.semantics.label.as_deref() == Some(name))
        })
        .map(|node| node.id)
        .ok_or_else(|| format!("inspector control {name} is missing").into())
}

fn center(hud: &Hud, node: NodeId) -> Result<[f32; 2]> {
    let rect = hud
        .tree
        .visual_bounds(node)
        .ok_or("control has no layout")?;
    Ok([rect.x + rect.width * 0.5, rect.y + rect.height * 0.5])
}

fn click(hud: &mut Hud, node: NodeId, now: Instant) -> Result<()> {
    let point = center(hud, node)?;
    click_at(hud, point, Some(node), now)
}

fn click_inspector(hud: &mut Hud, name: &str, now: Instant) -> Result<()> {
    let node = inspector_control(hud, name)?;
    click(hud, node, now)
}

fn click_at(hud: &mut Hud, point: [f32; 2], target: Option<NodeId>, now: Instant) -> Result<()> {
    let button = PointerButton::Primary;
    for phase in [PointerPhase::Down(button), PointerPhase::Up(button)] {
        let (response, action) = hud.dispatch(phase.at(PointerId::Mouse, point), now)?;
        if response.target != target || (target.is_none() && !response.consumed) || action.is_some()
        {
            return Err(format!(
                "pointer {phase:?} at {point:?} missed {target:?}: {response:?}, {action:?}"
            )
            .into());
        }
    }
    Ok(())
}

fn press_named(hud: &mut Hud, key: NamedKey, now: Instant) -> Result<()> {
    press(hud, Key::Named(key), None, Modifiers::default(), now)
}

fn press(
    hud: &mut Hud,
    key: Key,
    text: Option<&str>,
    modifiers: Modifiers,
    now: Instant,
) -> Result<()> {
    hud.key(
        NativeKey {
            key_without_modifiers: None,
            physical_key: None,
            right_alt: false,
            key: &key,
            state: ElementState::Pressed,
            repeat: false,
            text,
            modifiers,
            is_synthetic: false,
        },
        now,
    )?;
    Ok(())
}

fn replace_text(hud: &mut Hud, input: NodeId, text: &str, now: Instant) -> Result<()> {
    click(hud, input, now)?;
    press(
        hud,
        Key::Character("a".into()),
        Some("a"),
        Modifiers::PRIMARY,
        now,
    )?;
    for ch in text.chars() {
        let mut buffer = [0; 4];
        let ch: &str = ch.encode_utf8(&mut buffer);
        press(
            hud,
            Key::Character(ch.into()),
            Some(ch),
            Modifiers::default(),
            now,
        )?;
    }
    if hud.tree.text_edit(input).map(|edit| edit.draft()) != Some(text) {
        return Err(format!("native typing did not produce {text:?} in {input:?}").into());
    }
    Ok(())
}

fn edit(
    live: &mut Live,
    wake: &Receiver<()>,
    file: &Path,
    bytes: &[u8],
) -> Result<(Instant, Result<Reload>)> {
    let start = Instant::now();
    let mut temp = tempfile::NamedTempFile::new_in(file.parent().ok_or("missing edit directory")?)?;
    temp.write_all(bytes)?;
    temp.persist(file)?;
    let deadline = start + Duration::from_secs(5);
    loop {
        match live.reload() {
            Ok(Some(reload)) => return Ok((start, Ok(reload))),
            Err(error) => return Ok((start, Err(error))),
            Ok(None) => wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))?,
        }
    }
}

fn reject(result: Result<Reload>, label: &str) -> Result<()> {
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
