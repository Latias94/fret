//! Original sprite artwork, generated from geometric shapes in sRGB.

use fret_render::TextureId;

pub const CREST: TextureId = TextureId(81);
pub const RING: TextureId = TextureId(82);
pub const FRAME: TextureId = TextureId(83);
pub const PORTRAIT: TextureId = TextureId(84);
pub const MASK: TextureId = TextureId(85);

pub struct SpriteArt {
    pub id: TextureId,
    pub size: [u32; 2],
    pub rgba: Vec<u8>,
}

impl SpriteArt {
    fn draw(id: TextureId, size: [u32; 2], pixel: impl Fn(f32, f32) -> [u8; 4]) -> Self {
        let [width, height] = size;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                rgba.extend(pixel(
                    (x as f32 + 0.5) / width as f32,
                    (y as f32 + 0.5) / height as f32,
                ));
            }
        }
        Self { id, size, rgba }
    }
}

const AMBER: [u8; 4] = [255, 199, 91, 255];
const PAPER: [u8; 4] = [255, 238, 199, 255];
const RED: [u8; 4] = [236, 61, 85, 255];
const INK: [u8; 4] = [26, 15, 31, 255];
const WHITE: [u8; 4] = [255; 4];
const EMPTY: [u8; 4] = [0; 4];

pub fn sprites() -> [SpriteArt; 5] {
    [
        SpriteArt::draw(CREST, [96, 96], |x, y| {
            let diamond = (x - 0.5).abs() + (y - 0.5).abs();
            if diamond > 0.46 {
                EMPTY
            } else if diamond > 0.382 {
                AMBER
            } else if (x + y - 1.0).abs() < 0.061 || (x - y).abs() < 0.023 {
                PAPER
            } else if x > 0.51 {
                RED
            } else {
                INK
            }
        }),
        SpriteArt::draw(RING, [96, 96], |x, y| {
            let [x, y] = [x - 0.5, y - 0.5];
            let radius = x.hypot(y);
            let segment = (x.atan2(y) * (12.0 / std::f32::consts::TAU)).rem_euclid(1.0);
            if (0.35..0.46).contains(&radius) && segment > 0.085 || (0.27..0.29).contains(&radius) {
                WHITE
            } else {
                EMPTY
            }
        }),
        SpriteArt::draw(FRAME, [32, 32], |x, y| {
            let dx = x.min(1.0 - x);
            let dy = y.min(1.0 - y);
            if dx + dy < 0.125 {
                EMPTY
            } else if dx.min(dy) < 0.0625 || dx + dy < 0.18 {
                AMBER
            } else if dx.min(dy) < 0.155 && (x + y) * 8.0 % 1.0 < 0.47 {
                RED
            } else {
                EMPTY
            }
        }),
        SpriteArt::draw(PORTRAIT, [224, 192], portrait),
        SpriteArt::draw(MASK, [320, 112], |x, y| {
            let edge = 0.019 * (34.0 * x - 17.0 * y).fract().abs();
            let slope = y + x * 0.39;
            let from_edge = (slope - 0.43).min(0.91 - slope) - edge;
            let alpha = (from_edge * 38.0).clamp(0.0, 1.0);
            [255, 255, 255, (alpha * 255.0) as u8]
        }),
    ]
}

fn portrait(x: f32, y: f32) -> [u8; 4] {
    // Backlight, collar, helmet silhouette, overlapping plates, then the visor.
    let layers: &[(&[[f32; 2]], [u8; 4])] = &[
        (
            &[
                [0.0, 0.78],
                [0.76, 0.0],
                [1.0, 0.0],
                [0.20, 1.0],
                [0.0, 1.0],
            ],
            [117, 37, 64, 255],
        ),
        (
            &[
                [0.03, 1.0],
                [0.14, 0.76],
                [0.43, 0.68],
                [0.71, 0.66],
                [0.97, 0.88],
                [0.99, 1.0],
            ],
            [42, 25, 49, 255],
        ),
        (
            &[[0.03, 1.0], [0.14, 0.76], [0.33, 0.73], [0.23, 0.88]],
            RED,
        ),
        (
            &[
                [0.27, 0.56],
                [0.23, 0.25],
                [0.39, 0.10],
                [0.68, 0.07],
                [0.83, 0.22],
                [0.81, 0.58],
                [0.68, 0.80],
                [0.43, 0.77],
            ],
            INK,
        ),
        (
            &[
                [0.27, 0.30],
                [0.41, 0.14],
                [0.66, 0.11],
                [0.77, 0.21],
                [0.61, 0.29],
                [0.48, 0.43],
            ],
            [242, 89, 89, 255],
        ),
        (
            &[
                [0.50, 0.62],
                [0.68, 0.48],
                [0.79, 0.43],
                [0.76, 0.60],
                [0.65, 0.75],
                [0.53, 0.72],
            ],
            [146, 54, 77, 255],
        ),
        (
            &[
                [0.38, 0.50],
                [0.74, 0.30],
                [0.81, 0.31],
                [0.77, 0.38],
                [0.51, 0.55],
                [0.43, 0.56],
            ],
            AMBER,
        ),
        (
            &[
                [0.43, 0.52],
                [0.74, 0.33],
                [0.78, 0.33],
                [0.74, 0.37],
                [0.47, 0.54],
            ],
            PAPER,
        ),
        (
            &[[0.29, 0.41], [0.39, 0.47], [0.37, 0.65], [0.30, 0.61]],
            [77, 42, 63, 255],
        ),
        (
            &[[0.59, 0.83], [0.72, 0.72], [0.87, 0.82], [0.75, 0.98]],
            [190, 52, 72, 255],
        ),
    ];
    for &(points, color) in layers.iter().rev() {
        if inside(points, [x, y]) {
            return color;
        }
    }
    let hatch = (x * 116.0 + y * 23.0).rem_euclid(7.0) < 1.0;
    if hatch {
        [87, 30, 48, 255]
    } else {
        [63, 23, 45, 255]
    }
}

fn inside(points: &[[f32; 2]], [x, y]: [f32; 2]) -> bool {
    let mut inside = false;
    for (&[ax, ay], &[bx, by]) in points.iter().zip(points.iter().cycle().skip(1)) {
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax {
            inside = !inside;
        }
    }
    inside
}
