#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    ops::Range,
};

// Keep the frame layout shared by the public ABI and the backend's private primitive shaders.
macro_rules! frame_prelude {
    ($trailing_globals:literal) => { concat!(
        r"
struct FretGlobals {
    view_proj: mat4x4<f32>,
    local_transform: mat4x4<f32>,
    viewport_size: vec2<f32>,
    attachment_size: vec2<f32>,
    scale_factor: f32,
    hdr_white_scale: f32,
    flags: u32,
",
        $trailing_globals,
        r"
}
const FRET_SOFTWARE_SRGB: u32 = 1u;
const FRET_MIN_SURFACE_W: f32 = 1e-4;
const FRET_CLIP_NONE: u32 = 0u;
const FRET_POLYGON_CLIP: u32 = 16u;
const FRET_PLANAR_CLIP: u32 = 32u;
const FRET_AFFINE_BOX_CLIP: u32 = 64u;
const FRET_BOUNDED_CLIP_AA: u32 = 128u;

struct FretClip {
    rect: vec4<f32>,
    bounds: vec4<f32>,
    inverse_x: vec4<f32>,
    inverse_y: vec4<f32>,
    inverse_w: vec4<f32>,
    radii: vec4<f32>,
    refs: vec4<u32>,
}
struct FretVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) unit: vec2<f32>,
    @location(2) surface_position: vec4<f32>,
    @location(3) @interpolate(flat) instance: u32,
}
@group(0) @binding(0) var<uniform> fret_globals: FretGlobals;
@group(0) @binding(2) var<storage, read> fret_clips: array<FretClip>;

fn fret_vertex(point: vec2<f32>, unit: vec2<f32>, instance: u32) -> FretVertex {
    let surface = fret_globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    return FretVertex(fret_globals.view_proj * surface, point, unit, surface, instance);
}

fn fret_vertex_from_bounds(vertex: u32, instance: u32, bounds: vec4<f32>, pad: vec2<f32>) -> FretVertex {
    let unit = vec2<f32>(f32(vertex >> 1u), f32(vertex & 1u));
    let point = bounds.xy - pad + unit * (bounds.zw + 2.0 * pad);
    return fret_vertex(point, unit, instance);
}

fn fret_viewport_clip() -> vec4<f32> {
    return vec4<f32>(vec2<f32>(0.0), fret_globals.viewport_size / fret_globals.scale_factor);
}

fn fret_outside_clip(input: FretVertex, rect: vec4<f32>) -> bool {
    let surface = input.surface_position;
    if !(surface.w > FRET_MIN_SURFACE_W) { return true; }
    let point = surface.xy / surface.w;
    return any(point < rect.xy) || any(point >= rect.zw);
}

fn fret_clip_local(clip: FretClip, position: vec4<f32>) -> vec3<f32> {
    return vec3<f32>(dot(clip.inverse_x, position), dot(clip.inverse_y, position),
                     dot(clip.inverse_w, position));
}

struct FretRadii {
    x: vec4<f32>,
    y: vec4<f32>,
}

fn fret_corner_radius(p: vec2<f32>, radii: vec4<f32>) -> f32 {
    return select(select(radii.x, radii.y, p.x >= 0.0),
                  select(radii.w, radii.z, p.x >= 0.0), p.y >= 0.0);
}

// Signed distance and the local normal's footprint in one framebuffer pixel.
fn fret_round_contour(p: vec2<f32>, half_size: vec2<f32>, radii: vec4<f32>,
                      pixel_to_local: mat2x2<f32>) -> vec2<f32> {
    let radius = clamp(fret_corner_radius(p, radii), 0.0, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + radius;
    let outside = max(q, vec2<f32>(0.0));
    let outer_distance = length(outside);
    let distance = outer_distance + min(max(q.x, q.y), 0.0) - radius;
    var normal = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), q.x > q.y);
    if outer_distance > 0.0 { normal = outside / outer_distance; }
    normal *= select(vec2<f32>(-1.0), vec2<f32>(1.0), p >= vec2<f32>(0.0));
    return vec2<f32>(distance, max(length(normal * pixel_to_local), 0.00001));
}

fn fret_padding_radii(size: vec2<f32>, radii: vec4<f32>, widths: vec4<f32>) -> FretRadii {
    let x = max(radii - widths.xyyx, vec4<f32>(0.0));
    let y = max(radii - widths.zzww, vec4<f32>(0.0));
    // The same factor on both axes preserves each ellipse when adjacent corners meet.
    let span = vec2<f32>(max(x.x + x.y, x.z + x.w), max(y.x + y.w, y.y + y.z));
    let factor = min(1.0, min(size.x / max(span.x, 1e-20), size.y / max(span.y, 1e-20)));
    return FretRadii(x * factor, y * factor);
}

