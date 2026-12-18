use std::borrow::Cow;

use anyhow::{bail, Context, Result};
use ndarray::Array2;
use rayon::prelude::*;

use crate::core::alignment::affine;
use crate::core::alignment::pair;
use crate::core::astrometry::wcs::SIP_RESIDUAL_KEYS;
use crate::core::imaging::boundary::clamp_index;
use crate::core::stacking::combine::{
    check_percentile_window, comparison_terms, reject_and_combine_with, rejection_rescaling, stats_of_common_samples,
    KernelScratch, Sample, FRAME_STATS_MAX_SAMPLES,
};
use crate::core::stacking::planes::{
    check_planes, cropped_plane, plan_planes, plane_weight, planes_in_use, typical_inverse_variance, typical_weight,
    without_excluded, FramePlanes,
};
use crate::core::stacking::{
    never_cancelled, no_stage, stop_if_cancelled, CancelCheck, StageCallback, STAGE_ALIGN, STAGE_DRIZZLE,
};
use crate::types::error::AppError;
use crate::types::header::HduHeader;
use crate::types::stacking::{
    AlignmentMethod, DrizzleConfig, DrizzleKernel, DrizzleResult, FrameAlignment, RejectionMethod,
    RejectionParams, WeightKind,
};

struct KeepMask {
    bits: Vec<u8>,
    bytes_per_pixel: usize,
    in_rows: usize,
    in_cols: usize,
    shifts: Vec<(i64, i64)>,
    rejected: u64,
    rescaling: Option<Vec<Option<(f32, f32)>>>,
    reference_location: f32,
}

fn common_samples(slices: &[&[f32]], shifts: &[(i64, i64)], in_rows: usize, in_cols: usize) -> Vec<Vec<f32>> {
    let npix = in_rows * in_cols;
    let stride = (npix / FRAME_STATS_MAX_SAMPLES).max(1);
    let mut per_frame: Vec<Vec<f32>> = vec![Vec::with_capacity(npix / stride + 1); slices.len()];
    let mut values: Vec<f32> = Vec::with_capacity(slices.len());
    for idx in (0..npix).step_by(stride) {
        let (ry, rx) = ((idx / in_cols) as i64, (idx % in_cols) as i64);
        values.clear();
        for (slice, &(sx, sy)) in slices.iter().zip(shifts) {
            let (fy, fx) = (ry + sy, rx + sx);
            if fy < 0 || fx < 0 || fy >= in_rows as i64 || fx >= in_cols as i64 {
                break;
            }
            let v = slice[fy as usize * in_cols + fx as usize];
            if !v.is_finite() {
                break;
            }
            values.push(v);
        }
        if values.len() == slices.len() {
            for (buf, &v) in per_frame.iter_mut().zip(&values) {
                buf.push(v);
            }
        }
    }
    per_frame
}

impl KeepMask {
    fn build(
        frames: &[Cow<Array2<f32>>],
        offsets: &[(f64, f64)],
        in_rows: usize,
        in_cols: usize,
        params: &RejectionParams,
        cancelled: CancelCheck,
    ) -> Self {
        let frame_count = frames.len();
        let bytes_per_pixel = frame_count.div_ceil(8).max(1);
        let shifts: Vec<(i64, i64)> = offsets
            .iter()
            .map(|&(dx, dy)| (dx.round() as i64, dy.round() as i64))
            .collect();
        let slices: Vec<&[f32]> = frames
            .iter()
            .map(|f| f.as_ref().as_slice().expect("contiguous"))
            .collect();
        let stats = stats_of_common_samples(common_samples(&slices, &shifts, in_rows, in_cols));
        let rescaling = stats.as_ref().map(|stats| rejection_rescaling(stats, &vec![(0.0, 1.0); frame_count]));
        let reference_location = stats.as_ref().map_or(0.0, |stats| stats[0].location);
        let mut bits = vec![u8::MAX; in_rows * in_cols * bytes_per_pixel];
        let row_len = (in_cols * bytes_per_pixel).max(1);
        let rejected: u64 = bits
            .par_chunks_mut(row_len)
            .enumerate()
            .map(|(ry, row)| {
                let mut samples: Vec<Sample> = Vec::with_capacity(frame_count);
                let mut scratch = KernelScratch::default();
                let mut count = 0u64;
                if cancelled() {
                    return count;
                }
                for rx in 0..in_cols {
                    samples.clear();
                    for (i, slice) in slices.iter().enumerate() {
                        let (sx, sy) = shifts[i];
                        let fy = ry as i64 + sy;
                        let fx = rx as i64 + sx;
                        if fy < 0 || fx < 0 || fy >= in_rows as i64 || fx >= in_cols as i64 {
                            continue;
                        }
                        let v = slice[fy as usize * in_cols + fx as usize];
                        if v.is_finite() {
                            let cmp = match rescaling.as_ref().and_then(|r| r[i]) {
                                Some((location, relative_scale)) => (v - location) / relative_scale + reference_location,
                                None => v,
                            };
                            samples.push(Sample::normalized(v, cmp, i as u16));
                        }
                    }
                    if samples.len() < 2 {
                        continue;
                    }
                    let outcome = reject_and_combine_with(&mut samples, None, params, &mut scratch);
                    if outcome.kept == 0 {
                        continue;
                    }
                    for sample in &samples[outcome.kept..] {
                        let frame = sample.frame as usize;
                        row[rx * bytes_per_pixel + frame / 8] &= !(1u8 << (frame % 8));
                        count += 1;
                    }
                }
                count
            })
            .sum();
        Self { bits, bytes_per_pixel, in_rows, in_cols, shifts, rejected, rescaling, reference_location }
    }

    #[inline]
    fn keeps(&self, frame: usize, iy: usize, ix: usize) -> bool {
        let (sx, sy) = self.shifts[frame];
        self.keeps_reference_pixel(frame, iy as i64 - sy, ix as i64 - sx)
    }

    #[inline]
    fn keeps_reference_pixel(&self, frame: usize, ry: i64, rx: i64) -> bool {
        if ry < 0 || rx < 0 || ry >= self.in_rows as i64 || rx >= self.in_cols as i64 {
            return true;
        }
        let idx = (ry as usize * self.in_cols + rx as usize) * self.bytes_per_pixel + frame / 8;
        self.bits[idx] & (1u8 << (frame % 8)) != 0
    }
}

fn drizzle_support(scale: f64, pixfrac: f64, kernel: DrizzleKernel) -> (f64, f64, f64) {
    let half = pixfrac * scale * 0.5;
    let sigma = half.max(0.5);
    let support = match kernel {
        DrizzleKernel::Square => half,
        DrizzleKernel::Gaussian => sigma * 3.0,
        DrizzleKernel::Lanczos3 => 3.0 * scale,
    };
    (half, sigma, support)
}

#[allow(clippy::too_many_arguments)]
fn scatter_frame(
    acc: &mut DrizzleAccumulator,
    frame: &Array2<f32>,
    dx: f64,
    dy: f64,
    scale: f64,
    pixfrac: f64,
    kernel: DrizzleKernel,
    out_rows: usize,
    out_cols: usize,
    band_start: usize,
    band_end: usize,
    keep: Option<(&KeepMask, usize)>,
    planes: Option<DropPlanes>,
) {
    let (in_rows, in_cols) = frame.dim();
    let src = frame.as_slice().expect("contiguous");

    let (half, sigma, support) = drizzle_support(scale, pixfrac, kernel);

    let iy_lo_f = ((band_start as f64 - support) / scale) - dy - 2.5;
    let iy_hi_f = ((band_end as f64 + support) / scale) - dy + 1.5;
    let iy_lo = if iy_lo_f < 0.0 { 0 } else { (iy_lo_f.floor() as usize).min(in_rows) };
    let iy_hi = if iy_hi_f < 0.0 { 0 } else { (iy_hi_f.ceil() as usize).min(in_rows) };

    for iy in iy_lo..iy_hi {
        let row_base = iy * in_cols;
        for ix in 0..in_cols {
            let val = src[row_base + ix];
            if !val.is_finite() {
                continue;
            }
            if let Some((mask, frame_index)) = keep {
                if !mask.keeps(frame_index, iy, ix) {
                    continue;
                }
            }
            let (input_weight, variance) = DropPlanes::of_pixel(planes, row_base + ix);
            if !(input_weight > 0.0) {
                continue;
            }

            let cx = (ix as f64 + 0.5 + dx) * scale;
            let cy = (iy as f64 + 0.5 + dy) * scale;

            let ox_min = clamp_index((cx - support).floor() as i64, out_cols);
            let ox_max = clamp_index((cx + support).ceil() as i64, out_cols);
            let oy_min = clamp_index((cy - support).floor() as i64, out_rows).max(band_start);
            let oy_max = clamp_index((cy + support).ceil() as i64, out_rows).min(band_end - 1);
            if oy_min > oy_max {
                continue;
            }

            for oy in oy_min..=oy_max {
                for ox in ox_min..=ox_max {
                    let w = match kernel {
                        DrizzleKernel::Square => {
                            overlap_area(
                                cx - half, cy - half, cx + half, cy + half,
                                ox as f64, oy as f64, ox as f64 + 1.0, oy as f64 + 1.0,
                            )
                        }
                        DrizzleKernel::Gaussian => gaussian_weight(ox, oy, cx, cy, sigma),
                        DrizzleKernel::Lanczos3 => lanczos3_weight(ox, oy, cx, cy, scale),
                    };

                    if w.abs() > 1e-4 {
                        let idx = (oy - band_start) * out_cols + ox;
                        acc.push_with_variance(idx, val, w * input_weight, variance);
                    }
                }
            }
        }
    }
}

#[inline]
fn gaussian_weight(ox: usize, oy: usize, cx: f64, cy: f64, sigma: f64) -> f64 {
    let dist2 = (ox as f64 + 0.5 - cx).powi(2)
        + (oy as f64 + 0.5 - cy).powi(2);
    (-dist2 / (2.0 * sigma * sigma)).exp()
}

#[inline]
fn lanczos3_weight(ox: usize, oy: usize, cx: f64, cy: f64, scale: f64) -> f64 {
    let ddx = (ox as f64 + 0.5 - cx).abs() / scale;
    let ddy = (oy as f64 + 0.5 - cy).abs() / scale;
    lanczos3(ddx) * lanczos3(ddy)
}

type Corner = (f64, f64);

const CLIPPED_DROP_CORNERS: usize = 8;

fn clip_against(polygon: &[Corner], clipped: &mut [Corner; CLIPPED_DROP_CORNERS], inside: impl Fn(Corner) -> f64) -> usize {
    let mut count = 0;
    for (k, &point) in polygon.iter().enumerate() {
        let following = polygon[(k + 1) % polygon.len()];
        let (here, there) = (inside(point), inside(following));
        if here >= 0.0 && count < CLIPPED_DROP_CORNERS {
            clipped[count] = point;
            count += 1;
        }
        if (here >= 0.0) != (there >= 0.0) && count < CLIPPED_DROP_CORNERS {
            let t = here / (here - there);
            clipped[count] = (point.0 + t * (following.0 - point.0), point.1 + t * (following.1 - point.1));
            count += 1;
        }
    }
    count
}

fn polygon_area(polygon: &[Corner]) -> f64 {
    let mut twice = 0.0;
    for (k, &(x0, y0)) in polygon.iter().enumerate() {
        let (x1, y1) = polygon[(k + 1) % polygon.len()];
        twice += x0 * y1 - x1 * y0;
    }
    twice.abs() * 0.5
}

fn drop_overlap(drop: &[Corner; 4], ox: usize, oy: usize) -> f64 {
    let local = drop.map(|(x, y)| (x - ox as f64, y - oy as f64));
    let mut first = [(0.0, 0.0); CLIPPED_DROP_CORNERS];
    let mut second = [(0.0, 0.0); CLIPPED_DROP_CORNERS];
    let count = clip_against(&local, &mut first, |corner| corner.0);
    let count = clip_against(&first[..count], &mut second, |corner| 1.0 - corner.0);
    let count = clip_against(&second[..count], &mut first, |corner| corner.1);
    let count = clip_against(&first[..count], &mut second, |corner| 1.0 - corner.1);
    polygon_area(&second[..count])
}

fn columns_within(per_column: f64, at_first_column: f64, lowest: f64, highest: f64) -> (f64, f64) {
    if per_column.abs() < 1e-12 {
        return if at_first_column >= lowest && at_first_column <= highest {
            (f64::NEG_INFINITY, f64::INFINITY)
        } else {
            (f64::INFINITY, f64::NEG_INFINITY)
        };
    }
    let (one, other) = ((lowest - at_first_column) / per_column, (highest - at_first_column) / per_column);
    (one.min(other), one.max(other))
}

