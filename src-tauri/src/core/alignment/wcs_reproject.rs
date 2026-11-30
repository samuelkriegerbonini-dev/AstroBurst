use std::ops::Range;

use ndarray::{s, Array2};
use rayon::prelude::*;

use crate::core::analysis::star_detection::detect_stars;
use crate::core::astrometry::wcs::{WcsKind, WcsTransform};
use crate::core::imaging::resample::{box_reduce, compute_wcs_updates};
use crate::core::imaging::sampling::{bicubic_sample, bicubic_with_weights, bilinear_sample, bilinear_with_weights};
use crate::math::exact_median_f64;
use crate::math::polygon::{Point, SmallPolygon};
use crate::types::header::HduHeader;

pub const MAP_STEP_PX: usize = 8;
pub const MAP_TOLERANCE_PX: f64 = 1e-3;
const SLIVER_WEIGHT: f64 = 1e-6;
pub const REF_TIE_TOLERANCE: f64 = 0.005;
pub const PREFILTER_MIN_RATIO: f64 = 1.5;
const RESIDUAL_MIN_STARS: usize = 4;
const RESIDUAL_WINDOW_PX: usize = 512;
const RESIDUAL_WINDOW_GRID: usize = 3;
const RESIDUAL_DETECTION_SIGMA: f64 = 5.0;
const RESIDUAL_REFERENCE_STARS: usize = 30;
const RESIDUAL_MATCH_PX: f64 = 3.0;
const RESIDUAL_AGREEMENT_PX: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReprojectReport {
    pub scale_ratio: f64,
    pub rotation_deg: f64,
    pub area_ratio: f64,
    pub coverage: f64,
    pub prefilter_k: usize,
    pub wcs_kind: WcsKind,
}

pub(crate) struct CoarseMap {
    origin: (f64, f64),
    step: f64,
    nodes_x: usize,
    nodes_y: usize,
    sx: Vec<f64>,
    sy: Vec<f64>,
}

fn node_count(len: usize, step: usize) -> usize {
    if len == 0 {
        1
    } else {
        (len - 1).div_ceil(step) + 1
    }
}

#[inline]
fn weighted(value: f64, weight: f64) -> f64 {
    if weight == 0.0 {
        0.0
    } else {
        value * weight
    }
}

fn mapped(target_wcs: &WcsTransform, reference_wcs: &WcsTransform, points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let sky: Vec<(f64, f64)> = reference_wcs
        .pixel_to_world_batch(points)
        .into_iter()
        .map(|c| (c.ra, c.dec))
        .collect();
    target_wcs.world_to_pixel_batch(&sky)
}

impl CoarseMap {
    fn build(target_wcs: &WcsTransform, reference_wcs: &WcsTransform, out_rows: usize, out_cols: usize) -> CoarseMap {
        Self::build_at(target_wcs, reference_wcs, (0.0, 0.0), out_rows, out_cols, MAP_STEP_PX)
    }

    fn build_at(
        target_wcs: &WcsTransform,
        reference_wcs: &WcsTransform,
        origin: (f64, f64),
        rows: usize,
        cols: usize,
        step: usize,
    ) -> CoarseMap {
        let nodes_x = node_count(cols, step);
        let nodes_y = node_count(rows, step);
        let nodes: Vec<(f64, f64)> = (0..nodes_y)
            .flat_map(|j| (0..nodes_x).map(move |i| (origin.0 + (i * step) as f64, origin.1 + (j * step) as f64)))
            .collect();
        let (sx, sy) = mapped(target_wcs, reference_wcs, &nodes).into_iter().unzip();
        CoarseMap { origin, step: step as f64, nodes_x, nodes_y, sx, sy }
    }

    pub(crate) fn within(
        target_wcs: &WcsTransform,
        reference_wcs: &WcsTransform,
        origin: (f64, f64),
        rows: usize,
        cols: usize,
        tolerance_px: f64,
    ) -> CoarseMap {
        let mut step = MAP_STEP_PX;
        loop {
            let map = Self::build_at(target_wcs, reference_wcs, origin, rows, cols, step);
            if step == 1 || map.midpoint_error(target_wcs, reference_wcs) <= tolerance_px {
                return map;
            }
            step /= 2;
        }
    }

    fn midpoint_error(&self, target_wcs: &WcsTransform, reference_wcs: &WcsTransform) -> f64 {
        let (origin, step) = (self.origin, self.step);
        let midpoints: Vec<(f64, f64)> = (0..self.nodes_y.saturating_sub(1))
            .flat_map(|j| {
                (0..self.nodes_x.saturating_sub(1))
                    .map(move |i| (origin.0 + (i as f64 + 0.5) * step, origin.1 + (j as f64 + 0.5) * step))
            })
            .collect();
        midpoints
            .iter()
            .zip(mapped(target_wcs, reference_wcs, &midpoints))
            .map(|(&(x, y), (ex, ey))| {
                let (ix, iy) = self.sample(x, y);
                (ix - ex).hypot(iy - ey)
            })
            .filter(|error| error.is_finite())
            .fold(0.0, f64::max)
    }

    pub(crate) fn sample(&self, x: f64, y: f64) -> (f64, f64) {
        let step = self.step;
        let gx = (x - self.origin.0) / step;
        let gy = (y - self.origin.1) / step;
        let i0 = (gx.floor().max(0.0) as usize).min(self.nodes_x - 1);
        let j0 = (gy.floor().max(0.0) as usize).min(self.nodes_y - 1);
        let i1 = (i0 + 1).min(self.nodes_x - 1);
        let j1 = (j0 + 1).min(self.nodes_y - 1);
        let fx = gx - i0 as f64;
        let fy = gy - j0 as f64;
        let w00 = (1.0 - fx) * (1.0 - fy);
        let w10 = fx * (1.0 - fy);
        let w01 = (1.0 - fx) * fy;
        let w11 = fx * fy;
        let k00 = j0 * self.nodes_x + i0;
        let k10 = j0 * self.nodes_x + i1;
        let k01 = j1 * self.nodes_x + i0;
        let k11 = j1 * self.nodes_x + i1;
        let lerp = |v: &[f64]| {
            weighted(v[k00], w00) + weighted(v[k10], w10) + weighted(v[k01], w01) + weighted(v[k11], w11)
        };
        (lerp(&self.sx), lerp(&self.sy))
    }
}

fn grid_report(target_wcs: &WcsTransform, reference_wcs: &WcsTransform, finite: usize, total: usize) -> ReprojectReport {
    ReprojectReport {
        scale_ratio: target_wcs.pixel_scale_arcsec() / reference_wcs.pixel_scale_arcsec(),
        rotation_deg: relative_rotation_deg(target_wcs, reference_wcs),
        area_ratio: pixel_area_ratio(reference_wcs, target_wcs),
        coverage: if total == 0 { 0.0 } else { finite as f64 / total as f64 },
        prefilter_k: 1,
        wcs_kind: target_wcs.kind(),
    }
}

type Sampler = fn(&[f32], usize, usize, f64, f64) -> f32;

fn resample_through(
    target: &Array2<f32>,
    target_wcs: &WcsTransform,
    reference_wcs: &WcsTransform,
    out_rows: usize,
    out_cols: usize,
    build_map: impl FnOnce() -> CoarseMap,
    sampler: Sampler,
) -> (Array2<f32>, ReprojectReport) {
    let (rows, cols) = target.dim();
    let total = out_rows * out_cols;
    let mut buf = vec![f32::NAN; total];
    let mut finite = 0usize;
    if rows > 0 && cols > 0 && total > 0 {
        let standard = target.as_standard_layout();
        let slice = standard.as_slice().expect("standard layout is contiguous");
        let map = build_map();
        let max_x = cols as f64 - 0.5;
        let max_y = rows as f64 - 0.5;
        finite = buf
            .par_chunks_mut(out_cols)
            .enumerate()
            .map(|(y, row)| {
                let mut count = 0usize;
                for (x, px) in row.iter_mut().enumerate() {
                    let (sx, sy) = map.sample(x as f64, y as f64);
                    if sx >= -0.5 && sy >= -0.5 && sx <= max_x && sy <= max_y {
                        let v = sampler(slice, rows, cols, sy, sx);
                        *px = v;
                        if v.is_finite() {
                            count += 1;
                        }
                    }
                }
                count
            })
            .sum();
    }
    let image = Array2::from_shape_vec((out_rows, out_cols), buf).expect("buffer matches the output shape");
    (image, grid_report(target_wcs, reference_wcs, finite, total))
}

pub fn reproject_to_grid(
    target: &Array2<f32>,
    target_wcs: &WcsTransform,
    reference_wcs: &WcsTransform,
    out_rows: usize,
    out_cols: usize,
) -> (Array2<f32>, ReprojectReport) {
    let build_map = || CoarseMap::build(target_wcs, reference_wcs, out_rows, out_cols);
    resample_through(target, target_wcs, reference_wcs, out_rows, out_cols, build_map, bicubic_sample)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpolation {
    Bilinear,
    Bicubic,
}

pub fn reproject_to_grid_with(
    target: &Array2<f32>,
    target_wcs: &WcsTransform,
    reference_wcs: &WcsTransform,
    out_rows: usize,
    out_cols: usize,
    interpolation: Interpolation,
) -> (Array2<f32>, ReprojectReport) {
    let build_map = || CoarseMap::within(target_wcs, reference_wcs, (0.0, 0.0), out_rows, out_cols, MAP_TOLERANCE_PX);
    let sampler: Sampler = match interpolation {
        Interpolation::Bilinear => bilinear_sample,
        Interpolation::Bicubic => bicubic_sample,
    };
    resample_through(target, target_wcs, reference_wcs, out_rows, out_cols, build_map, sampler)
}

fn overlap_mean(slice: &[f32], rows: usize, cols: usize, quad: &[Point; 4]) -> Option<(f32, f32)> {
    overlap_mean_with(slice, rows, cols, quad, |_, _| {})
}

fn longest_edge(quad: &[Point; 4]) -> f64 {
    (0..4).map(|i| (quad[(i + 1) % 4][0] - quad[i][0]).hypot(quad[(i + 1) % 4][1] - quad[i][1])).fold(0.0, f64::max)
}

fn overlap_mean_with(slice: &[f32], rows: usize, cols: usize, quad: &[Point; 4], mut include: impl FnMut(usize, f64)) -> Option<(f32, f32)> {
    if quad.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
        return None;
    }
    let polygon = SmallPolygon::new(quad);
    let full = polygon.area();
    if !(full > 0.0) {
        return None;
    }
    let span = |axis: usize| {
        let low = quad.iter().map(|p| p[axis]).fold(f64::INFINITY, f64::min);
        let high = quad.iter().map(|p| p[axis]).fold(f64::NEG_INFINITY, f64::max);
        ((low + 0.5).floor() as i64, (high + 0.5).ceil() as i64 - 1)
    };
    let ((x0, x1), (y0, y1)) = (span(0), span(1));
    let (x0, x1) = (x0.max(0), x1.min(cols as i64 - 1));
    let (y0, y1) = (y0.max(0), y1.min(rows as i64 - 1));
    let (mut weighted, mut covered, mut holed) = (0.0f64, 0.0f64, false);
    for iy in y0..=y1 {
        let band = polygon.clip_band(1, iy as f64 - 0.5, iy as f64 + 0.5);
        if band.is_empty() {
            continue;
        }
        for ix in x0..=x1 {
            let piece = band.clip_band(0, ix as f64 - 0.5, ix as f64 + 0.5).area();
            if piece <= 0.0 {
                continue;
            }
            let index = iy as usize * cols + ix as usize;
            let value = slice[index];
            if value.is_finite() {
                weighted += piece * value as f64;
                covered += piece;
            } else if piece <= MAP_TOLERANCE_PX * longest_edge(quad) {
                continue;
            } else {
                holed = true;
            }
            include(index, piece);
        }
    }
    if holed {
        return Some((f32::NAN, (covered / full) as f32));
    }
    (covered > 0.0).then(|| ((weighted / covered) as f32, (covered / full) as f32))
}