// Round down in the same binary16 representation used by the CPU clip ABI.
fn fret_encode_inset(width: f32) -> u32 {
    let bits = min(bitcast<u32>(width) & 0x7fffffffu, 0x477fe000u);
    let exponent = bits >> 23u;
    if exponent < 103u { return 0u; }
    if exponent < 113u {
        return ((bits & 0x7fffffu) | 0x800000u) >> (126u - exponent);
    }
    return (bits - (112u << 23u)) >> 13u;
}

fn fret_decode_inset(encoded: u32) -> f32 {
    let bits = encoded & 0xffffu;
    if bits == 0u { return 0.0; }
    if bits < 0x0400u {
        let shift = countLeadingZeros(bits) - 21u;
        return bitcast<f32>(((113u - shift) << 23u) | (((bits << shift) & 0x03ffu) << 13u));
    }
    return bitcast<f32>((bits << 13u) + (112u << 23u));
}

fn fret_padding_contour(point: vec2<f32>, size: vec2<f32>, radii: FretRadii,
                        pixel_to_local: mat2x2<f32>) -> vec2<f32> {
    let far = size - point;
    let dx = vec4<f32>(point.x, far.x, far.x, point.x);
    let dy = vec4<f32>(point.y, point.y, far.y, far.y);
    let half_size = size * 0.5;
    var contour = fret_round_contour(point - half_size, half_size, vec4<f32>(0.0), pixel_to_local);
    let min_radius = max(1e-6 * max(size.x, size.y), 1e-18);
    for (var i = 0u; i < 4u; i += 1u) {
        let r = vec2<f32>(radii.x[i], radii.y[i]);
        let q = r - vec2<f32>(dx[i], dy[i]);
        if all(r > vec2<f32>(0.0)) && all(q > vec2<f32>(0.0)) {
            var distance: f32;
            var normal: vec2<f32>;
            let shortest = min(r.x, r.y);
            if shortest <= min_radius {
                // Scale the normal by the short radius before normalizing it. A thin
                // ellipse can still cover several device pixels after a transform.
                let weights = shortest / r;
                let scaled = q * weights;
                let span = max(max(scaled.x, scaled.y), 1e-20);
                let direction = scaled / span;
                let len = length(direction);
                let scaled_gradient = direction * weights;
                let gradient = max(length(scaled_gradient), 1e-20);
                distance = (span * len - shortest) * (len / gradient);
                normal = scaled_gradient / gradient;
            } else {
                // The normalized ellipse gives the exact zero contour. Its normal gives
                // the same pixel coverage as the outer contour at coincident circular corners.
                let unit = q / r;
                let len = length(unit);
                let gradient = unit / r;
                let magnitude = length(gradient);
                distance = len * (len - 1.0) / magnitude;
                normal = gradient / magnitude;
            }
            if distance > contour.x {
                let sign_x = select(-1.0, 1.0, i == 1u || i == 2u);
                let sign_y = select(-1.0, 1.0, i >= 2u);
                let footprint = normal * vec2<f32>(sign_x, sign_y) * pixel_to_local;
                contour = vec2<f32>(distance, max(length(footprint), 0.00001));
            }
        }
    }
    return contour;
}

fn fret_box_clip_distance(clip: FretClip, local: vec3<f32>) -> f32 {
    // Scaling the SDF by w preserves its zero contour without dividing at the horizon.
    let w = max(local.z, 0.0);
    let size = clip.bounds.zw * w;
    let point = local.xy - clip.bounds.xy * w;
    let edge = -min(point, size - point);
    if (clip.refs.y & 2u) == 0u { return edge.y; }
    if (clip.refs.y & 4u) == 0u { return edge.x; }
    return max(edge.x, edge.y);
}

fn fret_affine_box_clip_coverage(clip: FretClip, local: vec3<f32>, lx: vec3<f32>, ly: vec3<f32>) -> f32 {
    let point = local.xy / local.z;
    let dx = (lx.xy - point * lx.z) / local.z;
    let dy = (ly.xy - point * ly.z) / local.z;
    let p = point - clip.bounds.xy;
    // Parallel edges use the same footprint, so taking the innermost edges
    // gives exactly the minimum coverage of compatible ancestor boxes.
    let width = max(sqrt(dx * dx + dy * dy), vec2<f32>(0.00001));
    let coverage = clamp(0.5 + min(p, clip.bounds.zw - p) / width, vec2<f32>(0.0), vec2<f32>(1.0));
    if (clip.refs.y & 2u) == 0u { return coverage.y; }
    if (clip.refs.y & 4u) == 0u { return coverage.x; }
    return min(coverage.x, coverage.y);
}

