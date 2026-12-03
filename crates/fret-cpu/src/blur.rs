use crate::geometry::PixelRect;
use crate::pixel::{Pixel, unit};

type Sample = [u16; 4];
type Sum = [u64; 4];
const MAX_SAMPLE: f32 = u16::MAX as f32;

/// Scratch for a separable box filter. Integer sums make the result independent of the
/// starting row or column, so banded and partial redraws produce identical pixels.
#[derive(Debug, Default)]
pub(crate) struct Blur {
    horizontal: Vec<Sample>,
    vertical: Vec<Sum>,
}

impl Blur {
    pub fn apply(
        &mut self,
        pixels: &mut [Pixel],
        canvas: PixelRect,
        output: PixelRect,
        radius: usize,
        mut composite: impl FnMut(usize, usize, Pixel, &mut Pixel),
    ) {
        let width = output.width();
        let sample = output.expand(radius, canvas);
        let kernel = 2 * radius as u64 + 1;
        self.horizontal.resize(width * sample.height(), [0; 4]);
        let x_range = (canvas.x0, canvas.x1 - 1);
        for (y, row) in (sample.y0..sample.y1).zip(self.horizontal.chunks_exact_mut(width)) {
            let get = |x| {
                pixels[canvas.index(x, y)].map(|value| (unit(value) * MAX_SAMPLE).round() as u16)
            };
            let mut sum = start_sum(output.x0, radius, x_range, get);
            for (x, pixel) in (output.x0..output.x1).zip(row) {
                *pixel = sum.map(|value| ((value + kernel / 2) / kernel) as u16);
                step(&mut sum, x, radius, x_range, get);
            }
        }
        self.vertical.resize(width, [0; 4]);
        let y_range = (sample.y0, sample.y1 - 1);
        let horizontal = &self.horizontal;
        let get = |x, y| horizontal[(y - sample.y0) * width + x];
        for (x, sum) in self.vertical.iter_mut().enumerate() {
            *sum = start_sum(output.y0, radius, y_range, |y| get(x, y));
        }
        let normalization = (kernel as f32 * MAX_SAMPLE).recip();
        for y in output.y0..output.y1 {
            for (column, sum) in self.vertical.iter_mut().enumerate() {
                let x = output.x0 + column;
                let filtered = sum.map(|v| v as f32 * normalization);
                composite(x, y, filtered, &mut pixels[canvas.index(x, y)]);
                step(sum, y, radius, y_range, |y| get(column, y));
            }
        }
    }
}

fn start_sum(
    center: usize,
    radius: usize,
    (lo, hi): (usize, usize),
    get: impl Fn(usize) -> Sample,
) -> Sum {
    let left = radius.saturating_sub(center - lo) as u64;
    let right = radius.saturating_sub(hi - center) as u64;
    let low = get(lo);
    let high = get(hi);
    let mut sum = std::array::from_fn(|i| left * u64::from(low[i]) + right * u64::from(high[i]));
    for index in center.saturating_sub(radius).max(lo)..=center.saturating_add(radius).min(hi) {
        let pixel = get(index);
        for i in 0..4 {
            sum[i] += u64::from(pixel[i]);
        }
    }
    sum
}

fn step(
    sum: &mut Sum,
    center: usize,
    radius: usize,
    (lo, hi): (usize, usize),
    get: impl Fn(usize) -> Sample,
) {
    let leaving = get(center.saturating_sub(radius).max(lo));
    let entering = get(center.saturating_add(radius).saturating_add(1).min(hi));
    for i in 0..4 {
        sum[i] = sum[i] - u64::from(leaving[i]) + u64::from(entering[i]);
    }
}
