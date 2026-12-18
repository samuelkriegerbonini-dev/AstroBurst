use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use ndarray::{Array2, ArrayView2};
use rayon::prelude::*;

use crate::core::alignment::pair;
use crate::core::imaging::stats::is_valid_pixel;
use crate::core::stacking::planes::{
    check_planes, cropped_plane, plan_planes, plane_weight, planes_in_use, resampled_sigma, resampled_weight,
    typical_inverse_variance, typical_weight, without_excluded, FramePlanes,
};
use crate::core::stacking::{
    never_cancelled, no_stage, stop_if_cancelled, CancelCheck, StageCallback, STAGE_ALIGN, STAGE_COMBINE,
};
use crate::math::median::{exact_mad_mut, f32_cmp, median_f32_mut};
use crate::types::constants::MAD_TO_SIGMA;
use crate::types::stacking::{
    CombineMethod, FrameAlignment, NormalizationMethod, RejectionMethod, RejectionNormalization,
    RejectionParams, StackConfig, StackResult, StarFit, WeightKind,
};

const MEAN_ABS_DEV_TO_SIGMA: f64 = 1.2533141;
const WINSOR_HALF_WIDTH_SIGMAS: f32 = 1.5;
const WINSOR_SIGMA_CORRECTION: f64 = 1.134;
const WINSOR_MAX_STEPS: usize = 10;
const WINSOR_RELATIVE_TOLERANCE: f32 = 1e-4;
const LINEAR_FIT_MIN_SAMPLES: usize = 5;
const PERCENTILE_MIN_SAMPLES: usize = 3;
pub(crate) const FRAME_STATS_MAX_SAMPLES: usize = 131_072;
const MULTIPLICATIVE_MAX_RATIO: f64 = 10.0;
const MULTIPLICATIVE_MIN_LEVEL_SIGMAS: f64 = 3.0;
const PERCENTILE_MIN_WINDOW_SIGMAS: f64 = 0.5;
const PERCENTILE_LEVEL_QUANTILE: f64 = 0.1;
const SECOND_DIFFERENCE_VARIANCE: f64 = 6.0;
const SMALL_SAMPLE_MIN: usize = 3;
const SMALL_SAMPLE_MAX: usize = 5;
const STUDENT3_SERIES_FROM: f64 = 30.0;
const STUDENT3_SERIES_TERMS: i32 = 8;
const STUDENT3_BISECTIONS: usize = 80;
const NEGLIGIBLE_WEIGHT: f64 = 1e-12;

pub const E_SIZES_ALIGN_OFF: &str = "Frames have different sizes (frame 1 is {w1}x{h1}, frame {k} is {wk}x{hk}); with alignment off they would be stacked by their top-left corner. Turn alignment on, or crop/resample the frames to one size first.";
pub const W_SIZES_CROPPED: &str = "Frames {list} were cropped to the smallest frame ({w}x{h}) at the top-left before alignment.";

fn scale_from_deviations(mad: f32, abs_devs: &[f32]) -> f32 {
    let robust = mad as f64 * MAD_TO_SIGMA;
    if robust > 0.0 {
        return robust as f32;
    }
    let mean_abs = abs_devs.iter().map(|d| *d as f64).sum::<f64>() / abs_devs.len().max(1) as f64;
    (mean_abs * MEAN_ABS_DEV_TO_SIGMA) as f32
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub value: f32,
    pub cmp: f32,
    pub frame: u16,
}

impl Sample {
    pub fn plain(value: f32, frame: u16) -> Self {
        Self { value, cmp: value, frame }
    }