fn fret_clip_aa(clip: FretClip, width: f32) -> f32 {
    if (clip.refs.y & FRET_BOUNDED_CLIP_AA) == 0u { return width; }
    // Limit the fringe to the same two nominal pixels used by the prepare-side
    // inner rectangle proof. This also holds when replaying under minification.
    let extent = max(abs(clip.inverse_x.xy), abs(clip.inverse_y.xy));
    let margin = max(max(extent.x, extent.y) / fret_globals.scale_factor, 0.000005);
    return min(width, 2.0 * margin);
}

fn fret_polygon_coefficient(words: array<vec4<f32>, 6>, offset: u32) -> f32 {
    return words[offset >> 2u][offset & 3u];
}

fn fret_polygon_coverage(clip: FretClip, point: vec2<f32>, footprint: mat2x2<f32>) -> f32 {
    let data = fret_clips[clip.refs.z - 1u];
    let words = array<vec4<f32>, 6>(data.rect, data.bounds, data.inverse_x,
                                    data.inverse_y, data.inverse_w, data.radii);
    var coverage = 1.0;
    for (var index = 0u; index < clip.refs.w; index += 1u) {
        let first = index * 3u;
        let plane = vec3<f32>(fret_polygon_coefficient(words, first),
                              fret_polygon_coefficient(words, first + 1u),
                              fret_polygon_coefficient(words, first + 2u));
        let distance = dot(plane.xy, point) + plane.z;
        let aa = max(length(plane.xy * footprint), 0.00001);
        coverage = min(coverage, clamp(0.5 - distance / aa, 0.0, 1.0));
    }
    return coverage;
}

// The clip handle is taken from the flat instance and is constant across its fragments.
@diagnostic(off, derivative_uniformity)
fn fret_clip_coverage(input: FretVertex, handle: u32) -> f32 {
    if handle == FRET_CLIP_NONE {
        return select(1.0, 0.0, fret_outside_clip(input, fret_viewport_clip()));
    }
    let position = input.surface_position;
    // Sample derivatives uniformly before traversing the storage-driven chain.
    let dx = dpdx(position);
    let dy = dpdy(position);
    if fret_outside_clip(input, fret_clips[handle - 1u].rect) { return 0.0; }
    var coverage = 1.0;
    var index = handle;
    while index != 0u {
        let clip = fret_clips[index - 1u];
        if (clip.refs.y & 1u) != 0u {
            let local = fret_clip_local(clip, position);
            if !(local.z > 0.0) ||
               ((clip.refs.y & FRET_PLANAR_CLIP) != 0u && !(position.w > FRET_MIN_SURFACE_W * local.z)) {
                return 0.0;
            }
            let lx = fret_clip_local(clip, dx);
            let ly = fret_clip_local(clip, dy);
            let polygon = (clip.refs.y & FRET_POLYGON_CLIP) != 0u;
            var shape_coverage: f32;
            if polygon || any(clip.radii > vec4<f32>(0.0)) {
                let point = local.xy / local.z;
                let footprint = mat2x2<f32>((lx.xy - point * lx.z) / local.z,
                                             (ly.xy - point * ly.z) / local.z);
                if polygon {
                    shape_coverage = fret_polygon_coverage(clip, point, footprint);
                } else if (clip.refs.y & 8u) != 0u {
                    let insets = vec4<f32>(fret_decode_inset(clip.refs.z), fret_decode_inset(clip.refs.z >> 16u),
                                           fret_decode_inset(clip.refs.w), fret_decode_inset(clip.refs.w >> 16u));
                    let radii = fret_padding_radii(clip.bounds.zw, clip.radii, insets);
                    let contour = fret_padding_contour(point - clip.bounds.xy, clip.bounds.zw, radii, footprint);
                    shape_coverage = clamp(0.5 - contour.x / fret_clip_aa(clip, contour.y), 0.0, 1.0);
                } else {
                    let half_size = 0.5 * clip.bounds.zw;
                    let contour = fret_round_contour(point - clip.bounds.xy - half_size, half_size, clip.radii, footprint);
                    shape_coverage = clamp(0.5 - contour.x / fret_clip_aa(clip, contour.y), 0.0, 1.0);
                }
            } else if (clip.refs.y & FRET_AFFINE_BOX_CLIP) != 0u {
                shape_coverage = fret_affine_box_clip_coverage(clip, local, lx, ly);
            } else {
                let distance = fret_box_clip_distance(clip, local);
                let gradient = vec2<f32>(fret_box_clip_distance(clip, local + lx),
                                         fret_box_clip_distance(clip, local + ly)) - distance;
                shape_coverage = clamp(0.5 - distance / max(length(gradient), 0.00001), 0.0, 1.0);
            }
            coverage = min(coverage, shape_coverage);
            if coverage == 0.0 { return 0.0; }
        }
        index = clip.refs.x;
    }
    return coverage;
}

fn fret_premultiply(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * color.a, color.a);
}

