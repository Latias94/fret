//! Asset loader for Three Kingdoms P5R Menu Showcase.
//! Decodes all baked transparent RGBA PNGs from `examples/three_kingdoms_assets/`
//! and procedurally renders the crisp 2x-supersampled minimalist flat golden vector crown.

use std::io::Cursor;

use fret_render::TextureId;

// Stable TextureIds for all Three Kingdoms showcase textures
pub const TEX_ZY_F1: TextureId = TextureId(201);
pub const TEX_ZY_F2: TextureId = TextureId(202);
pub const TEX_ZY_F3: TextureId = TextureId(203);
pub const TEX_ZY_F4: TextureId = TextureId(204);

pub const TEX_LU_BU_ACTION: TextureId = TextureId(205);
pub const TEX_ZHUGE_ACTION: TextureId = TextureId(206);
pub const TEX_DIAOCHAN_ACTION: TextureId = TextureId(207);

pub const TEX_ZY_INSPECT: TextureId = TextureId(211);
pub const TEX_LU_BU_INSPECT: TextureId = TextureId(212);
pub const TEX_ZHUGE_INSPECT: TextureId = TextureId(213);
pub const TEX_DIAOCHAN_INSPECT: TextureId = TextureId(214);

pub const TEX_AVATAR_ZY: TextureId = TextureId(221);
pub const TEX_AVATAR_LU_BU: TextureId = TextureId(222);
pub const TEX_AVATAR_ZHUGE: TextureId = TextureId(223);
pub const TEX_AVATAR_DIAOCHAN: TextureId = TextureId(224);

pub const TEX_CREST_ZY: TextureId = TextureId(231);
pub const TEX_CREST_LU_BU: TextureId = TextureId(232);
pub const TEX_CREST_ZHUGE: TextureId = TextureId(233);
pub const TEX_CREST_DIAOCHAN: TextureId = TextureId(234);

pub const TEX_CROWN: TextureId = TextureId(240);
pub const TEX_STAMP_EQUIPPED: TextureId = TextureId(241);
pub const TEX_RIBBON: TextureId = TextureId(242);

pub const TEX_FX_PIERCE: TextureId = TextureId(251);
pub const TEX_FX_FIRE: TextureId = TextureId(252);
pub const TEX_FX_THUNDER: TextureId = TextureId(253);
pub const TEX_FX_HEAL: TextureId = TextureId(254);
pub const TEX_FX_GUARD: TextureId = TextureId(255);
pub const TEX_FX_SWIFT: TextureId = TextureId(256);

pub struct SpriteArt {
    pub id: TextureId,
    pub size: [u32; 2],
    pub rgba: Vec<u8>,
}

fn decode_png(id: TextureId, bytes: &[u8]) -> Result<SpriteArt, Box<dyn std::error::Error>> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![
        0u8;
        reader
            .output_buffer_size()
            .ok_or("png output size overflow")?
    ];
    let info = reader.next_frame(&mut buf)?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return Err("unexpected unexpanded indexed png".into()),
    };
    Ok(SpriteArt {
        id,
        size: [info.width, info.height],
        rgba,
    })
}

fn point_in_poly(p: [f32; 2], poly: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if ((a[1] > p[1]) != (b[1] > p[1]))
            && (p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0])
        {
            inside = !inside;
        }
    }
    inside
}

fn dist_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let pax = p[0] - a[0];
    let pay = p[1] - a[1];
    let bax = b[0] - a[0];
    let bay = b[1] - a[1];
    let denom = (bax * bax + bay * bay).max(1e-6);
    let h = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
    (pax - bax * h).hypot(pay - bay * h)
}

fn min_edge_dist(p: [f32; 2], poly: &[[f32; 2]]) -> f32 {
    let n = poly.len();
    let mut best = f32::MAX;
    for i in 0..n {
        let d = dist_to_segment(p, poly[i], poly[(i + 1) % n]);
        if d < best {
            best = d;
        }
    }
    best
}

