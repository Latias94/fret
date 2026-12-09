/// An affine RGBA filter in linear, unpremultiplied color space.
///
/// Each row consists of four channel weights followed by an additive bias.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorMatrix {
    /// Output red, green, blue, and alpha rows, in that order.
    pub rows: [[f32; 5]; 4],
}

impl Default for ColorMatrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl ColorMatrix {
    /// Leaves every channel unchanged.
    pub const IDENTITY: Self = Self {
        rows: [
            [1.0, 0.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0, 0.0],
        ],
    };

    const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

    /// Mixes RGB with its luminance. Zero is identity and one is fully grayscale.
    pub fn grayscale(amount: f32) -> Self {
        Self::saturate(1.0 - amount.clamp(0.0, 1.0))
    }

    /// Scales RGB's deviation from luminance. One preserves the original saturation.
    pub fn saturate(amount: f32) -> Self {
        let amount = amount.max(0.0);
        let mut matrix = Self::IDENTITY;
        for (channel, row) in matrix.rows[..3].iter_mut().enumerate() {
            for (index, luma) in Self::LUMA.into_iter().enumerate() {
                row[index] = (1.0 - amount) * luma + if index == channel { amount } else { 0.0 };
            }
        }
        matrix
    }

    /// Multiplies RGB by a non-negative brightness factor.
    pub fn brightness(amount: f32) -> Self {
        Self::rgb_scale(amount.max(0.0), 0.0)
    }

    /// Scales RGB around a midpoint of `0.5`, with one preserving the original contrast.
    pub fn contrast(amount: f32) -> Self {
        let amount = amount.max(0.0);
        Self::rgb_scale(amount, (1.0 - amount) * 0.5)
    }

    /// Rotates hue in linear RGB by the given angle in radians.
    pub fn hue_rotate(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        let [red, green, blue] = Self::LUMA;
        Self {
            rows: [
                [
                    red + (1.0 - red) * cos - red * sin,
                    green - green * (cos + sin),
                    blue - blue * cos + (1.0 - blue) * sin,
                    0.0,
                    0.0,
                ],
                [
                    red - red * cos + 0.143 * sin,
                    green + (1.0 - green) * cos + 0.140 * sin,
                    blue - blue * cos - 0.283 * sin,
                    0.0,
                    0.0,
                ],
                [
                    red - red * cos - (1.0 - red) * sin,
                    green - green * cos + green * sin,
                    blue + (1.0 - blue) * cos + blue * sin,
                    0.0,
                    0.0,
                ],
                Self::IDENTITY.rows[3],
            ],
        }
    }

    /// Mixes the original RGB with a sepia tone by an amount clamped to `0.0..=1.0`.
    pub fn sepia(amount: f32) -> Self {
        let amount = amount.clamp(0.0, 1.0);
        let mut matrix = Self::IDENTITY;
        let sepia = [
            [0.393, 0.769, 0.189],
            [0.349, 0.686, 0.168],
            [0.272, 0.534, 0.131],
        ];
        for (row, target) in matrix.rows.iter_mut().zip(sepia) {
            for (value, target) in row.iter_mut().zip(target) {
                *value = *value * (1.0 - amount) + target * amount;
            }
        }
        matrix
    }

    /// Composes the matrices by applying `rhs` first, then `self`.
    #[must_use]
    pub fn concat(self, rhs: Self) -> Self {
        Self {
            rows: std::array::from_fn(|row| {
                std::array::from_fn(|column| {
                    let bias = if column == 4 { self.rows[row][4] } else { 0.0 };
                    rhs.rows
                        .iter()
                        .zip(self.rows[row])
                        .fold(bias, |value, (rhs, coefficient)| {
                            value + coefficient * rhs[column]
                        })
                })
            }),
        }
    }

    fn rgb_scale(amount: f32, bias: f32) -> Self {
        let mut matrix = Self::IDENTITY;
        for (channel, row) in matrix.rows[..3].iter_mut().enumerate() {
            row[channel] = amount;
            row[4] = bias;
        }
        matrix
    }
}

#[cfg(test)]
mod tests {
    use super::ColorMatrix;

    fn apply(matrix: ColorMatrix, color: [f32; 4]) -> [f32; 4] {
        matrix.rows.map(|row| {
            row.into_iter()
                .zip(color)
                .map(|(weight, value)| weight * value)
                .sum::<f32>()
                + row[4]
        })
    }

    fn assert_color(actual: [f32; 4], expected: [f32; 4]) {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!(
                (actual - expected).abs() < 0.000_01,
                "{actual} != {expected}"
            );
        }
    }

    #[test]
    fn constructors_filter_linear_rgb_without_changing_alpha() {
        let color = [0.2, 0.4, 0.6, 0.3];
        assert_eq!(ColorMatrix::grayscale(0.0), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::sepia(0.0), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::hue_rotate(0.0), ColorMatrix::IDENTITY);
        assert_color(
            apply(ColorMatrix::grayscale(1.0), color),
            [0.37192, 0.37192, 0.37192, 0.3],
        );
        assert_color(
            apply(ColorMatrix::saturate(0.5), color),
            [0.28596, 0.38596, 0.48596, 0.3],
        );
        assert_color(
            apply(ColorMatrix::brightness(1.5), color),
            [0.3, 0.6, 0.9, 0.3],
        );
        assert_color(
            apply(ColorMatrix::contrast(0.5), color),
            [0.35, 0.45, 0.55, 0.3],
        );
        assert_color(
            apply(ColorMatrix::sepia(1.0), [1.0, 0.0, 0.0, 0.3]),
            [0.393, 0.349, 0.272, 0.3],
        );
        assert_color(
            apply(
                ColorMatrix::hue_rotate(std::f32::consts::FRAC_PI_2),
                [0.5, 0.5, 0.5, 0.3],
            ),
            [0.5, 0.5, 0.5, 0.3],
        );
    }

    #[test]
    fn concat_composes_linear_weights_and_affine_bias_in_order() {
        let brightness = ColorMatrix::brightness(2.0);
        let contrast = ColorMatrix::contrast(0.5);
        let color = [0.1, 0.2, 0.3, 0.4];
        assert_color(
            apply(contrast.concat(brightness), color),
            [0.35, 0.45, 0.55, 0.4],
        );
        assert_color(
            apply(brightness.concat(contrast), color),
            [0.6, 0.7, 0.8, 0.4],
        );
    }
}