fn fret_target_color(color: vec4<f32>) -> vec4<f32> {
    let rgb = color.rgb * fret_globals.hdr_white_scale;
    if (fret_globals.flags & FRET_SOFTWARE_SRGB) != 0u {
        if color.a <= 0.0 { return vec4<f32>(0.0); }
        let straight = clamp(rgb / color.a, vec3<f32>(0.0), vec3<f32>(1.0));
        let cutoff = vec3<f32>(0.0031308);
        let srgb = select(1.055 * pow(max(straight, cutoff), vec3<f32>(1.0 / 2.4)) - 0.055,
                          12.92 * straight, straight <= cutoff);
        return vec4<f32>(srgb * color.a, color.a);
    }
    return vec4<f32>(rgb, color.a);
}

fn fret_srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    let base = max((rgb + 0.055) / 1.055, vec3<f32>(0.04045 / 12.92));
    return select(pow(base, vec3<f32>(2.4)), rgb / 12.92, rgb <= vec3<f32>(0.04045));
}

"
    )
    };
}

/// Shared frame layout used to compile Fret's private primitive shaders.
#[doc(hidden)]
pub const FRAME_SHADER_PRELUDE: &str = concat!(
    frame_prelude!(
        r"
    primitive_aux_start: u32,
    gamma_ratios: vec4<f32>,
    glyph_contrast: f32,
"
    ),
    r"
const FRET_DITHER_SDR: u32 = 32u;
const FRET_DITHER_HARDWARE_SRGB: u32 = 64u;

fn fret_dither_sdr(color: vec4<f32>, position: vec2<f32>) -> vec4<f32> {
    if color.a <= 0.0 || (fret_globals.flags & FRET_DITHER_SDR) == 0u { return color; }
    let pixel = floor(position);
    let noise = fract(52.9829189 * fract(fma(pixel.x, 0.06711056, pixel.y * 0.00583715)));
    var step = vec3<f32>(1.0);
    if (fret_globals.flags & FRET_DITHER_HARDWARE_SRGB) != 0u {
        // Approximate the inverse sRGB slope from below so dark colors stay
        // within half an encoded step. The attachment still encodes the result.
        step = max(vec3<f32>(1.0 / 12.92), 1.4 * sqrt(clamp(color.rgb / color.a, vec3<f32>(0.0), vec3<f32>(1.0))));
    }
    // Work in premultiplied units and keep black and saturated channels exact.
    let room = max(vec3<f32>(0.0), min(color.rgb, color.a - color.rgb));
    let amplitude = min(room, step * (color.a * (0.5 / 255.0)));
    return vec4<f32>(color.rgb + (2.0 * noise - 1.0) * amplitude, color.a);
}
"
);

/// WGSL ABI for custom materials. Prefix this to the shader or import its definitions with WESL.
/// Fret owns group 0. The material may use groups 1 through 3. The trailing members of
/// `FretGlobals` are reserved. `fret_quad_vertex` emits a counterclockwise triangle strip
/// for screen overlays and for world-space panels viewed from their local positive Z side.
/// Call `fret_clip_coverage(input, item.clip)` with the instance's clip handle before divergent
/// fragment control flow and multiply
/// the premultiplied output by the coverage. `fret_target_color` applies HDR white and transfer.
pub const QUAD_SHADER_PRELUDE: &str = concat!(
    frame_prelude!(
        r"
    reserved0: u32,
    reserved1: vec4<u32>,
"
    ),
    r"
struct FretMaterialInstance {
    bounds: vec4<f32>,
    payload: array<vec4<u32>, 4>,
    clip: u32,
    payload_len: u32,
    opacity: f32,
    reserved: u32,
}
@group(0) @binding(1) var<storage, read> fret_instances: array<FretMaterialInstance>;

fn fret_quad_vertex(vertex: u32, instance: u32, padding: f32) -> FretVertex {
    return fret_vertex_from_bounds(vertex, instance, fret_instances[instance].bounds, vec2<f32>(padding));
}

fn fret_material_opacity(item: FretMaterialInstance) -> f32 { return item.opacity; }
fn fret_material_payload_len(item: FretMaterialInstance) -> u32 { return item.payload_len; }
fn fret_material_payload_vec4(item: FretMaterialInstance, i: u32) -> vec4<f32> {
    return bitcast<vec4<f32>>(item.payload[min(i, 3u)]);
}
"
);

const PRELUDE_MODULE: &str = "fret::prelude";
const FRAME_MODULE: &str = "fret::frame";

fn is_prelude(path: &str) -> bool {
    matches!(path, PRELUDE_MODULE | FRAME_MODULE)
}

/// An injected shader module. Paths use `package::module` notation.
#[derive(Debug, Clone, Copy)]
pub struct ShaderModuleSource<'a> {
    /// Qualified module name used by imports.
    pub path: &'a str,
    /// Shader source with optional imports and feature guards.
    pub source: &'a str,
}