/// Procedurally render the crisp minimalist 7-vertex flat 2D golden crown with 2.1px black outline
/// and single crimson ruby diamond (4x4 supersampled for razor-sharp edges at any DPI).
fn render_gold_crown() -> SpriteArt {
    let w = 120u32;
    let h = 92u32;
    // Coordinates in normalized crown space matching P5R v5:
    // y increases downward here (top peak is negative y)
    let crown: [[f32; 2]; 7] = [
        [-17.0, 10.0],
        [17.0, 10.0],
        [20.0, -10.0],
        [8.0, -1.0],
        [0.0, -14.0],
        [-8.0, -1.0],
        [-20.0, -10.0],
    ];
    let jewel: [[f32; 2]; 4] = [[0.0, -3.8], [3.4, 0.5], [0.0, 4.8], [-3.4, 0.5]];

    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let scale = 2.4f32;
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.54;

    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = (x as f32 + (sx as f32 + 0.5) * 0.25 - cx) / scale;
                    let py = (y as f32 + (sy as f32 + 0.5) * 0.25 - cy) / scale;
                    let pt = [px, py];
                    let in_c = point_in_poly(pt, &crown);
                    let edge_c = min_edge_dist(pt, &crown);
                    let sample = if edge_c <= 1.15 {
                        // Crisp thin black ink outline
                        [15.0, 12.0, 20.0, 255.0]
                    } else if in_c {
                        if point_in_poly(pt, &jewel) {
                            [217.0, 28.0, 61.0, 255.0]
                        } else if py > 5.0 {
                            // Subtle darker gold base band
                            [217.0, 163.0, 61.0, 255.0]
                        } else {
                            // Pure flat warm gold fill
                            [240.0, 199.0, 92.0, 255.0]
                        }
                    } else {
                        [0.0, 0.0, 0.0, 0.0]
                    };
                    let a = sample[3] / 255.0;
                    acc[0] += sample[0] * a;
                    acc[1] += sample[1] * a;
                    acc[2] += sample[2] * a;
                    acc[3] += sample[3];
                }
            }
            let a = acc[3] / 16.0;
            let idx = ((y * w + x) * 4) as usize;
            if a > 0.5 {
                let af = a / 255.0;
                rgba[idx] = (acc[0] / (16.0 * af)).clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (acc[1] / (16.0 * af)).clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (acc[2] / (16.0 * af)).clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = a.clamp(0.0, 255.0) as u8;
            }
        }
    }
    SpriteArt {
        id: TEX_CROWN,
        size: [w, h],
        rgba,
    }
}

/// Procedurally render a crisp 4x4-supersampled white alpha mask of the P5R v5 double-notched
/// swallowtail ribbon so `.fret` can declaratively stack & tint all 3 layers (shadow, crimson,
/// warm-ivory) without hitting convex-only `clip-path: polygon` constraints.
fn render_swallowtail_ribbon() -> SpriteArt {
    let w = 512u32;
    let h = 112u32;
    let poly: [[f32; 2]; 6] = [
        [0.000, 0.000],
        [1.000, 0.000],
        [0.935, 0.500],
        [1.000, 1.000],
        [0.000, 1.000],
        [0.025, 0.480],
    ];
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let wf = w as f32;
    let hf = h as f32;

    for y in 0..h {
        for x in 0..w {
            let mut hits = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let u = (x as f32 + (sx as f32 + 0.5) * 0.25) / wf;
                    let v = (y as f32 + (sy as f32 + 0.5) * 0.25) / hf;
                    if point_in_poly([u, v], &poly) {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = ((hits * 255 + 8) / 16).min(255) as u8;
            }
        }
    }

    SpriteArt {
        id: TEX_RIBBON,
        size: [w, h],
        rgba,
    }
}

pub(super) struct SceneArt {
    pub sprites: Vec<SpriteArt>,
    pub pngs: Vec<(TextureId, Vec<u8>)>,
}