#[derive(Clone, Copy)]
pub(crate) struct CompanionInput<'a> {
    pub variance: Option<&'a Array2<f64>>,
    pub dq: Option<&'a Array2<u32>>,
    pub no_data_dq: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NoiseCorrelation {
    pub map: Array2<f32>,
    pub factor: f64,
}

impl NoiseCorrelation {
    pub(crate) fn identity() -> Self {
        Self { map: Array2::ones((1, 1)), factor: 1.0 }
    }
}

pub(crate) fn smallest_odd_support(map: &Array2<f32>) -> Array2<f32> {
    let half = map.nrows() / 2;
    let reach = map
        .indexed_iter()
        .filter(|(_, value)| **value != 0.0)
        .map(|((y, x), _)| y.abs_diff(half).max(x.abs_diff(half)))
        .max()
        .unwrap_or(0)
        .min(half);
    map.slice(s![half - reach..=half + reach, half - reach..=half + reach]).to_owned()
}

pub(crate) struct CompanionMaps {
    pub variance: Option<Array2<f64>>,
    pub dq: Array2<u32>,
    pub noise: NoiseCorrelation,
}

const NOISE_BAND_ROWS: usize = 32;
const NOISE_EXTENT_SAMPLES: usize = 9;
const NOISE_EXTENT_TOLERANCE: f64 = 1e-6;
const BILINEAR_TAP_SPAN: f64 = 2.0;
const BICUBIC_TAP_SPAN: f64 = 4.0;

fn output_extent_per_input_pixel(map: &CoarseMap, rows: usize, cols: usize) -> f64 {
    if rows < 2 || cols < 2 {
        return 0.0;
    }
    let lattice = |len: usize| (0..NOISE_EXTENT_SAMPLES).map(move |i| (i * (len - 2)) as f64 / (NOISE_EXTENT_SAMPLES - 1) as f64);
    let mut extent = 0.0f64;
    for y in lattice(rows) {
        for x in lattice(cols) {
            let (x0, y0) = map.sample(x, y);
            let (x1, y1) = map.sample(x + 1.0, y);
            let (x2, y2) = map.sample(x, y + 1.0);
            let jacobian = [[x1 - x0, x2 - x0], [y1 - y0, y2 - y0]];
            let det = det(&jacobian).abs();
            if !(det > 0.0) || !det.is_finite() {
                continue;
            }
            let along_x = (jacobian[1][1].abs() + jacobian[0][1].abs()) / det;
            let along_y = (jacobian[1][0].abs() + jacobian[0][0].abs()) / det;
            extent = extent.max(along_x).max(along_y);
        }
    }
    extent
}

fn interpolation_noise_half_width(interpolation: Interpolation, extent: f64) -> usize {
    let span = match interpolation {
        Interpolation::Bilinear => BILINEAR_TAP_SPAN,
        Interpolation::Bicubic => BICUBIC_TAP_SPAN,
    };
    ((span * extent - NOISE_EXTENT_TOLERANCE).ceil().max(1.0) as usize) - 1
}

fn exact_noise_half_width(extent: f64) -> usize {
    ((extent - NOISE_EXTENT_TOLERANCE).ceil().max(1.0)) as usize
}

fn tap_dot(a: &[(usize, f64)], b: &[(usize, f64)]) -> f64 {
    let (mut i, mut j, mut sum) = (0, 0, 0.0);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                sum += a[i].1 * b[j].1;
                i += 1;
                j += 1;
            }
        }
    }
    sum
}

struct NoiseSums {
    half: usize,
    cross: Vec<f64>,
    pairs: Vec<usize>,
    squares: f64,
    finite: usize,
}

impl NoiseSums {
    fn new(half: usize) -> Self {
        let cells = (half + 1) * (2 * half + 1);
        Self { half, cross: vec![0.0; cells], pairs: vec![0; cells], squares: 0.0, finite: 0 }
    }

    fn cell(&self, dy: usize, dx: isize) -> usize {
        dy * (2 * self.half + 1) + (dx + self.half as isize) as usize
    }

    fn merge(mut self, other: Self) -> Self {
        for (sum, add) in self.cross.iter_mut().zip(&other.cross) {
            *sum += add;
        }
        for (count, add) in self.pairs.iter_mut().zip(&other.pairs) {
            *count += add;
        }
        self.squares += other.squares;
        self.finite += other.finite;
        self
    }
}

fn band_noise_sums(band: Range<usize>, kept: (&Range<usize>, &Range<usize>), half: usize, taps: &(impl Fn(usize, usize, &mut Vec<(usize, f64)>) + Sync)) -> NoiseSums {
    let (kept_rows, cols) = kept;
    let rows = band.start..(band.end + half).min(kept_rows.end);
    let width = cols.len();
    let mut offsets = Vec::with_capacity(rows.len() * width + 1);
    offsets.push(0usize);
    let mut entries: Vec<(usize, f64)> = Vec::new();
    let mut scratch = Vec::new();
    for y in rows.clone() {
        for x in cols.clone() {
            scratch.clear();
            taps(y, x, &mut scratch);
            scratch.sort_unstable_by_key(|(index, _)| *index);
            entries.extend_from_slice(&scratch);
            offsets.push(entries.len());
        }
    }
    let taps_of = |y: usize, x: usize| -> &[(usize, f64)] {
        let i = (y - rows.start) * width + (x - cols.start);
        &entries[offsets[i]..offsets[i + 1]]
    };
    let mut sums = NoiseSums::new(half);
    for y in band {
        for x in cols.clone() {
            let own = taps_of(y, x);
            if own.is_empty() {
                continue;
            }
            sums.finite += 1;
            sums.squares += own.iter().map(|(_, weight)| weight * weight).sum::<f64>();
            for dy in 0..=half {
                let qy = y + dy;
                if qy >= rows.end {
                    break;
                }
                let first_dx = if dy == 0 { 1 } else { -(half as isize) };
                for dx in first_dx..=half as isize {
                    let qx = x as isize + dx;
                    if qx < cols.start as isize || qx >= cols.end as isize {
                        continue;
                    }
                    let other = taps_of(qy, qx as usize);
                    if other.is_empty() {
                        continue;
                    }
                    let cell = sums.cell(dy, dx);
                    sums.cross[cell] += tap_dot(own, other);
                    sums.pairs[cell] += 1;
                }
            }
        }
    }
    sums
}

fn noise_correlation(dims: (usize, usize), border_crop: usize, half: usize, taps: impl Fn(usize, usize, &mut Vec<(usize, f64)>) + Sync) -> NoiseCorrelation {
    let (rows, cols) = (border_crop..dims.0.saturating_sub(border_crop), border_crop..dims.1.saturating_sub(border_crop));
    let bands: Vec<usize> = rows.clone().step_by(NOISE_BAND_ROWS).collect();
    let sums = bands
        .into_par_iter()
        .map(|y0| band_noise_sums(y0..(y0 + NOISE_BAND_ROWS).min(rows.end), (&rows, &cols), half, &taps))
        .collect::<Vec<NoiseSums>>()
        .into_iter()
        .fold(NoiseSums::new(half), NoiseSums::merge);
    if sums.finite == 0 {
        return NoiseCorrelation { factor: f64::NAN, ..NoiseCorrelation::identity() };
    }
    let mean_squares = sums.squares / sums.finite as f64;
    let mut map = Array2::zeros((2 * half + 1, 2 * half + 1));
    map[[half, half]] = 1.0;
    for dy in 0..=half {
        for dx in -(half as isize)..=half as isize {
            if dy == 0 && dx <= 0 {
                continue;
            }
            let cell = sums.cell(dy, dx);
            if sums.pairs[cell] == 0 {
                continue;
            }
            let value = (sums.cross[cell] / sums.pairs[cell] as f64 / mean_squares) as f32;
            map[[half + dy, (half as isize + dx) as usize]] = value;
            map[[half - dy, (half as isize - dx) as usize]] = value;
        }
    }
    NoiseCorrelation { map: smallest_odd_support(&map), factor: 1.0 / mean_squares.sqrt() }
}

impl CompanionInput<'_> {
    fn variance_at(&self, index: usize, cols: usize) -> f64 {
        self.variance.map_or(0.0, |plane| {
            let value = plane[[index / cols, index % cols]];
            if value.is_finite() && value >= 0.0 { value } else { f64::NAN }
        })
    }

    fn dq_at(&self, index: usize, cols: usize) -> u32 {
        self.dq.map_or(0, |plane| plane[[index / cols, index % cols]])
    }
}

fn companion_maps(dims: (usize, usize), input: CompanionInput<'_>, sample: impl Fn(usize, usize) -> (f64, u32) + Sync) -> (Option<Array2<f64>>, Array2<u32>) {
    let (rows, cols) = dims;
    let mut variance = input.variance.map(|_| vec![f64::NAN; rows * cols]);
    let mut dq = vec![input.no_data_dq; rows * cols];
    if rows > 0 && cols > 0 {
        let variance_rows: Vec<Option<&mut [f64]>> = match variance.as_mut() {
            Some(values) => values.chunks_mut(cols).map(Some).collect(),
            None => (0..rows).map(|_| None).collect(),
        };
        dq.par_chunks_mut(cols).zip(variance_rows.into_par_iter()).enumerate().for_each(|(y, (bits, mut variance))| {
            for (x, output) in bits.iter_mut().enumerate() {
                let (value, flags) = sample(y, x);
                *output = flags;
                if let Some(row) = variance.as_mut() {
                    row[x] = value;
                }
            }
        });
    }
    (
        variance.map(|values| Array2::from_shape_vec(dims, values).expect("variance matches the output shape")),
        Array2::from_shape_vec(dims, dq).expect("DQ matches the output shape"),
    )
}