impl<'a> ShaderModuleSource<'a> {
    /// Associates source text with its qualified module name.
    pub const fn new(path: &'a str, source: &'a str) -> Self {
        Self { path, source }
    }
}

/// Enabled compile-time features. Any unlisted feature evaluates to false.
#[derive(Debug, Default, Clone, Copy)]
pub struct ShaderFeatureFlags<'a> {
    enabled: &'a [&'a str],
}

impl<'a> ShaderFeatureFlags<'a> {
    /// Enables the given feature names when evaluating guards.
    pub const fn new(enabled: &'a [&'a str]) -> Self {
        Self { enabled }
    }
}

/// Failures while resolving shader imports or parsing composition directives.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShaderComposeError {
    /// A requested module was not supplied to the composer.
    MissingModule {
        /// Qualified path of the missing module.
        module: String,
    },
    /// Multiple sources declared the same module path.
    DuplicateModule {
        /// Qualified path declared more than once.
        module: String,
    },
    /// An import led back to a module already being resolved.
    ImportCycle {
        /// Module paths in import order, ending with the repeated path.
        chain: Vec<String>,
    },
    /// An imported symbol does not exist in the named module.
    MissingSymbol {
        /// Qualified path of the module that was expected to declare the symbol.
        module: String,
        /// Name of the requested declaration.
        symbol: String,
    },
    /// Two emitted declarations would occupy the same WGSL name.
    DuplicateSymbol {
        /// Name shared by the declarations.
        symbol: String,
        /// Module path of the first declaration.
        first: String,
        /// Module path of the conflicting declaration.
        second: String,
    },
    /// A module contained unexpected syntax during composition.
    Syntax {
        /// Qualified path of the module with the error.
        module: String,
        /// Byte offset into the module source.
        offset: usize,
        /// Description of the syntax expected there.
        expected: &'static str,
    },
}

impl fmt::Display for ShaderComposeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingModule { module } => write!(formatter, "missing shader module {module}"),
            Self::DuplicateModule { module } => {
                write!(formatter, "duplicate shader module {module}")
            }
            Self::ImportCycle { chain } => {
                write!(formatter, "shader import cycle: {}", chain.join(" -> "))
            }
            Self::MissingSymbol { module, symbol } => write!(
                formatter,
                "shader module {module} does not declare {symbol}"
            ),
            Self::DuplicateSymbol {
                symbol,
                first,
                second,
            } => write!(
                formatter,
                "shader symbol {symbol} is declared in {first} and {second}"
            ),
            Self::Syntax {
                module,
                offset,
                expected,
            } => write!(
                formatter,
                "shader module {module} at byte {offset}: expected {expected}"
            ),
        }
    }
}

impl std::error::Error for ShaderComposeError {}

/// Links selected declarations into a single WGSL global namespace at build or registration time.
/// Supports named imports, the `fret::prelude` material ABI, the `fret::frame` built-in ABI,
/// and module-scope `@if` guards on items and blocks.
/// A downstream WGSL implementation validates types, bindings, and entry points.
#[derive(Debug, Clone, Copy)]
pub struct ShaderComposer<'a> {
    modules: &'a [ShaderModuleSource<'a>],
}

impl<'a> ShaderComposer<'a> {
    /// Creates a composer over the caller's module sources.
    pub const fn new(modules: &'a [ShaderModuleSource<'a>]) -> Self {
        Self { modules }
    }

    /// Resolves imports and feature guards for `entry` and returns the resulting WGSL.
    pub fn compose(
        &self,
        entry: &str,
        features: ShaderFeatureFlags<'_>,
    ) -> Result<String, ShaderComposeError> {
        let mut sources = BTreeMap::from([
            (PRELUDE_MODULE, QUAD_SHADER_PRELUDE),
            (FRAME_MODULE, FRAME_SHADER_PRELUDE),
        ]);
        for module in self.modules {
            if sources.insert(module.path, module.source).is_some() {
                return Err(ShaderComposeError::DuplicateModule {
                    module: module.path.into(),
                });
            }
        }
        let mut linker = ShaderLinker {
            sources,
            features,
            ..ShaderLinker::default()
        };
        let entry = linker.load(entry)?;
        linker.emit(entry)
    }
}

#[derive(Debug, Default)]
struct ShaderLinker<'a, 'features> {
    sources: BTreeMap<&'a str, &'a str>,
    features: ShaderFeatureFlags<'features>,
    visiting: Vec<&'a str>,
    order: Vec<&'a str>,
    modules: BTreeMap<&'a str, ParsedShader<'a>>,
    requested: BTreeMap<&'a str, BTreeSet<usize>>,
}

