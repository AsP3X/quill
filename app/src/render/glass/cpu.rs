//! The glass shader (`glass.frag`) on the processor, for a computer with no GPU and for `quill export
//! --cpu-glass`.
//!
//! The same inputs as the shader: its uniforms ([`Uniforms`]), and the backdrop and the rim as the GPU is
//! given them (gamma-encoded, premultiplied bytes), sampled as its sampler samples them (linear filtering, the
//! picture mirrored past its edges). Every pixel is worked out by the shader's own steps, in the same order, in
//! 32-bit floats, and written as the GPU writes it: rounded to bytes.
//!
//! One thing can't be matched: the shader's grain (`fract(sin(…) * 43758.5453)`) takes the sine of numbers in
//! the hundreds of thousands, which GPUs work out to fewer bits than the processor. The grain is at most half
//! a step of a byte either way, so a pixel can come out one step apart; nothing else differs.

use super::super::bake::Grid;
use crate::raster::Bitmap;

/// How many outlines the shader joins at most (`u_box0` to `u_box7`).
const OUTLINES: usize = 8;
/// The shader's `IOR`.
const IOR: f32 = 1.5;
/// The shader's `STEEPEST`.
const STEEPEST: f32 = 6.0;
/// The shader's `BASE`.
const BASE: f32 = 0.25;
/// The shader's `HAIRLINE`.
const HAIRLINE: f32 = 1.1;
/// The shader's `SHARP_RIM`.
const SHARP_RIM: f32 = 0.9;

/// The shader's uniforms, as the renderer sets them (`Builder::glass`).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Uniforms {
    /// Where the pane's centre is on the picture, in pixels, and the pixels per document unit: what turns
    /// `gl_FragCoord` into an offset from the centre in document units.
    pub frame: [f32; 3],
    /// The scale and offset that turn a document offset from the centre into texture coordinates on the
    /// backdrop and the rim.
    pub map: [f32; 4],
    /// `u_count`.
    pub count: f32,
    /// `u_merge`.
    pub merge: f32,
    /// `u_box0` to `u_box7`; those past `count` are zero, as the GPU's block leaves them.
    pub boxes: [[f32; 4]; OUTLINES],
    /// `u_round0` to `u_round7`.
    pub rounds: [[f32; 4]; OUTLINES],
    /// `u_turn`.
    pub turn: [f32; 4],
    /// `u_scale`.
    pub scale: f32,
    /// `u_bevel`.
    pub bevel: f32,
    /// `u_thickness`.
    pub thickness: f32,
    /// `u_refraction`.
    pub refraction: f32,
    /// `u_dispersion`.
    pub dispersion: f32,
    /// `u_saturation`.
    pub saturation: f32,
    /// `u_brightness`.
    pub brightness: f32,
    /// `u_tint`.
    pub tint: [f32; 4],
    /// `u_highlight`.
    pub highlight: f32,
    /// `u_light`.
    pub light: [f32; 2],
}

/// A picture as the GPU samples it: bytes, four a pixel, read as 0–1.
pub(super) struct Texture<'a> {
    pub rgba: &'a [u8],
    pub w: usize,
    pub h: usize,
}

impl Texture<'_> {
    /// The texel at `x`, `y`, with the picture mirrored past its edges (the sampler's `MirrorRepeat`).
    fn texel(&self, x: i64, y: i64) -> [f32; 4] {
        let mirror = |i: i64, n: usize| -> usize {
            let n = i64::try_from(n).unwrap_or(i64::MAX).max(1);
            let t = i.rem_euclid(2 * n);
            usize::try_from(if t < n { t } else { 2 * n - 1 - t }).unwrap_or(0)
        };
        let at = (mirror(y, self.h) * self.w + mirror(x, self.w)) * 4;
        self.rgba.get(at..at + 4).map_or([0.0; 4], |p| [0, 1, 2, 3].map(|i| f32::from(p[i]) / 255.0))
    }

    /// The colour at texture coordinates `uv` (0–1 across the picture), mixed from the four texels around it
    /// as linear filtering does: texel centres lie at half steps.
    #[expect(clippy::cast_possible_truncation, reason = "texel indices of pictures a few thousand pixels wide")]
    fn sample(&self, uv: [f32; 2]) -> [f32; 4] {
        let across = uv[0] * narrow(self.w) - 0.5;
        let down = uv[1] * narrow(self.h) - 0.5;
        let (left, top) = (across.floor(), down.floor());
        let (right_part, low_part) = (across - left, down - top);
        let (column, row) = (left as i64, top as i64);
        let upper = [self.texel(column, row), self.texel(column + 1, row)];
        let lower = [self.texel(column, row + 1), self.texel(column + 1, row + 1)];
        [0, 1, 2, 3].map(|k| mix(mix(upper[0][k], upper[1][k], right_part), mix(lower[0][k], lower[1][k], right_part), low_part))
    }
}