pub(super) fn load_all_sprites() -> Result<SceneArt, Box<dyn std::error::Error>> {
    let entries: &[(TextureId, &[u8])] = &[
        (
            TEX_ZY_F1,
            include_bytes!("../../../../examples/three_kingdoms_assets/zhao_yun_f1.png"),
        ),
        (
            TEX_ZY_F2,
            include_bytes!("../../../../examples/three_kingdoms_assets/zhao_yun_f2.png"),
        ),
        (
            TEX_ZY_F3,
            include_bytes!("../../../../examples/three_kingdoms_assets/zhao_yun_f3.png"),
        ),
        (
            TEX_ZY_F4,
            include_bytes!("../../../../examples/three_kingdoms_assets/zhao_yun_f4.png"),
        ),
        (
            TEX_LU_BU_ACTION,
            include_bytes!("../../../../examples/three_kingdoms_assets/lu_bu_action.png"),
        ),
        (
            TEX_ZHUGE_ACTION,
            include_bytes!("../../../../examples/three_kingdoms_assets/zhuge_liang_action.png"),
        ),
        (
            TEX_DIAOCHAN_ACTION,
            include_bytes!("../../../../examples/three_kingdoms_assets/diaochan_action.png"),
        ),
        (
            TEX_ZY_INSPECT,
            include_bytes!("../../../../examples/three_kingdoms_assets/zhao_yun_inspect.png"),
        ),
        (
            TEX_LU_BU_INSPECT,
            include_bytes!("../../../../examples/three_kingdoms_assets/lu_bu_inspect.png"),
        ),
        (
            TEX_ZHUGE_INSPECT,
            include_bytes!("../../../../examples/three_kingdoms_assets/zhuge_liang_inspect.png"),
        ),
        (
            TEX_DIAOCHAN_INSPECT,
            include_bytes!("../../../../examples/three_kingdoms_assets/diaochan_inspect.png"),
        ),
        (
            TEX_AVATAR_ZY,
            include_bytes!("../../../../examples/three_kingdoms_assets/avatar_zhao_yun.png"),
        ),
        (
            TEX_AVATAR_LU_BU,
            include_bytes!("../../../../examples/three_kingdoms_assets/avatar_lu_bu.png"),
        ),
        (
            TEX_AVATAR_ZHUGE,
            include_bytes!("../../../../examples/three_kingdoms_assets/avatar_zhuge_liang.png"),
        ),
        (
            TEX_AVATAR_DIAOCHAN,
            include_bytes!("../../../../examples/three_kingdoms_assets/avatar_diaochan.png"),
        ),
        (
            TEX_CREST_ZY,
            include_bytes!("../../../../examples/three_kingdoms_assets/crest_zhao_yun.png"),
        ),
        (
            TEX_CREST_LU_BU,
            include_bytes!("../../../../examples/three_kingdoms_assets/crest_lu_bu.png"),
        ),
        (
            TEX_CREST_ZHUGE,
            include_bytes!("../../../../examples/three_kingdoms_assets/crest_zhuge_liang.png"),
        ),
        (
            TEX_CREST_DIAOCHAN,
            include_bytes!("../../../../examples/three_kingdoms_assets/crest_diaochan.png"),
        ),
        (
            TEX_STAMP_EQUIPPED,
            include_bytes!("../../../../examples/three_kingdoms_assets/ui_stamp_equipped.png"),
        ),
        (
            TEX_FX_PIERCE,
            include_bytes!("../../../../examples/three_kingdoms_assets/fx_pierce.png"),
        ),
        (
            TEX_FX_FIRE,
            include_bytes!("../../../../examples/three_kingdoms_assets/fx_fire.png"),
        ),
        (
            TEX_FX_THUNDER,
            include_bytes!("../../../../examples/three_kingdoms_assets/fx_thunder.png"),
        ),
        (
            TEX_FX_HEAL,
            include_bytes!("../../../../examples/three_kingdoms_assets/fx_heal.png"),
        ),
        (
            TEX_FX_GUARD,
            include_bytes!("../../../../examples/three_kingdoms_assets/fx_guard.png"),
        ),
        (
            TEX_FX_SWIFT,
            include_bytes!("../../../../examples/three_kingdoms_assets/fx_swift.png"),
        ),
    ];

    let mut sprites = Vec::with_capacity(entries.len() + 2);
    let mut pngs = Vec::with_capacity(sprites.capacity());
    for &(id, bytes) in entries {
        sprites.push(decode_png(id, bytes)?);
        pngs.push((id, bytes.to_vec()));
    }
    for sprite in [render_gold_crown(), render_swallowtail_ribbon()] {
        let png = super::sprite_bundle::encode_png(sprite.size, &sprite.rgba)?;
        pngs.push((sprite.id, png));
        sprites.push(sprite);
    }
    Ok(SceneArt { sprites, pngs })
}