impl<'a> ShaderLinker<'a, '_> {
    fn load(&mut self, path: &str) -> Result<&'a str, ShaderComposeError> {
        let Some((&path, &source)) = self.sources.get_key_value(path) else {
            return Err(ShaderComposeError::MissingModule {
                module: path.into(),
            });
        };
        if self.modules.contains_key(path) {
            return Ok(path);
        }
        if let Some(start) = self.visiting.iter().position(|&active| active == path) {
            return Err(ShaderComposeError::ImportCycle {
                chain: self.visiting[start..]
                    .iter()
                    .copied()
                    .chain([path])
                    .map(str::to_owned)
                    .collect(),
            });
        }
        self.visiting.push(path);
        let module = ShaderParser::new(path, source)?.parse(self.features)?;
        for import in &module.imports {
            let dependency = self.load(&import.path)?;
            let requested = self.requested.entry(dependency).or_default();
            for &symbol in &import.symbols {
                let Some(&index) = self.modules[dependency].symbols.get(symbol) else {
                    return Err(ShaderComposeError::MissingSymbol {
                        module: dependency.into(),
                        symbol: symbol.into(),
                    });
                };
                requested.insert(index);
            }
        }
        self.visiting.pop();
        self.order.push(path);
        self.modules.insert(path, module);
        Ok(path)
    }

    fn emit(mut self, entry: &str) -> Result<String, ShaderComposeError> {
        let mut output = String::new();
        let mut body = String::new();
        let mut seen_directives = BTreeSet::new();
        let mut seen_symbols = BTreeMap::new();
        for path in self.order {
            let module = &self.modules[path];
            let selected = if path == entry || is_prelude(path) {
                (0..module.items.len()).collect()
            } else {
                module.dependencies(self.requested.remove(path).unwrap_or_default())
            };
            for index in selected {
                let item = &module.items[index];
                if let Some(symbol) = item.symbol
                    && let Some(first) = seen_symbols.insert(symbol, path)
                {
                    return Err(ShaderComposeError::DuplicateSymbol {
                        symbol: symbol.into(),
                        first: first.into(),
                        second: path.into(),
                    });
                }
                let tokens = &module.tokens[item.tokens.clone()];
                let source =
                    &module.source[tokens[0].offset..tokens.last().expect("nonempty item").end()];
                if item.directive {
                    if seen_directives
                        .insert(tokens.iter().map(|token| token.text).collect::<Vec<_>>())
                    {
                        output.push_str(source);
                        output.push('\n');
                    }
                } else {
                    body.push_str(source);
                    body.push('\n');
                }
            }
        }
        output.push_str(&body);
        Ok(output)
    }
}

#[derive(Debug)]
struct ShaderImport<'a> {
    path: String,
    symbols: Vec<&'a str>,
}

#[derive(Debug)]
struct ShaderItem<'a> {
    symbol: Option<&'a str>,
    directive: bool,
    tokens: Range<usize>,
}

#[derive(Debug)]
struct ParsedShader<'a> {
    source: &'a str,
    tokens: Vec<ShaderToken<'a>>,
    imports: Vec<ShaderImport<'a>>,
    items: Vec<ShaderItem<'a>>,
    symbols: BTreeMap<&'a str, usize>,
}

impl ParsedShader<'_> {
    fn dependencies(&self, mut selected: BTreeSet<usize>) -> BTreeSet<usize> {
        selected.extend(
            self.items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| item.symbol.is_none().then_some(index)),
        );
        let mut pending: Vec<_> = selected.iter().copied().collect();
        while let Some(index) = pending.pop() {
            for token in &self.tokens[self.items[index].tokens.clone()] {
                if let Some(&referenced) = self.symbols.get(token.text)
                    && selected.insert(referenced)
                {
                    pending.push(referenced);
                }
            }
        }
        selected
    }
}

#[derive(Debug, Clone, Copy)]
struct ShaderToken<'a> {
    text: &'a str,
    offset: usize,
}

impl ShaderToken<'_> {
    fn end(self) -> usize {
        self.offset + self.text.len()
    }
}

struct ShaderParser<'a> {
    path: &'a str,
    source: &'a str,
    tokens: Vec<ShaderToken<'a>>,
    cursor: usize,
}