#[allow(clippy::too_many_arguments)]
fn scatter_transformed_frame(
    acc: &mut DrizzleAccumulator,
    frame: &Array2<f32>,
    to_reference: &affine::AffineTransform,
    scale: f64,
    pixfrac: f64,
    kernel: DrizzleKernel,
    out_rows: usize,
    out_cols: usize,
    band_start: usize,
    band_end: usize,
    keep: Option<(&KeepMask, usize)>,
    planes: Option<DropPlanes>,
) {
    let (in_rows, in_cols) = frame.dim();
    let src = frame.as_slice().expect("contiguous");

    let (half, sigma, support) = drizzle_support(scale, pixfrac, kernel);
    let (ux, uy) = (to_reference.a * half, to_reference.c * half);
    let (vx, vy) = (to_reference.b * half, to_reference.d * half);
    let (reach_x, reach_y) = match kernel {
        DrizzleKernel::Square => (ux.abs() + vx.abs(), uy.abs() + vy.abs()),
        DrizzleKernel::Gaussian | DrizzleKernel::Lanczos3 => (support, support),
    };
    let reference_x = ((-reach_x - 1.0) / scale - 0.5, (out_cols as f64 + reach_x + 1.0) / scale - 0.5);
    let reference_y = ((band_start as f64 - reach_y - 1.0) / scale - 0.5, (band_end as f64 + reach_y + 1.0) / scale - 0.5);

    for iy in 0..in_rows {
        let row = iy as f64;
        let by_x = columns_within(to_reference.a, to_reference.b * row + to_reference.tx, reference_x.0, reference_x.1);
        let by_y = columns_within(to_reference.c, to_reference.d * row + to_reference.ty, reference_y.0, reference_y.1);
        let (first, last) = (by_x.0.max(by_y.0), by_x.1.min(by_y.1));
        if !(first <= last) {
            continue;
        }
        let ix_lo = (first.floor() - 1.0).clamp(0.0, in_cols as f64) as usize;
        let ix_hi = (last.ceil() + 2.0).clamp(0.0, in_cols as f64) as usize;
        let row_base = iy * in_cols;
        for ix in ix_lo..ix_hi {
            let val = src[row_base + ix];
            if !val.is_finite() {
                continue;
            }
            let (rx, ry) = to_reference.map(ix as f64, row);
            if let Some((mask, frame_index)) = keep {
                if !mask.keeps_reference_pixel(frame_index, ry.round() as i64, rx.round() as i64) {
                    continue;
                }
            }
            let (input_weight, variance) = DropPlanes::of_pixel(planes, row_base + ix);
            if !(input_weight > 0.0) {
                continue;
            }

            let cx = (rx + 0.5) * scale;
            let cy = (ry + 0.5) * scale;

            let ox_min = clamp_index((cx - reach_x).floor() as i64, out_cols);
            let ox_max = clamp_index((cx + reach_x).ceil() as i64, out_cols);
            let oy_min = clamp_index((cy - reach_y).floor() as i64, out_rows).max(band_start);
            let oy_max = clamp_index((cy + reach_y).ceil() as i64, out_rows).min(band_end - 1);
            if oy_min > oy_max {
                continue;
            }
            let drop = [
                (cx - ux - vx, cy - uy - vy),
                (cx + ux - vx, cy + uy - vy),
                (cx + ux + vx, cy + uy + vy),
                (cx - ux + vx, cy - uy + vy),
            ];

            for oy in oy_min..=oy_max {
                for ox in ox_min..=ox_max {
                    let w = match kernel {
                        DrizzleKernel::Square => drop_overlap(&drop, ox, oy),
                        DrizzleKernel::Gaussian => gaussian_weight(ox, oy, cx, cy, sigma),
                        DrizzleKernel::Lanczos3 => lanczos3_weight(ox, oy, cx, cy, scale),
                    };

                    if w.abs() > 1e-4 {
                        let idx = (oy - band_start) * out_cols + ox;
                        acc.push_with_variance(idx, val, w * input_weight, variance);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct DropPlanes<'a> {
    sigma: Option<&'a [f32]>,
    weight: Option<&'a [f32]>,
    weight_unit: Option<f64>,
}

impl DropPlanes<'_> {
    #[inline]
    fn of_pixel(planes: Option<Self>, index: usize) -> (f64, f64) {
        let Some(planes) = planes else {
            return (1.0, 0.0);
        };
        let sigma = planes.sigma.map_or(f64::NAN, |sigma| sigma[index] as f64);
        let variance = sigma * sigma;
        match (planes.weight_unit, planes.weight) {
            (Some(unit), Some(weight)) => (plane_weight(weight[index], 1.0, 1.0, unit), variance),
            (Some(unit), None) if variance.is_finite() && variance > 0.0 => (1.0 / (variance * unit), variance),
            (Some(_), None) => (0.0, variance),
            (None, _) => (1.0, variance),
        }
    }
}

struct DrizzleAccumulator {
    vsum: Vec<f64>,
    wsum: Vec<f64>,
    esum: Vec<f64>,
    out_cols: usize,
}

impl DrizzleAccumulator {
    fn new(out_rows: usize, out_cols: usize) -> Self {
        let n = out_rows * out_cols;
        Self {
            vsum: vec![0.0; n],
            wsum: vec![0.0; n],
            esum: Vec::new(),
            out_cols,
        }
    }

    fn with_variances(mut self) -> Self {
        self.esum = vec![0.0; self.wsum.len()];
        self
    }

    #[inline]
    fn push(&mut self, idx: usize, val: f32, w: f64) {
        self.vsum[idx] += val as f64 * w;
        self.wsum[idx] += w;
    }

    #[inline]
    fn push_with_variance(&mut self, idx: usize, val: f32, w: f64, variance: f64) {
        self.push(idx, val, w);
        if let Some(sum) = self.esum.get_mut(idx) {
            *sum += w * w * variance;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn drizzle_frame(
        &mut self,
        frame: &Array2<f32>,
        dx: f64,
        dy: f64,
        scale: f64,
        pixfrac: f64,
        kernel: DrizzleKernel,
        full_out_rows: usize,
        band_start: usize,
        band_end: usize,
        keep: Option<(&KeepMask, usize)>,
        planes: Option<DropPlanes>,
    ) {
        let out_cols = self.out_cols;
        scatter_frame(
            self, frame, dx, dy, scale, pixfrac, kernel, full_out_rows, out_cols,
            band_start, band_end, keep, planes,
        );
    }

    fn finalize_into(&self, img: &mut [f32]) {
        for ((&v, &w), out) in self.vsum.iter().zip(self.wsum.iter()).zip(img.iter_mut()) {
            *out = if w > 1e-6 { (v / w) as f32 } else { f32::NAN };
        }
    }

    fn finalize_planes(&self, weight_unit: f64, error: &mut [f32], weight: &mut [f32]) {
        for (k, &w) in self.wsum.iter().enumerate() {
            let covered = w > 1e-6;
            weight[k] = if covered { (w * weight_unit) as f32 } else { 0.0 };
            if let Some(&variance) = self.esum.get(k) {
                error[k] = if covered { (variance.sqrt() / w) as f32 } else { f32::NAN };
            }
        }
    }
}

#[inline]
fn overlap_area(
    ax1: f64, ay1: f64, ax2: f64, ay2: f64,
    bx1: f64, by1: f64, bx2: f64, by2: f64,
) -> f64 {
    let ox = (ax2.min(bx2) - ax1.max(bx1)).max(0.0);
    let oy = (ay2.min(by2) - ay1.max(by1)).max(0.0);
    ox * oy
}

#[inline]
fn lanczos3(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        return 1.0;
    }
    if x.abs() >= 3.0 {
        return 0.0;
    }
    let pi_x = std::f64::consts::PI * x;
    let pi_x_3 = pi_x / 3.0;
    (pi_x.sin() / pi_x) * (pi_x_3.sin() / pi_x_3)
}

const SIP_MAX_ORDER_SUM: i32 = 128;

fn to_drizzle_pixel(p: f64, scale: f64) -> f64 {
    scale * (p - 0.5) + 0.5
}

fn sip_power_sum(key: &str) -> Option<i32> {
    let rest = ["AP_", "BP_", "A_", "B_"].iter().find_map(|prefix| key.strip_prefix(prefix))?;
    let (p, q) = rest.split_once('_')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(p) || !digits(q) {
        return None;
    }
    let sum = p.parse::<i32>().ok()?.checked_add(q.parse::<i32>().ok()?)?;
    (sum <= SIP_MAX_ORDER_SUM).then_some(sum)
}

pub fn drizzle_wcs_updates(header: &HduHeader, scale: f64) -> Vec<(String, f64)> {
    let mut updates = Vec::new();
    for key in ["CRPIX1", "CRPIX2"] {
        if let Some(v) = header.get_f64(key) {
            updates.push((key.to_string(), to_drizzle_pixel(v, scale)));
        }
    }
    let cd_keys = ["CD1_1", "CD1_2", "CD2_1", "CD2_2"];
    let pc_keys = ["PC1_1", "PC1_2", "PC2_1", "PC2_2"];
    let linear_keys = ["CDELT1", "CDELT2", "CROTA2"];
    let present = |keys: &[&str]| keys.iter().any(|k| header.get_f64(k).is_some());
    let has_cd = present(&cd_keys);
    if has_cd {
        for key in cd_keys {
            if let Some(v) = header.get_f64(key) {
                updates.push((key.to_string(), v / scale));
            }
        }
    }
    if present(&pc_keys) || (!has_cd && present(&linear_keys)) {
        for key in ["CDELT1", "CDELT2"] {
            updates.push((key.to_string(), header.get_f64(key).unwrap_or(1.0) / scale));
        }
    }
    let physical_keys = ["LTV1", "LTV2", "LTM1_1", "LTM1_2", "LTM2_1", "LTM2_2"];
    if physical_keys.iter().any(|k| header.get_f64(k).is_some()) {
        for key in ["LTV1", "LTV2"] {
            updates.push((key.to_string(), to_drizzle_pixel(header.get_f64(key).unwrap_or(0.0), scale)));
        }
        for key in ["LTM1_1", "LTM2_2"] {
            updates.push((key.to_string(), header.get_f64(key).unwrap_or(1.0) * scale));
        }
        for key in ["LTM1_2", "LTM2_1"] {
            if let Some(v) = header.get_f64(key) {
                updates.push((key.to_string(), v * scale));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    for (raw_key, _) in &header.cards {
        let key = raw_key.trim();
        if !seen.insert(key) {
            continue;
        }
        let factor = match key {
            "A_DMAX" | "B_DMAX" => Some(scale),
            _ => sip_power_sum(key).map(|sum| scale.powi(1 - sum)),
        };
        if let (Some(factor), Some(v)) = (factor, header.get_f64(key)) {
            updates.push((key.to_string(), v * factor));
        }
    }
    for key in SIP_RESIDUAL_KEYS {
        if let Some(v) = header.get_f64(key).filter(|v| v.is_finite()) {
            updates.push((key.to_string(), v * scale));
        }
    }
    updates
}

fn drizzle_band_rows(out_rows: usize, threads: usize) -> usize {
    let max_rows = out_rows.max(1);
    out_rows
        .div_ceil(4 * threads.max(1))
        .clamp(64.min(max_rows), max_rows)
}

#[derive(Debug, Clone, Copy)]
enum Placement {
    Shift(f64, f64),
    Transformed { to_frame: affine::AffineTransform, to_reference: affine::AffineTransform },
}

impl Placement {
    fn of(to_frame: affine::AffineTransform) -> Option<Self> {
        if to_frame.is_translation() && to_frame.tx.is_finite() && to_frame.ty.is_finite() {
            return Some(Placement::Shift(to_frame.tx, to_frame.ty));
        }
        to_frame.inverse().map(|to_reference| Placement::Transformed { to_frame, to_reference })
    }

    fn whole_frame_offset(&self) -> (f64, f64) {
        match *self {
            Placement::Shift(dx, dy) => (dx, dy),
            Placement::Transformed { .. } => (0.0, 0.0),
        }
    }
}

fn register_frame(
    reference: &pair::AlignReference,
    target: &Array2<f32>,
    method: AlignmentMethod,
    rows: usize,
    cols: usize,
) -> (Option<Placement>, FrameAlignment) {
    let registration = match method {
        AlignmentMethod::PhaseCorrelation => pair::register_shift_or_stars(reference, target, rows, cols),
        AlignmentMethod::Affine => pair::register_stars(reference, target),
    };
    let star_record = |result: &affine::AffineAlignResult, included: bool| FrameAlignment {
        method: result.method.to_string(),
        confidence: Some(result.confidence),
        included,
        rejection: result.rejection.clone(),
        transform: included.then(|| result.transform.terms()),
        rejection_terms: None,
        star_fit: result.star_fit(),
    };
    match registration {
        pair::Registration::Shift { dy, dx, confidence, rejection } => {
            let record = FrameAlignment {
                method: "phase_correlation".into(),
                confidence: Some(confidence),
                included: true,
                rejection,
                transform: Some(affine::AffineTransform::translation(dx, dy).terms()),
                ..FrameAlignment::unaligned()
            };
            (Some(Placement::Shift(dx, dy)), record)
        }
        pair::Registration::Warp(result) => match Placement::of(result.transform) {
            Some(placement) => (Some(placement), star_record(&result, true)),
            None => {
                let mut record = star_record(&result, false);
                record.rejection = Some(format!(
                    "the fitted transform cannot be inverted (determinant {:.3e})",
                    result.transform.determinant()
                ));
                (None, record)
            }
        },
        pair::Registration::Failed(result) => (None, star_record(&result, false)),
    }
}

struct PlacedPlanes<'a> {
    sigmas: Vec<Option<&'a [f32]>>,
    weights: Vec<Option<&'a [f32]>>,
    weight_unit: Option<f64>,
    propagate: bool,
}

struct Drizzled {
    image: Array2<f32>,
    keep_mask: Option<KeepMask>,
    error: Option<Array2<f32>>,
    weight: Option<Array2<f32>>,
}

struct BandJob<'a> {
    frames: &'a [&'a Array2<f32>],
    placements: &'a [Placement],
    planes: Option<&'a PlacedPlanes<'a>>,
    keep_mask: Option<&'a KeepMask>,
    scale: f64,
    pixfrac: f64,
    kernel: DrizzleKernel,
    out_rows: usize,
    out_cols: usize,
    band_rows: usize,
    cancelled: CancelCheck<'a>,
}

impl BandJob<'_> {
    fn run(&self, band: usize, image: &mut [f32], error_and_weight: Option<(&mut [f32], &mut [f32])>) {
        let band_start = band * self.band_rows;
        let band_end = (band_start + self.band_rows).min(self.out_rows);
        let mut accumulator = DrizzleAccumulator::new(band_end - band_start, self.out_cols);
        if self.planes.is_some_and(|planes| planes.propagate) {
            accumulator = accumulator.with_variances();
        }
        for (i, (&frame, placement)) in self.frames.iter().zip(self.placements).enumerate() {
            if (self.cancelled)() {
                return;
            }
            let keep = self.keep_mask.map(|mask| (mask, i));
            let planes = self.planes.map(|planes| DropPlanes {
                sigma: planes.sigmas[i],
                weight: planes.weights[i],
                weight_unit: planes.weight_unit,
            });
            match *placement {
                Placement::Shift(dx, dy) => accumulator.drizzle_frame(
                    frame, -dx, -dy, self.scale, self.pixfrac, self.kernel,
                    self.out_rows, band_start, band_end, keep, planes,
                ),
                Placement::Transformed { to_reference, .. } => scatter_transformed_frame(
                    &mut accumulator, frame, &to_reference, self.scale, self.pixfrac, self.kernel,
                    self.out_rows, self.out_cols, band_start, band_end, keep, planes,
                ),
            }
        }
        accumulator.finalize_into(image);
        if let Some((error, weight)) = error_and_weight {
            let weight_unit = self.planes.and_then(|planes| planes.weight_unit).unwrap_or(1.0);
            accumulator.finalize_planes(weight_unit, error, weight);
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn drizzle_placed(
    frames: &[&Array2<f32>],
    placements: &[Placement],
    scale: f64,
    pixfrac: f64,
    kernel: DrizzleKernel,
    rejection: Option<&RejectionParams>,
    band_rows: usize,
    cancelled: CancelCheck,
) -> Result<(Array2<f32>, Option<KeepMask>)> {
    let drizzled = drizzle_placed_with_planes(frames, placements, None, scale, pixfrac, kernel, rejection, band_rows, cancelled)?;
    Ok((drizzled.image, drizzled.keep_mask))
}

#[allow(clippy::too_many_arguments)]
fn drizzle_placed_with_planes(
    frames: &[&Array2<f32>],
    placements: &[Placement],
    planes: Option<&PlacedPlanes>,
    scale: f64,
    pixfrac: f64,
    kernel: DrizzleKernel,
    rejection: Option<&RejectionParams>,
    band_rows: usize,
    cancelled: CancelCheck,
) -> Result<Drizzled> {
    let (in_rows, in_cols) = frames[0].dim();
    let out_rows = (in_rows as f64 * scale).ceil() as usize;
    let out_cols = (in_cols as f64 * scale).ceil() as usize;

    let keep_mask = rejection.map(|params| {
        let offsets: Vec<(f64, f64)> = placements.iter().map(Placement::whole_frame_offset).collect();
        let on_the_reference_grid: Vec<Cow<Array2<f32>>> = frames
            .iter()
            .zip(placements)
            .map(|(&frame, placement)| match placement {
                Placement::Shift(..) => Cow::Borrowed(frame),
                Placement::Transformed { to_frame, .. } => Cow::Owned(affine::warp_image(frame, to_frame, in_rows, in_cols)),
            })
            .collect();
        KeepMask::build(&on_the_reference_grid, &offsets, in_rows, in_cols, params, cancelled)
    });
    stop_if_cancelled(cancelled)?;

    let mut img_data = vec![0.0f32; out_rows * out_cols];
    let (mut error_data, mut weight_data) = match planes {
        Some(_) => (vec![f32::NAN; out_rows * out_cols], vec![0.0f32; out_rows * out_cols]),
        None => (Vec::new(), Vec::new()),
    };

    let chunk = (band_rows * out_cols).max(1);
    let job = BandJob {
        frames,
        placements,
        planes,
        keep_mask: keep_mask.as_ref(),
        scale,
        pixfrac,
        kernel,
        out_rows,
        out_cols,
        band_rows,
        cancelled,
    };
    match planes {
        Some(_) => img_data
            .par_chunks_mut(chunk)
            .zip(error_data.par_chunks_mut(chunk))
            .zip(weight_data.par_chunks_mut(chunk))
            .enumerate()
            .for_each(|(band, ((image, error), weight))| job.run(band, image, Some((error, weight)))),
        None => img_data
            .par_chunks_mut(chunk)
            .enumerate()
            .for_each(|(band, image)| job.run(band, image, None)),
    }
    stop_if_cancelled(cancelled)?;

    let image = Array2::from_shape_vec((out_rows, out_cols), img_data)
        .context("Failed to reshape drizzle output")?;
    let (error, weight) = match planes {
        Some(planes) => (
            planes
                .propagate
                .then(|| Array2::from_shape_vec((out_rows, out_cols), error_data).context("Failed to reshape the drizzle error plane"))
                .transpose()?,
            Some(Array2::from_shape_vec((out_rows, out_cols), weight_data).context("Failed to reshape the drizzle weight plane")?),
        ),
        None => (None, None),
    };
    Ok(Drizzled { image, keep_mask, error, weight })
}

pub fn drizzle_stack(
    images: &[Array2<f32>],
    config: &DrizzleConfig,
) -> Result<DrizzleResult> {
    drizzle_stack_cancellable(images, config, &never_cancelled)
}

pub fn drizzle_stack_cancellable(
    images: &[Array2<f32>],
    config: &DrizzleConfig,
    cancelled: CancelCheck,
) -> Result<DrizzleResult> {
    drizzle_stack_staged(images, config, cancelled, &no_stage)
}

pub fn drizzle_stack_staged(
    images: &[Array2<f32>],
    config: &DrizzleConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<DrizzleResult> {
    drizzle_stack_with_planes(images, &[], config, cancelled, on_stage)
}

pub fn drizzle_stack_with_planes(
    images: &[Array2<f32>],
    planes: &[FramePlanes],
    config: &DrizzleConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<DrizzleResult> {
    if images.is_empty() {
        bail!("No images to drizzle");
    }
    if images.len() < 2 {
        bail!("Drizzle requires at least 2 frames for sub-pixel reconstruction");
    }
    check_planes(images, planes)?;

    let min_rows = images.iter().map(|img| img.dim().0).min().unwrap_or(0);
    let min_cols = images.iter().map(|img| img.dim().1).min().unwrap_or(0);
    let max_rows = images.iter().map(|img| img.dim().0).max().unwrap_or(0);
    let max_cols = images.iter().map(|img| img.dim().1).max().unwrap_or(0);

    let row_diff = max_rows - min_rows;
    let col_diff = max_cols - min_cols;
    let tolerance = (min_rows.max(min_cols) as f64 * 0.05) as usize;

    if row_diff > tolerance || col_diff > tolerance {
        bail!(
            "Frame dimensions vary too much (rows: {}px, cols: {}px, tolerance: {}px)",
            row_diff, col_diff, tolerance
        );
    }

    let in_rows = min_rows;
    let in_cols = min_cols;

    let mut excluded_pixels = 0u64;
    let blanked: Vec<Cow<Array2<f32>>> = images
        .iter()
        .enumerate()
        .map(|(i, image)| {
            let (frame, count) = without_excluded(image, planes.get(i));
            excluded_pixels += count;
            frame
        })
        .collect();
    let images_ref: Vec<Cow<Array2<f32>>> = blanked
        .iter()
        .map(|img| {
            let img = img.as_ref();
            let (r, c) = img.dim();
            if r == in_rows && c == in_cols {
                Cow::Borrowed(img)
            } else {
                Cow::Owned(img.slice(ndarray::s![..in_rows, ..in_cols]).to_owned())
            }
        })
        .collect();

    let scale = config.scale.clamp(1.0, 4.0);
    let pixfrac = config.pixfrac.clamp(0.1, 1.0);
    let out_rows = (in_rows as f64 * scale).ceil() as usize;
    let out_cols = (in_cols as f64 * scale).ceil() as usize;
    let params = config.rejection_params();

    let reference: &Array2<f32> = images_ref[0].as_ref();

    let total = images_ref.len();
    let mut placements: Vec<Placement> = Vec::with_capacity(total);
    placements.push(Placement::Shift(0.0, 0.0));
    let mut frames: Vec<&Array2<f32>> = Vec::with_capacity(total);
    frames.push(reference);
    let mut alignment: Vec<FrameAlignment> = Vec::with_capacity(total);
    alignment.push(FrameAlignment::reference());
    let mut members: Vec<usize> = vec![0];
    let mut warnings: Vec<String> = Vec::new();
    if config.kernel == DrizzleKernel::Lanczos3 && pixfrac < 1.0 {
        let message = format!(
            "The {} kernel does not use pixfrac {}: its footprint is always three input pixels on each side, as with pixfrac 1. Choose the square or gaussian kernel to shrink the drops.",
            config.kernel.name(),
            pixfrac
        );
        log::warn!("{}", message);
        warnings.push(message);
    }

    if config.align {
        let align_reference = pair::AlignReference::with_stars(reference);
        let registrations: Option<Vec<(Option<Placement>, FrameAlignment)>> = images_ref[1..]
            .par_iter()
            .map(|target| {
                (!cancelled()).then(|| {
                    let registration =
                        register_frame(&align_reference, target.as_ref(), config.alignment_method, in_rows, in_cols);
                    on_stage(STAGE_ALIGN);
                    registration
                })
            })
            .collect();
        let Some(registrations) = registrations else {
            return Err(AppError::Cancelled.into());
        };
        for (i, (placement, record)) in registrations.into_iter().enumerate() {
            match placement {
                Some(placement) => {
                    placements.push(placement);
                    frames.push(images_ref[1 + i].as_ref());
                    members.push(1 + i);
                    if let Some(reason) = record.rejection.as_deref() {
                        let message = format!(
                            "Frame {} of {} was drizzled on a {} shift (confidence {:.2}) after its star match was refused: {}",
                            i + 2,
                            total,
                            record.method,
                            record.confidence.unwrap_or(0.0),
                            reason
                        );
                        log::warn!("{}", message);
                        warnings.push(message);
                    }
                }
                None => {
                    let message = format!(
                        "Frame {} of {} was left out of the drizzle: it could not be aligned to frame 1 ({}, confidence {:.2}){}",
                        i + 2,
                        total,
                        record.method,
                        record.confidence.unwrap_or(0.0),
                        record.rejection.as_deref().map(|reason| format!(": {reason}")).unwrap_or_default()
                    );
                    log::warn!("{}", message);
                    warnings.push(message);
                }
            }
            alignment.push(record);
        }
    } else {
        for (i, target) in images_ref[1..].iter().enumerate() {
            placements.push(Placement::Shift(0.0, 0.0));
            frames.push(target.as_ref());
            alignment.push(FrameAlignment::unaligned());
            members.push(1 + i);
        }
    }

    if frames.len() < 2 {
        bail!(
            "Drizzle needs at least 2 aligned frames, but no frame could be aligned to the reference frame (frame 1); if the frames are already registered, drizzle them with alignment off. {}",
            warnings.join(" ")
        );
    }
    check_percentile_window(reference.view(), frames.len(), &params)?;

    let band_rows = drizzle_band_rows(out_rows, rayon::current_num_threads());
    on_stage(STAGE_DRIZZLE);

    let plan = planes_in_use(planes).then(|| plan_planes(planes, &members, total, None));
    if let Some(plan) = &plan {
        warnings.extend(plan.warnings.iter().cloned());
    }
    let sigmas: Vec<Option<Cow<Array2<f32>>>> = members
        .iter()
        .map(|&i| planes.get(i).and_then(|frame| frame.sigma.as_ref()).map(|sigma| cropped_plane(sigma, in_rows, in_cols)))
        .collect();
    let weight_planes: Vec<Option<Cow<Array2<f32>>>> = members
        .iter()
        .map(|&i| planes.get(i).and_then(|frame| frame.weight.as_ref()).map(|weight| cropped_plane(weight, in_rows, in_cols)))
        .collect();
    let placed = plan.as_ref().map(|plan| {
        let sigmas: Vec<Option<&[f32]>> =
            sigmas.iter().map(|sigma| sigma.as_ref().map(|sigma| sigma.as_slice().expect("contiguous"))).collect();
        let weights: Vec<Option<&[f32]>> =
            weight_planes.iter().map(|weight| weight.as_ref().map(|weight| weight.as_slice().expect("contiguous"))).collect();
        let weight_unit = match (weights[0], sigmas[0]) {
            _ if !plan.weighted => None,
            (Some(weight), _) => Some(typical_weight(weight, 1.0)),
            (None, sigma) => sigma.map(|sigma| typical_inverse_variance(sigma, 1.0)),
        };
        PlacedPlanes { sigmas, weights, weight_unit, propagate: plan.propagate }
    });

    let rejection = (config.rejection != RejectionMethod::None).then_some(&params);
    let Drizzled { image, keep_mask, error, weight } = drizzle_placed_with_planes(
        &frames, &placements, placed.as_ref(), scale, pixfrac, config.kernel, rejection, band_rows, cancelled,
    )?;
    let product_planes = match (plan, weight) {
        (Some(plan), Some(weight)) => {
            let weight_kind = match (plan.weighted, plan.relative) {
                (true, true) => WeightKind::OverlapRelative,
                (true, false) => WeightKind::OverlapInverseVariance,
                (false, _) => WeightKind::Overlap,
            };
            Some(plan.product(error, weight, weight_kind, excluded_pixels))
        }
        _ => None,
    };
    let rejected_pixels = keep_mask.as_ref().map_or(0, |mask| mask.rejected);
    if let Some(mask) = &keep_mask {
        match &mask.rescaling {
            Some(rescaling) => {
                for (&input, terms) in members.iter().zip(rescaling) {
                    alignment[input].rejection_terms = terms
                        .map(|(location, relative_scale)| comparison_terms(location, relative_scale, mask.reference_location));
                }
            }
            None => {
                let message = "Rejection normalization was skipped: fewer than 2 pixels are finite in every frame at once, so the frames share no common area to measure.".to_string();
                log::warn!("{}", message);
                warnings.push(message);
            }
        }
    }

    Ok(DrizzleResult {
        image,
        frame_count: frames.len(),
        output_scale: scale,
        input_dims: (in_rows, in_cols),
        output_dims: (out_rows, out_cols),
        offsets: placements.iter().map(Placement::whole_frame_offset).collect(),
        rejected_pixels,
        alignment,
        warnings,
        planes: product_planes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::astrometry::wcs::read_effective_cd;

    fn config(scale: f64) -> DrizzleConfig {
        DrizzleConfig {
            scale,
            pixfrac: 0.7,
            kernel: DrizzleKernel::Square,
            align: false,
            ..DrizzleConfig::default()
        }
    }

    #[test]
    fn uniform_frames_yield_weighted_mean_identity() {
        let frames = vec![
            Array2::from_elem((32, 32), 5.0f32),
            Array2::from_elem((32, 32), 5.0f32),
            Array2::from_elem((32, 32), 5.0f32),
        ];
        let result = drizzle_stack(&frames, &config(2.0)).unwrap();
        assert_eq!(result.rejected_pixels, 0);
        let covered: Vec<f32> = result.image.iter().copied().filter(|v| v.is_finite()).collect();
        assert!(covered.len() > result.image.len() / 2);
        for v in covered {
            assert!((v - 5.0).abs() < 1e-4, "pixel {} != 5.0", v);
        }
    }

    #[test]
    fn uncovered_output_pixels_are_nan_not_zero() {
        let frames = vec![
            Array2::from_elem((16, 16), 5.0f32),
            Array2::from_elem((16, 16), 5.0f32),
        ];
        let mut cfg = config(4.0);
        cfg.pixfrac = 0.1;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        let holes = result.image.iter().filter(|v| v.is_nan()).count();
        assert!(holes > 0);
        assert!(result.image.iter().all(|&v| v.is_nan() || (v - 5.0).abs() < 1e-4));
        assert!(!result.image.iter().any(|&v| v == 0.0));
    }

    fn blob_frame(cx: f32) -> Array2<f32> {
        Array2::from_shape_fn((300, 300), |(y, x)| {
            let dy = y as f32 - 150.0;
            let dx = x as f32 - cx;
            100.0 + 1000.0 * (-(dy * dy + dx * dx) / 18.0).exp()
        })
    }

    #[test]
    fn frame_with_an_out_of_range_shift_is_left_out_and_reported() {
        let reference = blob_frame(50.0);
        let frames = vec![reference.clone(), reference.clone(), blob_frame(250.0)];
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.frame_count, 2);
        assert_eq!(result.alignment.len(), 3);
        assert!(result.alignment[1].included, "{:?}", result.alignment[1]);
        assert!(!result.alignment[2].included, "{:?}", result.alignment[2]);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("Frame 3 of 3"), "{}", result.warnings[0]);
        assert!((result.image[[150, 250]] - 100.0).abs() < 1e-2, "ghost {}", result.image[[150, 250]]);

        let lonely = vec![reference, blob_frame(250.0)];
        let err = drizzle_stack(&lonely, &cfg).unwrap_err().to_string();
        assert!(err.contains("at least 2 aligned frames"), "{err}");
    }

    #[test]
    fn a_mirrored_frame_is_left_out_of_the_drizzle_with_the_reflection_named() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let frames = vec![
            a1_reference(A1_SIZE, A1_STARS),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0)),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Mirrored),
        ];
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.alignment_method = AlignmentMethod::Affine;
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.frame_count, 2, "{:?}", result.alignment);
        assert!(result.alignment[1].included, "{:?}", result.alignment[1]);
        assert!(!result.alignment[2].included, "{:?}", result.alignment[2]);
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(
            result.warnings[0].starts_with("Frame 3 of 3 was left out of the drizzle: it could not be aligned to frame 1 (identity, confidence 0.00): reflection (det="),
            "{}",
            result.warnings[0]
        );
    }

    #[test]
    fn a_frame_shifted_by_phase_correlation_after_its_star_match_was_refused_is_named_in_a_drizzle_warning() {
        use crate::core::alignment::triangles::{a1_jittered_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let frames = vec![
            a1_reference(A1_SIZE, A1_STARS),
            a1_jittered_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0), 1.2),
        ];
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.alignment_method = AlignmentMethod::Affine;
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        let record = &result.alignment[1];
        assert!(record.included && record.method == "phase_correlation", "{record:?}");
        let reason = record.rejection.clone().unwrap_or_default();
        assert!(reason.starts_with("rotation "), "{record:?}");
        assert_eq!(
            result.warnings,
            vec![format!(
                "Frame 2 of 2 was drizzled on a phase_correlation shift (confidence {:.2}) after its star match was refused: {reason}",
                record.confidence.unwrap_or_default()
            )]
        );
    }

    #[test]
    fn the_default_method_registers_a_rotated_frame_through_the_star_check_and_keeps_pc_for_a_plain_one() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let frames = vec![
            a1_reference(A1_SIZE, A1_STARS),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(0.0)),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0)),
        ];
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        assert_eq!(cfg.alignment_method, AlignmentMethod::PhaseCorrelation);
        let result = drizzle_stack(&frames, &cfg).unwrap();
        let identity = &result.alignment[1];
        assert!(identity.included && identity.method == "phase_correlation", "{identity:?}");
        let rotated = &result.alignment[2];
        assert!(rotated.included, "{rotated:?}");
        assert!(rotated.method == "affine" || rotated.method == "rigid", "{rotated:?}");
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }

    fn assert_default_method_registers_through_the_stars(view: crate::core::alignment::triangles::FrameView) {
        use crate::core::alignment::triangles::{a1_brightest_outer_star, a1_frame, a1_reference, A1_SIZE, A1_STARS};
        let reference = a1_reference(A1_SIZE, A1_STARS);
        let corner_star = a1_brightest_outer_star(A1_SIZE, A1_STARS);
        let frames = vec![reference.clone(), a1_frame(A1_SIZE, A1_STARS, view)];
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        assert_eq!(cfg.alignment_method, AlignmentMethod::PhaseCorrelation);
        let result = drizzle_stack(&frames, &cfg).unwrap();
        let rotated = &result.alignment[1];
        assert!(rotated.included, "{view:?}: {rotated:?}");
        assert!(rotated.method == "affine" || rotated.method == "rigid", "{view:?}: {rotated:?}");
        assert!(result.warnings.is_empty(), "{view:?}: {:?}", result.warnings);
        assert!(
            result.image[corner_star] >= reference[corner_star] * 0.75,
            "{view:?}: the outer star at {corner_star:?} was diluted: {} vs {}",
            result.image[corner_star],
            reference[corner_star]
        );
    }

    #[test]
    fn the_default_method_registers_a_fifth_of_a_degree_rotation_through_the_star_transform() {
        assert_default_method_registers_through_the_stars(crate::core::alignment::triangles::FrameView::Rotated(0.2));
    }

    #[test]
    fn the_default_method_registers_a_rotated_frame_with_a_small_dither_through_the_star_transform() {
        assert_default_method_registers_through_the_stars(crate::core::alignment::triangles::FrameView::Dithered {
            deg: 0.3,
            shift: (4.0, 0.0),
        });
    }

    #[test]
    fn a_confident_shift_survives_a_star_match_dominated_by_fixed_pattern_sources() {
        use crate::core::alignment::triangles::{fixed_pattern_pair, FIXED_PATTERN_SHIFT};
        let (reference, target) = fixed_pattern_pair(1024);
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        let result = drizzle_stack(&[reference, target], &cfg).unwrap();
        let record = &result.alignment[1];
        assert!(record.included && record.method == "phase_correlation", "{record:?}");
        let (dx, dy) = result.offsets[1];
        assert!((dx - FIXED_PATTERN_SHIFT.0).abs() < 0.3 && (dy - FIXED_PATTERN_SHIFT.1).abs() < 0.3, "{:?}", result.offsets);
        assert!(record.rejection.is_none(), "the moving stars confirm the shift once the fixed sources are dropped: {record:?}");
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }

    #[test]
    fn the_default_method_leaves_a_mirrored_frame_out_through_the_star_check() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let frames = vec![
            a1_reference(A1_SIZE, A1_STARS),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(0.0)),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Mirrored),
        ];
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.frame_count, 2, "{:?}", result.alignment);
        let mirrored = &result.alignment[2];
        assert!(!mirrored.included, "{mirrored:?}");
        assert!(mirrored.rejection.as_deref().unwrap_or_default().contains("reflection"), "{mirrored:?}");
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(result.warnings[0].contains("left out of the drizzle"), "{}", result.warnings[0]);
    }

    #[test]
    fn drizzle_percentile_clip_refuses_a_background_near_zero() {
        let frames: Vec<Array2<f32>> = (0..3)
            .map(|k| Array2::from_shape_fn((24, 24), |(y, x)| ((y * 7 + x * 13 + k * 5) % 11) as f32 - 5.0))
            .collect();
        let mut cfg = config(1.0);
        cfg.rejection = RejectionMethod::PercentileClip;
        let err = drizzle_stack(&frames, &cfg).unwrap_err().to_string();
        assert!(err.contains("Percentile clipping"), "{err}");
    }

    fn noisy_frames(scene: impl Fn(usize, usize) -> f32, count: usize, sigma: f32) -> Vec<Array2<f32>> {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let spread = sigma * 12f32.sqrt();
        (0..count)
            .map(|_| {
                Array2::from_shape_fn((32, 32), |(y, x)| {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let unit = ((state >> 40) as f32) / ((1u64 << 24) as f32);
                    scene(y, x) + (unit - 0.5) * spread
                })
            })
            .collect()
    }

    #[test]
    fn drizzle_percentile_clip_accepts_a_sky_gradient_and_small_stacks() {
        let mut cfg = config(1.0);
        cfg.rejection = RejectionMethod::PercentileClip;
        let gradient = noisy_frames(|_, x| 400.0 + 600.0 * x as f32 / 31.0, 3, 5.0);
        let result = drizzle_stack(&gradient, &cfg).unwrap();
        assert_eq!(result.frame_count, 3);

        let near_zero = noisy_frames(|_, _| 0.0, 2, 1.0);
        let result = drizzle_stack(&near_zero, &cfg).unwrap();
        assert_eq!(result.rejected_pixels, 0);
    }

    #[test]
    fn two_constant_frames_average_in_overlap() {
        let frames = vec![
            Array2::from_elem((24, 24), 2.0f32),
            Array2::from_elem((24, 24), 6.0f32),
        ];
        let result = drizzle_stack(&frames, &config(1.0)).unwrap();
        assert_eq!(result.rejected_pixels, 0);
        let center = result.image[[12, 12]];
        assert!((center - 4.0).abs() < 1e-4, "center {} != 4.0", center);
    }

    #[test]
    fn drizzle_rejects_a_cosmic_ray_present_in_one_of_five_frames() {
        let mut frames: Vec<Array2<f32>> =
            (0..5).map(|_| Array2::from_elem((16, 16), 1.0f32)).collect();
        frames[2][[8, 8]] = 10000.0;

        let result = drizzle_stack(&frames, &config(2.0)).unwrap();
        assert!(result.rejected_pixels >= 1, "rejected {}", result.rejected_pixels);
        for oy in 16..18 {
            for ox in 16..18 {
                let v = result.image[[oy, ox]];
                assert!((v - 1.0).abs() < 1e-3, "pixel ({}, {}) = {} != 1.0", oy, ox, v);
            }
        }

        let mut off = config(2.0);
        off.rejection = RejectionMethod::None;
        let leaked = drizzle_stack(&frames, &off).unwrap();
        assert_eq!(leaked.rejected_pixels, 0);
        assert!(leaked.image[[17, 17]] > 100.0, "ray missing without rejection: {}", leaked.image[[17, 17]]);
    }

    #[test]
    fn keep_mask_compares_frames_at_their_integer_shifted_positions() {
        let rows = 16;
        let cols = 16;
        let curve = |x: usize| 100.0 * (x * x) as f32;
        let reference = Array2::from_shape_fn((rows, cols), |(_, x)| curve(x));
        let mut shifted = Array2::from_shape_fn((rows, cols), |(_, x)| curve(x.saturating_sub(1)));
        shifted[[5, 6]] = 50000.0;
        let frames: Vec<Cow<Array2<f32>>> = vec![
            Cow::Borrowed(&reference),
            Cow::Owned(shifted),
            Cow::Borrowed(&reference),
            Cow::Borrowed(&reference),
            Cow::Borrowed(&reference),
        ];
        let offsets = vec![(0.0, 0.0), (1.0, 0.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)];
        let params = config(1.0).rejection_params();

        let mask = KeepMask::build(&frames, &offsets, rows, cols, &params, &never_cancelled);
        assert_eq!(mask.rejected, 1, "shift ignored: {} rejections", mask.rejected);
        assert!(!mask.keeps(1, 5, 6));
        assert!(mask.keeps(1, 5, 5));
        assert!(mask.keeps(0, 5, 5));
        assert!(mask.keeps(1, 0, 0));

        let unshifted = vec![(0.0, 0.0); 5];
        let naive = KeepMask::build(&frames, &unshifted, rows, cols, &params, &never_cancelled);
        assert!(naive.rejected > 100, "expected the curve to be rejected without the shift: {}", naive.rejected);
    }

    #[test]
    fn lanczos3_at_integer_scale_three_leaves_no_holes() {
        let frames = vec![
            Array2::from_elem((24, 24), 5.0f32),
            Array2::from_elem((24, 24), 5.0f32),
        ];
        let mut cfg = config(3.0);
        cfg.kernel = DrizzleKernel::Lanczos3;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.output_dims, (72, 72));
        for ((oy, ox), &v) in result.image.indexed_iter() {
            assert!((v - 5.0).abs() < 1e-3, "pixel ({}, {}) = {} != 5.0", oy, ox, v);
        }
    }

    #[test]
    fn mixed_frame_dims_are_cropped_to_smallest() {
        let frames = vec![
            Array2::from_elem((24, 24), 2.0f32),
            Array2::from_elem((25, 24), 6.0f32),
            Array2::from_elem((24, 25), 6.0f32),
        ];
        let mut cfg = config(1.0);
        cfg.pixfrac = 1.0;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.input_dims, (24, 24));
        assert_eq!(result.frame_count, 3);
        for &v in result.image.iter() {
            assert!((v - 14.0 / 3.0).abs() < 1e-4, "pixel {} != 14/3", v);
        }
    }

    fn distorted_header() -> HduHeader {
        let mut header = HduHeader::empty();
        for (key, value) in [
            ("CTYPE1", "RA---TAN-SIP"),
            ("CRPIX1", "7.3"),
            ("CRPIX2", "5.6"),
            ("CD1_1", "-2.0E-4"),
            ("CD1_2", "3.0E-5"),
            ("CD2_1", "4.0E-5"),
            ("CD2_2", "2.0E-4"),
            ("A_ORDER", "2"),
            ("A_2_0", "1.0E-4"),
            ("A_1_1", "-2.0E-5"),
            ("B_ORDER", "2"),
            ("B_0_2", "3.0E-5"),
            ("AP_ORDER", "2"),
            ("AP_1_0", "1.0E-6"),
            ("AP_2_0", "-1.0E-4"),
            ("A_DMAX", "0.5"),
            ("LTV1", "-10.0"),
            ("LTV2", "-20.0"),
        ] {
            header.set(key, value.to_string());
        }
        header
    }

    fn apply(header: &HduHeader, updates: Vec<(String, f64)>) -> HduHeader {
        let mut out = header.clone();
        for (key, value) in updates {
            out.set_f64(&key, value);
        }
        out
    }

    fn card(header: &HduHeader, key: &str) -> f64 {
        header.get_f64(key).unwrap_or(0.0)
    }

    fn intermediate(header: &HduHeader, px: f64, py: f64) -> (f64, f64) {
        let (u, v) = (px - card(header, "CRPIX1"), py - card(header, "CRPIX2"));
        let x = u + card(header, "A_2_0") * u * u + card(header, "A_1_1") * u * v;
        let y = v + card(header, "B_0_2") * v * v;
        (
            card(header, "CD1_1") * x + card(header, "CD1_2") * y,
            card(header, "CD2_1") * x + card(header, "CD2_2") * y,
        )
    }

    fn inverse_distortion(header: &HduHeader, u: f64) -> f64 {
        card(header, "AP_1_0") * u + card(header, "AP_2_0") * u * u
    }

    fn physical(header: &HduHeader, px: f64, py: f64) -> (f64, f64) {
        let ltm = |key: &str| header.get_f64(key).unwrap_or(1.0);
        ((px - card(header, "LTV1")) / ltm("LTM1_1"), (py - card(header, "LTV2")) / ltm("LTM2_2"))
    }

    #[test]
    fn drizzle_wcs_follows_the_pixel_the_drizzle_writes() {
        let (iy, ix) = (4usize, 6usize);
        let mut frame = Array2::from_elem((10, 12), 0.0f32);
        frame[[iy, ix]] = 900.0;
        let mut cfg = config(3.0);
        cfg.pixfrac = 1.0;
        cfg.rejection = RejectionMethod::None;
        let result = drizzle_stack(&[frame.clone(), frame], &cfg).unwrap();
        let (oy, ox) = (3 * iy + 1, 3 * ix + 1);
        for dy in 0..3 {
            for dx in 0..3 {
                assert_eq!(result.image[[oy - 1 + dy, ox - 1 + dx]], 900.0);
            }
        }
        assert_eq!(result.image[[oy - 2, ox]], 0.0);

        let source = distorted_header();
        let drizzled = apply(&source, drizzle_wcs_updates(&source, result.output_scale));
        let (in_px, in_py) = ((ix + 1) as f64, (iy + 1) as f64);
        let (out_px, out_py) = ((ox + 1) as f64, (oy + 1) as f64);
        let (a, b) = (intermediate(&source, in_px, in_py), intermediate(&drizzled, out_px, out_py));
        assert!((a.0 - b.0).abs() < 1e-12 && (a.1 - b.1).abs() < 1e-12, "{a:?} vs {b:?}");
        let (pa, pb) = (physical(&source, in_px, in_py), physical(&drizzled, out_px, out_py));
        assert!((pa.0 - pb.0).abs() < 1e-9 && (pa.1 - pb.1).abs() < 1e-9, "{pa:?} vs {pb:?}");

        let u_in = in_px - card(&source, "CRPIX1");
        let u_out = out_px - card(&drizzled, "CRPIX1");
        let expected = 3.0 * inverse_distortion(&source, u_in);
        assert!((inverse_distortion(&drizzled, u_out) - expected).abs() < 1e-9);
        assert_eq!(card(&drizzled, "A_DMAX"), 1.5);
        assert_eq!(drizzled.get("A_ORDER"), Some("2"));
        assert_eq!(drizzled.get("CTYPE1"), Some("RA---TAN-SIP"));
    }

    #[test]
    fn drizzle_wcs_scales_cdelt_when_there_is_no_cd_matrix() {
        let mut header = HduHeader::empty();
        for (key, value) in [("CRPIX1", "10.5"), ("CRPIX2", "20.5"), ("CDELT1", "-0.001"), ("PC1_2", "0.1")] {
            header.set(key, value.to_string());
        }
        let updates: std::collections::HashMap<String, f64> = drizzle_wcs_updates(&header, 2.0).into_iter().collect();
        assert_eq!(updates["CRPIX1"], 20.5);
        assert_eq!(updates["CRPIX2"], 40.5);
        assert_eq!(updates["CDELT1"], -0.0005);
        assert_eq!(updates["CDELT2"], 0.5);
        assert!(!updates.contains_key("PC1_2"));
        assert!(drizzle_wcs_updates(&HduHeader::empty(), 2.0).is_empty());
    }

    #[test]
    fn drizzle_wcs_scales_cdelt_next_to_pc_even_with_a_cd_matrix() {
        let mut header = HduHeader::empty();
        for (key, value) in [
            ("CRPIX1", "10.5"),
            ("CRPIX2", "20.5"),
            ("CD1_1", "-1.1111111111111E-05"),
            ("CD1_2", "0.0"),
            ("CD2_1", "0.0"),
            ("CD2_2", "1.1111111111111E-05"),
            ("CDELT1", "-2.0E-05"),
            ("CDELT2", "2.0E-05"),
            ("PC1_1", "0.8660254037844386"),
            ("PC1_2", "-0.5"),
            ("PC2_1", "0.5"),
            ("PC2_2", "0.8660254037844386"),
        ] {
            header.set(key, value.to_string());
        }
        let drizzled = apply(&header, drizzle_wcs_updates(&header, 2.0));
        let halved = read_effective_cd(&header).unwrap().map(|row| row.map(|v| v / 2.0));
        assert_eq!(read_effective_cd(&drizzled).unwrap(), halved);
        assert_eq!(card(&drizzled, "CD1_1"), -1.1111111111111E-05 / 2.0);
        assert_eq!(card(&drizzled, "CD2_2"), 1.1111111111111E-05 / 2.0);
    }

    #[test]
    fn sip_fit_residuals_scale_with_the_drizzle_grid() {
        let mut header = distorted_header();
        header.set("SIPMXERR", "0.01".to_string());
        header.set("SIPIVERR", "0.02".to_string());
        let updates: std::collections::HashMap<String, f64> = drizzle_wcs_updates(&header, 2.0).into_iter().collect();
        assert_eq!(updates.get("SIPMXERR").copied(), Some(0.02), "{updates:?}");
        assert_eq!(updates.get("SIPIVERR").copied(), Some(0.04), "{updates:?}");
        assert_eq!(updates.get("A_DMAX").copied(), Some(1.0));

        let plain: std::collections::HashMap<String, f64> = drizzle_wcs_updates(&distorted_header(), 2.0).into_iter().collect();
        assert!(!plain.contains_key("SIPMXERR") && !plain.contains_key("SIPIVERR"), "{plain:?}");
    }

    #[test]
    fn staged_drizzle_reports_align_stages_then_one_drizzle_stage() {
        let frames = vec![blob_frame(50.0), blob_frame(50.0), blob_frame(50.0), blob_frame(50.0)];
        let mut cfg = config(1.0);
        cfg.align = true;
        cfg.rejection = RejectionMethod::None;
        let stages = std::sync::Mutex::new(Vec::<String>::new());
        let record = |stage: &str| stages.lock().unwrap().push(stage.to_string());
        let result = drizzle_stack_staged(&frames, &cfg, &never_cancelled, &record).unwrap();
        assert_eq!(result.frame_count, 4);
        assert_eq!(*stages.lock().unwrap(), vec!["align", "align", "align", "drizzle"]);

        stages.lock().unwrap().clear();
        cfg.align = false;
        drizzle_stack_staged(&frames, &cfg, &never_cancelled, &record).unwrap();
        assert_eq!(*stages.lock().unwrap(), vec!["drizzle"]);
    }

    #[test]
    fn a_cancelled_drizzle_stops_with_a_cancellation_error() {
        let frames = vec![blob_frame(50.0), blob_frame(50.0), blob_frame(51.0)];
        let mut cfg = config(1.0);
        cfg.align = true;
        let err = drizzle_stack_cancellable(&frames, &cfg, &|| true).unwrap_err();
        assert!(crate::core::stacking::is_cancellation(&err), "{err:#}");

        let checks = std::sync::atomic::AtomicUsize::new(0);
        let late = || checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 2;
        let err = drizzle_stack_cancellable(&frames, &cfg, &late).unwrap_err();
        assert!(crate::core::stacking::is_cancellation(&err), "a cancel raised after registration was ignored");
    }

    #[test]
    fn band_rows_follow_thread_count_within_bounds() {
        assert_eq!(drizzle_band_rows(0, 8), 1);
        assert_eq!(drizzle_band_rows(48, 8), 48);
        assert_eq!(drizzle_band_rows(200, 1), 64);
        assert_eq!(drizzle_band_rows(200, 16), 64);
        assert_eq!(drizzle_band_rows(8000, 8), 250);
        assert_eq!(drizzle_band_rows(8000, 1), 2000);
    }

    #[test]
    fn multi_band_output_matches_input_gradient_exactly() {
        let rows = 100;
        let cols = 30;
        let gradient = Array2::from_shape_fn((rows, cols), |(y, x)| (y * cols + x) as f32);
        let frames = vec![gradient.clone(), gradient.clone()];
        let mut cfg = config(2.0);
        cfg.pixfrac = 1.0;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.output_dims, (200, 60));
        assert!(drizzle_band_rows(200, rayon::current_num_threads()) < 200);
        for ((oy, ox), &v) in result.image.indexed_iter() {
            let expected = gradient[[oy / 2, ox / 2]];
            assert!((v - expected).abs() < 1e-3, "pixel ({}, {}) = {} != {}", oy, ox, v, expected);
        }
    }

    struct SeededNoise(u64);

    impl SeededNoise {
        fn unit(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
        }

        fn gaussian(&mut self) -> f64 {
            let u1 = self.unit().max(1e-12);
            let u2 = self.unit();
            (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
        }
    }

    const DITHERED_SIZE: usize = 40;
    const DITHERED_FRAMES: usize = 10;

    fn dithered_star_frames(last_frame_extra_sky: f64) -> (Vec<Array2<f32>>, Vec<(f64, f64)>) {
        let mut rng = SeededNoise(0x9E37_79B9_7F4A_7C15);
        let star_sigma = 2.5 / 2.354_82;
        let peak = 40_000.0 / (std::f64::consts::TAU * star_sigma * star_sigma);
        let mut offsets = vec![(0.0, 0.0)];
        for _ in 1..DITHERED_FRAMES {
            offsets.push((rng.unit() * 4.0 - 2.0, rng.unit() * 4.0 - 2.0));
        }
        let frames = offsets
            .iter()
            .enumerate()
            .map(|(i, &(dx, dy))| {
                let extra = if i + 1 == DITHERED_FRAMES { last_frame_extra_sky } else { 0.0 };
                Array2::from_shape_fn((DITHERED_SIZE, DITHERED_SIZE), |(y, x)| {
                    let r2 = (x as f64 - 20.0 - dx).powi(2) + (y as f64 - 20.0 - dy).powi(2);
                    let model = 1000.0 + peak * (-r2 / (2.0 * star_sigma * star_sigma)).exp();
                    (model + model.sqrt() * rng.gaussian() + extra) as f32
                })
            })
            .collect();
        (frames, offsets)
    }

    fn pixels_rejected_in_the_last_frame(last_frame_extra_sky: f64) -> usize {
        let (frames, offsets) = dithered_star_frames(last_frame_extra_sky);
        let borrowed: Vec<Cow<Array2<f32>>> = frames.iter().map(Cow::Borrowed).collect();
        let params = config(1.0).rejection_params();
        let mask = KeepMask::build(&borrowed, &offsets, DITHERED_SIZE, DITHERED_SIZE, &params, &never_cancelled);
        (0..DITHERED_SIZE)
            .flat_map(|y| (0..DITHERED_SIZE).map(move |x| (y, x)))
            .filter(|&(y, x)| !mask.keeps(DITHERED_FRAMES - 1, y, x))
            .count()
    }

    #[test]
    fn keep_mask_is_invariant_to_a_per_frame_sky_offset() {
        let common_sky = pixels_rejected_in_the_last_frame(0.0);
        let brighter_sky = pixels_rejected_in_the_last_frame(300.0);
        let half_a_percent = DITHERED_SIZE * DITHERED_SIZE / 200;
        assert!(
            common_sky.abs_diff(brighter_sky) < half_a_percent,
            "frame 10 lost {common_sky} pixels at the common sky and {brighter_sky} pixels with 300 ADU more sky"
        );
    }

    #[test]
    fn lanczos3_with_a_pixfrac_below_one_says_that_pixfrac_is_not_used() {
        let frames = vec![Array2::from_elem((24, 24), 5.0f32), Array2::from_elem((24, 24), 5.0f32)];
        let mut cfg = config(2.0);
        cfg.kernel = DrizzleKernel::Lanczos3;
        cfg.pixfrac = 0.5;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(result.warnings[0].contains("lanczos3") && result.warnings[0].contains("pixfrac 0.5"), "{}", result.warnings[0]);

        cfg.pixfrac = 1.0;
        assert!(drizzle_stack(&frames, &cfg).unwrap().warnings.is_empty());
        cfg.kernel = DrizzleKernel::Square;
        cfg.pixfrac = 0.5;
        assert!(drizzle_stack(&frames, &cfg).unwrap().warnings.is_empty());
    }

    #[test]
    fn drizzle_reports_how_a_frame_with_more_sky_was_compared_and_where_each_frame_was_placed() {
        let (frames, _) = dithered_star_frames(300.0);
        let mut cfg = config(1.0);
        cfg.pixfrac = 1.0;
        let result = drizzle_stack(&frames, &cfg).unwrap();
        assert_eq!(result.alignment[0].rejection_terms, None);
        let (offset, scale) = result.alignment[DITHERED_FRAMES - 1].rejection_terms.expect("frame 10 was compared after a rescale");
        assert!((1300.0 * scale + offset - 1000.0).abs() < 15.0, "1300 ADU of sky maps to {}", 1300.0 * scale + offset);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert!(result.alignment.iter().all(|frame| frame.transform.is_none()), "{:?}", result.alignment);

        let aligned = vec![blob_frame(50.0), blob_frame(50.0)];
        cfg.align = true;
        let result = drizzle_stack(&aligned, &cfg).unwrap();
        let [a, b, tx, c, d, ty] = result.alignment[1].transform.expect("a registered frame records its placement");
        assert_eq!((a, b, c, d), (1.0, 0.0, 0.0, 1.0));
        assert_eq!((tx, ty), result.offsets[1]);

        let blank = vec![Array2::from_elem((8, 8), f32::NAN), Array2::from_elem((8, 8), 1.0f32), Array2::from_elem((8, 8), 1.0f32)];
        cfg.align = false;
        let result = drizzle_stack(&blank, &cfg).unwrap();
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(result.warnings[0].starts_with("Rejection normalization was skipped"), "{}", result.warnings[0]);
    }

    const DRIZZLE_ORACLE: &str = "scripts/oracle/drizzle_affine_oracle.py";
    const DRIZZLE_ORACLE_TOOL: &str = "numpy 2.5.4, reproject 0.21.0";
    const FIT_RADIUS: i64 = 8;
    const FIT_FLOOR: f64 = 0.2;
    const HALF_PIXEL_DITHERS: [(f64, f64); 4] = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.5), (0.5, 0.5)];

    fn drizzle_oracle() -> serde_json::Value {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stacking/drizzle_affine_golden.json");
        let document: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
        assert_eq!(document["generator"], DRIZZLE_ORACLE);
        assert!(document["tool"].as_str().unwrap().starts_with(DRIZZLE_ORACLE_TOOL), "{}", document["tool"]);
        document
    }

    fn numbers(value: &serde_json::Value) -> Vec<f64> {
        value.as_array().unwrap().iter().map(|number| number.as_f64().unwrap()).collect()
    }

    fn oracle_transforms(case: &serde_json::Value) -> Vec<affine::AffineTransform> {
        case["transforms"]
            .as_array()
            .unwrap()
            .iter()
            .map(|terms| {
                let t = numbers(terms);
                affine::AffineTransform { a: t[0], b: t[1], tx: t[2], c: t[3], d: t[4], ty: t[5] }
            })
            .collect()
    }

    fn fwhm_per_sigma() -> f64 {
        2.0 * (2.0 * std::f64::consts::LN_2).sqrt()
    }

    fn centre_sampled_stars(size: usize, stars: &[(f64, f64, f64)], to_frame: &affine::AffineTransform, fwhm: f64) -> Array2<f32> {
        let sigma = fwhm / fwhm_per_sigma();
        let mut frame = Array2::<f64>::zeros((size, size));
        for &(x, y, flux) in stars {
            let (fx, fy) = to_frame.map(x, y);
            let amplitude = flux / (2.0 * std::f64::consts::PI * sigma * sigma);
            for ((py, px), value) in frame.indexed_iter_mut() {
                let r2 = (px as f64 - fx).powi(2) + (py as f64 - fy).powi(2);
                *value += amplitude * (-r2 / (2.0 * sigma * sigma)).exp();
            }
        }
        frame.mapv(|value| value as f32)
    }

    fn placed(frames: &[Array2<f32>], placements: &[Placement], scale: f64, pixfrac: f64, kernel: DrizzleKernel, band_rows: usize) -> Array2<f32> {
        let borrowed: Vec<&Array2<f32>> = frames.iter().collect();
        drizzle_placed(&borrowed, placements, scale, pixfrac, kernel, None, band_rows, &never_cancelled).unwrap().0
    }

    fn largest_difference(a: &Array2<f32>, b: &Array2<f32>) -> f32 {
        assert_eq!(a.dim(), b.dim());
        a.iter()
            .zip(b.iter())
            .map(|(&p, &q)| if p.is_nan() && q.is_nan() { 0.0 } else { (p - q).abs() })
            .fold(0.0, |worst, gap| if gap > worst || gap.is_nan() { gap } else { worst })
    }

    fn turn_about_centre(size: usize, degrees: f64, shift: (f64, f64)) -> affine::AffineTransform {
        let centre = (size as f64 - 1.0) * 0.5;
        let (sin, cos) = degrees.to_radians().sin_cos();
        affine::AffineTransform {
            a: cos,
            b: -sin,
            tx: centre - cos * centre + sin * centre + shift.0,
            c: sin,
            d: cos,
            ty: centre - sin * centre - cos * centre + shift.1,
        }
    }

    fn half_turn_about_centre(size: usize, shift: (f64, f64)) -> affine::AffineTransform {
        let centre = (size as f64 - 1.0) * 0.5;
        affine::AffineTransform { a: -1.0, b: 0.0, tx: 2.0 * centre + shift.0, c: 0.0, d: -1.0, ty: 2.0 * centre + shift.1 }
    }

    struct OracleRun {
        name: String,
        case: serde_json::Value,
        stars: Vec<(f64, f64, f64)>,
        frames: Vec<Array2<f32>>,
        placements: Vec<Placement>,
        scale: f64,
        pixfrac: f64,
        kernel: DrizzleKernel,
        out: usize,
    }

    impl OracleRun {
        fn of(name: &str) -> Self {
            let document = drizzle_oracle();
            let case = document["cases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|case| case["name"] == name)
                .unwrap_or_else(|| panic!("{DRIZZLE_ORACLE} has no case {name}"))
                .clone();
            let size = case["size"].as_u64().unwrap() as usize;
            let scale = case["scale"].as_f64().unwrap();
            let stars: Vec<(f64, f64, f64)> = case["stars"]
                .as_array()
                .unwrap()
                .iter()
                .map(|star| {
                    let s = numbers(star);
                    (s[0], s[1], s[2])
                })
                .collect();
            let transforms = oracle_transforms(&case);
            let star_fwhm = case["star_fwhm"].as_f64().unwrap();
            Self {
                name: name.to_string(),
                frames: transforms.iter().map(|to_frame| centre_sampled_stars(size, &stars, to_frame, star_fwhm)).collect(),
                placements: transforms.iter().map(|&to_frame| Placement::of(to_frame).expect("an invertible transform")).collect(),
                stars,
                scale,
                pixfrac: case["pixfrac"].as_f64().unwrap(),
                kernel: DrizzleKernel::from_name(case["kernel"].as_str().unwrap()).unwrap(),
                out: (size as f64 * scale).ceil() as usize,
                case,
            }
        }

        fn drizzle(&self, pixfrac: f64, band_rows: usize) -> Array2<f32> {
            placed(&self.frames, &self.placements, self.scale, pixfrac, self.kernel, band_rows)
        }

        fn assert_every_pixel_matches(&self) -> Array2<f32> {
            let expected = self.case["expected"].as_array().unwrap();
            assert_eq!(expected.len(), self.out * self.out);
            let ignored = ["largest_change_from_ignoring_overlaps_below_1e-4", "largest_change_from_ignoring_weights_below_1e-4"]
                .iter()
                .find_map(|key| self.case[*key].as_f64())
                .unwrap();
            let tolerance = 4.0 * ignored + 1e-5 * self.case["peak"].as_f64().unwrap();
            for band_rows in [16, 5, self.out] {
                let image = self.drizzle(self.pixfrac, band_rows);
                assert_eq!(image.dim(), (self.out, self.out));
                for ((oy, ox), &got) in image.indexed_iter() {
                    match expected[oy * self.out + ox].as_f64() {
                        Some(want) => assert!(
                            (got as f64 - want).abs() <= tolerance,
                            "{}, bands of {band_rows} rows: pixel ({oy}, {ox}) is {got}, {DRIZZLE_ORACLE} gives {want} (tolerance {tolerance})",
                            self.name
                        ),
                        None => assert!(got.is_nan(), "{}: pixel ({oy}, {ox}) is {got} where no input pixel reaches", self.name),
                    }
                }
            }
            self.drizzle(self.pixfrac, self.out)
        }
    }

    fn output_position(x: f64, y: f64, scale: f64) -> (f64, f64) {
        ((x + 0.5) * scale - 0.5, (y + 0.5) * scale - 0.5)
    }

    fn star_window(image: &Array2<f32>, x: f64, y: f64) -> Vec<(f64, f64, f64)> {
        let (rows, cols) = image.dim();
        let (cx, cy) = (x.round() as i64, y.round() as i64);
        let mut window = Vec::new();
        for py in (cy - FIT_RADIUS).max(0)..(cy + FIT_RADIUS + 1).min(rows as i64) {
            for px in (cx - FIT_RADIUS).max(0)..(cx + FIT_RADIUS + 1).min(cols as i64) {
                let value = image[[py as usize, px as usize]] as f64;
                if value.is_finite() {
                    window.push(((px - cx) as f64, (py - cy) as f64, value));
                }
            }
        }
        window
    }

    fn solve_four(mut rows: [[f64; 5]; 4]) -> [f64; 4] {
        for col in 0..4 {
            let pivot = (col..4).max_by(|&p, &q| rows[p][col].abs().total_cmp(&rows[q][col].abs())).unwrap();
            rows.swap(col, pivot);
            for row in 0..4 {
                if row != col {
                    let factor = rows[row][col] / rows[col][col];
                    for k in col..5 {
                        rows[row][k] -= factor * rows[col][k];
                    }
                }
            }
        }
        [rows[0][4] / rows[0][0], rows[1][4] / rows[1][1], rows[2][4] / rows[2][2], rows[3][4] / rows[3][3]]
    }

    struct FittedStar {
        fwhm: f64,
        flux: f64,
    }

    fn fitted_star(image: &Array2<f32>, x: f64, y: f64) -> FittedStar {
        let window = star_window(image, x, y);
        let peak = window.iter().map(|&(_, _, value)| value).fold(f64::NEG_INFINITY, f64::max);
        let mut normal = [[0.0f64; 5]; 4];
        for &(dx, dy, value) in window.iter().filter(|&&(_, _, value)| value > FIT_FLOOR * peak) {
            let basis = [1.0, dx, dy, dx * dx + dy * dy];
            let weight = value * value;
            for (row, &left) in normal.iter_mut().zip(&basis) {
                for (cell, &right) in row.iter_mut().zip(&basis) {
                    *cell += weight * left * right;
                }
                row[4] += weight * left * value.ln();
            }
        }
        let curvature = solve_four(normal)[3];
        FittedStar {
            fwhm: (-1.0 / (2.0 * curvature)).sqrt() * fwhm_per_sigma(),
            flux: window.iter().map(|&(_, _, value)| value).sum(),
        }
    }

    fn star_moments(image: &Array2<f32>, x: f64, y: f64) -> (f64, f64, f64) {
        let window = star_window(image, x, y);
        let flux: f64 = window.iter().map(|&(_, _, value)| value).sum();
        let mean_x = window.iter().map(|&(dx, _, value)| dx * value).sum::<f64>() / flux;
        let mean_y = window.iter().map(|&(_, dy, value)| dy * value).sum::<f64>() / flux;
        let spread = window
            .iter()
            .map(|&(dx, dy, value)| ((dx - mean_x).powi(2) + (dy - mean_y).powi(2)) * value)
            .sum::<f64>()
            / flux;
        (x.round() + mean_x, y.round() + mean_y, spread * 0.5)
    }

    fn mean_fitted_fwhm(image: &Array2<f32>, stars: &[(f64, f64, f64)], scale: f64) -> f64 {
        stars
            .iter()
            .map(|&(x, y, _)| {
                let (ox, oy) = output_position(x, y, scale);
                fitted_star(image, ox, oy).fwhm
            })
            .sum::<f64>()
            / stars.len() as f64
    }

    #[test]
    fn drizzle_of_dithered_frames_with_small_rotations_matches_the_oracle() {
        OracleRun::of("dithers_with_small_rotations").assert_every_pixel_matches();
    }

    #[test]
    fn drizzle_of_a_half_turned_frame_matches_the_oracle() {
        OracleRun::of("half_turn_pair").assert_every_pixel_matches();
    }

    #[test]
    fn drizzle_with_pixfrac_one_matches_the_oracle_that_agrees_with_reproject_exact() {
        let run = OracleRun::of("pixfrac_one_wide_rotations");
        assert_eq!(run.pixfrac, 1.0);
        assert!(run.case["reproject_exact_largest_value_gap_over_peak"].as_f64().unwrap() < 1e-6);
        run.assert_every_pixel_matches();
    }

    #[test]
    fn lanczos3_drizzle_of_transformed_frames_matches_the_oracle_and_ignores_pixfrac() {
        let run = OracleRun::of("lanczos3_ignores_pixfrac");
        assert_eq!((run.kernel, run.pixfrac), (DrizzleKernel::Lanczos3, 0.5));
        let image = run.assert_every_pixel_matches();
        assert_eq!(largest_difference(&image, &run.drizzle(1.0, run.out)), 0.0);
    }

    #[test]
    fn transformed_drizzle_keeps_the_flux_and_the_fitted_width_of_every_star() {
        for name in ["dithers_with_small_rotations", "half_turn_pair"] {
            let run = OracleRun::of(name);
            let image = run.drizzle(run.pixfrac, run.out);
            let widths = numbers(&run.case["fitted_fwhm_output_px"]);
            assert_eq!(widths.len(), run.stars.len());
            for (&(x, y, flux), want) in run.stars.iter().zip(widths) {
                let (ox, oy) = output_position(x, y, run.scale);
                let star = fitted_star(&image, ox, oy);
                assert!(
                    (star.fwhm / want - 1.0).abs() < 0.005,
                    "{name}: the star at ({x}, {y}) has a fitted FWHM of {} output px, {DRIZZLE_ORACLE} gives {want}",
                    star.fwhm
                );
                let kept = star.flux / (run.scale * run.scale);
                assert!((kept / flux - 1.0).abs() < 1e-3, "{name}: the star of flux {flux} at ({x}, {y}) came out with {kept}");
            }
        }
    }

    #[test]
    fn a_half_turned_frame_half_a_pixel_away_keeps_each_centroid_and_adds_a_quarter_pixel_of_variance() {
        let run = OracleRun::of("half_turn_pair");
        let image = run.drizzle(run.pixfrac, run.out);
        let by_hand = (run.scale * 1.5 / fwhm_per_sigma()).powi(2) + 0.25;
        assert!((run.case["analytic_variance_output_px2"].as_f64().unwrap() - by_hand).abs() < 1e-12);
        for &(x, y, _) in &run.stars {
            let (ox, oy) = output_position(x, y, run.scale);
            let (mean_x, mean_y, variance) = star_moments(&image, ox, oy);
            assert!(
                (mean_x - ox).abs() < 0.01 && (mean_y - oy).abs() < 0.01,
                "the star expected at ({ox}, {oy}) has its centroid at ({mean_x}, {mean_y})"
            );
            assert!((variance / by_hand - 1.0).abs() < 0.005, "the star at ({ox}, {oy}) has variance {variance}, by hand {by_hand}");
        }
    }

    #[test]
    fn transformed_drizzle_of_white_noise_has_the_noise_the_drop_weights_predict() {
        let document = drizzle_oracle();
        let cases = document["noise"].as_array().unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0]["predicted_sigma_for_unit_noise"], 0.5);
        let mut rng = SeededNoise(0xD1CE_5EED_0BAD_F00D);
        for case in cases {
            let size = case["size"].as_u64().unwrap() as usize;
            let scale = case["scale"].as_f64().unwrap();
            let margin = case["margin_output_px"].as_u64().unwrap() as usize;
            let placements: Vec<Placement> = oracle_transforms(case)
                .into_iter()
                .map(|to_frame| Placement::of(to_frame).expect("an invertible transform"))
                .collect();
            let frames: Vec<Array2<f32>> = placements
                .iter()
                .map(|_| Array2::from_shape_fn((size, size), |_| rng.gaussian() as f32))
                .collect();
            let out = (size as f64 * scale).ceil() as usize;
            let image = placed(&frames, &placements, scale, case["pixfrac"].as_f64().unwrap(), DrizzleKernel::Square, out);
            let interior = image.slice(ndarray::s![margin..out - margin, margin..out - margin]);
            let sigma = (interior.iter().map(|&value| (value as f64).powi(2)).sum::<f64>() / interior.len() as f64).sqrt();
            let predicted = case["predicted_sigma_for_unit_noise"].as_f64().unwrap();
            assert!(
                (sigma / predicted - 1.0).abs() < 0.04,
                "{}: unit noise drizzles to sigma {sigma}, the drop weights of {DRIZZLE_ORACLE} predict {predicted}",
                case["name"]
            );
        }
    }

    fn scattered_stars(count: usize, size: usize) -> Vec<(f64, f64, f64)> {
        let mut rng = SeededNoise(0x5EED_0F57_A125_0001);
        let margin = 10.0;
        let span = size as f64 - 1.0 - 2.0 * margin;
        let mut stars: Vec<(f64, f64, f64)> = Vec::with_capacity(count);
        for _ in 0..count * 2000 {
            if stars.len() == count {
                break;
            }
            let (x, y) = (margin + rng.unit() * span, margin + rng.unit() * span);
            let flux = 4000.0 + rng.unit() * 6000.0;
            if stars.iter().all(|&(sx, sy, _)| (sx - x).abs().max((sy - y).abs()) >= 9.0) {
                stars.push((x, y, flux));
            }
        }
        assert_eq!(stars.len(), count);
        stars
    }

    fn star_view(stars: &[(f64, f64, f64)], size: usize, to_frame: &affine::AffineTransform) -> Array2<f32> {
        use crate::core::synth::psf::{render_stars, GaussianPsf};
        use crate::core::synth::star_field::Star;
        let seen: Vec<Star> = stars
            .iter()
            .map(|&(x, y, flux)| {
                let (fx, fy) = to_frame.map(x, y);
                Star { x: fx, y: fy, z: 0.0, flux, temperature: 5800.0 }
            })
            .collect();
        render_stars(&seen, &GaussianPsf::from_fwhm(1.5), size as u32, size as u32)
    }

    fn registered_by_stars(record: &FrameAlignment) -> bool {
        record.included && (record.method == "affine" || record.method == "rigid")
    }

    #[test]
    fn affine_drizzle_keeps_the_dither_resolution() {
        let stars = scattered_stars(30, 96);
        let frames: Vec<Array2<f32>> = HALF_PIXEL_DITHERS
            .iter()
            .map(|&(dx, dy)| star_view(&stars, 96, &affine::AffineTransform::translation(dx, dy)))
            .collect();
        let mut cfg = config(2.0);
        cfg.pixfrac = 0.5;
        cfg.align = true;
        cfg.rejection = RejectionMethod::None;
        let by_shift = drizzle_stack(&frames, &cfg).unwrap();
        cfg.alignment_method = AlignmentMethod::Affine;
        let by_stars = drizzle_stack(&frames, &cfg).unwrap();
        assert!(by_stars.alignment[1..].iter().all(registered_by_stars), "{:?}", by_stars.alignment);

        let known: Vec<Placement> = HALF_PIXEL_DITHERS.iter().map(|&(dx, dy)| Placement::Shift(dx, dy)).collect();
        let on_known_dithers = placed(&frames, &known, 2.0, 0.5, DrizzleKernel::Square, 192);
        let star_fwhm = mean_fitted_fwhm(&by_stars.image, &stars, 2.0);
        let shift_fwhm = mean_fitted_fwhm(&by_shift.image, &stars, 2.0);
        let known_fwhm = mean_fitted_fwhm(&on_known_dithers, &stars, 2.0);
        assert!(
            star_fwhm <= shift_fwhm * 1.02 && (star_fwhm / known_fwhm - 1.0).abs() <= 0.02,
            "mean fitted FWHM in output px: {star_fwhm} registered by stars, {shift_fwhm} registered by {:?}, {known_fwhm} placed on the known dithers",
            by_shift.alignment.iter().map(|record| record.method.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_frame_rotated_by_180_degrees_keeps_the_resolution_of_the_unrotated_pair() {
        let stars = scattered_stars(30, 96);
        let reference = star_view(&stars, 96, &affine::AffineTransform::identity());
        let dithered = star_view(&stars, 96, &affine::AffineTransform::translation(0.5, 0.5));
        let turned = star_view(&stars, 96, &half_turn_about_centre(96, (0.5, 0.5)));
        let mut cfg = config(2.0);
        cfg.pixfrac = 0.5;
        cfg.align = true;
        cfg.rejection = RejectionMethod::None;
        assert_eq!(cfg.alignment_method, AlignmentMethod::PhaseCorrelation);
        let unrotated = drizzle_stack(&[reference.clone(), dithered.clone()], &cfg).unwrap();
        let rotated = drizzle_stack(&[reference.clone(), turned], &cfg).unwrap();
        assert!(registered_by_stars(&rotated.alignment[1]), "{:?}", rotated.alignment[1]);

        let known = [Placement::Shift(0.0, 0.0), Placement::Shift(0.5, 0.5)];
        let on_known_dither = placed(&[reference, dithered], &known, 2.0, 0.5, DrizzleKernel::Square, 192);
        let rotated_fwhm = mean_fitted_fwhm(&rotated.image, &stars, 2.0);
        let unrotated_fwhm = mean_fitted_fwhm(&unrotated.image, &stars, 2.0);
        let known_fwhm = mean_fitted_fwhm(&on_known_dither, &stars, 2.0);
        assert!(
            rotated_fwhm <= unrotated_fwhm * 1.02 && (rotated_fwhm / known_fwhm - 1.0).abs() <= 0.02,
            "mean fitted FWHM in output px: {rotated_fwhm} with the second frame rotated by 180 degrees, {unrotated_fwhm} unrotated (registered by {}), {known_fwhm} placed on the known dither",
            unrotated.alignment[1].method
        );
    }

    #[test]
    fn a_frame_the_star_method_registers_by_phase_correlation_is_drizzled_on_its_shift() {
        let frames = vec![blob_frame(50.0), blob_frame(50.5)];
        let mut cfg = config(2.0);
        cfg.align = true;
        cfg.rejection = RejectionMethod::None;
        let by_shift = drizzle_stack(&frames, &cfg).unwrap();
        cfg.alignment_method = AlignmentMethod::Affine;
        let by_stars = drizzle_stack(&frames, &cfg).unwrap();
        let record = &by_stars.alignment[1];
        assert!(record.included && record.method == "phase_correlation", "{record:?}");
        assert_eq!(by_shift.alignment[1].method, "phase_correlation");
        let [a, b, tx, c, d, ty] = record.transform.expect("a registered frame records its placement");
        assert_eq!((a, b, c, d), (1.0, 0.0, 0.0, 1.0));
        let gap = largest_difference(&by_stars.image, &by_shift.image);
        assert!(gap == 0.0, "the shift ({tx}, {ty}) found by both methods gave images that differ by up to {gap}");
        assert_eq!(by_stars.offsets[1], (tx, ty));
    }

    #[test]
    fn a_registered_translation_is_placed_as_a_shift_and_a_flat_transform_is_refused() {
        let translation = Placement::of(affine::AffineTransform::translation(3.5, -2.0));
        assert!(matches!(translation, Some(Placement::Shift(dx, dy)) if dx == 3.5 && dy == -2.0), "{translation:?}");
        let flat = affine::AffineTransform { a: 1.0, b: 2.0, tx: 0.0, c: 2.0, d: 4.0, ty: 0.0 };
        assert!(Placement::of(flat).is_none());
        let half_turn = half_turn_about_centre(96, (0.5, 0.5));
        match Placement::of(half_turn) {
            Some(Placement::Transformed { to_frame, to_reference }) => {
                assert_eq!(to_frame.terms(), half_turn.terms());
                assert_eq!(to_reference.terms(), half_turn.terms());
            }
            other => panic!("a half turn was placed as {other:?}"),
        }
    }

    #[test]
    fn a_translation_placed_as_a_transform_drizzles_like_the_same_shift() {
        let stars = [(9.3, 11.6, 5000.0), (20.7, 18.2, 8000.0)];
        let (dx, dy) = (0.3, -1.7);
        let frames = vec![
            centre_sampled_stars(32, &stars, &affine::AffineTransform::identity(), 2.0),
            centre_sampled_stars(32, &stars, &affine::AffineTransform::translation(dx, dy), 2.0),
        ];
        let as_transform = Placement::Transformed {
            to_frame: affine::AffineTransform::translation(dx, dy),
            to_reference: affine::AffineTransform::translation(-dx, -dy),
        };
        for (kernel, pixfrac) in [
            (DrizzleKernel::Square, 0.7),
            (DrizzleKernel::Square, 1.0),
            (DrizzleKernel::Gaussian, 0.7),
            (DrizzleKernel::Lanczos3, 1.0),
        ] {
            let shifted = placed(&frames, &[Placement::Shift(0.0, 0.0), Placement::Shift(dx, dy)], 2.0, pixfrac, kernel, 64);
            let transformed = placed(&frames, &[Placement::Shift(0.0, 0.0), as_transform], 2.0, pixfrac, kernel, 64);
            let gap = largest_difference(&shifted, &transformed);
            assert!(gap <= 1e-3, "{kernel:?} at pixfrac {pixfrac}: the transform and the shift differ by up to {gap}");
        }
    }

    #[test]
    fn a_frame_identical_to_the_reference_drizzles_the_same_under_an_identity_transform() {
        let stars = [(9.3, 11.6, 5000.0), (20.7, 18.2, 8000.0)];
        let frame = centre_sampled_stars(32, &stars, &affine::AffineTransform::identity(), 2.0);
        let frames = vec![frame.clone(), frame];
        let unit = Placement::Transformed {
            to_frame: affine::AffineTransform::identity(),
            to_reference: affine::AffineTransform::identity(),
        };
        for (kernel, pixfrac) in [
            (DrizzleKernel::Square, 0.7),
            (DrizzleKernel::Square, 1.0),
            (DrizzleKernel::Gaussian, 0.7),
            (DrizzleKernel::Lanczos3, 0.5),
        ] {
            let unplaced = placed(&frames, &[Placement::Shift(0.0, 0.0), Placement::Shift(0.0, 0.0)], 2.0, pixfrac, kernel, 64);
            let transformed = placed(&frames, &[Placement::Shift(0.0, 0.0), unit], 2.0, pixfrac, kernel, 64);
            let gap = largest_difference(&unplaced, &transformed);
            assert!(gap <= 1e-3, "{kernel:?} at pixfrac {pixfrac}: the identity transform moved the image by up to {gap}");
        }
    }

    #[test]
    fn uncovered_output_pixels_of_a_transformed_frame_are_nan_not_zero() {
        let frames = vec![Array2::from_elem((16, 16), 5.0f32), Array2::from_elem((16, 16), 5.0f32)];
        let turned = Placement::of(turn_about_centre(16, 20.0, (0.3, -0.2))).expect("a rotation");
        let image = placed(&frames, &[Placement::Shift(0.0, 0.0), turned], 4.0, 0.1, DrizzleKernel::Square, 64);
        let holes = image.iter().filter(|value| value.is_nan()).count();
        assert!(holes > 0 && holes < image.len());
        assert!(image.iter().all(|&value| value.is_nan() || (value - 5.0).abs() < 1e-4));
    }

    #[test]
    fn a_cosmic_ray_in_a_transformed_frame_is_rejected() {
        let mut frames: Vec<Array2<f32>> = (0..5).map(|_| Array2::from_elem((24, 24), 1.0f32)).collect();
        frames[2][[8, 10]] = 10000.0;
        let mut placements = vec![Placement::Shift(0.0, 0.0); 5];
        placements[2] = Placement::of(half_turn_about_centre(24, (0.5, 0.5))).expect("a half turn");
        let borrowed: Vec<&Array2<f32>> = frames.iter().collect();
        let params = config(2.0).rejection_params();

        let (image, mask) =
            drizzle_placed(&borrowed, &placements, 2.0, 0.7, DrizzleKernel::Square, Some(&params), 48, &never_cancelled).unwrap();
        assert!(mask.is_some_and(|mask| mask.rejected >= 1));
        for oy in 29..35 {
            for ox in 25..31 {
                assert!((image[[oy, ox]] - 1.0).abs() < 1e-3, "pixel ({oy}, {ox}) = {} != 1.0", image[[oy, ox]]);
            }
        }

        let (leaked, _) =
            drizzle_placed(&borrowed, &placements, 2.0, 0.7, DrizzleKernel::Square, None, 48, &never_cancelled).unwrap();
        assert!(leaked[[31, 27]] > 100.0, "ray missing without rejection: {}", leaked[[31, 27]]);
    }

    #[test]
    fn the_overlap_of_a_turned_drop_with_an_output_pixel_is_the_clipped_area() {
        let diamond = [(0.0, 1.0), (1.0, 0.0), (2.0, 1.0), (1.0, 2.0)];
        for (ox, oy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            assert!((drop_overlap(&diamond, ox, oy) - 0.5).abs() < 1e-12, "pixel ({ox}, {oy}): {}", drop_overlap(&diamond, ox, oy));
        }
        assert!(drop_overlap(&diamond, 2, 2).abs() < 1e-12);
        let clockwise = [(1.0, 2.0), (2.0, 1.0), (1.0, 0.0), (0.0, 1.0)];
        assert!((drop_overlap(&clockwise, 0, 0) - 0.5).abs() < 1e-12);
        let inside = [(3.25, 7.25), (3.75, 7.25), (3.75, 7.75), (3.25, 7.75)];
        assert!((drop_overlap(&inside, 3, 7) - 0.25).abs() < 1e-12);
        assert_eq!(drop_overlap(&inside, 4, 7), 0.0);
        let covering = [(-1.0, -1.0), (3.0, -1.0), (3.0, 3.0), (-1.0, 3.0)];
        assert!((drop_overlap(&covering, 1, 1) - 1.0).abs() < 1e-12);

        let (sin, cos) = 30f64.to_radians().sin_cos();
        let (ux, uy, vx, vy) = (0.7 * cos, 0.7 * sin, -0.7 * sin, 0.7 * cos);
        let (cx, cy) = (5.3, 4.6);
        let turned = [
            (cx - ux - vx, cy - uy - vy),
            (cx + ux - vx, cy + uy - vy),
            (cx + ux + vx, cy + uy + vy),
            (cx - ux + vx, cy - uy + vy),
        ];
        let total: f64 = (0..10).flat_map(|oy| (0..10).map(move |ox| drop_overlap(&turned, ox, oy))).sum();
        assert!((total - 1.96).abs() < 1e-12, "a drop of side 1.4 spreads an area of {total}");
    }
}
