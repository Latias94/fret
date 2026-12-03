//! Faceted rift blade, breach pylons, and the tiled vault floor.

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    position: [f32; 3],
    normal: [f32; 3],
    pigment: [f32; 4],
}

type Point = [f32; 3];
type Pigment = [f32; 4]; // linear RGB and an emissive weight

const OBSIDIAN: Pigment = [0.047, 0.021, 0.063, 0.0];
const STEEL: Pigment = [0.15, 0.068, 0.13, 0.0];
const CRIMSON: Pigment = [0.64, 0.018, 0.080, 0.45];
const AMBER: Pigment = [1.0, 0.45, 0.064, 0.68];
const HOT: Pigment = [1.0, 0.79, 0.28, 1.0];

pub fn arena() -> Vec<Vertex> {
    let mut mesh = Mesh(Vec::new());
    for z in -10..6 {
        for x in -16..16 {
            let [x0, z0] = [x as f32, z as f32];
            let floor = if (x + z) % 2 == 0 {
                OBSIDIAN
            } else {
                [0.036, 0.016, 0.047, 0.0]
            };
            mesh.quad(
                [
                    [x0 + 0.016, -0.02, z0 + 0.016],
                    [x0 + 0.984, -0.02, z0 + 0.016],
                    [x0 + 0.984, -0.02, z0 + 0.984],
                    [x0 + 0.016, -0.02, z0 + 0.984],
                ],
                floor,
            );
        }
    }
    mesh.track(2.05, 2.13, 0.006, AMBER);
    mesh.track(2.27, 2.32, 0.008, CRIMSON);
    mesh.track(3.78, 3.81, 0.009, [0.29, 0.045, 0.12, 0.5]);
    mesh.track(5.42, 5.49, 0.01, [0.35, 0.035, 0.09, 0.5]);

    // The blade is submitted before the farther pylons and nearer shards so their
    // intersections and occlusion are resolved by depth, independent of draw order.
    mesh.frustum(
        [0.0, 0.0, 0.0],
        [0.0, 0.26, 0.0],
        [1.10, 0.83],
        8,
        [STEEL, OBSIDIAN],
    );
    mesh.frustum(
        [0.0, 0.26, 0.0],
        [0.0, 0.33, 0.0],
        [0.83, 0.80],
        8,
        [CRIMSON, CRIMSON],
    );
    mesh.frustum(
        [0.0, 0.33, 0.0],
        [0.0, 0.47, 0.0],
        [0.80, 0.63],
        8,
        [OBSIDIAN, STEEL],
    );
    mesh.crystal(
        [-0.40, 0.47, 0.04],
        [-0.12, 1.02, 0.0],
        [0.77, 3.10, 0.0],
        0.47,
        [AMBER, CRIMSON],
    );
    mesh.crystal(
        [-0.28, 0.68, 0.38],
        [-0.13, 1.16, 0.42],
        [0.67, 2.86, 0.12],
        0.10,
        [HOT, AMBER],
    );
    mesh.crystal(
        [-1.01, 0.42, 0.37],
        [-0.88, 0.69, 0.38],
        [-0.61, 1.64, 0.28],
        0.15,
        [CRIMSON, AMBER],
    );
    mesh.crystal(
        [0.57, 0.46, 0.61],
        [0.64, 0.64, 0.59],
        [0.97, 1.67, 0.46],
        0.16,
        [CRIMSON, AMBER],
    );

    for (x, z, height) in [
        (-8.1, -4.9, 4.2),
        (-5.4, -4.1, 3.2),
        (-3.2, -4.7, 3.7),
        (3.4, -4.4, 2.7),
        (5.5, -4.2, 3.8),
        (8.4, -5.1, 4.3),
    ] {
        mesh.frustum(
            [x, 0.0, z],
            [x + 0.22, height, z],
            [0.43, 0.27],
            4,
            [STEEL, OBSIDIAN],
        );
        mesh.crystal(
            [x, height - 0.60, z + 0.25],
            [x + 0.08, height - 0.28, z + 0.29],
            [x + 0.28, height + 0.34, z + 0.05],
            0.14,
            [CRIMSON, AMBER],
        );
    }
    mesh.0
}

struct Mesh(Vec<Vertex>);

impl Mesh {
    fn triangle(&mut self, [a, b, c]: [Point; 3], pigment: Pigment) {
        let [ux, uy, uz] = std::array::from_fn(|i| b[i] - a[i]);
        let [vx, vy, vz] = std::array::from_fn(|i| c[i] - a[i]);
        let normal = [uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx];
        let length = normal.iter().map(|v| v * v).sum::<f32>().sqrt();
        if length > 0.0 {
            let normal = normal.map(|v| v / length);
            self.0.extend([a, b, c].map(|position| Vertex {
                position,
                normal,
                pigment,
            }));
        }
    }

    fn quad(&mut self, [a, b, c, d]: [Point; 4], color: Pigment) {
        self.triangle([a, d, c], color);
        self.triangle([a, c, b], color);
    }

    fn frustum(
        &mut self,
        bottom: Point,
        top: Point,
        [r0, r1]: [f32; 2],
        sides: usize,
        colors: [Pigment; 2],
    ) {
        for side in 0..sides {
            let [a, b] =
                [side, side + 1].map(|i| i as f32 * std::f32::consts::TAU / sides as f32 + 0.35);
            self.quad(
                [
                    ring(bottom, r0, b),
                    ring(bottom, r0, a),
                    ring(top, r1, a),
                    ring(top, r1, b),
                ],
                colors[side % 2],
            );
            if r1 > 0.0 {
                self.triangle([top, ring(top, r1, b), ring(top, r1, a)], colors[1]);
            }
        }
    }

    fn crystal(&mut self, base: Point, belt: Point, tip: Point, radius: f32, colors: [Pigment; 2]) {
        self.frustum(base, belt, [0.04, radius], 4, [colors[1], colors[0]]);
        self.frustum(belt, tip, [radius, 0.0], 4, colors);
    }

    fn track(&mut self, inner: f32, outer: f32, height: f32, color: Pigment) {
        let center = [0.0, height, 0.0];
        for side in 0..8 {
            let a = side as f32 * std::f32::consts::FRAC_PI_4 + 0.016;
            let b = (side + 1) as f32 * std::f32::consts::FRAC_PI_4 - 0.016;
            self.quad(
                [
                    ring(center, inner, a),
                    ring(center, outer, a),
                    ring(center, outer, b),
                    ring(center, inner, b),
                ],
                color,
            );
        }
    }
}

fn ring([x, y, z]: Point, radius: f32, angle: f32) -> Point {
    let (sin, cos) = angle.sin_cos();
    [x + cos * radius, y, z + sin * radius]
}