/// A count of pixels as a float.
#[expect(clippy::cast_precision_loss, reason = "pictures are far smaller than f32's exact range")]
fn narrow(pixels: usize) -> f32 {
    pixels as f32
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn length(v: [f32; 2]) -> f32 {
    (v[0] * v[0] + v[1] * v[1]).sqrt()
}

fn to_linear(c: f32) -> f32 {
    // `mix(c / 12.92, pow(…), step(0.04045, c))`: both sides are worked out, as on the GPU.
    let (low, high) = (c / 12.92, ((c + 0.055) / 1.055).powf(2.4));
    if c < 0.040_45 { low } else { high }
}

fn to_gamma(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    let (low, high) = (c * 12.92, 1.055 * c.powf(1.0 / 2.4) - 0.055);
    if c < 0.003_130_8 { low } else { high }
}

fn box_distance(p: [f32; 2], half: [f32; 2], radii: [f32; 4]) -> f32 {
    let r = if p[0] < 0.0 {
        if p[1] < 0.0 { radii[0] } else { radii[3] }
    } else if p[1] < 0.0 {
        radii[1]
    } else {
        radii[2]
    };
    let q = [p[0].abs() - half[0] + r, p[1].abs() - half[1] + r];
    q[0].max(q[1]).min(0.0) + length([q[0].max(0.0), q[1].max(0.0)]) - r
}

fn oval_distance(p: [f32; 2], half: [f32; 2]) -> f32 {
    let k0 = length([p[0] / half[0], p[1] / half[1]]);
    let k1 = length([p[0] / (half[0] * half[0]), p[1] / (half[1] * half[1])]);
    if k1 > 1e-6 { k0 * (k0 - 1.0) / k1 } else { -half[0].min(half[1]) }
}

fn shape_distance(p: [f32; 2], outline: [f32; 4], radii: [f32; 4]) -> f32 {
    let at = [p[0] - outline[0], p[1] - outline[1]];
    if radii[0] < 0.0 { oval_distance(at, [outline[2], outline[3]]) } else { box_distance(at, [outline[2], outline[3]], radii) }
}

fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    if k <= 1e-3 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

impl Uniforms {
    /// The shader's `edge_distance`.
    // Human: as in the shader, outline i joins when `u_count` is above i - 0.5, which takes one outline more
    // than the pane has: an all-zero one, a point at the centre, which only matters where it is closer than
    // the merge distance to the edge (never, for a pane wider than that). Kept, so the two agree.
    fn edge_distance(&self, p: [f32; 2]) -> f32 {
        let mut d = shape_distance(p, self.boxes[0], self.rounds[0]);
        for (index, (outline, radii)) in self.boxes.iter().zip(&self.rounds).enumerate().skip(1) {
            if self.count > narrow(index) - 0.5 {
                d = smooth_min(d, shape_distance(p, *outline, *radii), self.merge);
            }
        }
        d
    }

    /// The shader's `behind`: what is behind at a document offset from the centre, in linear light.
    fn behind(&self, soft: &Texture<'_>, rim: &Texture<'_>, at: [f32; 2], sharp: f32) -> [f32; 4] {
        let uv = [at[0] * self.map[0] + self.map[2], at[1] * self.map[1] + self.map[3]];
        let (a, b) = (soft.sample(uv), rim.sample(uv));
        let c = [0, 1, 2, 3].map(|i| mix(a[i], b[i], sharp));
        let alpha = c[3].max(1e-4);
        [to_linear(c[0] / alpha) * c[3], to_linear(c[1] / alpha) * c[3], to_linear(c[2] / alpha) * c[3], c[3]]
    }

    /// The shader's `main` for the pixel at `x`, `y` of the picture: premultiplied, gamma-encoded, 0–1.
    fn pixel(&self, soft: &Texture<'_>, rim: &Texture<'_>, column: usize, row: usize) -> [f32; 4] {
        // `gl_FragCoord` is the pixel's centre; the wrapper of `shader::convert` makes it document units, y up.
        let coord = [(narrow(column) + 0.5 - self.frame[0]) / self.frame[2], (self.frame[1] - (narrow(row) + 0.5)) / self.frame[2]];
        let offset = [coord[0], -coord[1]];
        let turn = self.turn;
        let p = [turn[0] * offset[0] + turn[2] * offset[1], turn[1] * offset[0] + turn[3] * offset[1]];
        let dist = self.edge_distance(p);
        let cover = (0.5 - dist * self.scale).clamp(0.0, 1.0);
        if cover <= 0.0 {
            return [0.0; 4];
        }
        let e = (0.5 / self.scale).max(0.02);
        let slope_of = [
            self.edge_distance([p[0] + e, p[1]]) - self.edge_distance([p[0] - e, p[1]]),
            self.edge_distance([p[0], p[1] + e]) - self.edge_distance([p[0], p[1] - e]),
        ];
        let steep = length(slope_of);
        let out_layer = if steep > 1e-5 { [slope_of[0] / steep, slope_of[1] / steep] } else { [0.0; 2] };
        let outward = [turn[0] * out_layer[0] + turn[1] * out_layer[1], turn[2] * out_layer[0] + turn[3] * out_layer[1]];

        let inside = (-dist).max(0.0);
        let x = if self.bevel > 1e-3 { (inside / self.bevel).clamp(0.0, 1.0) } else { 1.0 };
        let k = 1.0 - x;
        let k4 = k * k * k * k;
        let height = (1.0 - k4).max(0.0).powf(0.25);
        let slope = if self.bevel > 1e-3 { (self.thickness / self.bevel) * k * k * k / (1.0 - k4).max(1e-4).powf(0.75) } else { 0.0 };
        let slope = slope.min(STEEPEST);
        let depth = (height * (1.0 - BASE) + BASE) * self.thickness * self.refraction;

        let sharp = SHARP_RIM * k * k.sqrt();
        let at = |ior: f32| {
            let bent = bend(slope, ior) * depth;
            [offset[0] - outward[0] * bent, offset[1] - outward[1] * bent]
        };
        let mut glass = if self.dispersion > 1e-3 {
            let split = 0.12 * self.dispersion;
            let red = self.behind(soft, rim, at(IOR - split), sharp);
            let green = self.behind(soft, rim, at(IOR), sharp);
            let blue = self.behind(soft, rim, at(IOR + split), sharp);
            [red[0], green[1], blue[2], green[3]]
        } else {
            self.behind(soft, rim, at(IOR), sharp)
        };

        let grey = glass[0] * 0.2126 + glass[1] * 0.7152 + glass[2] * 0.0722;
        for c in &mut glass[..3] {
            *c = mix(grey, *c, self.saturation).max(0.0);
        }
        let lift = self.brightness * glass[3];
        for c in &mut glass[..3] {
            *c = (*c + lift).clamp(0.0, 1.0);
        }
        let tint = self.tint;
        glass = [mix(glass[0], tint[0], tint[3]), mix(glass[1], tint[1], tint[3]), mix(glass[2], tint[2], tint[3]), mix(glass[3], 1.0, tint[3])];

        let facing = outward[0] * self.light[0] + outward[1] * self.light[1];
        let key = facing.max(0.0);
        let fill = (-facing).max(0.0);
        let shine = key * key + 0.45 * fill * fill;
        let up = 1.0 / (1.0 + slope * slope).sqrt();
        let fresnel = (1.0 - up).powf(3.0);
        let hairline = 1.0 - smoothstep(0.0, HAIRLINE, inside);
        let band = k * k;
        let light = self.highlight * (hairline * (0.16 + 0.84 * shine) + band * (0.10 * fresnel + 0.22 * shine * fresnel));
        let shade = 0.10 * self.highlight * band * (1.0 - hairline) * fill;
        for c in &mut glass[..3] {
            *c *= 1.0 - shade;
        }
        glass = [
            glass[0] + light * (1.0 - glass[0]),
            glass[1] + light * (1.0 - glass[1]),
            glass[2] + light * (1.0 - glass[2]),
            glass[3] + light * (1.0 - glass[3]),
        ];

        let alpha_in = glass[3].max(1e-4);
        let grain = [offset[0] * self.scale, offset[1] * self.scale];
        let noise = fract((grain[0] * 12.9898 + grain[1] * 78.233).sin() * 43_758.547) - 0.5;
        let straight = [0, 1, 2].map(|i| (to_gamma(glass[i] / alpha_in) + noise / 255.0).clamp(0.0, 1.0));
        let alpha = glass[3] * cover;
        [straight[0] * alpha, straight[1] * alpha, straight[2] * alpha, alpha]
    }
}

/// GLSL's `fract`: what is left above the largest whole number not above it, also below zero.
fn fract(v: f32) -> f32 {
    v - v.floor()
}

/// The shader's `bend`.
fn bend(slope: f32, ior: f32) -> f32 {
    let sin_i = slope / (1.0 + slope * slope).sqrt();
    let sin_t = sin_i / ior;
    let tan_t = sin_t / (1.0 - sin_t * sin_t).max(1e-4).sqrt();
    (slope - tan_t) / (1.0 + slope * tan_t)
}

/// The glass shader run on the processor over a picture on `grid`, from the backdrop and the rim as the GPU is
/// given them: the bytes the GPU would hand back, as a bitmap.
// Agent: SPAWNS a scoped thread for each processor (one band of rows each) and BLOCKS until all are done.
pub(super) fn draw(uniforms: &Uniforms, grid: &Grid, soft: &Texture<'_>, rim: &Texture<'_>) -> Bitmap {
    let (w, h) = (grid.w, grid.h);
    let mut bytes = vec![0_u8; w * h * 4];
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get).clamp(1, 64);
    let rows = h.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (band, chunk) in bytes.chunks_mut(rows * w * 4).enumerate() {
            scope.spawn(move || {
                for (index, out) in chunk.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (x, y) = (index % w, band * rows + index / w);
                    // Written to an 8-bit target as the GPU writes it: rounded to the nearest step.
                    *out = uniforms.pixel(soft, rim, x, y).map(crate::raster::byte);
                }
            });
        }
    });
    Bitmap::from_bytes(w, h, &bytes).unwrap_or_else(|| grid.bitmap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sampler_mixes_four_texels_and_mirrors_the_picture_past_its_edges() {
        // Two pixels side by side: black and white, one row.
        let rgba = [0, 0, 0, 255, 255, 255, 255, 255];
        let picture = Texture { rgba: &rgba, w: 2, h: 1 };
        // Texel centres lie at a quarter and three quarters across.
        assert!((picture.sample([0.25, 0.5])[0]).abs() < 1e-6);
        assert!((picture.sample([0.5, 0.5])[0] - 0.5).abs() < 1e-6);
        assert!((picture.sample([0.75, 0.5])[0] - 1.0).abs() < 1e-6);
        // Past the right edge the picture mirrors: white again, then black.
        assert!((picture.sample([1.0, 0.5])[0] - 1.0).abs() < 1e-6);
        assert!((picture.sample([1.25, 0.5])[0] - 1.0).abs() < 1e-6);
        assert!((picture.sample([1.75, 0.5])[0]).abs() < 1e-6);
        assert!((picture.sample([-0.25, 0.5])[0]).abs() < 1e-6);
    }

    #[test]
    fn the_shaders_small_functions_give_what_glsl_gives() {
        assert!((smoothstep(0.0, 1.1, 0.55) - 0.5).abs() < 1e-6);
        assert!((to_gamma(to_linear(0.5)) - 0.5).abs() < 1e-5);
        assert!((fract(-1.25) - 0.75).abs() < 1e-6);
        // Straight down through a flat top nothing bends; the steeper the rim, the further.
        assert!(bend(0.0, IOR).abs() < 1e-6 && bend(1.0, IOR) > 0.0 && bend(3.0, IOR) > bend(1.0, IOR));
        // A 40 × 20 box with round corners of 10: the centre is 10 inside, a point 5 right of the edge 5 out.
        assert!((box_distance([0.0, 0.0], [20.0, 10.0], [10.0; 4]) + 10.0).abs() < 1e-5);
        assert!((box_distance([25.0, 0.0], [20.0, 10.0], [10.0; 4]) - 5.0).abs() < 1e-5);
    }

    #[test]
    #[ignore = "a timing, not a check: cargo test --release -- --ignored --nocapture the_port_alone"]
    fn the_port_alone_draws_a_screen_of_glass_in_this_long() {
        use pen_doc::geom::Point;
        // A 1440 × 900 pane with round corners at 2x, over a backdrop as big, with the default glass numbers.
        let (w, h) = (2880, 1800);
        let grid = Grid { origin: Point::new(0.0, 0.0), scale: 2.0, w, h, fine: 1 };
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [u8::try_from(i % 251).unwrap(), 128, u8::try_from(i % 241).unwrap(), 255]).collect();
        let backdrop = Texture { rgba: &rgba, w, h };
        let mut boxes = [[0.0; 4]; OUTLINES];
        boxes[0] = [0.0, 0.0, 720.0, 450.0];
        let mut rounds = [[0.0; 4]; OUTLINES];
        rounds[0] = [40.0; 4];
        let uniforms = Uniforms {
            frame: [1440.0, 900.0, 2.0],
            map: [1.0 / 1440.0, 1.0 / 900.0, 0.5, 0.5],
            count: 1.0,
            merge: 0.0,
            boxes,
            rounds,
            turn: [1.0, 0.0, 0.0, 1.0],
            scale: 2.0,
            bevel: 20.0,
            thickness: 20.0,
            refraction: 1.0,
            dispersion: 0.5,
            saturation: 1.5,
            brightness: 0.05,
            tint: [1.0, 1.0, 1.0, 0.1],
            highlight: 1.0,
            light: [-0.7, -0.7],
        };
        let started = std::time::Instant::now();
        let drawn = draw(&uniforms, &grid, &backdrop, &backdrop);
        let took = started.elapsed();
        assert_eq!((drawn.w, drawn.h), (w, h));
        {
            eprintln!(
                "the port drew {w} × {h} pixels of glass in {took:.2?} on {} threads",
                std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
            );
        }
    }
}