impl<'a> ShaderParser<'a> {
    fn new(path: &'a str, source: &'a str) -> Result<Self, ShaderComposeError> {
        let mut tokens = Vec::new();
        let mut rest = source;
        while !rest.is_empty() {
            rest = rest.trim_start();
            let offset = source.len() - rest.len();
            let Some(first) = rest.chars().next() else {
                break;
            };
            if rest.starts_with("//") {
                rest = rest.find('\n').map_or("", |end| &rest[end..]);
                continue;
            }
            if let Some(tail) = rest.strip_prefix("/*") {
                let mut depth = 1_usize;
                rest = tail;
                while depth > 0 {
                    let opener = rest.find("/*");
                    let closer = rest.find("*/");
                    match (opener, closer) {
                        (Some(open), Some(close)) if open < close => {
                            rest = &rest[open + 2..];
                            depth += 1;
                        }
                        (_, Some(close)) => {
                            rest = &rest[close + 2..];
                            depth -= 1;
                        }
                        _ => {
                            return Err(ShaderComposeError::Syntax {
                                module: path.into(),
                                offset,
                                expected: "closing block comment",
                            });
                        }
                    }
                }
                continue;
            }
            let len = if rest.starts_with("::") {
                2
            } else if shader_identifier_start(first) || first.is_ascii_digit() {
                rest.find(|ch: char| !shader_identifier_start(ch) && !ch.is_ascii_digit())
                    .unwrap_or(rest.len())
            } else {
                first.len_utf8()
            };
            let (text, tail) = rest.split_at(len);
            tokens.push(ShaderToken { text, offset });
            rest = tail;
        }
        Ok(Self {
            path,
            source,
            tokens,
            cursor: 0,
        })
    }

