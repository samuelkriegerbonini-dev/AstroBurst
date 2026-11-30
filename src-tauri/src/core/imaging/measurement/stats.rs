use crate::math::median::{exact_median_mut, exact_mad_mut, f32_cmp};
use crate::types::image::{Histogram, ImageStats};
use crate::types::constants::{MAD_TO_SIGMA, HISTOGRAM_BINS};
use ndarray::Array2;
use rayon::prelude::*;

const CHUNK_SIZE: usize = 65536;
const HIST_BINS: usize = 65536;

#[inline]
pub fn is_padding(v: f32) -> bool {
    !v.is_finite() || v == 0.0
}

#[inline]
pub fn is_valid_pixel(v: f32) -> bool {
    !is_padding(v)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZeroRule {
    #[default]
    Auto,
    Data,
    Padding,
}

impl ZeroRule {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Data => "data",
            Self::Padding => "padding",
        }
    }

    pub fn leaves_out(self, v: f32) -> bool {
        self == Self::Padding && v == 0.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct ZeroOutcome {
    pub requested: ZeroRule,
    pub applied: ZeroRule,
    pub zeros_left_out: u64,
    pub nonfinite_left_out: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZeroDecision {
    pub requested: ZeroRule,
    pub applied: ZeroRule,
}

impl ZeroDecision {
    pub fn forced(rule: ZeroRule) -> Self {
        Self { requested: rule, applied: rule }
    }

    pub fn outcome(self, zeros_left_out: u64, nonfinite_left_out: u64) -> ZeroOutcome {
        ZeroOutcome { requested: self.requested, applied: self.applied, zeros_left_out, nonfinite_left_out }
    }
}

pub fn finite_values_are_integers<I: IntoIterator<Item = f32>>(values: I) -> bool {
    values.into_iter().all(|v| !v.is_finite() || v.fract() == 0.0)
}

pub fn zero_decision_for_plane<I: IntoIterator<Item = f32>>(requested: ZeroRule, plane: I) -> ZeroDecision {
    let applied = match requested {
        ZeroRule::Auto if finite_values_are_integers(plane) => ZeroRule::Data,
        ZeroRule::Auto => ZeroRule::Padding,
        forced => forced,
    };
    ZeroDecision { requested, applied }
}

#[inline]
pub fn is_degenerate_range(min: f64, max: f64) -> bool {
    !(max > min) || (max - min) <= f32::EPSILON as f64 * min.abs().max(max.abs())
}

const ROBUST_RANGE_SAMPLES: usize = 65_536;
const ROBUST_RANGE_MIN_SAMPLES: usize = 16;
const ROBUST_RANGE_TAIL: f64 = 0.001;
const EXTREME_RANGE_RATIO: f64 = 1e6;

fn robust_histogram_range(slice: &[f32], global_min: f64, global_max: f64) -> Option<(f64, f64)> {
    let stride = slice.len().div_ceil(ROBUST_RANGE_SAMPLES).max(1);
    let mut sample: Vec<f32> = slice.iter().step_by(stride).copied().filter(|&v| is_valid_pixel(v)).collect();
    if sample.len() < ROBUST_RANGE_MIN_SAMPLES {
        return None;
    }
    let low = percentile(&mut sample, ROBUST_RANGE_TAIL) as f64;
    let high = percentile(&mut sample, 1.0 - ROBUST_RANGE_TAIL) as f64;
    let core = high - low;
    if global_max - global_min <= EXTREME_RANGE_RATIO * core {
        return None;
    }
    let margin = core
        .max(f32::EPSILON as f64 * low.abs().max(high.abs()))
        .max(f64::MIN_POSITIVE);
    let lo = (low - margin).max(global_min);
    let hi = (high + margin).min(global_max);
    (hi > lo).then_some((lo, hi))
}

pub fn percentile(values: &mut [f32], pct: f64) -> f32 {
    let n = values.len();
    if n == 0 {
        return f32::NAN;
    }
    let idx = ((n as f64 * pct) as usize).min(n - 1);
    let (_, kth, _) = values.select_nth_unstable_by(idx, f32_cmp);
    *kth
}

pub fn compute_image_stats(data: &Array2<f32>) -> ImageStats {
    let slice = data.as_slice().expect("Array2 must be contiguous");

    if slice.len() > 4_000_000 {
        return compute_image_stats_hist(slice);
    }

    compute_image_stats_exact(slice)
}

pub fn compute_image_stats_with_known_range(
    data: &Array2<f32>,
    known_min: f64,
    known_max: f64,
) -> ImageStats {
    let slice = data.as_slice().expect("Array2 must be contiguous");

    if slice.len() <= 4_000_000 {
        return compute_image_stats_exact(slice);
    }

    if !known_min.is_finite() || !known_max.is_finite() || known_min >= known_max {
        return compute_image_stats_hist(slice);
    }

    compute_stats_hist_core(slice, known_min, known_max)
}

pub fn combine_channel_stats(a: &ImageStats, b: &ImageStats, c: &ImageStats) -> ImageStats {
    ImageStats {
        min: a.min.min(b.min).min(c.min),
        max: a.max.max(b.max).max(c.max),
        mean: (a.mean + b.mean + c.mean) / 3.0,
        median: (a.median + b.median + c.median) / 3.0,
        sigma: ((a.sigma.powi(2) + b.sigma.powi(2) + c.sigma.powi(2)) / 3.0).sqrt(),
        mad: (a.mad + b.mad + c.mad) / 3.0,
        valid_count: a.valid_count.max(b.valid_count).max(c.valid_count),
    }
}

pub fn finite_slice_stats(finite: &mut [f32]) -> ImageStats {
    stats_consuming(&mut finite.to_vec())
}

pub fn finite_output_stats(data: &Array2<f32>) -> (Option<ImageStats>, usize) {
    match data.as_slice_memory_order() {
        Some(values) => output_slice_stats(values),
        None => output_slice_stats(&data.iter().copied().collect::<Vec<f32>>()),
    }
}

fn output_slice_stats(values: &[f32]) -> (Option<ImageStats>, usize) {
    let (non_finite, valid) = values
        .par_chunks(CHUNK_SIZE)
        .map(|chunk| {
            chunk.iter().fold((0usize, 0usize), |(bad, good), &v| {
                (bad + usize::from(!v.is_finite()), good + usize::from(is_valid_pixel(v)))
            })
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    if valid == 0 {
        return (None, non_finite);
    }
    let mut scratch = Vec::with_capacity(valid);
    scratch.extend(values.iter().copied().filter(|&v| is_valid_pixel(v)));
    (Some(stats_consuming(&mut scratch)), non_finite)
}

fn stats_consuming(finite: &mut [f32]) -> ImageStats {
    if finite.is_empty() {
        return ImageStats::default();
    }
    let mut min = f64::MAX;
    let mut max = f64::MIN;
    let mut sum = 0.0f64;
    for &v in finite.iter() {
        let vf = v as f64;
        if vf < min {
            min = vf;
        }
        if vf > max {
            max = vf;
        }
        sum += vf;
    }
    let n = finite.len() as u64;
    let mean = sum / n as f64;
    let median = exact_median_mut(finite);
    let mad = exact_mad_mut(finite, median as f32) as f64;
    let sigma = (mad * MAD_TO_SIGMA).max(1e-30);
    ImageStats {
        min,
        max,
        median,
        mad,
        sigma,
        mean,
        valid_count: n,
    }
}

fn compute_image_stats_exact(slice: &[f32]) -> ImageStats {
    let (global_min, global_max, global_sum, total_valid) = scan_stats(slice);

    if total_valid == 0 {
        return ImageStats::default();
    }

    let mut valid = Vec::with_capacity(total_valid);
    for &v in slice {
        if is_valid_pixel(v) {
            valid.push(v);
        }
    }

    let n = valid.len() as u64;
    let mean = global_sum / n as f64;
    let median = exact_median_mut(&mut valid);
    let mad_f32 = exact_mad_mut(&mut valid, median as f32);
    let mad = mad_f32 as f64;
    let sigma = (mad * MAD_TO_SIGMA).max(1e-30);

    ImageStats {
        min: global_min,
        max: global_max,
        mean,
        sigma,
        median,
        mad,
        valid_count: n,
    }
}

fn compute_image_stats_hist(slice: &[f32]) -> ImageStats {
    let (global_min, global_max) = scan_minmax(slice);

    if global_min == f64::MAX {
        return ImageStats::default();
    }

    match robust_histogram_range(slice, global_min, global_max) {
        Some((lo, hi)) => ImageStats {
            min: global_min,
            max: global_max,
            ..compute_stats_hist_core(slice, lo, hi)
        },
        None => compute_stats_hist_core(slice, global_min, global_max),
    }
}

fn compute_stats_hist_core(slice: &[f32], global_min: f64, global_max: f64) -> ImageStats {
    let range = (global_max - global_min).max(1e-30);
    let bin_width = range / HIST_BINS as f64;
    let inv_bin = HIST_BINS as f64 / range;
    let last_bin = HIST_BINS - 1;

    let (global_sum, total_valid, value_hist) =
        scan_sum_and_hist(slice, global_min, inv_bin, last_bin);

    if total_valid == 0 {
        return ImageStats::default();
    }

    let n = total_valid as u64;
    let mean = global_sum / n as f64;
    let half_count = (total_valid as f64 * 0.5).ceil() as u64;

    let median_bin = find_percentile_bin(&value_hist, total_valid, 0.5);
    let count_before_median: u64 = value_hist[..median_bin].iter().sum();
    let median_bin_lo = global_min + median_bin as f64 * bin_width;
    let median_bin_hi = median_bin_lo + bin_width;

    let coarse_median = interpolate_percentile(
        &value_hist, total_valid, 0.5, global_min, bin_width,
    );

    let dev_range = range;
    let dev_bw = dev_range / HIST_BINS as f64;
    let dev_inv = HIST_BINS as f64 / dev_range;
    let coarse_med_f32 = coarse_median as f32;

    let refine_range = (median_bin_hi - median_bin_lo).max(1e-30);
    let refine_inv = HIST_BINS as f64 / refine_range;

    let (median_refine, dev_hist) = slice
        .par_chunks(CHUNK_SIZE)
        .fold(
            || (vec![0u64; HIST_BINS], vec![0u64; HIST_BINS]),
            |(mut refine, mut dev), chunk| {
                for &v in chunk {
                    if is_valid_pixel(v) {
                        let vf = v as f64;
                        if vf >= median_bin_lo && vf < median_bin_hi {
                            let idx = ((vf - median_bin_lo) * refine_inv) as usize;
                            refine[idx.min(last_bin)] += 1;
                        }
                        let d = (v - coarse_med_f32).abs();
                        let didx = (d as f64 * dev_inv) as usize;
                        dev[didx.min(last_bin)] += 1;
                    }
                }
                (refine, dev)
            },
        )
        .reduce(
            || (vec![0u64; HIST_BINS], vec![0u64; HIST_BINS]),
            |(mut ar, mut ad), (br, bd)| {
                for (a, b) in ar.iter_mut().zip(br.iter()) { *a += b; }
                for (a, b) in ad.iter_mut().zip(bd.iter()) { *a += b; }
                (ar, ad)
            },
        );

    let median_rank_in_bin = half_count.saturating_sub(count_before_median);
    let median_refine_bw = refine_range / HIST_BINS as f64;
    let median = resolve_rank_in_hist(
        &median_refine, median_rank_in_bin, median_bin_lo, median_refine_bw,
    );

    let mad_bin = find_percentile_bin(&dev_hist, total_valid, 0.5);
    let expand_lo = if mad_bin > 0 { mad_bin - 1 } else { 0 };
    let expand_hi = (mad_bin + 2).min(HIST_BINS);
    let mad_region_lo = expand_lo as f64 * dev_bw;
    let mad_region_hi = expand_hi as f64 * dev_bw;

    let exact_med_f32 = median as f32;
    let mad_refine_range = (mad_region_hi - mad_region_lo).max(1e-30);
    let mad_refine_inv = HIST_BINS as f64 / mad_refine_range;
    let mad_lo_f32 = mad_region_lo as f32;
    let mad_hi_f32 = mad_region_hi as f32;

    let (count_below, mad_refine) = slice
        .par_chunks(CHUNK_SIZE)
        .fold(
            || (0u64, vec![0u64; HIST_BINS]),
            |(mut below, mut h), chunk| {
                for &v in chunk {
                    if is_valid_pixel(v) {
                        let dev = (v - exact_med_f32).abs();
                        if dev < mad_lo_f32 {
                            below += 1;
                        } else if dev < mad_hi_f32 {
                            let idx = ((dev as f64 - mad_region_lo) * mad_refine_inv) as usize;
                            h[idx.min(last_bin)] += 1;
                        }
                    }
                }
                (below, h)
            },
        )
        .reduce(
            || (0u64, vec![0u64; HIST_BINS]),
            |(cb1, mut h1), (cb2, h2)| {
                for (a, b) in h1.iter_mut().zip(h2.iter()) { *a += b; }
                (cb1 + cb2, h1)
            },
        );

    let mad_rank_in_region = half_count.saturating_sub(count_below);
    let mad_refine_bw = mad_refine_range / HIST_BINS as f64;
    let mad = resolve_rank_in_hist(
        &mad_refine, mad_rank_in_region, mad_region_lo, mad_refine_bw,
    );

    let sigma = (mad * MAD_TO_SIGMA).max(1e-30);

    ImageStats {
        min: global_min,
        max: global_max,
        mean,
        sigma,
        median,
        mad,
        valid_count: n,
    }
}

fn scan_minmax(slice: &[f32]) -> (f64, f64) {
    slice
        .par_chunks(CHUNK_SIZE)
        .map(|chunk| {
            let mut mn = f64::MAX;
            let mut mx = f64::MIN;
            for &v in chunk {
                if is_valid_pixel(v) {
                    let vf = v as f64;
                    if vf < mn { mn = vf; }
                    if vf > mx { mx = vf; }
                }
            }
            (mn, mx)
        })
        .reduce(
            || (f64::MAX, f64::MIN),
            |(mn1, mx1), (mn2, mx2)| (mn1.min(mn2), mx1.max(mx2)),
        )
}

fn scan_stats(slice: &[f32]) -> (f64, f64, f64, usize) {
    slice
        .par_chunks(CHUNK_SIZE)
        .map(|chunk| {
            let mut mn = f64::MAX;
            let mut mx = f64::MIN;
            let mut s = 0.0f64;
            let mut cnt = 0usize;
            for &v in chunk {
                if is_valid_pixel(v) {
                    let vf = v as f64;
                    if vf < mn { mn = vf; }
                    if vf > mx { mx = vf; }
                    s += vf;
                    cnt += 1;
                }
            }
            (mn, mx, s, cnt)
        })
        .reduce(
            || (f64::MAX, f64::MIN, 0.0, 0usize),
            |(mn1, mx1, s1, c1), (mn2, mx2, s2, c2)| {
                (mn1.min(mn2), mx1.max(mx2), s1 + s2, c1 + c2)
            },
        )
}

fn scan_sum_and_hist(
    slice: &[f32],
    data_min: f64,
    inv_bin: f64,
    last_bin: usize,
) -> (f64, usize, Vec<u64>) {
    struct Acc {
        sum: f64,
        cnt: usize,
        hist: Vec<u64>,
    }

    let result = slice
        .par_chunks(CHUNK_SIZE)
        .fold(
            || Acc { sum: 0.0, cnt: 0, hist: vec![0u64; HIST_BINS] },
            |mut acc, chunk| {
                for &v in chunk {
                    if is_valid_pixel(v) {
                        let vf = v as f64;
                        acc.sum += vf;
                        acc.cnt += 1;
                        let idx = ((vf - data_min) * inv_bin) as usize;
                        acc.hist[idx.min(last_bin)] += 1;
                    }
                }
                acc
            },
        )
        .reduce(
            || Acc { sum: 0.0, cnt: 0, hist: vec![0u64; HIST_BINS] },
            |mut a, b| {
                a.sum += b.sum;
                a.cnt += b.cnt;
                for (ai, bi) in a.hist.iter_mut().zip(b.hist.iter()) { *ai += bi; }
                a
            },
        );

    (result.sum, result.cnt, result.hist)
}

fn find_percentile_bin(hist: &[u64], total: usize, pct: f64) -> usize {
    let target = (total as f64 * pct).ceil() as u64;
    let mut cum = 0u64;
    for (i, &count) in hist.iter().enumerate() {
        cum += count;
        if cum >= target {
            return i;
        }
    }
    hist.len() - 1
}

fn interpolate_percentile(
    hist: &[u64],
    total: usize,
    pct: f64,
    data_min: f64,
    bin_width: f64,
) -> f64 {
    let target = (total as f64 * pct).ceil() as u64;
    let mut cum = 0u64;
    for (i, &count) in hist.iter().enumerate() {
        cum += count;
        if cum >= target {
            let overshoot = cum - target;
            let frac = if count > 0 { 1.0 - (overshoot as f64 / count as f64) } else { 0.5 };
            return data_min + (i as f64 + frac) * bin_width;
        }
    }
    data_min + hist.len() as f64 * bin_width
}

fn resolve_rank_in_hist(
    hist: &[u64],
    rank: u64,
    region_lo: f64,
    sub_bin_width: f64,
) -> f64 {
    if rank == 0 {
        return region_lo;
    }
    let mut cum = 0u64;
    for (i, &count) in hist.iter().enumerate() {
        cum += count;
        if cum >= rank {
            let overshoot = cum - rank;
            let frac = if count > 0 { 1.0 - (overshoot as f64 / count as f64) } else { 0.5 };
            return region_lo + (i as f64 + frac) * sub_bin_width;
        }
    }
    region_lo + hist.len() as f64 * sub_bin_width
}

pub fn compute_histogram_with_stats(data: &Array2<f32>, stats: &ImageStats) -> Histogram {
    let slice = data.as_slice().expect("Array2 must be contiguous");
    build_histogram(slice, HISTOGRAM_BINS, stats.min, stats.max)
}

pub fn build_histogram(slice: &[f32], bins: usize, dmin: f64, dmax: f64) -> Histogram {
    let range = dmax - dmin;
    if bins == 0 {
        return Histogram {
            bins: Vec::new(),
            bin_edges: vec![dmin],
            min: dmin,
            max: dmax,
        };
    }
    if is_degenerate_range(dmin, dmax) {
        return Histogram {
            bins: vec![0u32; bins],
            bin_edges: vec![dmin; bins + 1],
            min: dmin,
            max: dmax,
        };
    }

    let inv_bin_width = bins as f64 / range;

    let last = bins - 1;
    let histogram = slice
        .par_chunks(CHUNK_SIZE)
        .fold(|| vec![0u32; bins], |mut local_bins, chunk| {
            for &v in chunk {
                if is_valid_pixel(v) {
                    let idx = ((v as f64 - dmin) * inv_bin_width) as usize;
                    local_bins[idx.min(last)] += 1;
                }
            }
            local_bins
        })
        .reduce_with(|mut a, b| {
            for (ai, bi) in a.iter_mut().zip(b.iter()) {
                *ai += bi;
            }
            a
        })
        .unwrap_or_else(|| vec![0u32; bins]);

    let step = range / bins as f64;
    let bin_edges: Vec<f64> = (0..=bins).map(|i| dmin + i as f64 * step).collect();

    Histogram {
        bins: histogram,
        bin_edges,
        min: dmin,
        max: dmax,
    }
}

pub fn downsample_histogram(hist: &Histogram, target_bins: usize) -> Vec<u32> {
    let src = &hist.bins;
    let src_len = src.len();
    if target_bins >= src_len {
        return src.clone();
    }

    let mut result = vec![0u32; target_bins];
    let ratio = src_len as f64 / target_bins as f64;

    for i in 0..target_bins {
        let start = (i as f64 * ratio) as usize;
        let end = (((i + 1) as f64 * ratio) as usize).min(src_len);
        let mut sum = 0u32;
        for j in start..end {
            sum = sum.saturating_add(src[j]);
        }
        result[i] = sum;
    }

    result
}

#[cfg(test)]
pub(crate) mod zero_rule_fixture {
    use crate::core::imaging::region::RegionShape;
    use ndarray::Array2;
    use serde_json::Value;

    const GOLDENS: &str = include_str!("../../../../tests/fixtures/zero_rule/zero_rule_goldens.json");
    const MEAN_RELATIVE_TOLERANCE: f64 = 1e-12;

    pub struct Expected {
        pub count: u64,
        pub mean: f64,
        pub median: f64,
        pub sum: f64,
        pub zeros_left_out: u64,
        pub pixels: u64,
    }

    pub struct Case {
        pub image: Array2<f32>,
        pub auto_applied: String,
        doc: Value,
    }

    impl Case {
        pub fn circle(&self) -> RegionShape {
            let c = &self.doc["circle"];
            RegionShape::Circle { x: c["x"].as_f64().unwrap(), y: c["y"].as_f64().unwrap(), r: c["r"].as_f64().unwrap() }
        }

        pub fn expected(&self, selection: &str, rule: &str) -> Expected {
            let e = &self.doc[selection][rule];
            Expected {
                count: e["count"].as_u64().unwrap(),
                mean: e["mean"].as_f64().unwrap(),
                median: e["median"].as_f64().unwrap(),
                sum: e["sum"].as_f64().unwrap(),
                zeros_left_out: e["zeros_left_out"].as_u64().unwrap(),
                pixels: e["pixels"].as_u64().unwrap(),
            }
        }
    }

    pub fn case(name: &str) -> Case {
        let doc: Value = serde_json::from_str(GOLDENS).unwrap();
        let found = doc["cases"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
        let rows = found["rows"].as_u64().unwrap() as usize;
        let cols = found["cols"].as_u64().unwrap() as usize;
        let values: Vec<f32> = found["values"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
        Case {
            image: Array2::from_shape_vec((rows, cols), values).unwrap(),
            auto_applied: found["auto_applied"].as_str().unwrap().to_string(),
            doc: found,
        }
    }

    pub fn assert_close(label: &str, got: f64, want: f64) {
        assert!((got - want).abs() <= MEAN_RELATIVE_TOLERANCE * want.abs().max(1.0), "{label}: {got} vs numpy {want}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_nearest_rank_no_interpolation() {
        let base: Vec<f32> = (0..10).map(|i| i as f32).collect();
        let mut v = base.clone();
        assert_eq!(percentile(&mut v, 0.5), 5.0);
        let mut v = base.clone();
        assert_eq!(percentile(&mut v, 0.0), 0.0);
        let mut v = base.clone();
        assert_eq!(percentile(&mut v, 1.0), 9.0);
        let mut v = base.clone();
        assert_eq!(percentile(&mut v, 0.16), 1.0);
    }

    #[test]
    fn percentile_empty_is_nan() {
        let mut v: Vec<f32> = vec![];
        assert!(percentile(&mut v, 0.5).is_nan());
    }

    #[test]
    fn finite_slice_stats_keeps_zero_and_negative_pixels() {
        let region = Array2::from_shape_vec((2, 3), vec![-5.0f32, -1.0, 0.0, 2.0, 6.0, f32::NAN]).unwrap();
        let mut finite: Vec<f32> = region.iter().copied().filter(|v| v.is_finite()).collect();
        let s = finite_slice_stats(&mut finite);

        assert_eq!(s.valid_count, 5);
        assert_eq!(s.min, -5.0);
        assert_eq!(s.max, 6.0);
        assert!((s.mean - 0.4).abs() < 1e-12);
        assert_eq!(s.median, 0.0);
        assert_eq!(s.mad, 2.0);
        assert!((s.sigma - 2.0 * MAD_TO_SIGMA).abs() < 1e-12);

        let core = compute_image_stats(&region);
        assert_eq!(core.valid_count, 4);
        assert_eq!(core.min, -5.0);
        assert_eq!(core.max, 6.0);
        assert_eq!(core.median, 0.5);
    }

    #[test]
    fn padding_is_non_finite_or_exact_zero_and_negatives_are_data() {
        for v in [0.0f32, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(is_padding(v), "{}", v);
            assert!(!is_valid_pixel(v), "{}", v);
        }
        for v in [-5.0f32, -1e-30, 1e-30, 5e-8, 1e-7, 2.0, f32::MIN_POSITIVE, f32::MAX, f32::MIN] {
            assert!(!is_padding(v), "{}", v);
            assert!(is_valid_pixel(v), "{}", v);
        }
    }

    #[test]
    fn image_stats_on_zero_mean_sky_keep_the_negative_half() {
        let values: Vec<f32> = (0..400).map(|i| (i as f32 - 199.5) * 0.01).collect();
        let mut with_padding = values.clone();
        with_padding.extend([0.0f32, 0.0, f32::NAN, 0.0]);
        let data = Array2::from_shape_vec((4, 101), with_padding).unwrap();
        let s = compute_image_stats(&data);
        assert_eq!(s.valid_count, 400);
        assert!(s.median.abs() < 1e-6, "median {}", s.median);
        assert!((s.min - (-1.995)).abs() < 1e-6, "min {}", s.min);
        assert!(s.mean.abs() < 1e-6, "mean {}", s.mean);

        let hist = compute_histogram_with_stats(&data, &s);
        assert_eq!(hist.bins.iter().map(|&c| c as u64).sum::<u64>(), 400);
    }

    #[test]
    fn histogram_path_matches_exact_path_on_signed_data() {
        let n = 2100usize * 2000;
        let values: Vec<f32> = (0..n)
            .map(|i| if i % 97 == 0 { 0.0 } else { ((i * 7919) % 2001) as f32 - 1000.0 })
            .collect();
        let exact = compute_image_stats_exact(&values);
        let hist = compute_image_stats_hist(&values);
        assert_eq!(exact.valid_count, hist.valid_count);
        assert_eq!(exact.min, -1000.0);
        assert_eq!(hist.min, -1000.0);
        assert!((exact.median - hist.median).abs() < 1.0, "{} vs {}", exact.median, hist.median);
    }

    fn gaussian_field(rows: usize, cols: usize, mean: f64, seed: u64) -> Array2<f32> {
        let mut state = seed;
        let mut uniform = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        };
        Array2::from_shape_fn((rows, cols), |_| {
            (mean + (-2.0 * uniform().ln()).sqrt() * (2.0 * std::f64::consts::PI * uniform()).cos()) as f32
        })
    }

    #[test]
    fn histogram_path_survives_one_extreme_finite_pixel() {
        let clean = gaussian_field(2100, 2000, 100.0, 77);
        let mut sorted: Vec<f32> = clean.iter().copied().skip(1).collect();
        let exact_median = exact_median_mut(&mut sorted);
        let exact_mad = exact_mad_mut(&mut sorted, exact_median as f32) as f64;
        for sentinel in [1e20f32, -1.6375e30] {
            let mut data = clean.clone();
            data[[0, 0]] = sentinel;
            let stats = compute_image_stats(&data);
            assert!(
                (stats.median - exact_median).abs() < 1e-3,
                "sentinel {sentinel:e}: median {} against {exact_median}",
                stats.median
            );
            assert!(
                (stats.mad / exact_mad - 1.0).abs() < 0.01,
                "sentinel {sentinel:e}: MAD {} against {exact_mad}",
                stats.mad
            );
            assert!(stats.min <= sentinel as f64 && stats.max >= sentinel as f64);
        }
    }

    #[test]
    fn build_histogram_handles_erg_units() {
        let values = [1e-19f32, 5e-19, 1e-17];
        let hist = build_histogram(&values, 4, values[0] as f64, values[2] as f64);
        assert_eq!(hist.bins.iter().sum::<u32>(), 3, "bins {:?}", hist.bins);
        assert_eq!(hist.bins[0], 2);
        assert_eq!(hist.bins[3], 1);
        assert!(hist.bin_edges.windows(2).all(|pair| pair[1] > pair[0]), "edges {:?}", hist.bin_edges);
    }

    #[test]
    fn build_histogram_with_zero_bins_does_not_underflow() {
        let h = build_histogram(&[1.0, 2.0, 3.0], 0, 1.0, 3.0);
        assert!(h.bins.is_empty());
        assert_eq!(h.bin_edges, vec![1.0]);
    }

    #[test]
    fn finite_slice_stats_matches_core_for_positive_data_and_handles_empty() {
        let region = Array2::from_shape_vec(
            (4, 4),
            vec![
                100.0f32, 101.0, 102.0, 103.0,
                104.0, 105.0, 106.0, 107.0,
                108.0, 109.0, 110.0, 111.0,
                112.0, 8000.0, 9000.0, f32::NAN,
            ],
        )
        .unwrap();
        let mut finite: Vec<f32> = region.iter().copied().filter(|v| v.is_finite()).collect();
        let ours = finite_slice_stats(&mut finite);
        let core = compute_image_stats(&region);
        assert_eq!(ours.valid_count, core.valid_count);
        assert_eq!(ours.min, core.min);
        assert_eq!(ours.max, core.max);
        assert_eq!(ours.median, core.median);
        assert_eq!(ours.mad, core.mad);
        assert!((ours.mean - core.mean).abs() < 1e-9);

        let empty = finite_slice_stats(&mut []);
        assert_eq!(empty.valid_count, 0);
    }

    fn two_copy_reference(data: &Array2<f32>) -> (Option<ImageStats>, usize) {
        let non_finite = data.iter().filter(|v| !v.is_finite()).count();
        let mut valid: Vec<f32> = data.iter().copied().filter(|v| is_valid_pixel(*v)).collect();
        if valid.is_empty() {
            return (None, non_finite);
        }
        let mut min = f64::MAX;
        let mut max = f64::MIN;
        let mut sum = 0.0f64;
        for &v in valid.iter() {
            min = min.min(v as f64);
            max = max.max(v as f64);
            sum += v as f64;
        }
        let median = exact_median_mut(&mut valid);
        let mut deviations = valid.to_vec();
        let mad = exact_mad_mut(&mut deviations, median as f32) as f64;
        let stats = ImageStats {
            min,
            max,
            median,
            mad,
            sigma: (mad * MAD_TO_SIGMA).max(1e-30),
            mean: sum / valid.len() as f64,
            valid_count: valid.len() as u64,
        };
        (Some(stats), non_finite)
    }

    fn assert_same(ours: (Option<ImageStats>, usize), reference: (Option<ImageStats>, usize)) {
        assert_eq!(ours.1, reference.1, "non-finite count");
        match (ours.0, reference.0) {
            (None, None) => {}
            (Some(a), Some(b)) => {
                assert_eq!(a.valid_count, b.valid_count);
                assert_eq!(a.min, b.min);
                assert_eq!(a.max, b.max);
                assert_eq!(a.median, b.median);
                assert_eq!(a.mad, b.mad);
                assert_eq!(a.sigma, b.sigma);
                assert_eq!(a.mean, b.mean);
            }
            (a, b) => panic!("stats presence differs: {a:?} vs {b:?}"),
        }
    }

    #[test]
    fn finite_output_stats_matches_the_two_copy_reference() {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(42);
        let (rows, cols) = (301usize, 517usize);
        let values: Vec<f32> = (0..rows * cols)
            .map(|_| match rng.gen_range(0..100) {
                0..=4 => f32::NAN,
                5 => f32::INFINITY,
                6 => f32::NEG_INFINITY,
                7..=11 => 0.0,
                _ => rng.gen_range(-500.0f32..2000.0),
            })
            .collect();
        let data = Array2::from_shape_vec((rows, cols), values).unwrap();
        assert!(rows * cols > 2 * CHUNK_SIZE);
        assert_same(finite_output_stats(&data), two_copy_reference(&data));

        let transposed = data.clone().reversed_axes();
        assert!(transposed.as_slice().is_none());
        assert_same(finite_output_stats(&transposed), two_copy_reference(&transposed));

        let strided = data.slice(ndarray::s![..;2, 1..;3]).to_owned();
        assert_same(finite_output_stats(&strided), two_copy_reference(&strided));

        let odd = Array2::from_shape_vec((1, 5), vec![3.0f32, -1.0, f32::NAN, 7.0, 0.0]).unwrap();
        assert_same(finite_output_stats(&odd), two_copy_reference(&odd));

        let nothing = Array2::from_shape_vec((2, 2), vec![0.0f32, f32::NAN, f32::INFINITY, 0.0]).unwrap();
        assert_eq!(finite_output_stats(&nothing).1, 2);
        assert_same(finite_output_stats(&nothing), two_copy_reference(&nothing));
    }
}
