use fret_render::{Affine2d, PixelSnap, Rect, SnapMode};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PixelRect {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl PixelRect {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            x0: 0,
            y0: 0,
            x1: width,
            y1: height,
        }
    }

    pub fn cover(rect: Rect, extent: Self, scale: f32, pad: f32) -> Self {
        let right = rect.x + rect.width;
        let bottom = rect.y + rect.height;
        if !(rect.width > 0.0 && rect.height > 0.0)
            || ![rect.x, rect.y, right, bottom]
                .into_iter()
                .all(f32::is_finite)
        {
            return Self::default();
        }
        let edge = |v: f32| f64::from(v) * f64::from(scale);
        Self {
            x0: (edge(rect.x) - f64::from(pad)).floor() as usize,
            y0: (edge(rect.y) - f64::from(pad)).floor() as usize,
            x1: (edge(right) + f64::from(pad)).ceil() as usize,
            y1: (edge(bottom) + f64::from(pad)).ceil() as usize,
        }
        .intersection(extent)
    }

    pub fn width(self) -> usize {
        self.x1.saturating_sub(self.x0)
    }

    pub fn height(self) -> usize {
        self.y1.saturating_sub(self.y0)
    }

    pub fn area(self) -> usize {
        self.width() * self.height()
    }

    pub fn is_empty(self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub fn index(self, x: usize, y: usize) -> usize {
        (y - self.y0) * self.width() + x - self.x0
    }

    pub fn contains(self, x: usize, y: usize) -> bool {
        self.x0 <= x && x < self.x1 && self.y0 <= y && y < self.y1
    }

    pub fn intersection(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    pub fn expand(self, pad: usize, extent: Self) -> Self {
        Self {
            x0: self.x0.saturating_sub(pad),
            y0: self.y0.saturating_sub(pad),
            x1: self.x1.saturating_add(pad),
            y1: self.y1.saturating_add(pad),
        }
        .intersection(extent)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Space {
    pub world: Affine2d,
    pub inverse: Affine2d,
    pub derivative: [[f32; 2]; 2],
    pub snap: SnapMode,
}

impl Space {
    pub fn new(world: Affine2d, scale: f32, snap: SnapMode) -> Option<Self> {
        let inverse = world.inverse(0.0)?;
        let [a, b, c, d, ..] = inverse.to_cols_array();
        Some(Self {
            world,
            inverse,
            derivative: [[a / scale, b / scale], [c / scale, d / scale]],
            snap,
        })
    }

    pub fn pixel_snap(self, scale: f32, origin: [f32; 2]) -> Option<PixelSnap> {
        (self.snap == SnapMode::Pixel).then(|| PixelSnap::with_origin(scale, self.world, origin))?
    }

    pub fn bounds(self, rect: Rect, extent: PixelRect, scale: f32, pad: f32) -> PixelRect {
        if rect.width > 0.0 && rect.height > 0.0 {
            PixelRect::cover(self.world.bounds(rect), extent, scale, pad)
        } else {
            PixelRect::default()
        }
    }
}

pub(crate) fn affine([x, y, z, t]: [[f32; 4]; 4]) -> Option<Affine2d> {
    (x[2..] == [0.0, 0.0]
        && y[2..] == [0.0, 0.0]
        && z == [0.0, 0.0, 1.0, 0.0]
        && t[2..] == [0.0, 1.0])
    .then(|| Affine2d::from_cols([x[0], x[1]], [y[0], y[1]], [t[0], t[1]]))
}

pub(crate) fn contains(rect: Rect, [x, y]: [f32; 2]) -> bool {
    x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
}