pub(crate) fn reproject_interpolated_companions(
    science: &Array2<f32>,
    input: CompanionInput<'_>,
    source_wcs: &WcsTransform,
    reference_wcs: &WcsTransform,
    dims: (usize, usize),
    interpolation: Interpolation,
    border_crop: usize,
) -> CompanionMaps {
    let (rows, cols) = science.dim();
    let standard = science.as_standard_layout();
    let slice = standard.as_slice().expect("standard layout is contiguous");
    let map = CoarseMap::within(source_wcs, reference_wcs, (0.0, 0.0), dims.0, dims.1, MAP_TOLERANCE_PX);
    let sampled_at = |y: usize, x: usize| {
        let (sx, sy) = map.sample(x as f64, y as f64);
        if rows == 0 || cols == 0 || !(sx >= -0.5 && sy >= -0.5 && sx <= cols as f64 - 0.5 && sy <= rows as f64 - 0.5) {
            return None;
        }
        Some(match interpolation {
            Interpolation::Bilinear => bilinear_with_weights(slice, rows, cols, sy, sx),
            Interpolation::Bicubic => bicubic_with_weights(slice, rows, cols, sy, sx),
        })
    };
    let (variance, dq) = companion_maps(dims, input, |y, x| {
        let Some(sampled) = sampled_at(y, x) else {
            return (f64::NAN, input.no_data_dq);
        };
        let mut variance = 0.0;
        let mut dq = 0;
        for (index, weight) in sampled.weights() {
            let overlaps = weight.abs() > SLIVER_WEIGHT;
            let pixel_variance = input.variance_at(index, cols);
            if overlaps || pixel_variance.is_finite() {
                variance += weight * weight * pixel_variance;
            }
            if overlaps {
                dq |= input.dq_at(index, cols);
            }
        }
        if sampled.value.is_finite() { (variance, dq) } else { (f64::NAN, dq | input.no_data_dq) }
    });
    let half = interpolation_noise_half_width(interpolation, output_extent_per_input_pixel(&map, dims.0, dims.1));
    let noise = noise_correlation(dims, border_crop, half, |y, x, taps| {
        if let Some(sampled) = sampled_at(y, x).filter(|sampled| sampled.value.is_finite()) {
            taps.extend(sampled.weights());
        }
    });
    CompanionMaps { variance, dq, noise }
}

pub(crate) fn reproject_exact_companions(
    science: &Array2<f32>,
    input: CompanionInput<'_>,
    source_wcs: &WcsTransform,
    reference_wcs: &WcsTransform,
    dims: (usize, usize),
    border_crop: usize,
) -> CompanionMaps {
    let (rows, cols) = science.dim();
    let standard = science.as_standard_layout();
    let slice = standard.as_slice().expect("standard layout is contiguous");
    let corners = CoarseMap::within(source_wcs, reference_wcs, (-0.5, -0.5), dims.0 + 1, dims.1 + 1, MAP_TOLERANCE_PX);
    let quad_at = |y: usize, x: usize| {
        let point = |dx: usize, dy: usize| {
            let (sx, sy) = corners.sample((x + dx) as f64 - 0.5, (y + dy) as f64 - 0.5);
            [sx, sy]
        };
        [point(0, 0), point(1, 0), point(1, 1), point(0, 1)]
    };
    let (variance, dq) = companion_maps(dims, input, |y, x| {
        let (mut variance, mut weight, mut dq) = (0.0, 0.0, 0);
        let quad = quad_at(y, x);
        let sliver = MAP_TOLERANCE_PX * longest_edge(&quad);
        let value = overlap_mean_with(slice, rows, cols, &quad, |index, area| {
            let overlaps = area > sliver;
            let pixel_variance = input.variance_at(index, cols);
            if overlaps || pixel_variance.is_finite() {
                variance += area * area * pixel_variance;
            }
            weight += area;
            if overlaps {
                dq |= input.dq_at(index, cols);
            }
        });
        if value.is_some_and(|(value, _)| value.is_finite()) {
            (variance / (weight * weight), dq)
        } else {
            (f64::NAN, dq | input.no_data_dq)
        }
    });
    let half = exact_noise_half_width(output_extent_per_input_pixel(&corners, dims.0, dims.1));
    let noise = noise_correlation(dims, border_crop, half, |y, x, taps| {
        let value = overlap_mean_with(slice, rows, cols, &quad_at(y, x), |index, area| taps.push((index, area)));
        if value.is_some_and(|(value, _)| value.is_finite()) {
            let covered: f64 = taps.iter().map(|(_, area)| area).sum();
            for (_, weight) in taps.iter_mut() {
                *weight /= covered;
            }
        } else {
            taps.clear();
        }
    });
    CompanionMaps { variance, dq, noise }
}

pub(crate) fn prefilter_companions(science: &Array2<f32>, input: CompanionInput<'_>, k: usize) -> (Option<Array2<f64>>, Array2<u32>) {
    let (rows, cols) = science.dim();
    companion_maps((rows / k, cols / k), input, |y, x| {
        let (mut variance, mut count, mut dq) = (0.0, 0usize, 0);
        for sy in y * k..(y + 1) * k {
            for sx in x * k..(x + 1) * k {
                if science[[sy, sx]].is_finite() {
                    let index = sy * cols + sx;
                    variance += input.variance_at(index, cols);
                    count += 1;
                    dq |= input.dq_at(index, cols);
                }
            }
        }
        if count > 0 { (variance / (count as f64).powi(2), dq) } else { (f64::NAN, input.no_data_dq) }
    })
}

pub fn reproject_exact_to_grid(
    target: &Array2<f32>,
    target_wcs: &WcsTransform,
    reference_wcs: &WcsTransform,
    out_rows: usize,
    out_cols: usize,
) -> (Array2<f32>, Array2<f32>, ReprojectReport) {
    let (rows, cols) = target.dim();
    let total = out_rows * out_cols;
    let mut values = vec![f32::NAN; total];
    let mut footprint = vec![0.0f32; total];
    let mut finite = 0usize;
    if rows > 0 && cols > 0 && total > 0 {
        let standard = target.as_standard_layout();
        let slice = standard.as_slice().expect("standard layout is contiguous");
        let corners = CoarseMap::within(target_wcs, reference_wcs, (-0.5, -0.5), out_rows + 1, out_cols + 1, MAP_TOLERANCE_PX);
        let corner_row = |j: usize| -> Vec<Point> {
            (0..=out_cols)
                .map(|i| {
                    let (x, y) = corners.sample(i as f64 - 0.5, j as f64 - 0.5);
                    [x, y]
                })
                .collect()
        };
        finite = values
            .par_chunks_mut(out_cols)
            .zip(footprint.par_chunks_mut(out_cols))
            .enumerate()
            .map(|(y, (row, cover))| {
                let (lower, upper) = (corner_row(y), corner_row(y + 1));
                let mut count = 0usize;
                for x in 0..out_cols {
                    let quad = [lower[x], lower[x + 1], upper[x + 1], upper[x]];
                    if let Some((value, fraction)) = overlap_mean(slice, rows, cols, &quad) {
                        row[x] = value;
                        cover[x] = fraction;
                        count += usize::from(value.is_finite());
                    }
                }
                count
            })
            .sum();
    }
    let image = Array2::from_shape_vec((out_rows, out_cols), values).expect("buffer matches the output shape");
    let footprint = Array2::from_shape_vec((out_rows, out_cols), footprint).expect("buffer matches the output shape");
    (image, footprint, grid_report(target_wcs, reference_wcs, finite, total))
}

pub fn prefilter_coarse_target(
    target: &Array2<f32>,
    target_header: &HduHeader,
    ratio: f64,
) -> Option<(Array2<f32>, HduHeader, usize)> {
    if !ratio.is_finite() || ratio < PREFILTER_MIN_RATIO {
        return None;
    }
    let k = (ratio.floor() as usize).max(2);
    let (rows, cols) = target.dim();
    let (out_rows, out_cols) = (rows / k, cols / k);
    if out_rows == 0 || out_cols == 0 {
        return None;
    }
    let (crop_rows, crop_cols) = (out_rows * k, out_cols * k);
    let reduced = box_reduce(target.slice(s![..crop_rows, ..crop_cols]), out_rows, out_cols).ok()?;
    let mut header = target_header.clone();
    for (key, value) in compute_wcs_updates(target_header, (crop_rows, crop_cols), (out_rows, out_cols)) {
        if key == "NAXIS1" || key == "NAXIS2" {
            header.set(&key, (value as i64).to_string());
        } else {
            header.set_f64(&key, value);
        }
    }
    Some((reduced, header, k))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarResidual {
    pub dy: f64,
    pub dx: f64,
    pub matched: usize,
    pub agreeing: usize,
    pub rms_px: f64,
}

type WindowStars = (Vec<(f64, f64)>, Vec<(f64, f64)>);

fn residual_window_spans(len: usize) -> Vec<(usize, usize)> {
    let count = (len / RESIDUAL_WINDOW_PX).clamp(1, RESIDUAL_WINDOW_GRID);
    let size = (len / count).min(RESIDUAL_WINDOW_PX);
    (0..count).map(|i| (((2 * i + 1) * len / (2 * count)).saturating_sub(size / 2), size)).collect()
}

fn window_stars(image: &Array2<f32>, (r0, rows): (usize, usize), (c0, cols): (usize, usize), limit: usize) -> Vec<(f64, f64)> {
    let window = image.slice(s![r0..r0 + rows, c0..c0 + cols]).to_owned();
    detect_stars(&window, RESIDUAL_DETECTION_SIGMA)
        .stars
        .into_iter()
        .take(limit)
        .map(|star| (c0 as f64 + star.x, r0 as f64 + star.y))
        .collect()
}

fn median_displacement(displacements: &[(f64, f64)]) -> (f64, f64) {
    let dy: Vec<f64> = displacements.iter().map(|d| d.0).collect();
    let dx: Vec<f64> = displacements.iter().map(|d| d.1).collect();
    (exact_median_f64(&dy), exact_median_f64(&dx))
}

fn residual_from_seed(windows: &[WindowStars], (seed_dy, seed_dx): (f64, f64)) -> Option<StarResidual> {
    let displacements: Vec<(f64, f64)> = windows
        .iter()
        .flat_map(|(references, targets)| {
            references.iter().filter_map(move |&(x, y)| {
                let (px, py) = (x + seed_dx, y + seed_dy);
                targets
                    .iter()
                    .map(|&(tx, ty)| ((tx - px).hypot(ty - py), (ty - y, tx - x)))
                    .filter(|(distance, _)| *distance <= RESIDUAL_MATCH_PX)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, displacement)| displacement)
            })
        })
        .collect();
    if displacements.is_empty() {
        return None;
    }
    let first = median_displacement(&displacements);
    let agreeing: Vec<(f64, f64)> = displacements
        .iter()
        .copied()
        .filter(|d| (d.0 - first.0).hypot(d.1 - first.1) <= RESIDUAL_AGREEMENT_PX)
        .collect();
    if agreeing.len() < RESIDUAL_MIN_STARS {
        return None;
    }
    let (dy, dx) = median_displacement(&agreeing);
    let rms_px = (agreeing.iter().map(|d| (d.0 - dy).powi(2) + (d.1 - dx).powi(2)).sum::<f64>() / agreeing.len() as f64).sqrt();
    Some(StarResidual { dy, dx, matched: displacements.len(), agreeing: agreeing.len(), rms_px })
}