    pub fn normalized(value: f32, cmp: f32, frame: u16) -> Self {
        Self { value, cmp, frame }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelOutcome {
    pub value: f32,
    pub rejected_low: u16,
    pub rejected_high: u16,
    pub kept: usize,
}

#[derive(Default)]
pub struct KernelScratch {
    deviations: Vec<f32>,
    work: Vec<f32>,
    student: Option<StudentLimits>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct StudentLimits {
    sigma_low: f32,
    sigma_high: f32,
    low: [f64; SMALL_SAMPLE_MAX - 2],
    high: [f64; SMALL_SAMPLE_MAX - 2],
}

impl KernelScratch {
    fn student_limits(&mut self, cfg: &RejectionParams) -> StudentLimits {
        match self.student {
            Some(limits) if limits.sigma_low == cfg.sigma_low && limits.sigma_high == cfg.sigma_high => limits,
            _ => {
                let quantiles = |sigma: f32| -> [f64; SMALL_SAMPLE_MAX - 2] {
                    std::array::from_fn(|i| student_threshold(sigma as f64, i + 1))
                };
                let limits = StudentLimits {
                    sigma_low: cfg.sigma_low,
                    sigma_high: cfg.sigma_high,
                    low: quantiles(cfg.sigma_low),
                    high: quantiles(cfg.sigma_high),
                };
                self.student = Some(limits);
                limits
            }
        }
    }
}

fn gaussian_upper_tail(sigma: f64) -> f64 {
    0.5 * libm::erfc(sigma / std::f64::consts::SQRT_2)
}

fn student3_upper_tail(t: f64) -> f64 {
    let u = t / 3f64.sqrt();
    if u <= STUDENT3_SERIES_FROM {
        return ((1.0 / u).atan() - u / (1.0 + u * u)) / std::f64::consts::PI;
    }
    let inverse_square = 1.0 / (u * u);
    let mut power = inverse_square / u;
    let mut sum = 0.0;
    for j in 1..=STUDENT3_SERIES_TERMS {
        let sign = if j % 2 == 1 { 1.0 } else { -1.0 };
        sum += sign * (2 * j) as f64 / (2 * j + 1) as f64 * power;
        power *= inverse_square;
    }
    sum / std::f64::consts::PI
}

fn student3_quantile(tail: f64) -> f64 {
    let mut hi = 1.0f64;
    while student3_upper_tail(hi) > tail {
        hi *= 2.0;
        if !hi.is_finite() {
            return f64::INFINITY;
        }
    }
    let mut lo = 0.0f64;
    for _ in 0..STUDENT3_BISECTIONS {
        let mid = 0.5 * (lo + hi);
        if student3_upper_tail(mid) > tail {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

pub(crate) fn student_threshold(sigma: f64, dof: usize) -> f64 {
    let tail = gaussian_upper_tail(sigma);
    if !(tail > 0.0) {
        return f64::INFINITY;
    }
    if tail >= 0.5 {
        return 0.0;
    }
    match dof {
        1 => 1.0 / (std::f64::consts::PI * tail).tan(),
        2 => (1.0 - 2.0 * tail) / (2.0 * tail * (1.0 - tail)).sqrt(),
        _ => student3_quantile(tail),
    }
}

struct Clipped {
    kept: usize,
    low: usize,
    high: usize,
    last_center: f32,
}

impl Clipped {
    fn untouched(n: usize, last_center: f32) -> Self {
        Self { kept: n, low: 0, high: 0, last_center }
    }
}

pub fn reject_and_combine(
    samples: &mut [Sample],
    weights: Option<&[f64]>,
    cfg: &RejectionParams,
) -> PixelOutcome {
    let mut scratch = KernelScratch::default();
    reject_and_combine_with(samples, weights, cfg, &mut scratch)
}

pub fn reject_and_combine_with(
    samples: &mut [Sample],
    weights: Option<&[f64]>,
    cfg: &RejectionParams,
    scratch: &mut KernelScratch,
) -> PixelOutcome {
    let n = samples.len();
    if n == 0 {
        return PixelOutcome { value: f32::NAN, rejected_low: 0, rejected_high: 0, kept: 0 };
    }
    if n == 1 {
        let value = match weights.filter(|_| cfg.combine == CombineMethod::Mean) {
            Some(w) => weighted_mean(samples, w),
            None => samples[0].value,
        };
        return PixelOutcome { value, rejected_low: 0, rejected_high: 0, kept: 1 };
    }

    let clipped = match cfg.rejection {
        RejectionMethod::None => Clipped::untouched(n, f32::NAN),
        RejectionMethod::SigmaClip => sigma_clip(samples, cfg, scratch),
        RejectionMethod::WinsorizedSigmaClip => winsorized_sigma_clip(samples, cfg, scratch),
        RejectionMethod::LinearFitClip => {
            if n >= LINEAR_FIT_MIN_SAMPLES {
                linear_fit_clip(samples, cfg, scratch)
            } else {
                sigma_clip(samples, cfg, scratch)
            }
        }
        RejectionMethod::PercentileClip => percentile_clip(samples, cfg),
        RejectionMethod::MinMax => min_max_clip(samples, cfg),
    };

    let value = if clipped.kept == 0 {
        if clipped.last_center.is_finite() { clipped.last_center } else { 0.0 }
    } else {
        combine_kept(&samples[..clipped.kept], weights, cfg.combine, scratch)
    };

    PixelOutcome {
        value,
        rejected_low: clipped.low as u16,
        rejected_high: clipped.high as u16,
        kept: clipped.kept,
    }
}

fn partition_by_deviation(samples: &mut [Sample], center: f32, lo: f32, hi: f32) -> (usize, usize, usize) {
    let mut write = 0;
    let mut low = 0;
    let mut high = 0;
    for read in 0..samples.len() {
        let dev = samples[read].cmp - center;
        if dev >= lo && dev <= hi {
            samples.swap(write, read);
            write += 1;
        } else if dev < lo {
            low += 1;
        } else {
            high += 1;
        }
    }
    (write, low, high)
}

fn median_by_cmp(samples: &mut [Sample]) -> f32 {
    let mid = samples.len() / 2;
    samples.select_nth_unstable_by(mid, |a, b| f32_cmp(&a.cmp, &b.cmp));
    samples[mid].cmp
}

fn robust_sigma(samples: &[Sample], center: f32, scratch: &mut KernelScratch) -> f32 {
    scratch.deviations.clear();
    scratch.deviations.extend(samples.iter().map(|s| (s.cmp - center).abs()));
    let dmid = scratch.deviations.len() / 2;
    scratch.deviations.select_nth_unstable_by(dmid, |a, b| f32_cmp(a, b));
    let mad = scratch.deviations[dmid];
    scale_from_deviations(mad, &scratch.deviations)
}

fn mean_and_sample_sigma(samples: &[Sample]) -> (f32, f32) {
    let n = samples.len() as f64;
    let mean = samples.iter().map(|s| s.cmp as f64).sum::<f64>() / n;
    let variance = samples
        .iter()
        .map(|s| {
            let d = s.cmp as f64 - mean;
            d * d
        })
        .sum::<f64>()
        / (n - 1.0).max(1.0);
    (mean as f32, variance.sqrt() as f32)
}

fn deleted_residual_excess(kept: &[Sample], index: usize, cfg: &RejectionParams, limits: &StudentLimits) -> (f64, bool) {
    let count = kept.len() as f64;
    let value = kept[index].cmp as f64;
    let others = || kept.iter().enumerate().filter(move |(j, _)| *j != index).map(|(_, s)| s.cmp as f64);
    let others_mean = others().sum::<f64>() / (count - 1.0);
    let deviation = value - others_mean;
    let is_high = deviation > 0.0;
    let (sigma, limit) = if is_high {
        (cfg.sigma_high, limits.high[kept.len() - SMALL_SAMPLE_MIN])
    } else {
        (cfg.sigma_low, limits.low[kept.len() - SMALL_SAMPLE_MIN])
    };
    let (min, max) = others().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let excess = if min == max {
        if value != min && (sigma as f64) * MEAN_ABS_DEV_TO_SIGMA < count {
            f64::INFINITY
        } else {
            0.0
        }
    } else {
        let others_sigma = (others().map(|v| (v - others_mean).powi(2)).sum::<f64>() / (count - 2.0)).sqrt();
        deviation.abs() / (others_sigma * (count / (count - 1.0)).sqrt()) / limit
    };
    (excess, is_high)
}

fn small_sample_sigma_clip(samples: &mut [Sample], cfg: &RejectionParams, scratch: &mut KernelScratch) -> Clipped {
    let limits = scratch.student_limits(cfg);
    let mut len = samples.len();
    let mut low = 0;
    let mut high = 0;
    let mut last_center = f32::NAN;

    for _ in 0..cfg.max_iterations {
        if len < SMALL_SAMPLE_MIN {
            break;
        }
        last_center = (samples[..len].iter().map(|s| s.cmp as f64).sum::<f64>() / len as f64) as f32;
        let mut worst: Option<(usize, f64, bool)> = None;
        for index in 0..len {
            let (excess, is_high) = deleted_residual_excess(&samples[..len], index, cfg, &limits);
            if excess > 1.0 && worst.map_or(true, |(_, largest, _)| excess > largest) {
                worst = Some((index, excess, is_high));
            }
        }
        let Some((index, _, is_high)) = worst else {
            break;
        };
        samples.swap(index, len - 1);
        len -= 1;
        if is_high {
            high += 1;
        } else {
            low += 1;
        }
    }

    Clipped { kept: len, low, high, last_center }
}

fn sigma_clip(samples: &mut [Sample], cfg: &RejectionParams, scratch: &mut KernelScratch) -> Clipped {
    if (SMALL_SAMPLE_MIN..=SMALL_SAMPLE_MAX).contains(&samples.len()) {
        return small_sample_sigma_clip(samples, cfg, scratch);
    }
    let mut len = samples.len();
    let mut low = 0;
    let mut high = 0;
    let mut last_center = f32::NAN;

    for iteration in 0..cfg.max_iterations {
        if len < 2 {
            break;
        }
        let (center, sigma) = if iteration == 0 {
            let med = median_by_cmp(&mut samples[..len]);
            (med, robust_sigma(&samples[..len], med, scratch))
        } else {
            mean_and_sample_sigma(&samples[..len])
        };
        last_center = center;
        if sigma <= 0.0 {
            break;
        }
        let (write, l, h) = partition_by_deviation(
            &mut samples[..len],
            center,
            -cfg.sigma_low * sigma,
            cfg.sigma_high * sigma,
        );
        low += l;
        high += h;
        let removed = len - write;
        len = write;
        if removed == 0 {
            break;
        }
    }

    Clipped { kept: len, low, high, last_center }
}

fn winsorized_sigma(
    samples: &[Sample],
    center: f32,
    initial_sigma: f32,
    cutoff: f32,
    scratch: &mut KernelScratch,
) -> f32 {
    let n = samples.len() as f64;
    let bound = if cutoff.is_finite() && cutoff > 0.0 { cutoff * initial_sigma } else { f32::INFINITY };
    scratch.work.clear();
    scratch.work.extend(samples.iter().map(|s| s.cmp.clamp(center - bound, center + bound)));

    let mut sigma = initial_sigma;
    for _ in 0..WINSOR_MAX_STEPS {
        let half = WINSOR_HALF_WIDTH_SIGMAS * sigma;
        let (lo, hi) = (center - half, center + half);
        let mean = scratch.work.iter().map(|v| v.clamp(lo, hi) as f64).sum::<f64>() / n;
        let variance = scratch
            .work
            .iter()
            .map(|v| {
                let d = v.clamp(lo, hi) as f64 - mean;
                d * d
            })
            .sum::<f64>()
            / (n - 1.0).max(1.0);
        let next = (variance.sqrt() * WINSOR_SIGMA_CORRECTION) as f32;
        if next <= 0.0 {
            return sigma;
        }
        let converged = (next - sigma).abs() <= WINSOR_RELATIVE_TOLERANCE * sigma;
        sigma = next;
        if converged {
            break;
        }
    }
    sigma
}

fn winsorized_sigma_clip(samples: &mut [Sample], cfg: &RejectionParams, scratch: &mut KernelScratch) -> Clipped {
    let mut len = samples.len();
    let mut low = 0;
    let mut high = 0;
    let mut last_center = f32::NAN;

    for _ in 0..cfg.max_iterations {
        if len < 3 {
            break;
        }
        let med = median_by_cmp(&mut samples[..len]);
        last_center = med;
        let robust = robust_sigma(&samples[..len], med, scratch);
        if robust <= 0.0 {
            break;
        }
        let sigma = winsorized_sigma(&samples[..len], med, robust, cfg.winsor_cutoff, scratch);
        if sigma <= 0.0 {
            break;
        }
        let (write, l, h) = partition_by_deviation(
            &mut samples[..len],
            med,
            -cfg.sigma_low * sigma,
            cfg.sigma_high * sigma,
        );
        low += l;
        high += h;
        let removed = len - write;
        len = write;
        if removed == 0 {
            break;
        }
    }

    Clipped { kept: len, low, high, last_center }
}

fn fit_line_inner_ranks(sorted: &[Sample]) -> (f32, f32) {
    let n = sorted.len();
    let trim = n / 4;
    let (start, end) = (trim, n - trim);
    let count = (end - start) as f64;
    let mean_x = (start + end - 1) as f64 / 2.0;
    let mean_y = sorted[start..end].iter().map(|s| s.cmp as f64).sum::<f64>() / count;
    let mut sxy = 0.0f64;
    let mut sxx = 0.0f64;
    for (i, s) in sorted[start..end].iter().enumerate() {
        let dx = (start + i) as f64 - mean_x;
        sxy += dx * (s.cmp as f64 - mean_y);
        sxx += dx * dx;
    }
    let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
    let intercept = mean_y - slope * mean_x;
    (intercept as f32, slope as f32)
}

fn linear_fit_clip(samples: &mut [Sample], cfg: &RejectionParams, scratch: &mut KernelScratch) -> Clipped {
    let mut len = samples.len();
    let mut low = 0;
    let mut high = 0;
    let mut last_center = f32::NAN;

    for _ in 0..cfg.max_iterations {
        if len < LINEAR_FIT_MIN_SAMPLES {
            break;
        }
        samples[..len].sort_unstable_by(|a, b| f32_cmp(&a.cmp, &b.cmp));
        let (intercept, slope) = fit_line_inner_ranks(&samples[..len]);
        last_center = intercept + slope * (len as f32 / 2.0);

        scratch.deviations.clear();
        scratch.deviations.extend(
            samples[..len]
                .iter()
                .enumerate()
                .map(|(i, s)| (s.cmp - (intercept + slope * i as f32)).abs()),
        );
        let dmid = len / 2;
        scratch.deviations.select_nth_unstable_by(dmid, |a, b| f32_cmp(a, b));
        let dispersion = scale_from_deviations(scratch.deviations[dmid], &scratch.deviations);
        if dispersion <= 0.0 {
            break;
        }

        let lo = -cfg.sigma_low * dispersion;
        let hi = cfg.sigma_high * dispersion;
        let mut write = 0;
        for read in 0..len {
            let residual = samples[read].cmp - (intercept + slope * read as f32);
            if residual >= lo && residual <= hi {
                samples.swap(write, read);
                write += 1;
            } else if residual < lo {
                low += 1;
            } else {
                high += 1;
            }
        }
        let removed = len - write;
        len = write;
        if removed == 0 {
            break;
        }
    }

    Clipped { kept: len, low, high, last_center }
}

fn percentile_clip(samples: &mut [Sample], cfg: &RejectionParams) -> Clipped {
    let n = samples.len();
    if n < PERCENTILE_MIN_SAMPLES {
        return Clipped::untouched(n, f32::NAN);
    }
    let med = median_by_cmp(samples);
    let magnitude = med.abs();
    if !(magnitude > 0.0) || !magnitude.is_finite() {
        return Clipped::untouched(n, med);
    }
    let lo = -cfg.percentile_low.max(0.0) * magnitude;
    let hi = cfg.percentile_high.max(0.0) * magnitude;
    let (write, low, high) = partition_by_deviation(samples, med, lo, hi);
    Clipped { kept: write, low, high, last_center: med }
}

fn min_max_clip(samples: &mut [Sample], cfg: &RejectionParams) -> Clipped {
    let n = samples.len();
    let (low, high) = (cfg.minmax_low, cfg.minmax_high);
    if low.checked_add(high).map_or(true, |dropped| n <= dropped) {
        return Clipped::untouched(n, f32::NAN);
    }
    samples.sort_unstable_by(|a, b| f32_cmp(&a.cmp, &b.cmp));
    samples.rotate_left(low);
    Clipped { kept: n - low - high, low, high, last_center: f32::NAN }
}

fn plain_mean(kept: &[Sample]) -> f32 {
    (kept.iter().map(|s| s.value as f64).sum::<f64>() / kept.len() as f64) as f32
}

fn weighted_mean(kept: &[Sample], weights: &[f64]) -> f32 {
    let mut vsum = 0.0f64;
    let mut wsum = 0.0f64;
    for s in kept {
        let w = weights.get(s.frame as usize).copied().unwrap_or(1.0);
        vsum += s.value as f64 * w;
        wsum += w;
    }
    if wsum > NEGLIGIBLE_WEIGHT {
        (vsum / wsum) as f32
    } else if weights.iter().any(|w| *w > NEGLIGIBLE_WEIGHT) {
        f32::NAN
    } else {
        plain_mean(kept)
    }
}

fn kept_weight_sum(kept: &[Sample], weights: Option<&[f64]>, combine: CombineMethod) -> (f64, bool) {
    let Some(weights) = weights.filter(|_| combine == CombineMethod::Mean) else {
        return (kept.len() as f64, true);
    };
    let sum: f64 = kept.iter().map(|s| weights.get(s.frame as usize).copied().unwrap_or(1.0)).sum();
    if sum > NEGLIGIBLE_WEIGHT {
        (sum, false)
    } else if weights.iter().any(|w| *w > NEGLIGIBLE_WEIGHT) {
        (0.0, false)
    } else {
        (kept.len() as f64, true)
    }
}

fn combine_kept(
    kept: &[Sample],
    weights: Option<&[f64]>,
    method: CombineMethod,
    scratch: &mut KernelScratch,
) -> f32 {
    match method {
        CombineMethod::Mean => match weights {
            Some(w) => weighted_mean(kept, w),
            None => plain_mean(kept),
        },
        CombineMethod::Median => {
            scratch.work.clear();
            scratch.work.extend(kept.iter().map(|s| s.value));
            median_f32_mut(&mut scratch.work)
        }
        CombineMethod::Min => kept.iter().map(|s| s.value).fold(f32::INFINITY, f32::min),
        CombineMethod::Max => kept.iter().map(|s| s.value).fold(f32::NEG_INFINITY, f32::max),
    }
}

pub fn validate_frame_weights(weights: Option<&[f64]>, frames: usize) -> Result<()> {
    let Some(weights) = weights else {
        return Ok(());
    };
    if weights.len() != frames {
        bail!(
            "{} frame weights were given for {} frames; pass exactly one weight per frame",
            weights.len(),
            frames
        );
    }
    if let Some((i, w)) = weights.iter().enumerate().find(|(_, w)| !w.is_finite() || **w < 0.0) {
        bail!("Weight {} of frame {} is invalid; frame weights must be finite and not negative", w, i + 1);
    }
    Ok(())
}

pub fn validate_minmax_counts(rejection: RejectionMethod, low: usize, high: usize, frames: usize) -> Result<()> {
    if rejection != RejectionMethod::MinMax {
        return Ok(());
    }
    let Some(dropped) = low.checked_add(high) else {
        bail!("Min/max rejection counts are too large (low {}, high {})", low, high);
    };
    if dropped >= frames {
        bail!(
            "Min/max rejection drops the {} lowest and {} highest values of each pixel, so it needs more than {} frames, but {} were given; lower the counts or add frames",
            low,
            high,
            dropped,
            frames
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameStats {
    pub(crate) location: f32,
    pub(crate) scale: f32,
}

fn faint_level_and_pixel_noise(frame: ArrayView2<f32>) -> Option<(f64, f64)> {
    let (rows, cols) = frame.dim();
    let row_stride = (rows.saturating_mul(cols) / FRAME_STATS_MAX_SAMPLES).max(1);
    let mut magnitudes: Vec<f32> = Vec::new();
    let mut curvature: Vec<f32> = Vec::new();
    for row in frame.rows().into_iter().step_by(row_stride) {
        let (mut before, mut last): (Option<f32>, Option<f32>) = (None, None);
        for &v in row.iter() {
            if !is_valid_pixel(v) {
                (before, last) = (None, None);
                continue;
            }
            magnitudes.push(v.abs());
            if let (Some(a), Some(b)) = (before, last) {
                curvature.push(a - 2.0 * b + v);
            }
            (before, last) = (last, Some(v));
        }
    }
    if curvature.len() < 2 {
        return None;
    }
    let k = ((magnitudes.len() as f64 * PERCENTILE_LEVEL_QUANTILE) as usize).min(magnitudes.len() - 1);
    magnitudes.select_nth_unstable_by(k, f32_cmp);
    let level = magnitudes[k] as f64;
    let center = median_f32_mut(&mut curvature);
    let mad = exact_mad_mut(&mut curvature, center);
    let noise = scale_from_deviations(mad, &curvature) as f64 / SECOND_DIFFERENCE_VARIANCE.sqrt();
    Some((level, noise))
}

pub(crate) fn check_percentile_window(reference: ArrayView2<f32>, frames: usize, params: &RejectionParams) -> Result<()> {
    if params.rejection != RejectionMethod::PercentileClip || frames < PERCENTILE_MIN_SAMPLES {
        return Ok(());
    }
    let fraction = [params.percentile_low, params.percentile_high]
        .into_iter()
        .filter(|f| *f > 0.0)
        .fold(f32::INFINITY, f32::min);
    if !fraction.is_finite() {
        return Ok(());
    }
    let Some((level, noise)) = faint_level_and_pixel_noise(reference) else {
        return Ok(());
    };
    if noise > 0.0 && fraction as f64 * level < PERCENTILE_MIN_WINDOW_SIGMAS * noise {
        bail!(
            "Percentile clipping keeps samples within {}% below and {}% above each pixel's median, so every pixel must sit well above zero. A tenth of the reference frame's pixels are within {:.4} of zero while its pixel-to-pixel noise is {:.4}, so ordinary noise at those pixels would be rejected as outliers (typical of sky-subtracted or pedestal-free data). Use sigma clipping or winsorized sigma clipping instead.",
            params.percentile_low * 100.0,
            params.percentile_high * 100.0,
            level,
            noise
        );
    }
    Ok(())
}

fn overlap_frame_stats(frames: &[&[f32]], npix: usize) -> Option<Vec<FrameStats>> {
    let stride = (npix / FRAME_STATS_MAX_SAMPLES).max(1);
    let mut per_frame: Vec<Vec<f32>> = vec![Vec::with_capacity(npix / stride + 1); frames.len()];
    for idx in (0..npix).step_by(stride) {
        if frames.iter().all(|f| f[idx].is_finite()) {
            for (f, buf) in frames.iter().zip(per_frame.iter_mut()) {
                buf.push(f[idx]);
            }
        }
    }
    stats_of_common_samples(per_frame)
}

pub(crate) fn stats_of_common_samples(per_frame: Vec<Vec<f32>>) -> Option<Vec<FrameStats>> {
    if per_frame.first().map_or(true, |b| b.len() < 2) {
        return None;
    }
    Some(
        per_frame
            .into_par_iter()
            .map(|mut buf| {
                let location = median_f32_mut(&mut buf);
                let mad = exact_mad_mut(&mut buf, location);
                FrameStats { location, scale: (mad as f64 * MAD_TO_SIGMA) as f32 }
            })
            .collect(),
    )
}

fn clearly_above_noise(stats: FrameStats) -> bool {
    stats.location as f64 >= MULTIPLICATIVE_MIN_LEVEL_SIGMAS * stats.scale as f64
}

fn multiplicative_scale(reference: FrameStats, frame: FrameStats) -> Option<f64> {
    let (m0, mf) = (reference.location as f64, frame.location as f64);
    if !(m0 > 0.0 && mf > 0.0 && m0.is_finite() && mf.is_finite()) {
        return None;
    }
    let ratio = m0 / mf;
    let comparable = ratio >= 1.0 / MULTIPLICATIVE_MAX_RATIO && ratio <= MULTIPLICATIVE_MAX_RATIO;
    (comparable || (clearly_above_noise(reference) && clearly_above_noise(frame))).then_some(ratio)
}

fn normalization_terms(method: NormalizationMethod, reference: FrameStats, frame: FrameStats) -> Option<(f64, f64)> {
    let (m0, s0) = (reference.location as f64, reference.scale as f64);
    let (mf, sf) = (frame.location as f64, frame.scale as f64);
    let scale_ratio = if s0 > 0.0 && sf > 0.0 && s0.is_finite() && sf.is_finite() { s0 / sf } else { 1.0 };
    let location_shift = if m0.is_finite() && mf.is_finite() { m0 - mf } else { 0.0 };
    match method {
        NormalizationMethod::None => Some((0.0, 1.0)),
        NormalizationMethod::Additive => Some((location_shift, 1.0)),
        NormalizationMethod::Multiplicative => multiplicative_scale(reference, frame).map(|ratio| (0.0, ratio)),
        NormalizationMethod::AdditiveScaling => Some((m0 - scale_ratio * mf, scale_ratio)),
        NormalizationMethod::MultiplicativeScaling => Some((0.0, scale_ratio)),
    }
}

fn unmeasurable_cause(frames: &[Cow<Array2<f32>>], members: &[usize], total: usize) -> String {
    let blank: Vec<String> = frames
        .iter()
        .zip(members)
        .filter(|(frame, _)| !frame.iter().any(|v| v.is_finite()))
        .map(|(_, &i)| (i + 1).to_string())
        .collect();
    if blank.is_empty() {
        "fewer than 2 pixels are finite in every frame at once, so the frames share no common area to measure".to_string()
    } else {
        format!("frame(s) {} of {} contain no finite pixels", blank.join(", "), total)
    }
}

pub(crate) fn comparison_terms(location: f32, relative_scale: f32, reference_location: f32) -> (f64, f64) {
    let scale = 1.0 / relative_scale as f64;
    (reference_location as f64 - location as f64 * scale, scale)
}

pub(crate) fn rejection_rescaling(
    stats: &[FrameStats],
    applied: &[(f64, f64)],
) -> Vec<Option<(f32, f32)>> {
    let post: Vec<(f64, f64)> = stats
        .iter()
        .zip(applied)
        .map(|(st, &(offset, scale))| (st.location as f64 * scale + offset, st.scale as f64 * scale))
        .collect();
    let (m0, s0) = post[0];
    post.iter()
        .map(|&(m, s)| {
            let relative = if s0 > 0.0 && s > 0.0 { s / s0 } else { 1.0 };
            if m == m0 && relative == 1.0 {
                None
            } else {
                Some((m as f32, relative as f32))
            }
        })
        .collect()
}

struct PlaneRows<'a> {
    sigmas: Vec<Option<&'a [f32]>>,
    weights: Vec<Option<&'a [f32]>>,
    sigma_scales: Vec<f64>,
    frame_factors: Vec<f64>,
    weighted: bool,
    weight_unit: f64,
    propagate: bool,
}

impl PlaneRows<'_> {
    fn sigma_at(&self, frame: usize, idx: usize) -> f64 {
        self.sigmas[frame].map_or(f64::NAN, |sigma| sigma[idx] as f64 * self.sigma_scales[frame])
    }

    fn pixel_weight(&self, frame: usize, idx: usize) -> f64 {
        if let Some(weight) = self.weights[frame] {
            return plane_weight(weight[idx], self.sigma_scales[frame], self.frame_factors[frame], self.weight_unit);
        }
        let sigma = self.sigma_at(frame, idx);
        if sigma.is_finite() && sigma > 0.0 {
            self.frame_factors[frame] / (sigma * sigma * self.weight_unit)
        } else {
            0.0
        }
    }

    fn error_and_weight(&self, kept: &[Sample], weights: Option<&[f64]>, combine: CombineMethod, idx: usize) -> (f32, f32) {
        let (sum, unit_weights) = kept_weight_sum(kept, weights, combine);
        let weight = if self.weighted { sum * self.weight_unit } else { sum };
        if !self.propagate || !(sum > 0.0) {
            return (f32::NAN, weight as f32);
        }
        let variance: f64 = kept
            .iter()
            .map(|s| {
                let frame = s.frame as usize;
                let w = match weights.filter(|_| !unit_weights) {
                    Some(weights) => weights.get(frame).copied().unwrap_or(1.0),
                    None => 1.0,
                };
                (w * self.sigma_at(frame, idx)).powi(2)
            })
            .sum();
        ((variance.sqrt() / sum) as f32, weight as f32)
    }
}

struct RowCombiner<'a> {
    slices: &'a [&'a [f32]],
    cols: usize,
    rescaling: Option<&'a [Option<(f32, f32)>]>,
    reference_location: f32,
    weights: Option<&'a [f64]>,
    params: &'a RejectionParams,
    planes: Option<&'a PlaneRows<'a>>,
}

impl RowCombiner<'_> {
    fn combine_row(
        &self,
        y: usize,
        row_buf: &mut [f32],
        mut low_map: Option<&mut [u16]>,
        mut high_map: Option<&mut [u16]>,
        mut error_and_weight: Option<(&mut [f32], &mut [f32])>,
    ) -> u64 {
        let base = y * self.cols;
        let mut rejected: u64 = 0;
        let mut samples: Vec<Sample> = Vec::with_capacity(self.slices.len());
        let mut scratch = KernelScratch::default();
        let mut pixel_weights: Vec<f64> = match self.planes {
            Some(planes) if planes.weighted => vec![0.0; self.slices.len()],
            _ => Vec::new(),
        };
        for x in 0..self.cols {
            samples.clear();
            pixel_weights.fill(0.0);
            let idx = base + x;
            for (i, s) in self.slices.iter().enumerate() {
                let v = s[idx];
                if !v.is_finite() {
                    continue;
                }
                let cmp = match self.rescaling.and_then(|r| r[i]) {
                    Some((location, relative_scale)) => (v - location) / relative_scale + self.reference_location,
                    None => v,
                };
                samples.push(Sample::normalized(v, cmp, i as u16));
                if let (Some(planes), Some(weight)) = (self.planes, pixel_weights.get_mut(i)) {
                    *weight = planes.pixel_weight(i, idx);
                }
            }
            let weights = if pixel_weights.is_empty() { self.weights } else { Some(pixel_weights.as_slice()) };
            let out = reject_and_combine_with(&mut samples, weights, self.params, &mut scratch);
            row_buf[x] = out.value;
            rejected += out.rejected_low as u64 + out.rejected_high as u64;
            if let Some(low) = low_map.as_deref_mut() {
                low[x] = out.rejected_low;
            }
            if let Some(high) = high_map.as_deref_mut() {
                high[x] = out.rejected_high;
            }
            if let (Some(planes), Some((error, weight))) = (self.planes, error_and_weight.as_mut()) {
                (error[x], weight[x]) = planes.error_and_weight(&samples[..out.kept], weights, self.params.combine, idx);
            }
        }
        rejected
    }
}

pub fn stack_images(
    images: &[Array2<f32>],
    config: &StackConfig,
) -> Result<StackResult> {
    stack_images_cancellable(images, config, &never_cancelled)
}

pub fn stack_images_cancellable(
    images: &[Array2<f32>],
    config: &StackConfig,
    cancelled: CancelCheck,
) -> Result<StackResult> {
    stack_images_staged(images, config, cancelled, &no_stage)
}

pub fn stack_images_staged(
    images: &[Array2<f32>],
    config: &StackConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<StackResult> {
    stack_images_with_planes(images, &[], config, cancelled, on_stage)
}

pub fn stack_images_with_planes(
    images: &[Array2<f32>],
    planes: &[FramePlanes],
    config: &StackConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<StackResult> {
    if images.is_empty() {
        bail!("No images to stack");
    }

    let n = images.len();
    validate_frame_weights(config.weights.as_deref(), n)?;
    validate_minmax_counts(config.rejection, config.minmax_low, config.minmax_high, n)?;
    check_planes(images, planes)?;

    let min_rows = images.iter().map(|img| img.dim().0).min().unwrap_or(0);
    let min_cols = images.iter().map(|img| img.dim().1).min().unwrap_or(0);
    let mut warnings: Vec<String> = Vec::new();

    let reference_dim = images[0].dim();
    if let Some((k, odd)) = images.iter().enumerate().find(|(_, img)| img.dim() != reference_dim) {
        if !config.align {
            bail!(size_refusal_text(reference_dim, k + 1, odd.dim()));
        }
        let cropped: Vec<String> = images
            .iter()
            .enumerate()
            .filter(|(_, img)| img.dim() != (min_rows, min_cols))
            .map(|(i, _)| (i + 1).to_string())
            .collect();
        let message = W_SIZES_CROPPED
            .replace("{list}", &cropped.join(", "))
            .replace("{w}", &min_cols.to_string())
            .replace("{h}", &min_rows.to_string());
        log::warn!("{}", message);
        warnings.push(message);
    }

    fn crop_to(img: &Array2<f32>, rows: usize, cols: usize) -> Cow<'_, Array2<f32>> {
        let (r, c) = img.dim();
        if r == rows && c == cols {
            Cow::Borrowed(img)
        } else {
            Cow::Owned(img.slice(ndarray::s![..rows, ..cols]).to_owned())
        }
    }

    let mut excluded_pixels = 0u64;
    let frames: Vec<Cow<Array2<f32>>> = images
        .iter()
        .enumerate()
        .map(|(i, image)| {
            let (frame, blanked) = without_excluded(image, planes.get(i));
            excluded_pixels += blanked;
            frame
        })
        .collect();
    let sigma_plane =
        |i: usize| planes.get(i).and_then(|frame| frame.sigma.as_ref()).map(|sigma| cropped_plane(sigma, min_rows, min_cols));
    let frame_weight_plane =
        |i: usize| planes.get(i).and_then(|frame| frame.weight.as_ref()).map(|weight| cropped_plane(weight, min_rows, min_cols));

    let ref_cropped = crop_to(frames[0].as_ref(), min_rows, min_cols);
    let reference = pair::AlignReference::new(ref_cropped.as_ref());

    let mut aligned: Vec<Cow<Array2<f32>>> = Vec::with_capacity(n);
    let mut sigmas: Vec<Option<Cow<Array2<f32>>>> = Vec::with_capacity(n);
    let mut weight_planes: Vec<Option<Cow<Array2<f32>>>> = Vec::with_capacity(n);
    let mut members: Vec<usize> = Vec::with_capacity(n);
    let mut offsets: Vec<(i32, i32)> = vec![(0, 0); n];
    let mut alignment: Vec<FrameAlignment> = Vec::with_capacity(n);

    aligned.push(Cow::Borrowed(ref_cropped.as_ref()));
    sigmas.push(sigma_plane(0));
    weight_planes.push(frame_weight_plane(0));
    members.push(0);
    alignment.push(FrameAlignment::reference());

    for (i, image) in frames.iter().enumerate().skip(1) {
        stop_if_cancelled(cancelled)?;
        let cropped = crop_to(image.as_ref(), min_rows, min_cols);

        if !config.align {
            aligned.push(cropped);
            sigmas.push(sigma_plane(i));
            weight_planes.push(frame_weight_plane(i));
            members.push(i);
            alignment.push(FrameAlignment::unaligned());
            continue;
        }

        let (result, transform) =
            pair::align_pair_recorded(&reference, cropped.as_ref(), config.align_method, min_rows, min_cols)?;
        pair::log_alignment(&format!("frame_{}", i), config.align_method, &result);
        on_stage(STAGE_ALIGN);
        alignment.push(FrameAlignment {
            method: result.method_used.clone(),
            confidence: Some(result.confidence),
            included: result.registered,
            rejection: result.rejection.clone(),
            transform: result.registered.then(|| transform.terms()),
            rejection_terms: None,
            star_fit: (result.matched_stars > 0).then_some(StarFit {
                matched_stars: result.matched_stars,
                inliers: result.inliers,
                residual_px: result.residual_px,
            }),
        });
        if result.registered {
            offsets[i] = (result.center_offset.0.round() as i32, result.center_offset.1.round() as i32);
            sigmas.push(sigma_plane(i).map(|sigma| {
                Cow::Owned(resampled_sigma(cropped.as_ref(), sigma.as_ref(), &transform, min_rows, min_cols))
            }));
            weight_planes.push(
                frame_weight_plane(i).map(|weight| Cow::Owned(resampled_weight(weight.as_ref(), &result.aligned, &transform))),
            );
            aligned.push(Cow::Owned(result.aligned));
            members.push(i);
            if let Some(reason) = result.rejection.as_deref() {
                let message = format!(
                    "Frame {} of {} was stacked on a {} shift (confidence {:.2}) after its star match was refused: {}",
                    i + 1,
                    n,
                    result.method_used,
                    result.confidence,
                    reason
                );
                log::warn!("{}", message);
                warnings.push(message);
            }
        } else {
            let message = format!(
                "Frame {} of {} was left out of the stack: it could not be aligned to frame 1 ({}, confidence {:.2}){}",
                i + 1,
                n,
                result.method_used,
                result.confidence,
                result.rejection.as_deref().map(|reason| format!(": {reason}")).unwrap_or_default()
            );
            log::warn!("{}", message);
            warnings.push(message);
        }
    }

    if members.len() < 2 && n > 1 {
        bail!(
            "No frame could be aligned to the reference frame (frame 1); if the frames are already registered, stack them with alignment off. {}",
            warnings.join(" ")
        );
    }

    let m = members.len();
    let rows = min_rows;
    let cols = min_cols;
    let npix = rows * cols;
    let params = config.rejection_params();

    check_percentile_window(aligned[0].view(), m, &params)?;

    let needs_stats = config.normalization != NormalizationMethod::None
        || config.rejection_normalization == RejectionNormalization::ScaleOffset;
    let stats = if needs_stats {
        let slices: Vec<&[f32]> = aligned
            .iter()
            .map(|img| img.as_slice().expect("contiguous"))
            .collect();
        overlap_frame_stats(&slices, npix)
    } else {
        None
    };

    if needs_stats && stats.is_none() {
        let cause = unmeasurable_cause(&aligned, &members, n);
        if config.normalization != NormalizationMethod::None {
            bail!(
                "Cannot apply {} normalization: {}. Remove the frame or set normalization to none.",
                config.normalization.name(),
                cause
            );
        }
        let message = format!("Rejection normalization was skipped: {}.", cause);
        log::warn!("{}", message);
        warnings.push(message);
    }

    let mut applied = vec![(0.0f64, 1.0f64); m];
    if let Some(stats) = &stats {
        if config.normalization != NormalizationMethod::None {
            for f in 1..m {
                match normalization_terms(config.normalization, stats[0], stats[f]) {
                    Some((offset, scale)) => {
                        if offset != 0.0 || scale != 1.0 {
                            let (k, z) = (scale as f32, offset as f32);
                            aligned[f].to_mut().par_mapv_inplace(|v| v * k + z);
                            applied[f] = (offset, scale);
                        }
                    }
                    None => {
                        let message = format!(
                            "Frame {} of {} was not normalized: {} normalization needs positive background levels that are within a factor of {} of each other or at least {} times their noise (reference {:.4}, frame {:.4})",
                            members[f] + 1,
                            n,
                            config.normalization.name(),
                            MULTIPLICATIVE_MAX_RATIO,
                            MULTIPLICATIVE_MIN_LEVEL_SIGMAS,
                            stats[0].location,
                            stats[f].location
                        );
                        log::warn!("{}", message);
                        warnings.push(message);
                    }
                }
            }
        }
    }

    let mut normalization_applied = vec![(0.0f64, 1.0f64); n];
    for (&input, &terms) in members.iter().zip(&applied) {
        normalization_applied[input] = terms;
    }

    let rescaling: Option<Vec<Option<(f32, f32)>>> = match (&stats, config.rejection_normalization) {
        (Some(stats), RejectionNormalization::ScaleOffset) => {
            Some(rejection_rescaling(stats, &applied))
        }
        _ => None,
    };
    let reference_location = stats.as_ref().map(|s| s[0].location).unwrap_or(0.0);
    if let Some(rescaling) = &rescaling {
        for (&input, terms) in members.iter().zip(rescaling) {
            alignment[input].rejection_terms =
                terms.map(|(location, relative_scale)| comparison_terms(location, relative_scale, reference_location));
        }
    }

    let aligned_slices: Vec<&[f32]> = aligned
        .iter()
        .map(|img| img.as_slice().expect("contiguous"))
        .collect();

    let weights: Option<Vec<f64>> = config
        .weights
        .as_ref()
        .map(|w| members.iter().zip(&applied).map(|(&i, &(_, k))| w[i] / (k * k)).collect());

    let mut weights_applied: Vec<Option<f64>> = vec![None; n];
    if let Some(weights) = &weights {
        for (&input, &w) in members.iter().zip(weights) {
            weights_applied[input] = Some(w);
        }
    }

    let plan = planes_in_use(planes).then(|| {
        let other_combine = (config.combine != CombineMethod::Mean).then(|| config.combine.name());
        plan_planes(planes, &members, n, other_combine)
    });
    if let Some(plan) = &plan {
        warnings.extend(plan.warnings.iter().cloned());
    }
    let plane_rows = plan.as_ref().map(|plan| {
        let sigma_scales: Vec<f64> = applied.iter().map(|&(_, scale)| scale.abs()).collect();
        let sigma_slices: Vec<Option<&[f32]>> = sigmas
            .iter()
            .map(|sigma| sigma.as_ref().map(|sigma| sigma.as_slice().expect("contiguous")))
            .collect();
        let weight_slices: Vec<Option<&[f32]>> = weight_planes
            .iter()
            .map(|weight| weight.as_ref().map(|weight| weight.as_slice().expect("contiguous")))
            .collect();
        let weight_unit = match (weight_slices[0], sigma_slices[0]) {
            _ if !plan.weighted => 1.0,
            (Some(weight), _) => typical_weight(weight, sigma_scales[0]),
            (None, Some(sigma)) => typical_inverse_variance(sigma, sigma_scales[0]),
            (None, None) => 1.0,
        };
        PlaneRows {
            frame_factors: match config.weights.as_ref() {
                Some(given) => members.iter().map(|&i| given[i]).collect(),
                None => vec![1.0; m],
            },
            sigmas: sigma_slices,
            weights: weight_slices,
            sigma_scales,
            weighted: plan.weighted,
            weight_unit,
            propagate: plan.propagate,
        }
    });

    let combiner = RowCombiner {
        slices: &aligned_slices,
        cols,
        rescaling: rescaling.as_deref(),
        reference_location,
        weights: weights.as_deref(),
        params: &params,
        planes: plane_rows.as_ref(),
    };

    let mut result_data = vec![0.0f32; npix];
    let total_rejected = AtomicU64::new(0);

    let (mut low_map, mut high_map) = if config.rejection_maps || plane_rows.is_some() {
        (vec![0u16; npix], vec![0u16; npix])
    } else {
        (Vec::new(), Vec::new())
    };
    let (mut error_plane, mut weight_plane) = if plane_rows.is_some() {
        (vec![f32::NAN; npix], vec![0.0f32; npix])
    } else {
        (Vec::new(), Vec::new())
    };

    stop_if_cancelled(cancelled)?;
    on_stage(STAGE_COMBINE);
    if plane_rows.is_some() {
        result_data
            .par_chunks_mut(cols)
            .zip(low_map.par_chunks_mut(cols))
            .zip(high_map.par_chunks_mut(cols))
            .zip(error_plane.par_chunks_mut(cols))
            .zip(weight_plane.par_chunks_mut(cols))
            .enumerate()
            .for_each(|(y, ((((row_buf, low), high), error), weight))| {
                if cancelled() {
                    return;
                }
                let rejected = combiner.combine_row(y, row_buf, Some(low), Some(high), Some((error, weight)));
                total_rejected.fetch_add(rejected, Ordering::Relaxed);
            });
    } else if config.rejection_maps {
        result_data
            .par_chunks_mut(cols)
            .zip(low_map.par_chunks_mut(cols))
            .zip(high_map.par_chunks_mut(cols))
            .enumerate()
            .for_each(|(y, ((row_buf, low), high))| {
                if cancelled() {
                    return;
                }
                let rejected = combiner.combine_row(y, row_buf, Some(low), Some(high), None);
                total_rejected.fetch_add(rejected, Ordering::Relaxed);
            });
    } else {
        result_data
            .par_chunks_mut(cols)
            .enumerate()
            .for_each(|(y, row_buf)| {
                if cancelled() {
                    return;
                }
                let rejected = combiner.combine_row(y, row_buf, None, None, None);
                total_rejected.fetch_add(rejected, Ordering::Relaxed);
            });
    }
    stop_if_cancelled(cancelled)?;

    let rejected_pixels = total_rejected.load(Ordering::Relaxed);

    let (rejection_low, rejection_high) = if config.rejection_maps {
        (
            Some(Array2::from_shape_vec((rows, cols), low_map).context("Failed to reshape low rejection map")?),
            Some(Array2::from_shape_vec((rows, cols), high_map).context("Failed to reshape high rejection map")?),
        )
    } else {
        (None, None)
    };

    let product_planes = match plan {
        Some(plan) => {
            let error = Array2::from_shape_vec((rows, cols), error_plane).context("Failed to reshape the error plane")?;
            let weight = Array2::from_shape_vec((rows, cols), weight_plane).context("Failed to reshape the weight plane")?;
            let weight_kind = if plan.relative && weights.is_some() {
                WeightKind::FrameWeightsRelative
            } else if plan.relative {
                WeightKind::Relative
            } else if plan.weighted && weights.is_some() {
                WeightKind::FrameWeightsInverseVariance
            } else if plan.weighted {
                WeightKind::InverseVariance
            } else if weights.is_some() && config.combine == CombineMethod::Mean {
                WeightKind::FrameWeights
            } else {
                WeightKind::FrameCount
            };
            Some(plan.product(Some(error), weight, weight_kind, excluded_pixels))
        }
        None => None,
    };

    Ok(StackResult {
        image: Array2::from_shape_vec((rows, cols), result_data)
            .context("Failed to reshape stacked image")?,
        frame_count: m,
        rejected_pixels,
        offsets,
        rejection_low,
        rejection_high,
        normalization_applied,
        weights_applied,
        alignment,
        warnings,
        planes: product_planes,
    })
}

fn size_refusal_text(reference: (usize, usize), frame: usize, odd: (usize, usize)) -> String {
    E_SIZES_ALIGN_OFF
        .replace("{w1}", &reference.1.to_string())
        .replace("{h1}", &reference.0.to_string())
        .replace("{k}", &frame.to_string())
        .replace("{wk}", &odd.1.to_string())
        .replace("{hk}", &odd.0.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(values: &[f32], sigma_low: f32, sigma_high: f32, weights: Option<&[f64]>) -> (f32, u32) {
        let mut samples = samples_from(values);
        let cfg = RejectionParams { sigma_low, sigma_high, max_iterations: 5, ..params(RejectionMethod::SigmaClip, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, weights, &cfg);
        (out.value, out.rejected_low as u32 + out.rejected_high as u32)
    }

    fn clip_weighted(pairs: &[(f32, f32)], sigma_low: f32, sigma_high: f32) -> (f32, u32) {
        let values: Vec<f32> = pairs.iter().map(|p| p.0).collect();
        let weights: Vec<f64> = pairs.iter().map(|p| p.1 as f64).collect();
        clip(&values, sigma_low, sigma_high, Some(&weights))
    }

    #[test]
    fn test_sigma_clip_clean_data() {
        let vals = vec![10.0, 10.1, 9.9, 10.0, 10.2];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert!((mean - 10.04).abs() < 0.1);
        assert_eq!(rejected, 0);
    }

    #[test]
    fn test_sigma_clip_with_outlier() {
        let vals = vec![10.0, 10.1, 9.9, 10.0, 500.0];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert!(mean < 15.0);
        assert!(rejected > 0);
    }

    #[test]
    fn test_sigma_clip_cosmic_ray() {
        let vals = vec![100.0, 100.2, 99.8, 100.1, 100.0, 5000.0, 99.9];
        let (mean, rejected) = clip(&vals, 2.0, 2.0, None);
        assert!((mean - 100.0).abs() < 1.0);
        assert!(rejected >= 1);
    }

    #[test]
    fn test_sigma_clip_zero_mad_keeps_small_deviations() {
        let vals = vec![1000.0, 1000.0, 1000.0, 1001.0, 999.0];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert_eq!(rejected, 0);
        assert!((mean - 1000.0).abs() < 1e-4);

        let vals = vec![1000.0, 1000.0, 1000.0, 1001.0, 1002.0];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert_eq!(rejected, 0);
        assert!((mean - 1000.6).abs() < 1e-3);
    }

    #[test]
    fn test_sigma_clip_zero_mad_still_rejects_outlier() {
        let vals = vec![100.0, 100.0, 100.0, 50000.0, 100.0];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert_eq!(rejected, 1);
        assert!((mean - 100.0).abs() < 1e-4);
    }

    #[test]
    fn test_sigma_clip_all_equal_rejects_nothing() {
        let vals = vec![7.0; 6];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert_eq!(rejected, 0);
        assert_eq!(mean, 7.0);
    }

    #[test]
    fn weighted_combine_zero_mad_keeps_small_deviations() {
        let vals = vec![
            (1000.0f32, 1.0f32),
            (1000.0f32, 1.0f32),
            (1000.0f32, 1.0f32),
            (1001.0f32, 1.0f32),
            (999.0f32, 1.0f32),
        ];
        let (mean, rejected) = clip_weighted(&vals, 3.0, 3.0);
        assert_eq!(rejected, 0);
        assert!((mean - 1000.0).abs() < 1e-4);
    }

    #[test]
    fn test_sigma_clip_empty() {
        let vals: Vec<f32> = vec![];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert!(mean.is_nan());
        assert_eq!(rejected, 0);
    }

    #[test]
    fn test_sigma_clip_single() {
        let vals = vec![42.0];
        let (mean, rejected) = clip(&vals, 3.0, 3.0, None);
        assert_eq!(mean, 42.0);
        assert_eq!(rejected, 0);
    }

    #[test]
    fn test_stack_identical() {
        let img = Array2::from_shape_vec(
            (4, 4),
            (0..16).map(|i| i as f32 * 10.0).collect(),
        )
            .unwrap();

        let images = vec![img.clone(), img.clone(), img.clone()];
        let config = StackConfig {
            align: false,
            ..Default::default()
        };

        let result = stack_images(&images, &config).unwrap();
        assert_eq!(result.frame_count, 3);
        assert!((result.image[[0, 0]] - 0.0).abs() < 1e-4);
        assert!((result.image[[1, 1]] - 50.0).abs() < 1e-4);
    }

    #[test]
    fn test_stack_rejects_outlier() {
        let clean = Array2::from_shape_vec((4, 4), vec![100.0; 16]).unwrap();

        let mut noisy = clean.clone();
        noisy[[2, 2]] = 50000.0;

        let images = vec![
            clean.clone(),
            clean.clone(),
            clean.clone(),
            noisy,
            clean.clone(),
        ];

        let config = StackConfig {
            sigma_low: 3.0,
            sigma_high: 3.0,
            max_iterations: 5,
            align: false,
            ..StackConfig::default()
        };

        let result = stack_images(&images, &config).unwrap();
        assert!((result.image[[2, 2]] - 100.0).abs() < 1.0);
        assert!(result.rejected_pixels > 0);
    }

    #[test]
    fn weighted_combine_favors_high_weight() {
        let vals = vec![(10.0f32, 1.0f32), (20.0f32, 3.0f32)];
        let (m, _) = clip_weighted(&vals, 3.0, 3.0);
        assert!((m - 17.5).abs() < 1e-4);
    }

    #[test]
    fn weighted_combine_rejects_outlier() {
        let vals = vec![
            (100.0f32, 1.0f32),
            (100.2f32, 1.0f32),
            (99.8f32, 1.0f32),
            (100.1f32, 1.0f32),
            (5000.0f32, 1.0f32),
        ];
        let (m, rej) = clip_weighted(&vals, 2.0, 2.0);
        assert!((m - 100.0).abs() < 1.0);
        assert!(rej >= 1);
    }

    #[test]
    fn weighted_stack_pulls_toward_high_weight_frame() {
        let dark = Array2::from_elem((2, 2), 10.0f32);
        let bright = Array2::from_elem((2, 2), 20.0f32);
        let config = StackConfig {
            align: false,
            weights: Some(vec![1.0, 3.0]),
            normalization: NormalizationMethod::None,
            ..Default::default()
        };
        let result = stack_images(&[dark, bright], &config).unwrap();
        assert!((result.image[[0, 0]] - 17.5).abs() < 1e-3);
    }

    fn legacy_sigma_clip(values: &mut Vec<f32>, sigma_low: f32, sigma_high: f32, max_iter: usize) -> (f32, u32) {
        let n_orig = values.len();
        if n_orig == 0 {
            return (f32::NAN, 0);
        }
        if n_orig == 1 {
            return (values[0], 0);
        }
        let mut scratch: Vec<f32> = Vec::with_capacity(n_orig);
        let mut len = n_orig;
        let mut rejected = 0u32;
        let mut last_center: f32 = f32::NAN;
        for iteration in 0..max_iter {
            if len < 2 {
                break;
            }
            let (center, sigma) = if iteration == 0 {
                let mid = len / 2;
                values[..len].select_nth_unstable_by(mid, |a, b| f32_cmp(a, b));
                let med = values[mid];
                scratch.clear();
                scratch.extend(values[..len].iter().map(|v| (v - med).abs()));
                let dmid = scratch.len() / 2;
                scratch.select_nth_unstable_by(dmid, |a, b| f32_cmp(a, b));
                let mad = scratch[dmid];
                (med, scale_from_deviations(mad, &scratch[..len]))
            } else {
                let n = len as f64;
                let mean = values[..len].iter().map(|v| *v as f64).sum::<f64>() / n;
                let variance = values[..len]
                    .iter()
                    .map(|v| {
                        let d = *v as f64 - mean;
                        d * d
                    })
                    .sum::<f64>()
                    / (n - 1.0).max(1.0);
                (mean as f32, variance.sqrt() as f32)
            };
            last_center = center;
            if sigma <= 0.0 {
                break;
            }
            let lo = -sigma_low * sigma;
            let hi = sigma_high * sigma;
            let mut write = 0;
            for read in 0..len {
                let dev = values[read] - center;
                if dev >= lo && dev <= hi {
                    values[write] = values[read];
                    write += 1;
                }
            }
            let removed = len - write;
            rejected += removed as u32;
            len = write;
            if removed == 0 {
                break;
            }
        }
        if len == 0 {
            let fallback = if last_center.is_finite() { last_center } else { 0.0 };
            return (fallback, rejected);
        }
        let mean = values[..len].iter().map(|v| *v as f64).sum::<f64>() / len as f64;
        (mean as f32, rejected)
    }

    struct Lcg(u64);

    impl Lcg {
        fn next_unit(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 40) as f32) / ((1u64 << 24) as f32)
        }
    }

    fn samples_from(values: &[f32]) -> Vec<Sample> {
        values.iter().enumerate().map(|(i, &v)| Sample::plain(v, i as u16)).collect()
    }

    fn params(rejection: RejectionMethod, combine: CombineMethod) -> RejectionParams {
        RejectionParams { rejection, combine, ..RejectionParams::default() }
    }

    #[test]
    fn kernel_sigma_clip_matches_legacy_bit_for_bit() {
        let mut rng = Lcg(42);
        for case in 0..400 {
            let n = 2 + (case % 11);
            if (SMALL_SAMPLE_MIN..=SMALL_SAMPLE_MAX).contains(&n) {
                continue;
            }
            let mut values: Vec<f32> = (0..n).map(|_| 1000.0 + (rng.next_unit() - 0.5) * 20.0).collect();
            if case % 3 == 0 {
                values[case % n] = 60000.0;
            }
            if case % 5 == 0 {
                values[(case + 1) % n] = -500.0;
            }
            let (sigma_low, sigma_high) = if case % 2 == 0 { (3.0, 3.0) } else { (2.0, 2.5) };
            let mut legacy_values = values.clone();
            let (legacy_value, legacy_rejected) = legacy_sigma_clip(&mut legacy_values, sigma_low, sigma_high, 5);
            let mut samples = samples_from(&values);
            let cfg = RejectionParams { sigma_low, sigma_high, max_iterations: 5, ..params(RejectionMethod::SigmaClip, CombineMethod::Mean) };
            let out = reject_and_combine(&mut samples, None, &cfg);
            assert_eq!(out.value.to_bits(), legacy_value.to_bits(), "case {case}: {values:?}");
            assert_eq!(out.rejected_low as u32 + out.rejected_high as u32, legacy_rejected, "case {case}");
            assert_eq!(out.kept, n - legacy_rejected as usize);
        }
    }

    #[test]
    fn kernel_leaves_rejected_samples_after_kept_prefix() {
        let mut samples = samples_from(&[100.0, 101.0, 50000.0, 99.0, -50000.0, 100.0, 102.0]);
        let cfg = RejectionParams { sigma_low: 3.0, sigma_high: 3.0, ..params(RejectionMethod::SigmaClip, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.kept, 5);
        assert_eq!(out.rejected_high, 1);
        assert_eq!(out.rejected_low, 1);
        let mut rejected_frames: Vec<u16> = samples[out.kept..].iter().map(|s| s.frame).collect();
        rejected_frames.sort_unstable();
        assert_eq!(rejected_frames, vec![2, 4]);
        assert!(samples[..out.kept].iter().all(|s| (99.0..=102.0).contains(&s.value)));
        assert!((out.value - 100.4).abs() < 1e-4);
    }

    #[test]
    fn winsorized_rejects_single_high_outlier() {
        let mut samples = samples_from(&[10.0, 10.2, 9.9, 10.1, 60.0]);
        let out = reject_and_combine(&mut samples, None, &params(RejectionMethod::WinsorizedSigmaClip, CombineMethod::Mean));
        assert!((out.value - 10.05).abs() < 1e-3, "value {}", out.value);
        assert_eq!(out.rejected_high, 1);
        assert_eq!(out.rejected_low, 0);
        assert_eq!(out.kept, 4);
    }

    #[test]
    fn winsorized_keeps_gaussian_like_scatter() {
        let mut samples = samples_from(&[100.0, 101.5, 98.7, 100.4, 99.1, 100.9, 99.6]);
        let out = reject_and_combine(&mut samples, None, &params(RejectionMethod::WinsorizedSigmaClip, CombineMethod::Mean));
        assert_eq!(out.rejected_low + out.rejected_high, 0);
        assert!((out.value - 100.0286).abs() < 1e-3);
    }

    #[test]
    fn percentile_clip_rejects_high_outlier_from_three() {
        let mut samples = samples_from(&[10.0, 10.1, 60.0]);
        let cfg = RejectionParams { percentile_high: 0.2, ..params(RejectionMethod::PercentileClip, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.rejected_high, 1);
        assert_eq!(out.rejected_low, 0);
        assert!((out.value - 10.05).abs() < 1e-4);
    }

    #[test]
    fn percentile_clip_is_single_pass_and_also_rejects_low() {
        let mut samples = samples_from(&[1.0, 10.0, 10.2, 9.9, 10.1, 60.0]);
        let cfg = RejectionParams { percentile_low: 0.2, percentile_high: 0.1, ..params(RejectionMethod::PercentileClip, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.rejected_low, 1);
        assert_eq!(out.rejected_high, 1);
        assert_eq!(out.kept, 4);
    }

    #[test]
    fn linear_fit_rejects_only_injected_outlier_on_ramp() {
        let mut samples = samples_from(&[100.0, 101.0, 102.0, 103.0, 104.0, 105.0, 106.0, 500.0]);
        let out = reject_and_combine(&mut samples, None, &params(RejectionMethod::LinearFitClip, CombineMethod::Mean));
        assert_eq!(out.rejected_high, 1);
        assert_eq!(out.rejected_low, 0);
        assert_eq!(out.kept, 7);
        assert!((out.value - 103.0).abs() < 1e-4, "value {}", out.value);
    }

    #[test]
    fn linear_fit_keeps_noisy_ramp_without_outlier() {
        let mut samples = samples_from(&[100.3, 100.9, 102.2, 102.8, 104.1, 104.9, 106.2, 106.8, 108.1]);
        let out = reject_and_combine(&mut samples, None, &params(RejectionMethod::LinearFitClip, CombineMethod::Mean));
        assert_eq!(out.rejected_low + out.rejected_high, 0);
    }

    #[test]
    fn linear_fit_falls_back_to_sigma_clip_below_five_samples() {
        let values = [100.0, 100.2, 99.8, 5000.0];
        let mut a = samples_from(&values);
        let mut b = samples_from(&values);
        let fit = reject_and_combine(&mut a, None, &params(RejectionMethod::LinearFitClip, CombineMethod::Mean));
        let clip = reject_and_combine(&mut b, None, &params(RejectionMethod::SigmaClip, CombineMethod::Mean));
        assert_eq!(fit, clip);
        assert_eq!(fit.rejected_high, 1);
    }

    #[test]
    fn min_max_drops_exactly_the_two_extremes() {
        let mut samples = samples_from(&[5.0, 1.0, 9.0, 3.0, 7.0]);
        let cfg = RejectionParams { minmax_low: 1, minmax_high: 1, ..params(RejectionMethod::MinMax, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.rejected_low, 1);
        assert_eq!(out.rejected_high, 1);
        assert_eq!(out.kept, 3);
        assert!((out.value - 5.0).abs() < 1e-6);
        let mut kept: Vec<f32> = samples[..3].iter().map(|s| s.value).collect();
        kept.sort_by(f32_cmp);
        assert_eq!(kept, vec![3.0, 5.0, 7.0]);
    }

    #[test]
    fn min_max_rejects_nothing_when_frames_do_not_exceed_low_plus_high() {
        let mut samples = samples_from(&[5.0, 1.0]);
        let cfg = RejectionParams { minmax_low: 1, minmax_high: 1, ..params(RejectionMethod::MinMax, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.kept, 2);
        assert!((out.value - 3.0).abs() < 1e-6);
    }

    #[test]
    fn min_max_counts_that_overflow_reject_nothing_instead_of_panicking() {
        let mut samples = samples_from(&[5.0, 1.0, 9.0]);
        let cfg = RejectionParams { minmax_low: usize::MAX, minmax_high: 1, ..params(RejectionMethod::MinMax, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.kept, 3);
        assert!((out.value - 5.0).abs() < 1e-6);
    }

    #[test]
    fn min_max_counts_must_leave_a_frame_to_combine() {
        assert!(validate_minmax_counts(RejectionMethod::MinMax, usize::MAX, 1, 3).is_err());
        assert!(validate_minmax_counts(RejectionMethod::MinMax, 2, 1, 3).is_err());
        assert!(validate_minmax_counts(RejectionMethod::MinMax, 1, 1, 3).is_ok());
        assert!(validate_minmax_counts(RejectionMethod::SigmaClip, 5, 5, 3).is_ok());

        let frame = Array2::from_elem((4, 4), 10.0f32);
        let config = StackConfig {
            align: false,
            rejection: RejectionMethod::MinMax,
            minmax_low: 1,
            minmax_high: 1,
            ..StackConfig::default()
        };
        let err = stack_images(&[frame.clone(), frame.clone()], &config).unwrap_err().to_string();
        assert!(err.contains("needs more than 2 frames"), "{err}");
        assert!(stack_images(&[frame.clone(), frame.clone(), frame], &config).is_ok());
    }

    #[test]
    fn a_cancelled_stack_stops_with_a_cancellation_error() {
        let images: Vec<Array2<f32>> = (0..3).map(|k| textured_frame(100.0 + k as f32)).collect();
        let config = StackConfig { align: false, ..StackConfig::default() };
        let err = stack_images_cancellable(&images, &config, &|| true).unwrap_err();
        assert!(crate::core::stacking::is_cancellation(&err), "{err:#}");

        let checks = AtomicU64::new(0);
        let late = || checks.fetch_add(1, Ordering::Relaxed) >= 3;
        let err = stack_images_cancellable(&images, &config, &late).unwrap_err();
        assert!(crate::core::stacking::is_cancellation(&err), "a cancel raised during the combine was ignored");

        let finished = stack_images_cancellable(&images, &config, &never_cancelled).unwrap();
        assert_eq!(finished.image, stack_images(&images, &config).unwrap().image);
    }

    #[test]
    fn median_combine_ignores_weights() {
        let values = [1.0, 2.0, 3.0, 4.0, 100.0];
        let weights = [10.0, 1.0, 1.0, 1.0, 1.0];
        let mut a = samples_from(&values);
        let mut b = samples_from(&values);
        let cfg = params(RejectionMethod::None, CombineMethod::Median);
        let unweighted = reject_and_combine(&mut a, None, &cfg);
        let weighted = reject_and_combine(&mut b, Some(&weights), &cfg);
        assert_eq!(unweighted.value.to_bits(), weighted.value.to_bits());
        assert_eq!(unweighted.value, 3.0);
        let mut c = samples_from(&values);
        let mean = reject_and_combine(&mut c, Some(&weights), &params(RejectionMethod::None, CombineMethod::Mean));
        assert!((mean.value - (10.0 + 2.0 + 3.0 + 4.0 + 100.0) / 14.0).abs() < 1e-4);
    }

    #[test]
    fn median_combine_averages_the_two_middle_values_for_even_counts() {
        let mut samples = samples_from(&[4.0, 1.0, 3.0, 2.0]);
        let out = reject_and_combine(&mut samples, None, &params(RejectionMethod::None, CombineMethod::Median));
        assert_eq!(out.value, 2.5);
    }

    #[test]
    fn min_and_max_combine_after_rejection() {
        let values = [10.0, 12.0, 11.0, 9.0, 5000.0];
        let mut a = samples_from(&values);
        let mut b = samples_from(&values);
        let min = reject_and_combine(&mut a, None, &RejectionParams { sigma_low: 3.0, sigma_high: 3.0, ..params(RejectionMethod::SigmaClip, CombineMethod::Min) });
        let max = reject_and_combine(&mut b, None, &RejectionParams { sigma_low: 3.0, sigma_high: 3.0, ..params(RejectionMethod::SigmaClip, CombineMethod::Max) });
        assert_eq!(min.value, 9.0);
        assert_eq!(max.value, 12.0);
        assert_eq!(max.rejected_high, 1);
    }

    #[test]
    fn no_samples_yields_nan_and_single_sample_passes_through() {
        let mut empty: Vec<Sample> = Vec::new();
        let out = reject_and_combine(&mut empty, None, &RejectionParams::default());
        assert!(out.value.is_nan());
        assert_eq!(out.kept, 0);
        let mut one = samples_from(&[42.0]);
        let out = reject_and_combine(&mut one, None, &params(RejectionMethod::MinMax, CombineMethod::Median));
        assert_eq!(out.value, 42.0);
        assert_eq!(out.kept, 1);
    }

    #[test]
    fn scale_offset_normalized_samples_reject_on_cmp_and_combine_on_value() {
        let mut samples = vec![
            Sample::normalized(100.0, 100.0, 0),
            Sample::normalized(150.0, 100.0, 1),
            Sample::normalized(100.0, 100.0, 2),
            Sample::normalized(100.0, 100.0, 3),
            Sample::normalized(60000.0, 59950.0, 4),
        ];
        let cfg = RejectionParams { sigma_low: 3.0, sigma_high: 3.0, ..params(RejectionMethod::SigmaClip, CombineMethod::Mean) };
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.rejected_high, 1);
        assert_eq!(out.kept, 4);
        assert!((out.value - 112.5).abs() < 1e-4);
    }

    fn textured_frame(level: f32) -> Array2<f32> {
        Array2::from_shape_fn((12, 12), |(y, x)| level + ((y * 7 + x * 13) % 11) as f32 * 2.0)
    }

    #[test]
    fn additive_normalization_matches_offset_frame_to_reference() {
        let base = textured_frame(100.0);
        let images = vec![base.clone(), base.clone(), base.clone(), textured_frame(150.0)];
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::Additive,
            rejection_normalization: RejectionNormalization::None,
            sigma_low: 3.0,
            sigma_high: 3.0,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        assert_eq!(result.rejected_pixels, 0);
        for (a, b) in result.image.iter().zip(base.iter()) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }
        assert_eq!(result.normalization_applied.len(), 4);
        assert_eq!(result.normalization_applied[0], (0.0, 1.0));
        assert!((result.normalization_applied[3].0 + 50.0).abs() < 1e-6);
        assert_eq!(result.normalization_applied[3].1, 1.0);

        let raw = StackConfig {
            normalization: NormalizationMethod::None,
            ..config.clone()
        };
        let raw_result = stack_images(&images, &raw).unwrap();
        assert!(raw_result.rejected_pixels > 0);
        assert!(raw_result.normalization_applied.iter().all(|&(o, s)| o == 0.0 && s == 1.0));
    }

    #[test]
    fn scale_offset_rejection_normalization_keeps_offset_frame_without_rescaling_output() {
        let base = textured_frame(100.0);
        let images = vec![base.clone(), base.clone(), base.clone(), textured_frame(150.0)];
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::None,
            rejection_normalization: RejectionNormalization::ScaleOffset,
            sigma_low: 3.0,
            sigma_high: 3.0,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        assert_eq!(result.rejected_pixels, 0);
        for (a, b) in result.image.iter().zip(base.iter()) {
            assert!((a - (b + 12.5)).abs() < 1e-3, "{a} vs {}", b + 12.5);
        }
    }

    #[test]
    fn multiplicative_normalization_scales_frame_to_reference_median() {
        let base = textured_frame(100.0);
        let doubled = base.mapv(|v| v * 2.0);
        let images = vec![base.clone(), doubled];
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::Multiplicative,
            rejection: RejectionMethod::None,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        for (a, b) in result.image.iter().zip(base.iter()) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }
        assert!((result.normalization_applied[1].1 - 0.5).abs() < 1e-6);
        assert_eq!(result.normalization_applied[1].0, 0.0);
    }

    #[test]
    fn additive_scaling_normalization_matches_dispersion_and_location() {
        let base = textured_frame(100.0);
        let stretched = base.mapv(|v| (v - 100.0) * 3.0 + 400.0);
        let images = vec![base.clone(), stretched];
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::AdditiveScaling,
            rejection: RejectionMethod::None,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        for (a, b) in result.image.iter().zip(base.iter()) {
            assert!((a - b).abs() < 1e-2, "{a} vs {b}");
        }
        let (offset, scale) = result.normalization_applied[1];
        assert!((scale - 1.0 / 3.0).abs() < 1e-4, "scale {scale}");
        assert!((400.0 * scale + offset - 100.0).abs() < 1e-2, "offset {offset}");
    }

    #[test]
    fn rejection_maps_count_matches_rejected_pixels() {
        let clean = Array2::from_shape_vec((4, 4), vec![100.0; 16]).unwrap();
        let mut hot = clean.clone();
        hot[[2, 2]] = 50000.0;
        hot[[0, 1]] = 50000.0;
        let mut cold = clean.clone();
        cold[[3, 3]] = -50000.0;
        let images = vec![clean.clone(), hot, clean.clone(), cold, clean.clone()];
        let config = StackConfig {
            align: false,
            sigma_low: 3.0,
            sigma_high: 3.0,
            rejection_maps: true,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        let low = result.rejection_low.as_ref().expect("low map");
        let high = result.rejection_high.as_ref().expect("high map");
        assert_eq!(low.dim(), (4, 4));
        let total: u64 = low.iter().map(|&v| v as u64).sum::<u64>() + high.iter().map(|&v| v as u64).sum::<u64>();
        assert_eq!(total, result.rejected_pixels);
        assert_eq!(result.rejected_pixels, 3);
        assert_eq!(high[[2, 2]], 1);
        assert_eq!(high[[0, 1]], 1);
        assert_eq!(low[[3, 3]], 1);
        assert_eq!(low[[2, 2]], 0);

        let without = StackConfig { rejection_maps: false, ..config };
        let plain = stack_images(&images, &without).unwrap();
        assert!(plain.rejection_low.is_none() && plain.rejection_high.is_none());
        assert_eq!(plain.rejected_pixels, 3);
    }

    #[test]
    fn stack_images_normalization_skips_nan_borders_when_measuring_frames() {
        let base = textured_frame(100.0);
        let mut shifted = textured_frame(150.0);
        for x in 0..12 {
            shifted[[0, x]] = f32::NAN;
        }
        let images = vec![base.clone(), shifted];
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::Additive,
            rejection: RejectionMethod::None,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        assert!((result.normalization_applied[1].0 + 50.0).abs() < 1e-6);
        assert!((result.image[[0, 0]] - base[[0, 0]]).abs() < 1e-3);
        assert!((result.image[[5, 5]] - base[[5, 5]]).abs() < 1e-3);
    }

    fn plain_stack_config() -> StackConfig {
        StackConfig {
            rejection: RejectionMethod::None,
            normalization: NormalizationMethod::None,
            rejection_normalization: RejectionNormalization::None,
            ..StackConfig::default()
        }
    }

    fn blob_frame(cy: f32, cx: f32) -> Array2<f32> {
        Array2::from_shape_fn((300, 300), |(y, x)| {
            let dy = y as f32 - cy;
            let dx = x as f32 - cx;
            100.0 + 1000.0 * (-(dy * dy + dx * dx) / 18.0).exp()
        })
    }

    #[test]
    fn staged_stack_reports_one_align_stage_per_frame_then_one_combine_stage() {
        let frame = blob_frame(150.0, 50.0);
        let images = vec![frame.clone(), frame.mapv(|v| v + 1.0), frame.mapv(|v| v + 2.0), frame.mapv(|v| v + 3.0)];
        let stages = std::sync::Mutex::new(Vec::<String>::new());
        let record = |stage: &str| stages.lock().unwrap().push(stage.to_string());
        let result = stack_images_staged(&images, &plain_stack_config(), &never_cancelled, &record).unwrap();
        assert_eq!(result.frame_count, 4);
        assert_eq!(*stages.lock().unwrap(), vec!["align", "align", "align", "combine"]);

        stages.lock().unwrap().clear();
        let unaligned = StackConfig { align: false, ..plain_stack_config() };
        stack_images_staged(&images, &unaligned, &never_cancelled, &record).unwrap();
        assert_eq!(*stages.lock().unwrap(), vec!["combine"]);
    }

    #[test]
    fn frame_that_fails_alignment_is_left_out_and_reported() {
        let reference = blob_frame(150.0, 50.0);
        let images = vec![reference.clone(), reference.clone(), blob_frame(150.0, 250.0)];
        let result = stack_images(&images, &plain_stack_config()).unwrap();
        assert_eq!(result.frame_count, 2);
        assert_eq!(result.alignment.len(), 3);
        assert_eq!(result.alignment[0], FrameAlignment::reference());
        assert!(result.alignment[1].included, "{:?}", result.alignment[1]);
        assert!(!result.alignment[2].included);
        assert_eq!(result.alignment[2].method, "phase_correlation_identity");
        assert_eq!(result.offsets, vec![(0, 0); 3]);
        assert_eq!(result.normalization_applied.len(), 3);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("Frame 3 of 3"), "{}", result.warnings[0]);
        for (a, b) in result.image.iter().zip(reference.iter()) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }
    }

    #[test]
    fn stack_fails_when_no_frame_can_be_aligned_to_the_reference() {
        let images = vec![blob_frame(150.0, 50.0), blob_frame(150.0, 250.0)];
        let err = stack_images(&images, &plain_stack_config()).unwrap_err().to_string();
        assert!(err.contains("No frame could be aligned"), "{err}");
        assert!(err.contains("Frame 2 of 2"), "{err}");
    }

    #[test]
    fn weights_follow_input_frames_when_a_frame_is_left_out() {
        let reference = blob_frame(150.0, 50.0);
        let images = vec![reference.clone(), blob_frame(150.0, 250.0), reference.mapv(|v| v * 2.0)];
        let config = StackConfig { weights: Some(vec![1.0, 5.0, 3.0]), ..plain_stack_config() };
        let result = stack_images(&images, &config).unwrap();
        assert_eq!(result.frame_count, 2);
        let background = result.image[[10, 280]];
        assert!((background - 175.0).abs() < 1e-3, "background {background}");
    }

    #[test]
    fn affine_offsets_report_the_centre_displacement() {
        let images = vec![pair::star_field(400, 0.0, 21), pair::star_field(400, 3.0, 22)];
        let config = StackConfig {
            align_method: crate::types::compose::AlignMethod::Affine,
            ..plain_stack_config()
        };
        let result = stack_images(&images, &config).unwrap();
        assert!(result.alignment[1].included, "{:?}", result.alignment[1]);
        assert_eq!(result.offsets[1], (0, 0));
    }

    fn affine_stack_config() -> StackConfig {
        StackConfig {
            align_method: crate::types::compose::AlignMethod::Affine,
            ..plain_stack_config()
        }
    }

    #[test]
    fn meridian_flip_halves_are_both_stacked() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView, A1_ROTATIONS_DEG, A1_SIZE, A1_STARS};
        let mut images = vec![a1_reference(A1_SIZE, A1_STARS)];
        images.extend(A1_ROTATIONS_DEG.iter().map(|&deg| a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(deg))));
        images.push(a1_frame(A1_SIZE, A1_STARS, FrameView::Mirrored));
        let result = stack_images(&images, &affine_stack_config()).unwrap();
        let summary: Vec<String> = result.alignment.iter().map(|a| format!("{a:?}")).collect();
        assert_eq!(result.frame_count, 1 + A1_ROTATIONS_DEG.len(), "{}", summary.join("\n"));
        for (index, deg) in A1_ROTATIONS_DEG.iter().enumerate() {
            let record = &result.alignment[index + 1];
            assert!(record.included && record.rejection.is_none(), "{deg} deg: {record:?}");
        }
        let mirrored = &result.alignment[images.len() - 1];
        assert!(!mirrored.included, "{mirrored:?}");
        assert!(mirrored.rejection.as_deref().unwrap_or_default().contains("reflection"), "{mirrored:?}");
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
    }

    #[test]
    fn the_default_stack_checks_a_confident_phase_shift_against_the_star_match() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let reference = a1_reference(A1_SIZE, A1_STARS);
        let peak = reference.indexed_iter().max_by(|a, b| a.1.total_cmp(b.1)).map(|(idx, _)| idx).unwrap();
        let images = vec![
            reference.clone(),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(0.0)),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0)),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Mirrored),
        ];
        let config = plain_stack_config();
        assert_eq!(config.align_method, crate::types::compose::AlignMethod::PhaseCorrelation);
        let result = stack_images(&images, &config).unwrap();
        let summary: Vec<String> = result.alignment.iter().map(|a| format!("{a:?}")).collect();
        assert_eq!(result.frame_count, 3, "{}", summary.join("\n"));
        let plain = &result.alignment[1];
        assert!(plain.included && plain.method == "phase_correlation" && plain.rejection.is_none(), "{plain:?}");
        let rotated = &result.alignment[2];
        assert!(rotated.included && (rotated.method == "affine" || rotated.method == "rigid"), "{rotated:?}");
        let mirrored = &result.alignment[3];
        assert!(!mirrored.included, "{mirrored:?}");
        assert!(mirrored.rejection.as_deref().unwrap_or_default().contains("reflection"), "{mirrored:?}");
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(result.warnings[0].starts_with("Frame 4 of 4 was left out of the stack"), "{}", result.warnings[0]);
        assert!(
            result.image[peak] >= reference[peak] * 0.75,
            "the rotated frame diluted the star: {} vs {}",
            result.image[peak],
            reference[peak]
        );
    }

    #[test]
    fn the_default_stack_registers_a_rotated_frame_with_a_small_dither_through_the_star_transform() {
        use crate::core::alignment::triangles::{a1_brightest_outer_star, a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let reference = a1_reference(A1_SIZE, A1_STARS);
        let corner_star = a1_brightest_outer_star(A1_SIZE, A1_STARS);
        let images = vec![reference.clone(), a1_frame(A1_SIZE, A1_STARS, FrameView::Dithered { deg: 0.3, shift: (4.0, 0.0) })];
        let result = stack_images(&images, &plain_stack_config()).unwrap();
        let rotated = &result.alignment[1];
        assert!(rotated.included && (rotated.method == "affine" || rotated.method == "rigid"), "{rotated:?}");
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(
            result.image[corner_star] >= reference[corner_star] * 0.75,
            "the outer star at {corner_star:?} was diluted: {} vs {}",
            result.image[corner_star],
            reference[corner_star]
        );
    }

    #[test]
    fn a_mirrored_frames_stack_warning_contains_reflection() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let images = vec![
            a1_reference(A1_SIZE, A1_STARS),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0)),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Mirrored),
        ];
        let result = stack_images(&images, &affine_stack_config()).unwrap();
        assert_eq!(result.frame_count, 2);
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        let warning = &result.warnings[0];
        assert!(
            warning.starts_with("Frame 3 of 3 was left out of the stack: it could not be aligned to frame 1 (identity, confidence 0.00): reflection (det="),
            "{warning}"
        );
    }

    #[test]
    fn a_frame_shifted_by_phase_correlation_after_its_star_match_was_refused_is_named_in_a_warning() {
        use crate::core::alignment::triangles::{a1_jittered_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let images = vec![
            a1_reference(A1_SIZE, A1_STARS),
            a1_jittered_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0), 1.2),
        ];
        let result = stack_images(&images, &affine_stack_config()).unwrap();
        let record = &result.alignment[1];
        assert!(record.included && record.method == "phase_correlation", "{record:?}");
        let reason = record.rejection.clone().unwrap_or_default();
        assert!(reason.starts_with("rotation "), "{record:?}");
        assert_eq!(
            result.warnings,
            vec![format!(
                "Frame 2 of 2 was stacked on a phase_correlation shift (confidence {:.2}) after its star match was refused: {reason}",
                record.confidence.unwrap_or_default()
            )]
        );
    }

    #[test]
    fn frame_weights_must_match_the_frames_and_be_usable() {
        let frame = Array2::from_elem((2, 2), 10.0f32);
        let images = vec![frame.clone(), frame.clone(), frame.clone()];
        let base = StackConfig { align: false, ..StackConfig::default() };
        for weights in [vec![1.0, 2.0], vec![1.0, -0.5, 1.0], vec![1.0, f64::NAN, 1.0]] {
            let config = StackConfig { weights: Some(weights.clone()), ..base.clone() };
            assert!(stack_images(&images, &config).is_err(), "{weights:?} accepted");
        }
        let ok = StackConfig { weights: Some(vec![1.0, 0.0, 2.0]), ..base };
        assert!(stack_images(&images, &ok).is_ok());
    }

    fn level_frame(level: f32) -> Array2<f32> {
        Array2::from_shape_fn((12, 12), |(y, x)| level + (((y * 7 + x * 13) % 11) as f32 - 5.0) * 0.001)
    }

    #[test]
    fn multiplicative_normalization_skips_frames_without_a_positive_comparable_level() {
        for (reference, frame) in [(0.01f32, -0.005f32), (0.003, 0.0001)] {
            let images = vec![level_frame(reference), level_frame(frame)];
            let config = StackConfig {
                align: false,
                normalization: NormalizationMethod::Multiplicative,
                rejection: RejectionMethod::None,
                rejection_normalization: RejectionNormalization::None,
                ..StackConfig::default()
            };
            let result = stack_images(&images, &config).unwrap();
            assert_eq!(result.normalization_applied[1], (0.0, 1.0), "levels {reference} / {frame}");
            assert_eq!(result.warnings.len(), 1);
            assert!(result.warnings[0].contains("Frame 2 of 2 was not normalized"), "{}", result.warnings[0]);
        }
    }

    #[test]
    fn normalization_that_cannot_be_measured_is_reported() {
        let base = textured_frame(100.0);
        let blank = Array2::from_elem((12, 12), f32::NAN);
        let images = vec![base.clone(), base.clone(), blank];
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::Additive,
            rejection: RejectionMethod::None,
            ..StackConfig::default()
        };
        let err = stack_images(&images, &config).unwrap_err().to_string();
        assert!(err.contains("frame(s) 3 of 3 contain no finite pixels"), "{err}");

        let rejection_only = StackConfig { normalization: NormalizationMethod::None, ..config };
        let result = stack_images(&images, &rejection_only).unwrap();
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].starts_with("Rejection normalization was skipped"), "{}", result.warnings[0]);
    }

    #[test]
    fn percentile_clip_refuses_a_background_near_zero() {
        let mut rng = Lcg(7);
        let images: Vec<Array2<f32>> = (0..5)
            .map(|_| Array2::from_shape_fn((32, 32), |_| (rng.next_unit() - 0.5) * 2.0))
            .collect();
        let config = StackConfig {
            align: false,
            rejection: RejectionMethod::PercentileClip,
            ..StackConfig::default()
        };
        let err = stack_images(&images, &config).unwrap_err().to_string();
        assert!(err.contains("Percentile clipping"), "{err}");

        let pedestal: Vec<Array2<f32>> = images.iter().map(|f| f.mapv(|v| v + 1000.0)).collect();
        let result = stack_images(&pedestal, &config).unwrap();
        assert_eq!(result.frame_count, 5);
    }

    fn noisy_frames(scene: impl Fn(usize, usize) -> f32, count: usize, sigma: f32, seed: u64) -> Vec<Array2<f32>> {
        let mut rng = Lcg(seed);
        let spread = sigma * 12f32.sqrt();
        (0..count)
            .map(|_| Array2::from_shape_fn((64, 64), |(y, x)| scene(y, x) + (rng.next_unit() - 0.5) * spread))
            .collect()
    }

    fn sky_gradient(_y: usize, x: usize) -> f32 {
        400.0 + 600.0 * x as f32 / 63.0
    }

    fn field_filling_nebula(y: usize, x: usize) -> f32 {
        let (dy, dx) = (y as f32 - 32.0, x as f32 - 32.0);
        300.0 + 2000.0 * (-(dy * dy + dx * dx) / 800.0).exp()
    }

    #[test]
    fn percentile_clip_stacks_frames_with_a_sky_gradient_or_a_field_filling_nebula() {
        let config = StackConfig {
            align: false,
            rejection: RejectionMethod::PercentileClip,
            ..StackConfig::default()
        };
        for (name, scene) in [("gradient", sky_gradient as fn(usize, usize) -> f32), ("nebula", field_filling_nebula)] {
            let images = noisy_frames(scene, 5, 5.0, 11);
            let result = stack_images(&images, &config).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(result.frame_count, 5);
            let error = result
                .image
                .indexed_iter()
                .map(|((y, x), v)| (v - scene(y, x)).abs() as f64)
                .sum::<f64>()
                / (64.0 * 64.0);
            assert!(error < 5.0, "{name}: mean error {error}");
        }
    }

    #[test]
    fn percentile_clip_is_not_refused_when_too_few_frames_remain_to_reject() {
        let images = noisy_frames(|_, _| 0.0, 2, 1.0, 5);
        let config = StackConfig {
            align: false,
            rejection: RejectionMethod::PercentileClip,
            normalization: NormalizationMethod::None,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        assert_eq!(result.rejected_pixels, 0);
        assert!((result.image[[3, 4]] - (images[0][[3, 4]] + images[1][[3, 4]]) / 2.0).abs() < 1e-5);
    }

    #[test]
    fn percentile_guard_judges_only_the_sides_that_clip() {
        let pedestal = noisy_frames(|_, _| 1000.0, 5, 1.0, 9);
        let one_sided = StackConfig {
            align: false,
            rejection: RejectionMethod::PercentileClip,
            percentile_low: 0.0,
            ..StackConfig::default()
        };
        assert!(stack_images(&pedestal, &one_sided).is_ok());

        let near_zero = noisy_frames(|_, _| 0.0, 5, 1.0, 9);
        let err = stack_images(&near_zero, &one_sided).unwrap_err().to_string();
        assert!(err.contains("Percentile clipping"), "{err}");
    }

    #[test]
    fn percentile_guard_reads_a_reference_in_any_memory_layout() {
        let cfg = params(RejectionMethod::PercentileClip, CombineMethod::Mean);
        let near_zero = noisy_frames(|_, _| 0.0, 1, 1.0, 3).remove(0);
        assert!(check_percentile_window(near_zero.t(), 5, &cfg).is_err());
        let pedestal = near_zero.mapv(|v| v + 1000.0);
        assert!(check_percentile_window(pedestal.t(), 5, &cfg).is_ok());
    }

    #[test]
    fn all_zero_frame_weights_stack_as_a_plain_mean() {
        let images: Vec<Array2<f32>> = [10.0f32, 20.0, 30.0].iter().map(|&v| Array2::from_elem((2, 2), v)).collect();
        let config = StackConfig {
            align: false,
            weights: Some(vec![0.0, 0.0, 0.0]),
            rejection: RejectionMethod::None,
            normalization: NormalizationMethod::None,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config).unwrap();
        assert!((result.image[[1, 1]] - 20.0).abs() < 1e-5);
    }

    #[test]
    fn multiplicative_normalization_scales_frames_with_clear_pedestals_beyond_ten_times() {
        let base = textured_frame(100.0);
        let short = base.mapv(|v| v / 20.0);
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::Multiplicative,
            rejection: RejectionMethod::None,
            rejection_normalization: RejectionNormalization::None,
            ..StackConfig::default()
        };
        let result = stack_images(&[base.clone(), short], &config).unwrap();
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!((result.normalization_applied[1].1 - 20.0).abs() < 1e-3, "{:?}", result.normalization_applied);
        for (a, b) in result.image.iter().zip(base.iter()) {
            assert!((a - b).abs() < 1e-2, "{a} vs {b}");
        }
    }

    fn flat_noise_frame(level: f32, sigma: f32, seed: u64) -> Array2<f32> {
        let mut rng = Lcg(seed);
        let spread = sigma * 12f32.sqrt();
        Array2::from_shape_fn((256, 256), |_| level + (rng.next_unit() - 0.5) * spread)
    }

    fn sample_sigma(image: &Array2<f32>) -> f64 {
        let n = image.len() as f64;
        let mean = image.iter().map(|&v| v as f64).sum::<f64>() / n;
        (image.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt()
    }

    #[test]
    fn noise_weights_are_divided_by_the_normalization_scale_squared() {
        let frame_a = flat_noise_frame(100.0, 1.0, 21);
        let frame_b = flat_noise_frame(100.0, 1.0, 22).mapv(|v| v * 0.5);
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::Multiplicative,
            rejection: RejectionMethod::None,
            weights: Some(vec![0.4, 1.6]),
            ..StackConfig::default()
        };
        let result = stack_images(&[frame_a, frame_b], &config).unwrap();
        let sigma = sample_sigma(&result.image);
        assert!((sigma - 0.707).abs() / 0.707 < 0.05, "stack sigma {sigma}, expected about 0.707");
        let k = result.normalization_applied[1].1;
        assert!((k - 2.0).abs() < 0.02, "scale {k}");
        assert_eq!(result.weights_applied.len(), 2, "{:?}", result.weights_applied);
        assert_eq!(result.weights_applied[0], Some(0.4));
        let weight_b = result.weights_applied[1].expect("frame 2 is a member");
        assert!((weight_b - 1.6 / (k * k)).abs() < 1e-6, "weight {weight_b} for scale {k}");
        assert!((weight_b - 0.4).abs() < 0.01, "weight {weight_b}");
    }

    #[test]
    fn weights_unchanged_when_normalization_is_none() {
        let frame_a = flat_noise_frame(100.0, 1.0, 31);
        let frame_b = flat_noise_frame(100.0, 1.0, 32).mapv(|v| v * 0.5);
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::None,
            rejection: RejectionMethod::None,
            weights: Some(vec![0.4, 1.6]),
            ..StackConfig::default()
        };
        let result = stack_images(&[frame_a.clone(), frame_b.clone()], &config).unwrap();
        let expected = (0.4 * frame_a[[5, 7]] + 1.6 * frame_b[[5, 7]]) / 2.0;
        assert!((result.image[[5, 7]] - expected).abs() < 1e-4, "{} vs {expected}", result.image[[5, 7]]);
        assert_eq!(result.weights_applied, vec![Some(0.4), Some(1.6)]);
    }

    #[test]
    fn different_sizes_with_alignment_off_are_refused() {
        let images = vec![Array2::from_elem((64, 64), 100.0f32), Array2::from_elem((60, 62), 100.0f32)];
        let config = StackConfig {
            align: false,
            normalization: NormalizationMethod::None,
            rejection: RejectionMethod::None,
            ..StackConfig::default()
        };
        let result = stack_images(&images, &config);
        assert!(result.is_err(), "frames of different sizes were stacked with alignment off");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("frame 1 is 64x64"), "{err}");
        assert!(err.contains("frame 2 is 62x60"), "{err}");
        assert!(err.contains("Turn alignment on"), "{err}");
    }

    #[test]
    fn different_sizes_with_alignment_on_warn_about_the_crop() {
        let frame1 = pair::star_field(64, 0.0, 7);
        let frame2 = pair::shift_image_subpixel(&frame1, 1.0, 2.0).slice(ndarray::s![..60, ..62]).to_owned();
        let config = StackConfig {
            align: true,
            normalization: NormalizationMethod::None,
            rejection: RejectionMethod::None,
            rejection_normalization: RejectionNormalization::None,
            ..StackConfig::default()
        };
        let result = stack_images(&[frame1, frame2], &config).unwrap();
        assert_eq!(result.frame_count, 2);
        assert_eq!(result.image.dim(), (60, 62));
        assert!(
            result.warnings.iter().any(|w| w.contains("cropped to the smallest frame (62x60)")),
            "{:?}",
            result.warnings
        );
        assert!(result.warnings[0].starts_with("Frames 1 were cropped"), "{:?}", result.warnings);
    }

    fn unit_gaussian(rng: &mut Lcg) -> f32 {
        let u1 = rng.next_unit().max(1e-7);
        let u2 = rng.next_unit();
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
    }

    fn rejected_fraction_of_gaussian_noise(frames: usize, pixels: usize, cfg: &RejectionParams) -> f64 {
        let mut rng = Lcg(20_261_125 + frames as u64);
        let mut scratch = KernelScratch::default();
        let mut rejected = 0usize;
        for _ in 0..pixels {
            let values: Vec<f32> = (0..frames).map(|_| unit_gaussian(&mut rng)).collect();
            let mut samples = samples_from(&values);
            rejected += frames - reject_and_combine_with(&mut samples, None, cfg, &mut scratch).kept;
        }
        rejected as f64 / (frames * pixels) as f64
    }

    #[test]
    fn sigma_clip_of_three_to_five_gaussian_samples_rejects_under_one_percent() {
        let cfg = RejectionParams { sigma_low: 4.0, sigma_high: 3.0, max_iterations: 5, ..params(RejectionMethod::SigmaClip, CombineMethod::Mean) };
        for frames in 3..=5 {
            let fraction = rejected_fraction_of_gaussian_noise(frames, 2000, &cfg);
            assert!(
                fraction < 0.01,
                "{frames} frames: {:.2}% of Gaussian samples rejected at -4/+3 sigma, the Gaussian tails hold 0.14%",
                100.0 * fraction
            );
        }
    }

    #[test]
    fn a_zero_weight_frame_does_not_fill_pixels_the_weighted_frames_lack() {
        let mut weighted = Array2::from_elem((4, 4), 10.0f32);
        weighted[[0, 0]] = f32::NAN;
        let excluded = Array2::from_elem((4, 4), 500.0f32);
        let config = |weights: Vec<f64>| StackConfig { align: false, weights: Some(weights), ..plain_stack_config() };

        let pair = stack_images(&[weighted.clone(), excluded.clone()], &config(vec![1.0, 0.0])).unwrap();
        assert!(pair.image[[0, 0]].is_nan(), "the weight 0 frame decided a pixel: {}", pair.image[[0, 0]]);
        assert_eq!(pair.image[[1, 1]], 10.0);

        let trio = stack_images(&[weighted, excluded.clone(), excluded], &config(vec![1.0, 0.0, 0.0])).unwrap();
        assert!(trio.image[[0, 0]].is_nan(), "two weight 0 frames decided a pixel: {}", trio.image[[0, 0]]);
        assert_eq!(trio.image[[1, 1]], 10.0);
    }

    const STUDENT_ORACLE: &str = "scripts/oracle/sigma_clip_small_sample_oracle.py";
    const STUDENT_ORACLE_TOOL: &str = "scipy 1.18.1";

    fn student_oracle() -> serde_json::Value {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stacking/student_thresholds.json");
        let document: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
        assert_eq!(document["generator"], STUDENT_ORACLE);
        assert!(document["tool"].as_str().unwrap().starts_with(STUDENT_ORACLE_TOOL), "{}", document["tool"]);
        document
    }

    #[test]
    fn student_thresholds_match_scipy() {
        let document = student_oracle();
        let rows = document["thresholds"].as_array().unwrap();
        assert_eq!(rows.len(), 24);
        for row in rows {
            let sigma = row["sigma"].as_f64().unwrap();
            let dof = row["dof"].as_u64().unwrap() as usize;
            let expected = row["threshold"].as_f64().unwrap();
            let got = student_threshold(sigma, dof);
            assert!(((got - expected) / expected).abs() < 1e-9, "sigma {sigma}, {dof} dof: {got} vs scipy {expected}");
        }
        assert_eq!(student_threshold(40.0, 1), f64::INFINITY);
        assert_eq!(student_threshold(0.0, 3), 0.0);
    }

    #[test]
    fn sigma_clip_of_three_to_five_gaussian_samples_rejects_the_gaussian_tail_fraction() {
        let document = student_oracle();
        let cases = document["monte_carlo"]["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 9);
        for case in cases {
            let frames = case["frames"].as_u64().unwrap() as usize;
            let cfg = RejectionParams {
                sigma_low: case["sigma_low"].as_f64().unwrap() as f32,
                sigma_high: case["sigma_high"].as_f64().unwrap() as f32,
                max_iterations: 5,
                ..params(RejectionMethod::SigmaClip, CombineMethod::Mean)
            };
            let fraction = rejected_fraction_of_gaussian_noise(frames, 60_000, &cfg);
            let expected = case["gaussian_tail_fraction"].as_f64().unwrap();
            assert!(
                (fraction - expected).abs() < 0.0015,
                "{frames} frames at -{}/+{} sigma: rejected {fraction}, Gaussian tails {expected}",
                cfg.sigma_low,
                cfg.sigma_high
            );
        }
    }

    #[test]
    fn small_stacks_reject_a_strong_outlier_and_keep_a_marginal_one() {
        let cfg = params(RejectionMethod::SigmaClip, CombineMethod::Mean);
        assert_eq!((cfg.sigma_low, cfg.sigma_high), (4.0, 3.0));
        for values in [
            vec![100.0, 100.2, 60000.0],
            vec![100.0, 100.2, 99.8, 5000.0],
            vec![100.0, 100.2, 99.8, 100.1, 5000.0],
        ] {
            let mut samples = samples_from(&values);
            let out = reject_and_combine(&mut samples, None, &cfg);
            assert_eq!((out.rejected_high, out.rejected_low, out.kept), (1, 0, values.len() - 1), "{values:?}");
            assert!((out.value - 100.1).abs() < 0.11, "{values:?}: {}", out.value);
        }

        let marginal = [100.0, 101.0, 110.0];
        let statistic = (110.0f64 - 100.5) / (0.5f64.sqrt() * 1.5f64.sqrt());
        assert!(statistic < 235.8, "the deleted residual {statistic} must stay under the 1 dof limit");
        let mut samples = samples_from(&marginal);
        let out = reject_and_combine(&mut samples, None, &cfg);
        assert_eq!(out.kept, 3, "a value {statistic:.1} deleted sigmas away was rejected from three frames");

        let mut quantized = samples_from(&[1000.0, 1000.0, 1001.0]);
        assert_eq!(reject_and_combine(&mut quantized, None, &cfg).kept, 3);
        let mut samples = samples_from(&[5.0, 9.0]);
        assert_eq!(reject_and_combine(&mut samples, None, &cfg).kept, 2);
    }
}
