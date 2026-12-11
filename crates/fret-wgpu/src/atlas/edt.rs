use fret_render::raster::RasterImage;

pub(super) const SPREAD: u32 = 6;
const FAR: f64 = 1e12;

#[derive(Default)]
pub(super) struct DistanceField {
    inside: Vec<f64>,
    outside: Vec<f64>,
    line: Vec<f64>,
    sites: Vec<usize>,
    edges: Vec<f64>,
}

impl DistanceField {
    pub(super) fn encode(&mut self, image: &mut RasterImage) {
        let padding = SPREAD as usize;
        let old_width = image.placement.width as usize;
        let old_height = image.placement.height as usize;
        let width = old_width + 2 * padding;
        let height = old_height + 2 * padding;
        let area = width * height;
        self.inside.resize(area, FAR);
        self.inside.fill(FAR);
        self.outside.resize(area, 0.0);
        self.outside.fill(0.0);
        for (row, alpha) in image.data.chunks_exact(old_width).enumerate() {
            let offset = (row + padding) * width + padding;
            for (column, &alpha) in alpha.iter().enumerate() {
                let pixel = offset + column;
                let edge = f64::from(alpha) / 255.0 - 0.5;
                self.inside[pixel] = if alpha == 0 {
                    FAR
                } else {
                    edge.min(0.0).powi(2)
                };
                self.outside[pixel] = if alpha == 255 {
                    FAR
                } else {
                    edge.max(0.0).powi(2)
                };
            }
        }
        let span = width.max(height);
        self.line.resize(span, 0.0);
        self.sites.resize(span, 0);
        self.edges.resize(span + 1, 0.0);
        for field in [&mut self.inside, &mut self.outside] {
            for column in 0..width {
                self.line[..height]
                    .iter_mut()
                    .zip(field[column..].iter().step_by(width))
                    .for_each(|(value, sample)| *value = *sample);
                transform(
                    &self.line[..height],
                    &mut self.sites,
                    &mut self.edges,
                    field[column..].iter_mut().step_by(width),
                );
            }
            for row in field.chunks_exact_mut(width) {
                self.line[..width].copy_from_slice(row);
                transform(
                    &self.line[..width],
                    &mut self.sites,
                    &mut self.edges,
                    row.iter_mut(),
                );
            }
        }
        image.data.resize(area, 0);
        for ((pixel, inside), outside) in image.data.iter_mut().zip(&self.inside).zip(&self.outside)
        {
            let signed = outside.sqrt() - inside.sqrt();
            *pixel = (128.0 + signed * (127.0 / f64::from(SPREAD))).round() as u8;
        }
        image.placement.width = width as u32;
        image.placement.height = height as u32;
    }
}

/// Squared Euclidean distance via the lower envelope of sample parabolas.
/// Algorithm from Felzenszwalb and Huttenlocher, *Distance Transforms of Sampled Functions*.
fn transform<'a>(
    line: &[f64],
    sites: &mut [usize],
    edges: &mut [f64],
    output: impl Iterator<Item = &'a mut f64>,
) {
    let mut last = 0;
    sites[0] = 0;
    edges[0] = f64::NEG_INFINITY;
    edges[1] = f64::INFINITY;
    for index in 1..line.len() {
        let intersect = |prior: usize| {
            let delta = (index - prior) as f64;
            (line[index] - line[prior]) / (2.0 * delta) + (index + prior) as f64 * 0.5
        };
        let mut edge = intersect(sites[last]);
        while edge <= edges[last] {
            last -= 1;
            edge = intersect(sites[last]);
        }
        last += 1;
        sites[last] = index;
        edges[last] = edge;
        edges[last + 1] = f64::INFINITY;
    }
    let mut site = 0;
    for (index, result) in output.enumerate() {
        while edges[site + 1] < index as f64 {
            site += 1;
        }
        let source = sites[site];
        *result = (source.abs_diff(index) as f64).powi(2) + line[source];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_matches_brute_force_for_fractional_and_empty_seeds() {
        for line in [[FAR, 0.16, FAR, FAR, 0.0, 0.01], [FAR; 6]] {
            let mut output = [0.0; 6];
            transform(&line, &mut [0; 6], &mut [0.0; 7], output.iter_mut());
            for (index, actual) in output.into_iter().enumerate() {
                let expected = line
                    .iter()
                    .enumerate()
                    .map(|(source, value)| value + (source.abs_diff(index) as f64).powi(2))
                    .fold(f64::INFINITY, f64::min);
                assert_eq!(actual, expected);
            }
        }
    }
}