    fn parse(
        mut self,
        features: ShaderFeatureFlags<'_>,
    ) -> Result<ParsedShader<'a>, ShaderComposeError> {
        let mut imports = Vec::new();
        let mut items = Vec::new();
        let mut symbols = BTreeMap::new();
        let mut scopes = Vec::new();
        let mut enabled = true;
        while self.peek().is_some() {
            if self.take("}") {
                enabled = scopes
                    .pop()
                    .ok_or_else(|| self.error("module declaration"))?;
                continue;
            }
            let mut include = enabled;
            let mut guarded = false;
            while self.peek() == Some("@")
                && self
                    .tokens
                    .get(self.cursor + 1)
                    .is_some_and(|token| token.text == "if")
            {
                self.cursor += 2;
                self.expect("(")?;
                let negate = self.take("!");
                let feature = self.identifier()?;
                self.expect(")")?;
                include &= features.enabled.contains(&feature) != negate;
                guarded = true;
            }
            if guarded && self.take("{") {
                scopes.push(enabled);
                enabled = include;
                continue;
            }
            if self.take("import") {
                let import = self.import()?;
                if include {
                    imports.push(import);
                }
            } else if !self.take(";") {
                let item = self.item()?;
                if include {
                    if let Some(symbol) = item.symbol
                        && symbols.insert(symbol, items.len()).is_some()
                    {
                        return Err(ShaderComposeError::DuplicateSymbol {
                            symbol: symbol.into(),
                            first: self.path.into(),
                            second: self.path.into(),
                        });
                    }
                    items.push(item);
                }
            }
        }
        if !scopes.is_empty() {
            return Err(self.error("}"));
        }
        Ok(ParsedShader {
            source: self.source,
            tokens: self.tokens,
            imports,
            items,
            symbols,
        })
    }

    fn import(&mut self) -> Result<ShaderImport<'a>, ShaderComposeError> {
        let mut path = self.identifier()?.to_owned();
        let mut symbols = Vec::new();
        while self.take("::") {
            if self.take("{") {
                loop {
                    symbols.push(self.identifier()?);
                    if self.take("}") {
                        break;
                    }
                    self.expect(",")?;
                    if self.take("}") {
                        break;
                    }
                }
                break;
            }
            path.push_str("::");
            path.push_str(self.identifier()?);
        }
        if symbols.is_empty() && !is_prelude(&path) {
            return Err(self.error("::{symbol, ...}"));
        }
        self.expect(";")?;
        Ok(ShaderImport { path, symbols })
    }

    fn item(&mut self) -> Result<ShaderItem<'a>, ShaderComposeError> {
        let start = self.cursor;
        while self.take("@") {
            self.identifier()?;
            if self.take("(") {
                self.close_group("(", ")")?;
            }
        }
        let kind = self.identifier()?;
        let directive = matches!(kind, "enable" | "requires" | "diagnostic");
        let symbol = match kind {
            "var" => {
                if self.take("<") {
                    self.close_group("<", ">")?;
                }
                Some(self.identifier()?)
            }
            "fn" | "struct" | "const" | "override" | "alias" => Some(self.identifier()?),
            "const_assert" | "enable" | "requires" | "diagnostic" => None,
            _ => return Err(self.error("WGSL module declaration")),
        };
        if matches!(kind, "fn" | "struct") {
            self.until("{")?;
            self.close_group("{", "}")?;
        } else {
            self.until(";")?;
        }
        Ok(ShaderItem {
            symbol,
            directive,
            tokens: start..self.cursor,
        })
    }

    fn close_group(&mut self, open: &str, close: &'static str) -> Result<(), ShaderComposeError> {
        let mut depth = 1_usize;
        while depth > 0 {
            match self.peek() {
                Some(token) if token == open => depth += 1,
                Some(token) if token == close => depth -= 1,
                Some(_) => {}
                None => return Err(self.error(close)),
            }
            self.cursor += 1;
        }
        Ok(())
    }

    fn until(&mut self, end: &'static str) -> Result<(), ShaderComposeError> {
        while !self.take(end) {
            if matches!(self.peek(), None | Some("}")) {
                return Err(self.error(end));
            }
            self.cursor += 1;
        }
        Ok(())
    }

    fn identifier(&mut self) -> Result<&'a str, ShaderComposeError> {
        let name = self
            .peek()
            .filter(|token| token.starts_with(shader_identifier_start))
            .ok_or_else(|| self.error("identifier"))?;
        self.cursor += 1;
        Ok(name)
    }

    fn expect(&mut self, text: &'static str) -> Result<(), ShaderComposeError> {
        self.take(text)
            .then_some(())
            .ok_or_else(|| self.error(text))
    }

    fn peek(&self) -> Option<&'a str> {
        self.tokens.get(self.cursor).map(|token| token.text)
    }

    fn take(&mut self, text: &str) -> bool {
        if self.peek() == Some(text) {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    fn error(&self, expected: &'static str) -> ShaderComposeError {
        ShaderComposeError::Syntax {
            module: self.path.into(),
            offset: self
                .tokens
                .get(self.cursor)
                .map_or(self.source.len(), |token| token.offset),
            expected,
        }
    }
}

fn shader_identifier_start(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphabetic() || !ch.is_ascii() && !ch.is_whitespace()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compose(modules: &[ShaderModuleSource<'_>]) -> Result<String, ShaderComposeError> {
        ShaderComposer::new(modules).compose("hud::main", ShaderFeatureFlags::default())
    }

    #[test]
    fn includes_private_dependencies_once_across_named_imports_and_guards() {
        let source = [
            ShaderModuleSource::new(
                "hud::main",
                r"
                /* ignore /* a nested comment */ import hud::missing; */
                import hud::left::{left};
                import hud::right::{right};
                @if(!unknown) { @if(unknown) import hud::missing::{none}; }
                fn entry() -> f32 { return left() + right(); }
            ",
            ),
            ShaderModuleSource::new(
                "hud::left",
                r"
                import fret::prelude;
                import hud::shared::{shared};
                fn left() -> f32 { return shared(); }
            ",
            ),
            ShaderModuleSource::new(
                "hud::right",
                r"
                import fret::prelude;
                import hud::shared::{shared};
                fn right() -> f32 { return shared(); }
            ",
            ),
            ShaderModuleSource::new(
                "hud::shared",
                r"
                const SHARED_GAIN: f32 = 0.6;
                fn shared() -> f32 { return SHARED_GAIN; }
                fn unused() -> f32 { return 0.0; }
            ",
            ),
        ];
        let output = compose(&source).unwrap();
        assert_eq!(output.matches("@group(0) @binding(1)").count(), 1);
        assert_eq!(output.matches("fn shared(").count(), 1);
        assert_eq!(output.matches("const SHARED_GAIN").count(), 1);
        assert!(!output.contains("fn unused("));
        assert!(!output.contains("hud::missing"));
        assert_eq!(
            output,
            compose(&source.into_iter().rev().collect::<Vec<_>>()).unwrap()
        );
    }

    #[test]
    fn reports_missing_modules_symbols_cycles_and_abi_collisions() {
        let main = ShaderModuleSource::new("hud::main", "import hud::dep::{gain};");
        assert_eq!(
            compose(&[main]),
            Err(ShaderComposeError::MissingModule {
                module: "hud::dep".into()
            })
        );
        let empty = ShaderModuleSource::new("hud::dep", "fn other() {}");
        assert_eq!(
            compose(&[main, empty]),
            Err(ShaderComposeError::MissingSymbol {
                module: "hud::dep".into(),
                symbol: "gain".into()
            })
        );
        let cyclic = ShaderModuleSource::new("hud::dep", "import hud::main::{entry}; fn gain() {}");
        assert_eq!(
            compose(&[main, cyclic]),
            Err(ShaderComposeError::ImportCycle {
                chain: ["hud::main", "hud::dep", "hud::main"]
                    .map(str::to_owned)
                    .to_vec()
            })
        );
        let colliding = ShaderModuleSource::new(
            "hud::main",
            "import fret::prelude; fn fret_quad_vertex() {}",
        );
        assert_eq!(
            compose(&[colliding]),
            Err(ShaderComposeError::DuplicateSymbol {
                symbol: "fret_quad_vertex".into(),
                first: "fret::prelude".into(),
                second: "hud::main".into()
            })
        );
    }
}