pub fn point_source_residual(reference: &Array2<f32>, reprojected: &Array2<f32>, seeds: &[(f64, f64)]) -> Option<StarResidual> {
    let (rows, cols) = reference.dim();
    if reprojected.dim() != (rows, cols) {
        return None;
    }
    let spans: Vec<((usize, usize), (usize, usize))> = residual_window_spans(rows)
        .into_iter()
        .flat_map(|r| residual_window_spans(cols).into_iter().map(move |c| (r, c)))
        .collect();
    let windows: Vec<WindowStars> = spans
        .par_iter()
        .map(|&(r, c)| (window_stars(reference, r, c, RESIDUAL_REFERENCE_STARS), window_stars(reprojected, r, c, usize::MAX)))
        .collect();
    seeds
        .iter()
        .filter_map(|&seed| residual_from_seed(&windows, seed))
        .reduce(|best, next| if next.agreeing > best.agreeing { next } else { best })
}

fn det(m: &[[f64; 2]; 2]) -> f64 {
    m[0][0] * m[1][1] - m[0][1] * m[1][0]
}

pub fn pixel_area_ratio(reference: &WcsTransform, target: &WcsTransform) -> f64 {
    det(&reference.raw_params().4).abs() / det(&target.raw_params().4).abs()
}

pub fn relative_rotation_deg(target: &WcsTransform, reference: &WcsTransform) -> f64 {
    let cd_ref = reference.raw_params().4;
    let cd_target = target.raw_params().4;
    let d = det(&cd_ref);
    let inv = [[cd_ref[1][1] / d, -cd_ref[0][1] / d], [-cd_ref[1][0] / d, cd_ref[0][0] / d]];
    let m00 = inv[0][0] * cd_target[0][0] + inv[0][1] * cd_target[1][0];
    let m01 = inv[0][0] * cd_target[0][1] + inv[0][1] * cd_target[1][1];
    let m10 = inv[1][0] * cd_target[0][0] + inv[1][1] * cd_target[1][0];
    let m11 = inv[1][0] * cd_target[0][1] + inv[1][1] * cd_target[1][1];
    let deg = (m10 - m01).atan2(m00 + m11).to_degrees();
    if deg <= -180.0 {
        deg + 360.0
    } else {
        deg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scientific_prefilter_uses_only_finite_science_and_keeps_unknown_variance() {
        let mut science = Array2::from_elem((5, 5), 2.0);
        let mut variance = Array2::from_elem((5, 5), 4.0);
        let dq = Array2::from_shape_fn((5, 5), |(y, x)| 1u32 << (y * 5 + x));
        science[[0, 0]] = f32::NAN;
        variance[[0, 0]] = f64::NAN;
        variance[[0, 2]] = f64::NAN;
        for y in 2..4 {
            for x in 0..2 {
                science[[y, x]] = f32::NAN;
            }
        }
        let (reduced_variance, reduced_dq) = prefilter_companions(&science, CompanionInput { variance: Some(&variance), dq: Some(&dq), no_data_dq: 513 }, 2);
        let errors = reduced_variance.unwrap();
        assert_eq!(errors.dim(), (2, 2));
        assert_eq!(errors[[0, 0]], 4.0 / 3.0);
        assert!(errors[[0, 1]].is_nan());
        assert!(errors[[1, 0]].is_nan());
        assert_eq!(errors[[1, 1]], 1.0);
        assert_eq!(reduced_dq[[0, 0]], (1 << 1) | (1 << 5) | (1 << 6));
        assert_eq!(reduced_dq[[1, 0]], 513);
        let (absent_variance, absent_dq) = prefilter_companions(&science, CompanionInput { variance: None, dq: None, no_data_dq: 513 }, 3);
        assert!(absent_variance.is_none());
        assert_eq!(absent_dq.dim(), (1, 1));
    }

    #[test]
    fn scientific_exact_support_normalizes_partial_overlap_before_squaring() {
        let science = [2.0, 6.0];
        let quad = [[0.0, -0.5], [1.0, -0.5], [1.0, 0.5], [0.0, 0.5]];
        let mut weights = Vec::new();
        let (value, coverage) = overlap_mean_with(&science, 1, 2, &quad, |index, area| weights.push((index, area))).unwrap();
        assert_eq!((value, coverage), (4.0, 1.0));
        assert_eq!(weights, [(0, 0.5), (1, 0.5)]);
        assert_eq!(weights.iter().map(|(_, weight)| weight * weight * 4.0).sum::<f64>(), 2.0);
        let mut holed = Vec::new();
        let (value, coverage) = overlap_mean_with(&[f32::NAN, 6.0], 1, 2, &quad, |index, area| holed.push((index, area))).unwrap();
        assert!(value.is_nan(), "a quad over a NaN input pixel has no mean: {value}");
        assert_eq!(coverage, 0.5, "the footprint counts the finite part only");
        assert_eq!(holed, [(0, 0.5), (1, 0.5)], "the NaN contributor is reported so its DQ is carried");
        let outside = [[5.0, -0.5], [6.0, -0.5], [6.0, 0.5], [5.0, 0.5]];
        assert!(overlap_mean_with(&science, 1, 2, &outside, |_, _| {}).is_none());
    }

    #[test]
    fn exact_outputs_whose_quad_touches_a_nan_input_are_nan_and_carry_its_dq() {
        let reference = tan_header((6, 6), (3.5, 3.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let target = tan_header((6, 6), (3.0, 3.0), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let (ref_wcs, tgt_wcs) = (wcs(&reference), wcs(&target));
        let mut science = Array2::from_shape_fn((6, 6), |(y, x)| (10 * y + x) as f32);
        science[[2, 2]] = f32::NAN;
        let variance = Array2::from_elem((6, 6), 1.0);
        let dq = Array2::from_shape_fn((6, 6), |(y, x)| if (y, x) == (2, 2) { 8 } else { 0 });
        let (image, footprint, report) = reproject_exact_to_grid(&science, &tgt_wcs, &ref_wcs, 6, 6);
        let input = CompanionInput { variance: Some(&variance), dq: Some(&dq), no_data_dq: 513 };
        let maps = reproject_exact_companions(&science, input, &tgt_wcs, &ref_wcs, (6, 6), 0);
        let err = maps.variance.as_ref().unwrap();
        assert!((image[[1, 1]] - 5.5).abs() < 1e-5, "a half-pixel shift averages four input pixels: {}", image[[1, 1]]);
        for ((y, x), value) in image.indexed_iter() {
            let touches_the_hole = (2..=3).contains(&y) && (2..=3).contains(&x);
            if touches_the_hole {
                assert!(value.is_nan(), "({x}, {y}) = {value}");
                assert_eq!(maps.dq[[y, x]], 8 | 513, "({x}, {y})");
                assert!(err[[y, x]].is_nan(), "({x}, {y})");
                assert!((footprint[[y, x]] - 0.75).abs() < 1e-6, "({x}, {y}): three of four quarters are finite, {}", footprint[[y, x]]);
            } else if x >= 1 && y >= 1 {
                assert!(value.is_finite(), "({x}, {y})");
                assert_eq!(maps.dq[[y, x]], 0, "({x}, {y})");
                assert!((err[[y, x]] - 0.25).abs() < 1e-9, "({x}, {y}): four quarter weights give variance 0.25, got {}", err[[y, x]]);
                assert!((footprint[[y, x]] - 1.0).abs() < 1e-6, "({x}, {y})");
            }
        }
        assert!((report.coverage - 32.0 / 36.0).abs() < 1e-12, "{}", report.coverage);
    }

    #[test]
    fn a_nan_sliver_within_the_map_tolerance_leaves_the_output_finite_and_its_dq_clean() {
        let science = [6.0, f32::NAN];
        let intruding = |depth: f64| [[-0.5 + depth, -0.5], [0.5 + depth, -0.5], [0.5 + depth, 0.5], [-0.5 + depth, 0.5]];
        let mut contributors = Vec::new();
        let (value, coverage) = overlap_mean_with(&science, 1, 2, &intruding(0.5 * MAP_TOLERANCE_PX), |index, area| contributors.push((index, area))).unwrap();
        assert_eq!(value, 6.0, "a quad that reaches a NaN pixel by half the map tolerance keeps the mean of its finite part");
        assert!((f64::from(coverage) - (1.0 - 0.5 * MAP_TOLERANCE_PX)).abs() < 1e-7, "{coverage}");
        assert_eq!(contributors.len(), 1, "the NaN sliver adds no DQ: {contributors:?}");
        assert_eq!(contributors[0].0, 0);
        let mut holed = Vec::new();
        let (value, _) = overlap_mean_with(&science, 1, 2, &intruding(2.0 * MAP_TOLERANCE_PX), |index, area| holed.push((index, area))).unwrap();
        assert!(value.is_nan(), "twice the map tolerance is an overlap the map cannot have invented: {value}");
        assert_eq!(holed.iter().map(|(index, _)| *index).collect::<Vec<_>>(), [0, 1]);
        let wide = [[-0.5 + 1.5 * MAP_TOLERANCE_PX, -1.5], [0.5 + 1.5 * MAP_TOLERANCE_PX, -1.5], [0.5 + 1.5 * MAP_TOLERANCE_PX, 1.5], [-0.5 + 1.5 * MAP_TOLERANCE_PX, 1.5]];
        let tall = [6.0, f32::NAN, 6.0, f32::NAN, 6.0, f32::NAN];
        let (value, _) = overlap_mean_with(&tall, 3, 2, &wide, |_, _| {}).unwrap();
        assert_eq!(value, 6.0, "the tolerance scales with the longest edge of the quad: a 3 px edge tolerates 3 x 1e-3 px2");
    }

    #[test]
    fn an_aligned_exact_downsample_keeps_every_nan_input_pixel_in_one_output_far_from_the_tangent_point() {
        let reference = tan_header((8, 8), (4.5 + 20000.0, 4.5 - 15000.0), (359.9, 2.0), rotated_cd(0.002, 0.0));
        let target = tan_header((16, 16), (8.5 + 40000.0, 8.5 - 30000.0), (359.9, 2.0), rotated_cd(0.001, 0.0));
        let (ref_wcs, tgt_wcs) = (wcs(&reference), wcs(&target));
        for hole in (0..16).flat_map(|y| (0..16).map(move |x| (y, x))) {
            let mut science = Array2::from_elem((16, 16), 7.0f32);
            science[hole] = f32::NAN;
            let dq = Array2::from_shape_fn((16, 16), |index| if index == hole { 8 } else { 0 });
            let (image, footprint, _) = reproject_exact_to_grid(&science, &tgt_wcs, &ref_wcs, 8, 8);
            let maps = reproject_exact_companions(&science, CompanionInput { variance: None, dq: Some(&dq), no_data_dq: 513 }, &tgt_wcs, &ref_wcs, (8, 8), 0);
            let owner = (hole.0 / 2, hole.1 / 2);
            let nan: Vec<(usize, usize)> = image.indexed_iter().filter(|(_, value)| value.is_nan()).map(|(index, _)| index).collect();
            assert_eq!(nan, [owner], "NaN input {hole:?}: only the output holding it is NaN on a grid aligned in truth");
            assert_eq!(maps.dq[owner], 8 | 513, "{hole:?}");
            for ((y, x), value) in image.indexed_iter().filter(|(index, _)| *index != owner) {
                assert_eq!(maps.dq[[y, x]], 0, "NaN input {hole:?}: ({x}, {y}) shares at most a roundoff sliver with it");
                assert!((value - 7.0).abs() < 1e-5 && footprint[[y, x]] > 0.999_999, "NaN input {hole:?}: ({x}, {y}) = {value} at {}", footprint[[y, x]]);
            }
        }
    }

    fn planes_with_one_flagged_pixel(side: usize, flagged: (usize, usize)) -> (Array2<f64>, Array2<u32>) {
        (
            Array2::from_shape_fn((side, side), |index| if index == flagged { f64::NAN } else { 4.0 }),
            Array2::from_shape_fn((side, side), |index| if index == flagged { 8 } else { 0 }),
        )
    }

    fn assert_only_the_owner_is_marked(maps: &CompanionMaps, owner: Option<(usize, usize)>, clean_variance: f64, context: &str) {
        let expected: Vec<(usize, usize)> = owner.into_iter().collect();
        let flagged: Vec<(usize, usize)> = maps.dq.indexed_iter().filter(|(_, bits)| **bits != 0).map(|(index, _)| index).collect();
        assert_eq!(flagged, expected, "{context}: outputs carrying a DQ flag");
        let variance = maps.variance.as_ref().unwrap();
        let unknown: Vec<(usize, usize)> = variance.indexed_iter().filter(|(_, value)| value.is_nan()).map(|(index, _)| index).collect();
        assert_eq!(unknown, expected, "{context}: outputs with an unknown variance");
        for (index, value) in variance.indexed_iter().filter(|(index, _)| Some(*index) != owner) {
            assert!((value - clean_variance).abs() < 1e-6, "{context}: variance {value} at {index:?}");
        }
    }

    #[test]
    fn the_flag_of_a_finite_pixel_stays_in_its_owner_output_on_an_aligned_exact_downsample() {
        let reference = tan_header((8, 8), (4.5 + 20000.0, 4.5 - 15000.0), (359.9, 2.0), rotated_cd(0.002, 0.0));
        let target = tan_header((16, 16), (8.5 + 40000.0, 8.5 - 30000.0), (359.9, 2.0), rotated_cd(0.001, 0.0));
        let (ref_wcs, tgt_wcs) = (wcs(&reference), wcs(&target));
        let science = Array2::from_elem((16, 16), 7.0f32);
        for flagged in (0..16).flat_map(|y| (0..16).map(move |x| (y, x))) {
            let (variance, dq) = planes_with_one_flagged_pixel(16, flagged);
            let input = CompanionInput { variance: Some(&variance), dq: Some(&dq), no_data_dq: 513 };
            let maps = reproject_exact_companions(&science, input, &tgt_wcs, &ref_wcs, (8, 8), 0);
            let owner = (flagged.0 / 2, flagged.1 / 2);
            assert_eq!(maps.dq[owner], 8, "{flagged:?}: a finite flagged pixel gives its flag and no no-data bit");
            assert_only_the_owner_is_marked(&maps, Some(owner), 1.0, &format!("exact, input {flagged:?}: four whole pixels of variance 4 average to variance 4 * 4 / 16 = 1"));
        }
    }

    #[test]
    fn the_flag_of_a_finite_pixel_stays_in_its_owner_output_on_an_interpolated_integer_shift() {
        let reference = tan_header((8, 8), (4.5 + 20000.0, 4.5 - 15000.0), (359.9, 2.0), rotated_cd(0.002, 0.0));
        let target = tan_header((12, 12), (6.5 + 20000.0, 6.5 - 15000.0), (359.9, 2.0), rotated_cd(0.002, 0.0));
        let (ref_wcs, tgt_wcs) = (wcs(&reference), wcs(&target));
        let science = Array2::from_elem((12, 12), 7.0f32);
        for interpolation in [Interpolation::Bilinear, Interpolation::Bicubic] {
            for flagged in (0..12).flat_map(|y| (0..12).map(move |x| (y, x))) {
                let (variance, dq) = planes_with_one_flagged_pixel(12, flagged);
                let input = CompanionInput { variance: Some(&variance), dq: Some(&dq), no_data_dq: 513 };
                let maps = reproject_interpolated_companions(&science, input, &tgt_wcs, &ref_wcs, (8, 8), interpolation, 0);
                let inside = (2..10).contains(&flagged.0) && (2..10).contains(&flagged.1);
                let owner = inside.then(|| (flagged.0 - 2, flagged.1 - 2));
                assert_only_the_owner_is_marked(&maps, owner, 4.0, &format!("{interpolation:?}, input {flagged:?}: output (x, y) is input (x + 2, y + 2) with weight 1"));
            }
        }
    }

    fn delta_map(k: usize) -> Array2<f32> {
        Array2::from_shape_fn((k, k), |(y, x)| f32::from(u8::from(y == k / 2 && x == k / 2)))
    }

    fn assert_map_close(actual: &Array2<f32>, expected: &Array2<f32>, context: &str) {
        let reach = (actual.nrows().max(expected.nrows()) / 2) as isize;
        let at = |map: &Array2<f32>, dy: isize, dx: isize| {
            let centre = (map.nrows() / 2) as isize;
            let (y, x) = (centre + dy, centre + dx);
            if (0..map.nrows() as isize).contains(&y) && (0..map.ncols() as isize).contains(&x) { map[[y as usize, x as usize]] } else { 0.0 }
        };
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let (got, want) = (at(actual, dy, dx), at(expected, dy, dx));
                assert!((got - want).abs() < 1e-6, "{context}: Q({dx}, {dy}) = {got} against {want} in {actual:?}");
            }
        }
    }

    fn ring_peak(map: &Array2<f32>, ring: usize) -> f32 {
        let centre = map.nrows() / 2;
        map.indexed_iter().filter(|((y, x), _)| y.abs_diff(centre).max(x.abs_diff(centre)) == ring).map(|(_, value)| value.abs()).fold(0.0, f32::max)
    }

    fn triangle() -> Array2<f32> {
        Array2::from_shape_vec((3, 3), vec![0.0, 0.0, 0.0, 0.5, 1.0, 0.5, 0.0, 0.0, 0.0]).unwrap()
    }

    fn quarters() -> Array2<f32> {
        Array2::from_shape_vec((3, 3), vec![0.25, 0.5, 0.25, 0.5, 1.0, 0.5, 0.25, 0.5, 0.25]).unwrap()
    }

    #[test]
    fn noise_correlation_keeps_the_smallest_odd_size_holding_every_nonzero_value_over_the_kept_pixels() {
        let identity = noise_correlation((6, 6), 0, 3, |y, x, taps| taps.push((y * 6 + x, 1.0)));
        assert_eq!(identity, NoiseCorrelation { map: delta_map(1), factor: 1.0 }, "no two outputs share an input pixel: K = 1");
        let halves = |y: usize, x: usize, taps: &mut Vec<(usize, f64)>| taps.extend([(y * 7 + x, 0.5), (y * 7 + x + 1, 0.5)]);
        let shifted = noise_correlation((6, 6), 0, 3, halves);
        assert_eq!(shifted, NoiseCorrelation { map: triangle(), factor: 1.0 / 0.5f64.sqrt() }, "the window of half width 3 shrinks to the non-zero 3x3");
        let edged = |y: usize, x: usize, taps: &mut Vec<(usize, f64)>| if x == 5 { taps.push((y * 7 + x, 1.0)) } else { halves(y, x, taps) };
        assert_eq!(noise_correlation((6, 6), 1, 3, edged), NoiseCorrelation { map: triangle(), factor: 1.0 / 0.5f64.sqrt() }, "a border crop of 1 leaves the renormalised edge column out");
        let counted = noise_correlation((6, 6), 0, 3, edged);
        assert!(counted.factor < 1.35, "the edge column has sum w^2 = 1 and lowers NCORRALN once it is counted: {}", counted.factor);
        let empty = noise_correlation((6, 6), 3, 3, halves);
        assert_eq!(empty.map, delta_map(1));
        assert!(empty.factor.is_nan(), "no kept pixel, no factor");
        let padded = Array2::from_shape_fn((7, 7), |(y, x)| if (2..5).contains(&y) && (2..5).contains(&x) { quarters()[[y - 2, x - 2]] } else { 0.0 });
        assert_eq!(smallest_odd_support(&padded), quarters());
        assert_eq!(smallest_odd_support(&delta_map(5)), delta_map(1));
    }

    #[test]
    fn noise_correlation_divides_the_mean_cross_product_of_each_lag_by_the_mean_squared_weight() {
        let alternating = |_: usize, x: usize, taps: &mut Vec<(usize, f64)>| if x % 2 == 0 { taps.push((x, 1.0)) } else { taps.extend([(x - 1, 0.5), (x + 1, 0.5)]) };
        let noise = noise_correlation((1, 8), 0, 2, alternating);
        let (one, two) = (2.0f32 / 3.0, 1.0f32 / 6.0);
        let expected = Array2::from_shape_fn((5, 5), |(y, x)| if y == 2 { [two, one, 1.0, one, two][x] } else { 0.0 });
        assert_map_close(&noise.map, &expected, "sum w^2 alternates 1 and 0.5 (mean 0.75); every lag-1 pair shares 0.5 and half the lag-2 pairs share 0.25, so Q(1) = 0.5/0.75 and Q(2) = 0.125/0.75 on both sides; dividing each pair by its own sum w^2 would give 5/7 at +1 and 11/14 at -1, which is no autocorrelation");
        assert!((noise.factor - 1.0 / 0.75f64.sqrt()).abs() < 1e-12, "{}", noise.factor);
    }

    #[test]
    fn the_noise_window_reads_an_extent_within_1e_6_above_an_integer_as_that_integer() {
        for (interpolation, half) in [(Interpolation::Bilinear, 1), (Interpolation::Bicubic, 3)] {
            assert_eq!(interpolation_noise_half_width(interpolation, 1.0 + 1e-9), half, "{interpolation:?}: an integer shift measures its extent as 1 plus TAN roundoff, and roundoff tap products near 1e-22 must not widen K beyond the contracted pure-translation size");
            assert_eq!(interpolation_noise_half_width(interpolation, 1.0 + 1e-5), half + 1, "{interpolation:?}: a real rotation or scale above the allowance widens the window");
        }
        assert_eq!(exact_noise_half_width(2.0 + 1e-9), 2, "a 2x upsample keeps K = 2 * 2 + 1 = 5 although its clipping slivers reach a third output");
        assert_eq!(exact_noise_half_width(2.0 + 1e-5), 3);
        assert_eq!(exact_noise_half_width(0.5), 1, "every input pixel can still touch two neighbouring outputs");
    }

    #[test]
    fn noise_correlation_of_an_integer_shift_is_the_delta_and_of_a_half_pixel_shift_the_triangle() {
        let reference = tan_header((8, 8), (4.5, 4.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let integer = tan_header((12, 12), (6.5, 6.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let half = tan_header((12, 12), (7.0, 6.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let science = Array2::from_elem((12, 12), 3.0f32);
        let input = CompanionInput { variance: None, dq: None, no_data_dq: 513 };
        let bilinear = |header: &HduHeader| reproject_interpolated_companions(&science, input, &wcs(header), &wcs(&reference), (8, 8), Interpolation::Bilinear, 0);
        let integer_shift = bilinear(&integer);
        assert!(integer_shift.noise.map.nrows() <= 3, "{:?}", integer_shift.noise.map);
        assert_map_close(&integer_shift.noise.map, &delta_map(1), "bilinear integer shift: off-centre cells hold TAN roundoff only");
        assert!((integer_shift.noise.factor - 1.0).abs() < 1e-9, "{}", integer_shift.noise.factor);
        let shifted = bilinear(&half);
        assert_eq!(shifted.noise.map.dim(), (3, 3), "half weights two outputs apart never meet: K = 3");
        assert_map_close(&shifted.noise.map, &triangle(), "bilinear half-pixel shift");
        assert!((shifted.noise.factor - 2f64.sqrt()).abs() < 1e-9, "two half weights: {}", shifted.noise.factor);
        let bicubic = reproject_interpolated_companions(&science, input, &wcs(&integer), &wcs(&reference), (8, 8), Interpolation::Bicubic, 0);
        assert!(bicubic.noise.map.nrows() <= 7, "{:?}", bicubic.noise.map);
        assert_map_close(&bicubic.noise.map, &delta_map(1), "bicubic integer shift");
        assert!((bicubic.noise.factor - 1.0).abs() < 1e-9, "{}", bicubic.noise.factor);
    }

    #[test]
    fn exact_noise_correlation_follows_the_pixel_footprint_and_its_size_the_geometry() {
        let reference = tan_header((8, 8), (4.5, 4.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let science = Array2::from_elem((16, 16), 3.0f32);
        let input = CompanionInput { variance: None, dq: None, no_data_dq: 513 };
        let finer = tan_header((16, 16), (8.5, 8.5), (83.0, 22.0), rotated_cd(0.05, 0.0));
        let blocks = reproject_exact_companions(&science, input, &wcs(&finer), &wcs(&reference), (8, 8), 0);
        assert!(blocks.noise.map.nrows() <= 3, "{:?}", blocks.noise.map);
        assert_map_close(&blocks.noise.map, &delta_map(1), "two by two blocks share no input pixel; clipping slivers leave roundoff only");
        assert!((blocks.noise.factor - 2.0).abs() < 1e-9, "four quarter weights: {}", blocks.noise.factor);
        let coarser = tan_header((4, 4), (2.5, 2.5), (83.0, 22.0), rotated_cd(0.2, 0.0));
        let coarse = Array2::from_elem((4, 4), 3.0f32);
        let split = reproject_exact_companions(&coarse, input, &wcs(&coarser), &wcs(&reference), (8, 8), 0);
        assert!(split.noise.map.nrows() <= 5, "an input pixel two output pixels wide bounds K by 2 * 2 + 1: {:?}", split.noise.map);
        let (side, corner) = (4.0f32 / 7.0, 16.0f32 / 49.0);
        let shared = Array2::from_shape_vec((3, 3), vec![corner, side, corner, side, 1.0, side, corner, side, corner]).unwrap();
        assert_map_close(&split.noise.map, &shared, "2x upsample on 8 columns: Q is the mean over the 7 neighbour pairs of a row, 4 of which share their input pixel");
        assert!((split.noise.factor - 1.0).abs() < 1e-9, "{}", split.noise.factor);
        let rotated = tan_header((16, 16), (8.5, 8.5), (83.0, 22.0), rotated_cd(0.1, 45.0));
        let diagonal = reproject_exact_companions(&science, input, &wcs(&rotated), &wcs(&reference), (8, 8), 0);
        assert_eq!(diagonal.noise.map.dim(), (5, 5), "a 45 degree input pixel spans sqrt(2) output pixels, so outputs two apart share inputs");
        assert!(ring_peak(&diagonal.noise.map, 2) > 1e-6, "ring 2 holds real overlaps: {:?}", diagonal.noise.map);
        assert_eq!(diagonal.noise.map[[2, 2]], 1.0);
        let interpolated = reproject_interpolated_companions(&science, input, &wcs(&rotated), &wcs(&reference), (8, 8), Interpolation::Bilinear, 0);
        assert_eq!(interpolated.noise.map.dim(), (5, 5), "taps two input pixels apart can sit two output pixels apart on the diagonal");
        assert!(ring_peak(&interpolated.noise.map, 2) > 1e-6, "{:?}", interpolated.noise.map);
    }

    #[test]
    fn noise_correlation_counts_only_the_pixels_left_after_the_border_crop() {
        let reference = tan_header((6, 6), (3.5, 3.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let target = tan_header((6, 6), (3.0, 3.0), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let (ref_wcs, tgt_wcs) = (wcs(&reference), wcs(&target));
        let science = Array2::from_elem((6, 6), 5.0f32);
        let input = CompanionInput { variance: None, dq: None, no_data_dq: 513 };
        let kept = reproject_exact_companions(&science, input, &tgt_wcs, &ref_wcs, (6, 6), 1);
        assert_map_close(&kept.noise.map, &quarters(), "four quarter weights on every kept output");
        assert!((kept.noise.factor - 2.0).abs() < 1e-9, "{}", kept.noise.factor);
        let whole = reproject_exact_companions(&science, input, &tgt_wcs, &ref_wcs, (6, 6), 0);
        assert!(whole.noise.factor < 1.9, "the first row and column hold renormalised partial overlaps: {}", whole.noise.factor);
        let nothing = reproject_interpolated_companions(&science, input, &tgt_wcs, &ref_wcs, (6, 6), Interpolation::Bilinear, 3);
        assert!(nothing.noise.factor.is_nan() && nothing.noise.map == delta_map(1), "{:?}", nothing.noise);
    }
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    const ARCSEC_DEG: f64 = 1.0 / 3600.0;
    const FWHM_TO_SIGMA: f64 = 0.424_660_900_144_009_5;

    fn header(numeric: &[(&str, f64)], text: &[(&str, &str)]) -> HduHeader {
        let mut h = HduHeader::empty();
        for (k, v) in text {
            h.set(k, v.to_string());
        }
        for (k, v) in numeric {
            h.set_f64(k, *v);
        }
        h
    }

    fn tan_header(naxis: (usize, usize), crpix: (f64, f64), crval: (f64, f64), cd: [[f64; 2]; 2]) -> HduHeader {
        header(
            &[
                ("CRPIX1", crpix.0),
                ("CRPIX2", crpix.1),
                ("CRVAL1", crval.0),
                ("CRVAL2", crval.1),
                ("CD1_1", cd[0][0]),
                ("CD1_2", cd[0][1]),
                ("CD2_1", cd[1][0]),
                ("CD2_2", cd[1][1]),
            ],
            &[
                ("NAXIS1", &naxis.0.to_string()),
                ("NAXIS2", &naxis.1.to_string()),
                ("CTYPE1", "RA---TAN"),
                ("CTYPE2", "DEC--TAN"),
            ],
        )
    }

    fn rotated_cd(scale_arcsec: f64, angle_deg: f64) -> [[f64; 2]; 2] {
        let s = scale_arcsec * ARCSEC_DEG;
        let (sin, cos) = angle_deg.to_radians().sin_cos();
        [[-s * cos, s * sin], [s * sin, s * cos]]
    }

    fn wcs(h: &HduHeader) -> WcsTransform {
        WcsTransform::from_header(h).unwrap()
    }

    fn f200w_header() -> HduHeader {
        header(
            &[
                ("CRPIX1", 7185.307253487335),
                ("CRPIX2", 4294.478201664114),
                ("CRVAL1", 274.7298929226303),
                ("CRVAL2", -13.851728302049773),
                ("CDELT1", 0.0000086738920163002),
                ("CDELT2", 0.0000086738920163002),
                ("PC1_1", 0.03196958810575354),
                ("PC1_2", 0.9994888420769631),
                ("PC2_1", 0.9994888420769631),
                ("PC2_2", -0.03196958810575354),
            ],
            &[
                ("NAXIS1", "14344"),
                ("NAXIS2", "8589"),
                ("CTYPE1", "RA---TAN"),
                ("CTYPE2", "DEC--TAN"),
                ("RADESYS", "ICRS"),
            ],
        )
    }

    fn f444w_header() -> HduHeader {
        header(
            &[
                ("CRPIX1", 3545.3994741278593),
                ("CRPIX2", 2092.707324684303),
                ("CRVAL1", 274.7299961326976),
                ("CRVAL2", -13.851596271958135),
                ("CDELT1", 0.0000174739632912783),
                ("CDELT2", 0.0000174739632912783),
                ("PC1_1", 0.04044713241775692),
                ("PC1_2", 0.99918167991571),
                ("PC2_1", 0.99918167991571),
                ("PC2_2", -0.04044713241775692),
            ],
            &[
                ("NAXIS1", "7065"),
                ("NAXIS2", "4177"),
                ("CTYPE1", "RA---TAN"),
                ("CTYPE2", "DEC--TAN"),
                ("RADESYS", "ICRS"),
            ],
        )
    }

    fn render_stars(rows: usize, cols: usize, pedestal: f32, stars: &[(f64, f64, f64)], sigma_px: f64) -> Array2<f32> {
        let mut img = Array2::from_elem((rows, cols), pedestal);
        let reach = (6.0 * sigma_px).ceil() as i64;
        for &(x, y, peak) in stars {
            let cx = x.round() as i64;
            let cy = y.round() as i64;
            for r in (cy - reach)..=(cy + reach) {
                if r < 0 || r >= rows as i64 {
                    continue;
                }
                for c in (cx - reach)..=(cx + reach) {
                    if c < 0 || c >= cols as i64 {
                        continue;
                    }
                    let dx = c as f64 - x;
                    let dy = r as f64 - y;
                    let value = peak * (-(dx * dx + dy * dy) / (2.0 * sigma_px * sigma_px)).exp();
                    img[[r as usize, c as usize]] += value as f32;
                }
            }
        }
        img
    }

    fn window_sum(img: &Array2<f32>, x0: f64, y0: f64, half: i64, pedestal: f64) -> f64 {
        let (rows, cols) = img.dim();
        let cx = x0.round() as i64;
        let cy = y0.round() as i64;
        let mut sum = 0.0;
        for r in (cy - half)..=(cy + half) {
            for c in (cx - half)..=(cx + half) {
                if r < 0 || c < 0 || r >= rows as i64 || c >= cols as i64 {
                    continue;
                }
                let v = img[[r as usize, c as usize]] as f64;
                if v.is_finite() {
                    sum += v - pedestal;
                }
            }
        }
        sum
    }

    fn centroid(img: &Array2<f32>, x0: f64, y0: f64, half: i64, pedestal: f64) -> (f64, f64) {
        let (rows, cols) = img.dim();
        let cx = x0.round() as i64;
        let cy = y0.round() as i64;
        let (mut sw, mut sx, mut sy) = (0.0, 0.0, 0.0);
        for r in (cy - half)..=(cy + half) {
            for c in (cx - half)..=(cx + half) {
                if r < 0 || c < 0 || r >= rows as i64 || c >= cols as i64 {
                    continue;
                }
                let v = img[[r as usize, c as usize]] as f64;
                if !v.is_finite() {
                    continue;
                }
                let w = (v - pedestal).max(0.0);
                sw += w;
                sx += w * c as f64;
                sy += w * r as f64;
            }
        }
        (sx / sw, sy / sw)
    }

    fn finite_median(img: &Array2<f32>) -> f64 {
        let mut values: Vec<f32> = img.iter().copied().filter(|v| v.is_finite()).collect();
        assert!(!values.is_empty(), "no finite pixel");
        values.sort_by(|a, b| a.partial_cmp(b).unwrap());
        values[values.len() / 2] as f64
    }

    fn sky_separation_deg(a: (f64, f64), b: (f64, f64)) -> f64 {
        let dra = (a.0 - b.0) * a.1.to_radians().cos();
        let ddec = a.1 - b.1;
        (dra * dra + ddec * ddec).sqrt()
    }

    fn half_scale_rotated_pair() -> (HduHeader, HduHeader) {
        let reference = tan_header((512, 512), (256.5, 256.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let target = tan_header((256, 256), (128.5, 128.5), (83.0, 22.0 + 3.0 * ARCSEC_DEG), rotated_cd(0.2, 0.5));
        (reference, target)
    }

    const STAR_REF_POSITIONS: [(f64, f64); 12] = [
        (90.3, 100.7),
        (420.6, 95.2),
        (95.9, 415.4),
        (410.2, 430.8),
        (256.4, 256.6),
        (150.25, 300.75),
        (330.5, 160.5),
        (200.0, 420.0),
        (380.3, 300.1),
        (120.8, 210.9),
        (300.7, 390.3),
        (240.1, 130.6),
    ];

    #[test]
    fn reprojection_of_a_half_scale_rotated_channel_lands_stars_on_the_reference_grid() {
        let (ref_header, tgt_header) = half_scale_rotated_pair();
        let (ref_wcs, tgt_wcs) = (wcs(&ref_header), wcs(&tgt_header));
        let sigma_target = 2.5 * FWHM_TO_SIGMA;
        let sigma_reference = 5.0 * FWHM_TO_SIGMA;
        let pedestal = 100.0f32;
        let peak = 1000.0;
        let mut ref_stars = Vec::new();
        let mut tgt_stars = Vec::new();
        for &(x, y) in &STAR_REF_POSITIONS {
            let sky = ref_wcs.pixel_to_world(x, y);
            let (tx, ty) = tgt_wcs.world_to_pixel(sky.ra, sky.dec);
            assert!(tx > 12.0 && tx < 243.0 && ty > 12.0 && ty < 243.0, "star at ({x},{y}) maps to ({tx},{ty})");
            ref_stars.push((x, y, peak));
            tgt_stars.push((tx, ty, peak));
        }
        let reference = render_stars(512, 512, pedestal, &ref_stars, sigma_reference);
        let target = render_stars(256, 256, pedestal, &tgt_stars, sigma_target);

        let (out, report) = reproject_to_grid(&target, &tgt_wcs, &ref_wcs, 512, 512);

        assert_eq!(out.dim(), (512, 512));
        for (i, &(x, y)) in STAR_REF_POSITIONS.iter().enumerate() {
            let expected = centroid(&reference, x, y, 8, pedestal as f64);
            let got = centroid(&out, x, y, 8, pedestal as f64);
            let d = ((got.0 - expected.0).powi(2) + (got.1 - expected.1).powi(2)).sqrt();
            assert!(d < 0.15, "star {i}: centroid {got:?} vs {expected:?} ({d} px)");
            let flux_target = window_sum(&target, tgt_stars[i].0, tgt_stars[i].1, 6, pedestal as f64);
            let flux_out = window_sum(&out, x, y, 12, pedestal as f64);
            let ratio = flux_out / flux_target;
            assert!((3.9..=4.1).contains(&ratio), "star {i}: output flux / target flux = {ratio} (4 pixels per target pixel, values unscaled)");
        }
        assert!((finite_median(&out) - finite_median(&target)).abs() < 1e-3);
        assert!((report.scale_ratio - 2.0).abs() < 1e-6, "{}", report.scale_ratio);
        assert!((report.rotation_deg - 0.5).abs() < 1e-6, "{}", report.rotation_deg);
        assert!((report.area_ratio - 0.25).abs() < 1e-9, "{}", report.area_ratio);
        assert!(report.coverage > 0.9 && report.coverage < 1.0, "{}", report.coverage);
        assert_eq!(report.prefilter_k, 1);
    }

    #[test]
    fn the_report_states_the_wcs_kind_of_the_target_as_used() {
        use std::sync::Arc;

        use crate::core::astrometry::gwcs::test_support::fixture_pipeline;
        use crate::core::astrometry::gwcs::{GwcsOrigin, GwcsSource};

        let source = Arc::new(GwcsSource {
            pipeline: fixture_pipeline("wcs_jwst_nircam_cal300.asdf"),
            origin: GwcsOrigin::AsdfTree { key: "wcs".into() },
            wcsinfo_sip_max_err_px: None,
            wcsinfo_sip_inv_err_px: None,
        });
        let dims = header(&[], &[("NAXIS1", "2048"), ("NAXIS2", "2048")]);
        let gwcs = WcsTransform::from_gwcs(source, &dims).unwrap();
        let (crpix1, crpix2, crval1, crval2, cd, _) = gwcs.raw_params();
        let reference = wcs(&tan_header((64, 64), (32.5, 32.5), (crval1, crval2), cd));
        let target = Array2::<f32>::ones((2048, 2048));

        let (_, report) = reproject_to_grid(&target, &gwcs, &reference, 64, 64);
        assert_eq!(report.wcs_kind, WcsKind::Gwcs, "{report:?}");
        assert!(report.coverage > 0.99, "{}", report.coverage);
        assert_eq!(report.prefilter_k, 1);

        let header_target = wcs(&tan_header((2048, 2048), (crpix1, crpix2), (crval1, crval2), cd));
        let (_, report) = reproject_to_grid(&target, &header_target, &reference, 64, 64);
        assert_eq!(report.wcs_kind, WcsKind::Header, "{report:?}");
    }

    #[test]
    fn coarse_map_interpolation_matches_the_exact_mapping() {
        let (ref_header, tgt_header) = half_scale_rotated_pair();
        let (ref_wcs, tgt_wcs) = (wcs(&ref_header), wcs(&tgt_header));
        let map = CoarseMap::build(&tgt_wcs, &ref_wcs, 512, 512);
        let mut rng = StdRng::seed_from_u64(42);
        let mut worst = 0.0f64;
        for _ in 0..500 {
            let x = rng.gen_range(0.0..511.0);
            let y = rng.gen_range(0.0..511.0);
            let sky = ref_wcs.pixel_to_world(x, y);
            let exact = tgt_wcs.world_to_pixel(sky.ra, sky.dec);
            let interp = map.sample(x, y);
            let d = ((interp.0 - exact.0).powi(2) + (interp.1 - exact.1).powi(2)).sqrt();
            assert!(d < 1e-3, "({x},{y}): interpolated {interp:?} vs exact {exact:?}");
            worst = worst.max(d);
        }
        assert!(worst.is_finite());
    }

    #[test]
    fn pixels_outside_the_target_footprint_are_nan() {
        let reference = tan_header((512, 512), (256.5, 256.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let target = tan_header((128, 128), (64.5, 64.5), (83.0, 22.0), rotated_cd(0.2, 0.0));
        let image = Array2::from_elem((128, 128), 7.0f32);
        let (out, report) = reproject_to_grid(&image, &wcs(&target), &wcs(&reference), 512, 512);
        for (x, y) in [(0usize, 0usize), (511, 0), (0, 511), (511, 511), (100, 256), (256, 400)] {
            assert!(out[[y, x]].is_nan(), "({x},{y}) = {}", out[[y, x]]);
        }
        for (x, y) in [(256usize, 256usize), (140, 256), (370, 256), (256, 140), (256, 370)] {
            assert!((out[[y, x]] - 7.0).abs() < 1e-4, "({x},{y}) = {}", out[[y, x]]);
        }
        assert!((report.coverage - 0.25).abs() < 0.02, "{}", report.coverage);
    }

    #[test]
    fn reprojected_values_are_never_scaled_whatever_bunit() {
        let reference = tan_header((256, 256), (128.5, 128.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let ref_wcs = wcs(&reference);
        for bunit in ["ADU", "MJy/sr"] {
            let mut target = tan_header((128, 128), (64.5, 64.5), (83.0, 22.0), rotated_cd(0.2, 0.0));
            target.set("BUNIT", bunit.to_string());
            let image = Array2::from_elem((128, 128), 100.0f32);
            let (out, report) = reproject_to_grid(&image, &wcs(&target), &ref_wcs, 256, 256);
            let finite: Vec<f32> = out.iter().copied().filter(|v| v.is_finite()).collect();
            assert!(finite.len() > 60000, "{bunit}: {} finite pixels", finite.len());
            assert!(finite.iter().all(|v| (v - 100.0).abs() < 1e-3), "{bunit}: values were scaled");
            assert!((report.area_ratio - 0.25).abs() < 1e-9, "{bunit}: {}", report.area_ratio);
        }
    }

    #[test]
    fn pixel_area_ratio_is_det_cd_ref_over_det_cd_target() {
        let (f200w, f444w) = (wcs(&f200w_header()), wcs(&f444w_header()));
        let ratio = pixel_area_ratio(&f200w, &f444w);
        assert!((ratio - 0.246403).abs() < 1e-6, "{ratio}");
        let swapped = pixel_area_ratio(&f444w, &f200w);
        assert!((swapped - 4.0584).abs() < 1e-4, "{swapped}");
    }

    #[test]
    fn relative_rotation_is_signed_by_the_stated_convention() {
        let (f200w, f444w) = (wcs(&f200w_header()), wcs(&f444w_header()));
        let forward = relative_rotation_deg(&f444w, &f200w);
        assert!((forward - 0.486).abs() < 0.002, "{forward}");
        let swapped = relative_rotation_deg(&f200w, &f444w);
        assert!((swapped + 0.486).abs() < 0.002, "{swapped}");
    }

    #[test]
    fn coarse_reference_conserves_star_flux() {
        let reference = tan_header((128, 128), (64.5 + 3.37, 64.5 - 2.61), (83.0, 22.0), rotated_cd(0.2, 0.0));
        let tgt_header = tan_header((256, 256), (128.5, 128.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        let (ref_wcs, tgt_wcs) = (wcs(&reference), wcs(&tgt_header));
        let sigma = 1.2 * FWHM_TO_SIGMA;
        let mut rng = StdRng::seed_from_u64(7);
        let stars: Vec<(f64, f64, f64)> = (0..12)
            .map(|_| (rng.gen_range(40.0..216.0), rng.gen_range(40.0..216.0), 1000.0))
            .collect();
        let target = render_stars(256, 256, 0.0, &stars, sigma);

        let (reduced, adjusted_header, k) = prefilter_coarse_target(&target, &tgt_header, 2.0).expect("ratio 2 prefilters");
        assert_eq!(k, 2);
        assert_eq!(reduced.dim(), (128, 128));
        let adjusted = wcs(&adjusted_header);
        for (i, j) in [(0usize, 0usize), (37, 91), (127, 127), (64, 10)] {
            let got = adjusted.pixel_to_world(i as f64, j as f64);
            let want = tgt_wcs.pixel_to_world(2.0 * i as f64 + 0.5, 2.0 * j as f64 + 0.5);
            let sep = sky_separation_deg((got.ra, got.dec), (want.ra, want.dec));
            assert!(sep < 1e-9, "reduced ({i},{j}): {sep} deg");
        }

        let (out, report) = reproject_to_grid(&reduced, &adjusted, &ref_wcs, 128, 128);
        assert!(report.coverage > 0.9, "{}", report.coverage);
        for (i, &(x, y, _)) in stars.iter().enumerate() {
            let flux_target = window_sum(&target, x, y, 5, 0.0);
            let sky = tgt_wcs.pixel_to_world(x, y);
            let (rx, ry) = ref_wcs.world_to_pixel(sky.ra, sky.dec);
            let aperture = window_sum(&out, rx, ry, 2, 0.0);
            let expected = flux_target / 4.0;
            let rel = (aperture - expected).abs() / expected;
            assert!(rel < 0.03, "star {i} at ({x:.2},{y:.2}): aperture {aperture} vs {expected} ({rel:.4})");
        }
    }

    #[test]
    fn reference_without_overlap_yields_all_nan_and_zero_coverage() {
        let reference = tan_header((128, 128), (64.5, 64.5), (83.0, 22.0), rotated_cd(0.2, 0.0));
        let target = tan_header((128, 128), (64.5, 64.5), (83.0, 23.0), rotated_cd(0.2, 0.0));
        let image = Array2::from_elem((128, 128), 5.0f32);
        let (out, report) = reproject_to_grid(&image, &wcs(&target), &wcs(&reference), 128, 128);
        assert!(out.iter().all(|v| v.is_nan()));
        assert_eq!(report.coverage, 0.0);
    }

    #[test]
    fn prefilter_rescales_sip_so_block_centres_keep_their_sky_positions() {
        let mut tgt_header = tan_header((256, 256), (128.5, 128.5), (83.0, 22.0), rotated_cd(0.1, 0.0));
        tgt_header.set("CTYPE1", "RA---TAN-SIP".to_string());
        tgt_header.set("CTYPE2", "DEC--TAN-SIP".to_string());
        tgt_header.set_f64("A_ORDER", 2.0);
        tgt_header.set_f64("B_ORDER", 2.0);
        tgt_header.set_f64("A_2_0", 2.0e-5);
        tgt_header.set_f64("A_1_1", -1.0e-5);
        tgt_header.set_f64("B_0_2", 3.0e-5);
        tgt_header.set_f64("A_DMAX", 1.5);
        let original = wcs(&tgt_header);
        let image = Array2::zeros((256, 256));
        let (_, adjusted_header, k) = prefilter_coarse_target(&image, &tgt_header, 2.0).unwrap();
        assert_eq!(k, 2);
        assert_eq!(adjusted_header.get_i64("NAXIS1"), Some(128));
        assert_eq!(adjusted_header.get_i64("NAXIS2"), Some(128));
        assert!((adjusted_header.get_f64("A_DMAX").unwrap() - 0.75).abs() < 1e-12);
        let adjusted = wcs(&adjusted_header);
        for (i, j) in [(0usize, 0usize), (5, 120), (100, 100), (127, 3)] {
            let got = adjusted.pixel_to_world(i as f64, j as f64);
            let want = original.pixel_to_world(2.0 * i as f64 + 0.5, 2.0 * j as f64 + 0.5);
            let sep = sky_separation_deg((got.ra, got.dec), (want.ra, want.dec));
            assert!(sep < 1e-9, "reduced ({i},{j}): {sep} deg");
        }
    }

    fn random_stars(rows: usize, cols: usize, count: usize, seed: u64) -> Vec<(f64, f64, f64)> {
        let mut rng = StdRng::seed_from_u64(seed);
        (0..count)
            .map(|_| (rng.gen_range(20.0..cols as f64 - 20.0), rng.gen_range(20.0..rows as f64 - 20.0), rng.gen_range(400.0..2000.0)))
            .collect()
    }

    fn with_noise(img: Array2<f32>, amplitude: f32, seed: u64) -> Array2<f32> {
        let mut rng = StdRng::seed_from_u64(seed);
        img.mapv(|v| v + rng.gen_range(-amplitude..amplitude))
    }

    fn moved(stars: &[(f64, f64, f64)], dy: f64, dx: f64) -> Vec<(f64, f64, f64)> {
        stars.iter().map(|&(x, y, peak)| (x + dx, y + dy, peak)).collect()
    }

    #[test]
    fn point_sources_measure_the_residual_of_a_reprojection_whatever_the_seed() {
        let stars = random_stars(600, 600, 40, 11);
        let reference = with_noise(render_stars(600, 600, 100.0, &stars, 1.0), 2.0, 1);
        let reprojected = with_noise(render_stars(600, 600, 100.0, &moved(&stars, 0.6, -1.3), 2.0), 2.0, 2);

        let prior = point_source_residual(&reference, &reprojected, &[(0.0, 0.0)]).expect("40 point sources");
        assert!((prior.dy - 0.6).abs() < 0.05 && (prior.dx + 1.3).abs() < 0.05, "{prior:?}");
        assert!(prior.agreeing >= 30 && prior.agreeing <= prior.matched, "{prior:?}");
        assert!(prior.rms_px < 0.2, "{prior:?}");

        let spurious = point_source_residual(&reference, &reprojected, &[(0.0, 0.0), (-1.694, -1.309)]).expect("40 point sources");
        assert!((spurious.dy - 0.6).abs() < 0.05 && (spurious.dx + 1.3).abs() < 0.05, "a wrong seed does not move the point sources: {spurious:?}");
    }

    #[test]
    fn a_residual_beyond_the_match_radius_is_found_only_from_its_seed() {
        let stars = random_stars(600, 600, 40, 12);
        let reference = with_noise(render_stars(600, 600, 100.0, &stars, 1.0), 2.0, 3);
        let reprojected = with_noise(render_stars(600, 600, 100.0, &moved(&stars, 0.0, 8.2), 2.0), 2.0, 4);

        assert_eq!(point_source_residual(&reference, &reprojected, &[(0.0, 0.0)]), None);
        let seeded = point_source_residual(&reference, &reprojected, &[(0.0, 0.0), (0.3, 7.6)]).expect("seeded match");
        assert!(seeded.dy.abs() < 0.05 && (seeded.dx - 8.2).abs() < 0.05, "{seeded:?}");
    }

    #[test]
    fn extended_emission_with_three_point_sources_is_not_a_measurement() {
        let nebula = |dx: f64| {
            Array2::from_shape_fn((300, 300), |(y, x)| {
                let d2 = (x as f64 - 150.0 - dx).powi(2) + (y as f64 - 140.0).powi(2);
                (100.0 + 800.0 * (-d2 / (2.0 * 60.0 * 60.0)).exp()) as f32
            })
        };
        let few = [(40.0, 40.0, 1500.0), (250.0, 60.0, 1500.0), (60.0, 250.0, 1500.0)];
        let mut reference = render_stars(300, 300, 0.0, &few, 1.0);
        reference += &nebula(0.0);
        let mut reprojected = render_stars(300, 300, 0.0, &few, 2.0);
        reprojected += &nebula(2.5);

        assert_eq!(point_source_residual(&with_noise(reference, 2.0, 5), &with_noise(reprojected, 2.0, 6), &[(0.0, 0.0), (0.0, 2.5)]), None);
    }

    #[test]
    fn prefilter_block_size_follows_the_ratio() {
        let image = Array2::from_elem((7, 9), 1.0f32);
        let h = tan_header((9, 7), (4.0, 3.0), (83.0, 22.0), rotated_cd(0.1, 0.0));
        assert!(prefilter_coarse_target(&image, &h, 1.49).is_none());
        assert!(prefilter_coarse_target(&image, &h, f64::NAN).is_none());
        assert_eq!(prefilter_coarse_target(&image, &h, 1.5).map(|r| r.2), Some(2));
        assert_eq!(prefilter_coarse_target(&image, &h, 2.9).map(|r| r.2), Some(2));
        let (reduced, adjusted, k) = prefilter_coarse_target(&image, &h, 3.0).unwrap();
        assert_eq!(k, 3);
        assert_eq!(reduced.dim(), (2, 3));
        assert!(reduced.iter().all(|v| (v - 1.0).abs() < 1e-6));
        assert_eq!(adjusted.get_i64("NAXIS1"), Some(3));
        assert_eq!(adjusted.get_i64("NAXIS2"), Some(2));
        assert!((adjusted.get_f64("CRPIX1").unwrap() - ((4.0 - 0.5) / 3.0 + 0.5)).abs() < 1e-12);
        assert!((adjusted.get_f64("CRPIX2").unwrap() - ((3.0 - 0.5) / 3.0 + 0.5)).abs() < 1e-12);
        assert!((adjusted.get_f64("CD1_1").unwrap() - 3.0 * h.get_f64("CD1_1").unwrap()).abs() < 1e-18);
        assert!(prefilter_coarse_target(&image, &h, 8.0).is_none());
    }
}
