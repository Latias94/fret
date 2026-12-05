/// Converts linear sRGB coordinates to OKLab without gamut clipping.
pub fn linear_srgb_to_oklab([red, green, blue]: [f64; 3]) -> [f64; 3] {
    let long = (0.4122214708 * red + 0.5363325363 * green + 0.0514459929 * blue).cbrt();
    let medium = (0.2119034982 * red + 0.6806995451 * green + 0.1073969566 * blue).cbrt();
    let short = (0.0883024619 * red + 0.2817188376 * green + 0.6299787005 * blue).cbrt();
    [
        0.2104542553 * long + 0.7936177850 * medium - 0.0040720468 * short,
        1.9779984951 * long - 2.4285922050 * medium + 0.4505937099 * short,
        0.0259040371 * long + 0.7827717662 * medium - 0.8086757660 * short,
    ]
}

/// Converts OKLab coordinates to linear sRGB without gamut clipping.
pub fn oklab_to_linear_srgb([lightness, green_red, blue_yellow]: [f64; 3]) -> [f64; 3] {
    let long = (lightness + 0.3963377774 * green_red + 0.2158037573 * blue_yellow).powi(3);
    let medium = (lightness - 0.1055613458 * green_red - 0.0638541728 * blue_yellow).powi(3);
    let short = (lightness - 0.0894841775 * green_red - 1.2914855480 * blue_yellow).powi(3);
    [
        4.0767416621 * long - 3.3077115913 * medium + 0.2309699292 * short,
        -1.2684380046 * long + 2.6097574011 * medium - 0.3413193965 * short,
        -0.0041960863 * long - 0.7034186147 * medium + 1.7076147010 * short,
    ]
}
