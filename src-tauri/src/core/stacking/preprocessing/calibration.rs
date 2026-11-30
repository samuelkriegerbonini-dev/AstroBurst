use anyhow::{bail, Context, Result};
use ndarray::Array2;
use rayon::prelude::*;

use crate::core::stacking::cfa_guard::{refuse_cfa_frames, CfaStep};
use crate::core::stacking::combine::{
    reject_and_combine_with, stack_images_with_planes, validate_frame_weights, validate_minmax_counts,
    KernelScratch, Sample,
};
use crate::core::imaging::calibration_pipeline::CalibrationMasters;
use crate::core::stacking::companions::{issue_warnings, load_frame_planes, CompanionIssue};
use crate::core::stacking::consistency::{channel_prefix, file_label, format_sig4};
use crate::core::stacking::drizzle::drizzle_stack_with_planes;
use crate::core::stacking::planes::FramePlanes;
use crate::core::stacking::frame_cards::{exposure_seconds, read_frame_cards, read_merged_header, FrameCards};
use crate::core::stacking::masters::{
    assign_dark_groups, build_masters_from_frames, check_channel_lights, read_master_frames, MasterRequest,
};
use crate::core::stacking::memory::{drizzle_memory_check, effective_memory, stack_memory_check, MemoryInfo};
use crate::core::stacking::{never_cancelled, stop_if_cancelled, CancelCheck, StageCallback, STAGE_LOW_MEMORY};
use crate::infra::progress::ProgressHandle;
use crate::math::median::{f32_cmp, median_f32_mut};
use crate::types::constants::STAGE_LOAD_FRAME;
use crate::types::stacking::{
    CombineMethod, DrizzleConfig, DrizzleResult, RejectionMethod, RejectionParams, StackConfig, StackResult,
};
pub(crate) use crate::infra::fits::reader::load_fits_image;

const FLAT_MEDIAN_MAX_SAMPLES: usize = 131_072;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MasterConfig {
    pub rejection: RejectionMethod,
    pub combine: CombineMethod,
    pub sigma_low: f32,
    pub sigma_high: f32,
}

impl Default for MasterConfig {
    fn default() -> Self {
        Self {
            rejection: RejectionMethod::WinsorizedSigmaClip,
            combine: CombineMethod::Mean,
            sigma_low: 4.0,
            sigma_high: 3.0,
        }
    }
}

impl MasterConfig {
    pub fn rejection_params(&self) -> RejectionParams {
        RejectionParams {
            rejection: self.rejection,
            combine: self.combine,
            sigma_low: self.sigma_low,
            sigma_high: self.sigma_high,
            ..RejectionParams::default()
        }
    }
}

pub struct CalibrationConfig {
    pub master_bias: Option<Array2<f32>>,
    pub master_dark: Option<Array2<f32>>,
    pub master_flat: Option<Array2<f32>>,
    pub dark_exposure_ratio: f32,
}

pub fn subtract_bias(image: &Array2<f32>, master_bias: &Array2<f32>) -> Array2<f32> {
    image - master_bias
}

pub fn subtract_dark(
    image: &Array2<f32>,
    master_dark: &Array2<f32>,
    exposure_ratio: f32,
) -> Array2<f32> {
    image - &(master_dark * exposure_ratio)
}

fn ensure_master_dims(
    name: &str,
    master: Option<&Array2<f32>>,
    rows: usize,
    cols: usize,
    target: &str,
) -> Result<()> {
    if let Some(m) = master {
        if m.dim() != (rows, cols) {
            bail!(
                "master {} shape {:?} does not match {} {:?}",
                name,
                m.dim(),
                target,
                (rows, cols)
            );
        }
    }
    Ok(())
}

pub fn calibrate_image(raw: &Array2<f32>, config: &CalibrationConfig) -> Result<Array2<f32>> {
    let (rows, cols) = raw.dim();
    ensure_master_dims("bias", config.master_bias.as_ref(), rows, cols, "science frame")?;
    ensure_master_dims("dark", config.master_dark.as_ref(), rows, cols, "science frame")?;
    ensure_master_dims("flat", config.master_flat.as_ref(), rows, cols, "science frame")?;
    let npix = rows * cols;
    let src = raw.as_slice().expect("contiguous");

    let bias_slice = config.master_bias.as_ref().and_then(|b| b.as_slice());
    let dark_slice = config.master_dark.as_ref().and_then(|d| d.as_slice());
    let flat_slice = config.master_flat.as_ref().and_then(|f| f.as_slice());
    let dark_ratio = config.dark_exposure_ratio;

    let result: Vec<f32> = (0..npix)
        .into_par_iter()
        .map(|i| {
            let mut v = src[i];

            if let Some(bias) = bias_slice {
                v -= bias[i];
            }

            if let Some(dark) = dark_slice {
                v -= dark[i] * dark_ratio;
            }

            if let Some(flat) = flat_slice {
                let fv = flat[i];
                if fv.is_finite() && fv.abs() > 1e-4 {
                    v /= fv;
                }
            }

            v
        })
        .collect();

    Ok(Array2::from_shape_vec((rows, cols), result).unwrap())
}

pub fn combine_master_frames(
    frames: &[Array2<f32>],
    config: &MasterConfig,
    cancelled: CancelCheck,
) -> Result<Array2<f32>> {
    let Some(first) = frames.first() else {
        bail!("No frames to combine");
    };
    let (rows, cols) = first.dim();
    for (i, frame) in frames.iter().enumerate().skip(1) {
        if frame.dim() != (rows, cols) {
            bail!(
                "Dimension mismatch: frame {} is {:?}, expected ({}, {})",
                i, frame.dim(), rows, cols
            );
        }
    }

    let n = frames.len();
    let npix = rows * cols;
    let params = config.rejection_params();

    let slices: Vec<&[f32]> = frames
        .iter()
        .map(|f| f.as_slice().expect("contiguous"))
        .collect();

    let mut result = vec![0.0f32; npix];

    result
        .par_chunks_mut(cols)
        .enumerate()
        .for_each(|(y, row_buf)| {
            if cancelled() {
                return;
            }
            let mut samples: Vec<Sample> = Vec::with_capacity(n);
            let mut scratch = KernelScratch::default();
            let base = y * cols;
            for x in 0..cols {
                samples.clear();
                let idx = base + x;
                for (i, s) in slices.iter().enumerate() {
                    let v = s[idx];
                    if v.is_finite() {
                        samples.push(Sample::plain(v, i as u16));
                    }
                }
                let out = reject_and_combine_with(&mut samples, None, &params, &mut scratch);
                row_buf[x] = if out.kept == 0 { 0.0 } else { out.value };
            }
        });
    stop_if_cancelled(cancelled)?;

    Array2::from_shape_vec((rows, cols), result).context("Failed to reshape combined master")
}

fn sampled_positive_median(frame: &Array2<f32>) -> Option<f32> {
    let stride = (frame.len() / FLAT_MEDIAN_MAX_SAMPLES).max(1);
    let mut samples: Vec<f32> = frame
        .iter()
        .step_by(stride)
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if samples.is_empty() {
        return None;
    }
    Some(median_f32_mut(&mut samples))
}

pub fn scale_flats_to_first_median(frames: &mut [Array2<f32>]) {
    let Some(reference) = frames.first().and_then(sampled_positive_median) else {
        return;
    };
    frames.par_iter_mut().skip(1).for_each(|frame| {
        if let Some(median) = sampled_positive_median(frame) {
            if median > 0.0 {
                let gain = reference / median;
                if gain.is_finite() && gain != 1.0 {
                    frame.mapv_inplace(|v| v * gain);
                }
            }
        }
    });
}

fn load_matching_frames(paths: &[String], cancelled: CancelCheck) -> Result<Vec<Array2<f32>>> {
    let first = load_fits_image(&paths[0])?;
    let (rows, cols) = first.dim();

    let mut frames = Vec::with_capacity(paths.len());
    frames.push(first);

    for path in &paths[1..] {
        stop_if_cancelled(cancelled)?;
        let frame = load_fits_image(path)?;
        if frame.dim() != (rows, cols) {
            bail!(
                "Dimension mismatch: expected ({}, {}), got {:?}",
                rows, cols, frame.dim()
            );
        }
        frames.push(frame);
    }
    Ok(frames)
}

pub fn create_master_bias(bias_paths: &[String]) -> Result<Array2<f32>> {
    create_master_bias_cancellable(bias_paths, &never_cancelled)
}

pub fn create_master_bias_cancellable(bias_paths: &[String], cancelled: CancelCheck) -> Result<Array2<f32>> {
    if bias_paths.is_empty() {
        bail!("No bias frames provided");
    }
    let frames = load_matching_frames(bias_paths, cancelled)?;
    combine_master_frames(&frames, &MasterConfig::default(), cancelled).context("Failed to combine master bias")
}

pub fn create_master_dark(
    dark_paths: &[String],
    master_bias: Option<&Array2<f32>>,
) -> Result<Array2<f32>> {
    create_master_dark_cancellable(dark_paths, master_bias, &never_cancelled)
}

pub fn create_master_dark_cancellable(
    dark_paths: &[String],
    master_bias: Option<&Array2<f32>>,
    cancelled: CancelCheck,
) -> Result<Array2<f32>> {
    if dark_paths.is_empty() {
        bail!("No dark frames provided");
    }

    let mut frames = load_matching_frames(dark_paths, cancelled)?;
    let (rows, cols) = frames[0].dim();
    ensure_master_dims("bias", master_bias, rows, cols, "darks")?;
    if let Some(bias) = master_bias {
        for frame in frames.iter_mut() {
            *frame = subtract_bias(frame, bias);
        }
    }
    combine_master_frames(&frames, &MasterConfig::default(), cancelled).context("Failed to combine master dark")
}

pub fn create_master_flat_dark_cancellable(flat_dark_paths: &[String], cancelled: CancelCheck) -> Result<Array2<f32>> {
    if flat_dark_paths.is_empty() {
        bail!("No flat-dark frames provided");
    }
    let frames = load_matching_frames(flat_dark_paths, cancelled)?;
    combine_master_frames(&frames, &MasterConfig::default(), cancelled).context("Failed to combine master flat-dark")
}

pub fn read_exposure_seconds(path: &str) -> Option<f64> {
    let exposure = read_merged_header(path).and_then(|header| exposure_seconds(&header));
    if exposure.is_none() {
        log::warn!("{} has no usable EXPTIME, XPOSURE or EFFEXPTM card; exposure scaling ignores it", path);
    }
    exposure
}

pub fn median_exposure_seconds(paths: &[String]) -> Option<f64> {
    let mut vals: Vec<f64> = paths.iter().filter_map(|p| read_exposure_seconds(p)).collect();
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    Some(vals[vals.len() / 2])
}

fn flat_dark_scale(flat_exposure: Option<f64>, dark_exposure: Option<f64>) -> f32 {
    match (flat_exposure, dark_exposure) {
        (Some(flat), Some(dark)) if dark > 0.0 && flat.is_finite() && flat >= 0.0 => {
            ((flat / dark) as f32).clamp(DARK_SCALE_MIN, DARK_SCALE_MAX)
        }
        _ => 1.0,
    }
}

pub fn create_master_flat(
    flat_paths: &[String],
    master_bias: Option<&Array2<f32>>,
    master_dark: Option<&Array2<f32>>,
    dark_exposure_seconds: Option<f64>,
) -> Result<Array2<f32>> {
    create_master_flat_cancellable(flat_paths, master_bias, master_dark, None, dark_exposure_seconds, &never_cancelled)
}

pub fn create_master_flat_cancellable(
    flat_paths: &[String],
    master_bias: Option<&Array2<f32>>,
    master_dark: Option<&Array2<f32>>,
    master_flat_dark: Option<&Array2<f32>>,
    dark_exposure_seconds: Option<f64>,
    cancelled: CancelCheck,
) -> Result<Array2<f32>> {
    if flat_paths.is_empty() {
        bail!("No flat frames provided");
    }

    let dark_scale = if master_flat_dark.is_none() && master_dark.is_some() && master_bias.is_some() {
        flat_dark_scale(median_exposure_seconds(flat_paths), dark_exposure_seconds)
    } else {
        1.0
    };

    let mut frames = load_matching_frames(flat_paths, cancelled)?;
    let (rows, cols) = frames[0].dim();
    ensure_master_dims("flat-dark", master_flat_dark, rows, cols, "flats")?;
    ensure_master_dims("bias", master_bias, rows, cols, "flats")?;
    ensure_master_dims("dark", master_dark, rows, cols, "flats")?;
    for frame in frames.iter_mut() {
        if let Some(flat_dark) = master_flat_dark {
            *frame = subtract_bias(frame, flat_dark);
            continue;
        }
        if let Some(bias) = master_bias {
            *frame = subtract_bias(frame, bias);
        }
        if let Some(dark) = master_dark {
            *frame = subtract_dark(frame, dark, dark_scale);
        }
    }

    scale_flats_to_first_median(&mut frames);

    let mut result =
        combine_master_frames(&frames, &MasterConfig::default(), cancelled).context("Failed to combine master flat")?;

    let mut positives: Vec<f32> = result
        .iter()
        .filter(|v| v.is_finite() && **v > 0.0)
        .copied()
        .collect();

    if !positives.is_empty() {
        let mid = positives.len() / 2;
        positives.select_nth_unstable_by(mid, |a, b| f32_cmp(a, b));
        let median = positives[mid] as f64;
        let inv_median = if median.abs() > 1e-10 { 1.0 / median as f32 } else { 1.0 };

        result.par_mapv_inplace(|v| {
            if v.is_finite() && v > 0.0 {
                v * inv_median
            } else {
                1.0
            }
        });
    }

    Ok(result)
}

#[derive(Debug, Clone)]
pub struct CalibratedFrame {
    pub image: Array2<f32>,
    pub dark_scale: f32,
    pub warnings: Vec<String>,
}

pub const DARK_SCALE_MIN: f32 = 0.0;
pub const DARK_SCALE_MAX: f32 = 20.0;
const DARK_SCALE_SNAP: f32 = 0.01;

fn ratio_without_bias_error(ratio: f32) -> String {
    format!(
        "A dark exposure ratio of {} needs a master bias: without one the master dark still contains the bias level and cannot be scaled. Add bias frames or leave the ratio at 1.",
        format_sig4(ratio as f64)
    )
}

fn exposure_unknown_warning(path: &str) -> String {
    format!("{} has no usable EXPTIME, XPOSURE or EFFEXPTM card; dark scaling uses 1.0.", file_label(path))
}

fn dark_scale_limit_text(subject: &str, frames: &str, exposure: f64, dark_exposure: f64, advice: &str) -> Option<String> {
    let ratio = exposure / dark_exposure;
    let limit = DARK_SCALE_MAX as f64;
    (ratio.is_finite() && ratio > limit).then(|| {
        format!(
            "{} of {} s with darks of {} s give an exposure ratio {}, which is limited to {}: about {}% of the dark signal stays in the {}. {} darks of at least {} s.",
            subject,
            format_sig4(exposure),
            format_sig4(dark_exposure),
            format_sig4(ratio),
            format_sig4(limit),
            format_sig4(100.0 * (1.0 - limit / ratio)),
            frames,
            advice,
            format_sig4(exposure / limit)
        )
    })
}

pub fn light_dark_scale_limit_warning(channel: &str, light_exposure: f64, dark_exposure: f64) -> Option<String> {
    let subject = format!("{}lights", channel_prefix(channel));
    dark_scale_limit_text(&subject, "lights", light_exposure, dark_exposure, "Use")
}

pub fn flat_dark_scale_limit_warning(flat_exposure: f64, dark_exposure: f64) -> Option<String> {
    dark_scale_limit_text("Flats", "flats", flat_exposure, dark_exposure, "Add flat-dark frames, or use")
}

pub fn auto_dark_scale(light_exposure: f64, dark_exposure: f64) -> f32 {
    let scale = ((light_exposure / dark_exposure) as f32).clamp(DARK_SCALE_MIN, DARK_SCALE_MAX);
    if (scale - 1.0).abs() < DARK_SCALE_SNAP {
        1.0
    } else {
        scale
    }
}

fn calibration_dark_scale(
    light: &FrameCards,
    darks: &[FrameCards],
    dark_exposure: Option<f64>,
    has_bias: bool,
    requested: Option<f32>,
    warnings: &mut Vec<String>,
) -> Result<f32> {
    if darks.is_empty() {
        return Ok(1.0);
    }
    if let Some(ratio) = requested {
        if (ratio - 1.0).abs() > f32::EPSILON && !has_bias {
            bail!(ratio_without_bias_error(ratio));
        }
        return Ok(ratio);
    }
    if !has_bias {
        return Ok(1.0);
    }
    match (light.exposure_s, dark_exposure) {
        (Some(light_exposure), Some(dark_exposure)) if dark_exposure > 0.0 => {
            warnings.extend(light_dark_scale_limit_warning("", light_exposure, dark_exposure));
            Ok(auto_dark_scale(light_exposure, dark_exposure))
        }
        _ => {
            if light.exposure_s.is_none() {
                warnings.push(exposure_unknown_warning(&light.path));
            }
            if dark_exposure.is_none() {
                warnings.extend(darks.iter().filter(|d| d.exposure_s.is_none()).map(|d| exposure_unknown_warning(&d.path)));
            }
            Ok(1.0)
        }
    }
}

pub fn calibrate_from_paths(
    science_path: &str,
    bias_paths: Option<&[String]>,
    dark_paths: Option<&[String]>,
    flat_paths: Option<&[String]>,
    flat_dark_paths: Option<&[String]>,
    dark_exposure_ratio: Option<f32>,
) -> Result<CalibratedFrame> {
    let science = load_fits_image(science_path)?;
    let request = MasterRequest {
        bias: bias_paths.unwrap_or(&[]),
        darks: dark_paths.unwrap_or(&[]),
        flats: flat_paths.unwrap_or(&[]),
        flat_darks: flat_dark_paths.unwrap_or(&[]),
    };
    let frames = read_master_frames(&request);
    let light = read_frame_cards(science_path);
    let mut warnings = check_channel_lights(&frames, "", std::slice::from_ref(&light), false)?;
    let (masters, report) = build_masters_from_frames(&request, &frames, &never_cancelled)?;
    warnings.extend(report.warnings);
    let (groups, temperature_warnings) = assign_dark_groups(&masters.dark_groups, std::slice::from_ref(&light), "");
    warnings.extend(temperature_warnings);

    let CalibrationMasters { bias, dark, flat, mut dark_groups } = masters;
    let group = groups.first().copied().flatten().filter(|g| *g < dark_groups.len());
    let dark_exposure = group.and_then(|g| dark_groups[g].exposure_s).or(report.dark_exposure_s);
    let dark_scale =
        calibration_dark_scale(&light, &frames.darks, dark_exposure, bias.is_some(), dark_exposure_ratio, &mut warnings)?;
    let master_dark = match group {
        Some(g) => Some(dark_groups.swap_remove(g).master),
        None => dark,
    };

    let config = CalibrationConfig {
        master_bias: bias,
        master_dark,
        master_flat: flat,
        dark_exposure_ratio: dark_scale,
    };

    Ok(CalibratedFrame { image: calibrate_image(&science, &config)?, dark_scale, warnings })
}

struct LoadedFrames {
    images: Vec<Array2<f32>>,
    planes: Vec<FramePlanes>,
    warnings: Vec<String>,
}

fn load_frames_staged(paths: &[String], cancelled: CancelCheck, on_stage: StageCallback) -> Result<LoadedFrames> {
    let mut images: Vec<Array2<f32>> = Vec::with_capacity(paths.len());
    let mut planes: Vec<FramePlanes> = Vec::with_capacity(paths.len());
    let mut issues: Vec<Vec<CompanionIssue>> = Vec::with_capacity(paths.len());
    for path in paths {
        stop_if_cancelled(cancelled)?;
        let image = load_fits_image(path)?;
        let companions = load_frame_planes(path, image.dim());
        images.push(image);
        planes.push(companions.planes);
        issues.push(companions.issues);
        on_stage(STAGE_LOAD_FRAME);
    }
    Ok(LoadedFrames { images, planes, warnings: issue_warnings(&issues) })
}

pub fn stack_frames_staged(
    paths: &[String],
    config: &StackConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<StackResult> {
    let loaded = load_frames_staged(paths, cancelled, on_stage)?;
    let mut result = stack_images_with_planes(&loaded.images, &loaded.planes, config, cancelled, on_stage)?;
    result.warnings.extend(loaded.warnings);
    Ok(result)
}

pub fn drizzle_frames_staged(
    paths: &[String],
    config: &DrizzleConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<DrizzleResult> {
    let loaded = load_frames_staged(paths, cancelled, on_stage)?;
    let mut result = drizzle_stack_with_planes(&loaded.images, &loaded.planes, config, cancelled, on_stage)?;
    result.warnings.extend(loaded.warnings);
    Ok(result)
}

fn with_progress<T>(
    progress: Option<&ProgressHandle>,
    run: impl FnOnce(CancelCheck, StageCallback) -> Result<T>,
) -> Result<T> {
    let cancelled = || progress.is_some_and(|p| p.is_cancelled());
    let on_stage = |stage: &str| {
        if let Some(p) = progress {
            if stage == STAGE_LOW_MEMORY {
                p.emit_stage(stage);
            } else {
                p.tick_with_stage(stage);
            }
        }
    };
    run(&cancelled, &on_stage)
}

pub fn stack_from_paths(paths: &[String], config: &StackConfig, progress: Option<&ProgressHandle>) -> Result<StackResult> {
    stack_from_paths_with_memory(paths, config, progress, effective_memory())
}

pub fn stack_from_paths_with_memory(
    paths: &[String],
    config: &StackConfig,
    progress: Option<&ProgressHandle>,
    info: Option<MemoryInfo>,
) -> Result<StackResult> {
    with_progress(progress, |cancelled, on_stage| stack_from_paths_cancellable(paths, config, info, cancelled, on_stage))
}

pub fn stack_from_paths_cancellable(
    paths: &[String],
    config: &StackConfig,
    info: Option<MemoryInfo>,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<StackResult> {
    if paths.is_empty() {
        bail!("No image paths provided");
    }
    validate_frame_weights(config.weights.as_deref(), paths.len())?;
    validate_minmax_counts(config.rejection, config.minmax_low, config.minmax_high, paths.len())?;
    if config.align {
        refuse_cfa_frames(paths, CfaStep::Align)?;
    }
    let warning = stack_memory_check(paths, config, info)?;
    if warning.is_some() {
        on_stage(STAGE_LOW_MEMORY);
    }
    let mut result = stack_frames_staged(paths, config, cancelled, on_stage)?;
    result.warnings.extend(warning);
    Ok(result)
}

pub fn drizzle_from_paths(
    paths: &[String],
    config: &DrizzleConfig,
    progress: Option<&ProgressHandle>,
) -> Result<DrizzleResult> {
    drizzle_from_paths_with_memory(paths, config, progress, effective_memory())
}

pub fn drizzle_from_paths_with_memory(
    paths: &[String],
    config: &DrizzleConfig,
    progress: Option<&ProgressHandle>,
    info: Option<MemoryInfo>,
) -> Result<DrizzleResult> {
    with_progress(progress, |cancelled, on_stage| drizzle_from_paths_cancellable(paths, config, info, cancelled, on_stage))
}

pub fn drizzle_from_paths_cancellable(
    paths: &[String],
    config: &DrizzleConfig,
    info: Option<MemoryInfo>,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<DrizzleResult> {
    if paths.is_empty() {
        bail!("No image paths provided");
    }
    refuse_cfa_frames(paths, CfaStep::Drizzle)?;
    let warning = drizzle_memory_check(paths, config, info)?;
    if warning.is_some() {
        on_stage(STAGE_LOW_MEMORY);
    }
    let mut result = drizzle_frames_staged(paths, config, cancelled, on_stage)?;
    result.warnings.extend(warning);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::image_ref::ImageRef;

    #[test]
    fn flat_dark_scale_scales_by_exposure_ratio() {
        let s = flat_dark_scale(Some(5.0), Some(300.0));
        assert!((s - (5.0 / 300.0)).abs() < 1e-6, "got {}", s);
    }

    #[test]
    fn flat_dark_scale_identity_on_equal_exposure() {
        assert!((flat_dark_scale(Some(300.0), Some(300.0)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn flat_dark_scale_falls_back_to_one_when_unknown() {
        assert_eq!(flat_dark_scale(None, Some(300.0)), 1.0);
        assert_eq!(flat_dark_scale(Some(5.0), None), 1.0);
        assert_eq!(flat_dark_scale(Some(5.0), Some(0.0)), 1.0);
    }

    #[test]
    fn test_subtract_bias() {
        let image =
            Array2::from_shape_vec((2, 2), vec![110.0, 120.0, 130.0, 140.0]).unwrap();
        let bias = Array2::from_shape_vec((2, 2), vec![10.0, 10.0, 10.0, 10.0]).unwrap();
        let result = subtract_bias(&image, &bias);
        assert!((result[[0, 0]] - 100.0).abs() < 1e-6);
        assert!((result[[1, 1]] - 130.0).abs() < 1e-6);
    }

    #[test]
    fn test_subtract_dark_with_ratio() {
        let image =
            Array2::from_shape_vec((2, 2), vec![200.0, 200.0, 200.0, 200.0]).unwrap();
        let dark = Array2::from_shape_vec((2, 2), vec![20.0, 20.0, 20.0, 20.0]).unwrap();
        let result = subtract_dark(&image, &dark, 2.0);
        assert!((result[[0, 0]] - 160.0).abs() < 1e-6);
    }

    #[test]
    fn calibrate_image_skips_unusable_flat_pixels() {
        let image =
            Array2::from_shape_vec((2, 2), vec![100.0, 200.0, 300.0, 400.0]).unwrap();
        let config = CalibrationConfig {
            master_bias: None,
            master_dark: None,
            master_flat: Some(Array2::from_shape_vec((2, 2), vec![0.0, 0.5, f32::NAN, 2.0]).unwrap()),
            dark_exposure_ratio: 1.0,
        };
        let result = calibrate_image(&image, &config).unwrap();
        assert!((result[[0, 0]] - 100.0).abs() < 1e-4);
        assert!((result[[0, 1]] - 400.0).abs() < 1e-4);
        assert!((result[[1, 0]] - 300.0).abs() < 1e-4);
        assert!((result[[1, 1]] - 200.0).abs() < 1e-4);
    }

    fn write_mef_with_exposure(dir: &tempfile::TempDir, name: &str, exposure: &str, data: Vec<f32>) -> String {
        use crate::infra::fits::reader::test_fixtures::{write_test_mef, HduData, TestHdu};
        let path = dir.path().join(name);
        write_test_mef(
            &path,
            &[("EXPTIME", exposure.to_string())],
            &[TestHdu { extname: Some("SCI"), extver: Some(1), cols: 2, rows: data.len() / 2, data: HduData::F32(data), extra_cards: vec![] }],
        );
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn exposure_is_read_through_an_hdu_ref() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_mef_with_exposure(&dir, "flat.fits", "5.0", vec![1.0, 2.0, 3.0, 4.0]);
        let reference = ImageRef::hdu(&path, 1).cache_key();
        assert_ne!(reference, path);
        assert_eq!(read_exposure_seconds(&reference), Some(5.0));
        assert_eq!(read_exposure_seconds(&path), Some(5.0));
        assert_eq!(median_exposure_seconds(&[reference.clone(), reference]), Some(5.0));
        assert_eq!(read_exposure_seconds(&format!("{}/missing.fits#hdu=1", dir.path().display())), None);
    }

    #[test]
    fn master_flat_from_hdu_refs_scales_the_dark_by_exposure() {
        let dir = tempfile::tempdir().unwrap();
        let flats: Vec<String> = (0..3)
            .map(|i| {
                let path = write_mef_with_exposure(&dir, &format!("flat{i}.fits"), "5.0", vec![1000.0, 2000.0, 1000.0, 2000.0]);
                ImageRef::hdu(&path, 1).cache_key()
            })
            .collect();
        let bias = Array2::from_elem((2, 2), 0.0f32);
        let dark = Array2::from_elem((2, 2), 600.0f32);
        let master = create_master_flat(&flats, Some(&bias), Some(&dark), Some(300.0)).unwrap();
        let ratio = master[[0, 1]] / master[[0, 0]];
        let expected = (2000.0 - 10.0) / (1000.0 - 10.0);
        assert!((ratio - expected).abs() < 1e-4, "ratio {ratio}, expected {expected}");
    }

    #[test]
    fn test_full_calibration_pipeline() {
        let raw = Array2::from_shape_vec(
            (3, 3),
            vec![
                110.0, 120.0, 130.0, 140.0, 150.0, 160.0, 170.0, 180.0, 190.0,
            ],
        )
        .unwrap();
        let bias = Array2::from_shape_vec((3, 3), vec![10.0; 9]).unwrap();
        let dark = Array2::from_shape_vec((3, 3), vec![5.0; 9]).unwrap();
        let flat = Array2::from_shape_vec((3, 3), vec![1.0; 9]).unwrap();

        let config = CalibrationConfig {
            master_bias: Some(bias),
            master_dark: Some(dark),
            master_flat: Some(flat),
            dark_exposure_ratio: 1.0,
        };

        let result = calibrate_image(&raw, &config).unwrap();
        assert!((result[[0, 0]] - 95.0).abs() < 1e-4);
        assert!((result[[2, 2]] - 175.0).abs() < 1e-4);
    }

    #[test]
    fn test_calibrate_rejects_mismatched_master() {
        let raw = Array2::from_elem((4, 4), 100.0f32);
        let config = CalibrationConfig {
            master_bias: Some(Array2::from_elem((3, 3), 10.0f32)),
            master_dark: None,
            master_flat: None,
            dark_exposure_ratio: 1.0,
        };
        assert!(calibrate_image(&raw, &config).is_err());
    }

    struct Lcg(u64);

    impl Lcg {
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

    fn gaussian_frames(n: usize, rows: usize, cols: usize, mean: f32, sigma: f32, seed: u64) -> Vec<Array2<f32>> {
        let mut rng = Lcg(seed);
        (0..n)
            .map(|_| Array2::from_shape_fn((rows, cols), |_| mean + sigma * rng.gaussian() as f32))
            .collect()
    }

    fn sample_sigma(arr: &Array2<f32>) -> f64 {
        let n = arr.len() as f64;
        let mean = arr.iter().map(|&v| v as f64).sum::<f64>() / n;
        (arr.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt()
    }

    #[test]
    fn master_config_default_is_winsorized_mean_with_pixinsight_sigmas() {
        let c = MasterConfig::default();
        assert_eq!(c.rejection, RejectionMethod::WinsorizedSigmaClip);
        assert_eq!(c.combine, CombineMethod::Mean);
        assert_eq!((c.sigma_low, c.sigma_high), (4.0, 3.0));
    }

    #[test]
    fn master_combine_removes_cosmic_ray_and_keeps_level() {
        let mut frames: Vec<Array2<f32>> = (0..7).map(|_| Array2::from_elem((4, 4), 100.0)).collect();
        frames[3][[1, 2]] = 60000.0;
        let master = combine_master_frames(&frames, &MasterConfig::default(), &never_cancelled).unwrap();
        assert_eq!(master.dim(), (4, 4));
        assert!((master[[1, 2]] - 100.0).abs() < 1e-3, "cosmic ray leaked: {}", master[[1, 2]]);
        assert!((master[[0, 0]] - 100.0).abs() < 1e-3);

        let plain_mean = MasterConfig { rejection: RejectionMethod::None, combine: CombineMethod::Mean, ..MasterConfig::default() };
        let leaked = combine_master_frames(&frames, &plain_mean, &never_cancelled).unwrap();
        assert!(leaked[[1, 2]] > 8000.0);
    }

    #[test]
    fn master_combine_reduces_noise_like_a_mean_not_a_median() {
        let frames = gaussian_frames(7, 64, 64, 1000.0, 1.0, 20260919);
        let mean_master = combine_master_frames(&frames, &MasterConfig::default(), &never_cancelled).unwrap();
        let median_only = MasterConfig { rejection: RejectionMethod::None, combine: CombineMethod::Median, ..MasterConfig::default() };
        let median_master = combine_master_frames(&frames, &median_only, &never_cancelled).unwrap();
        let expected = 1.0 / 7f64.sqrt();
        let s_mean = sample_sigma(&mean_master);
        let s_median = sample_sigma(&median_master);
        assert!((s_mean - expected).abs() < 0.15 * expected, "mean master sigma {s_mean} vs expected {expected}");
        assert!(s_median > s_mean * 1.1, "median master {s_median} should be noisier than mean master {s_mean}");
    }

    #[test]
    fn master_combine_rejects_shape_mismatch_and_empty_input() {
        let frames = vec![Array2::from_elem((2, 2), 1.0f32), Array2::from_elem((2, 3), 1.0f32)];
        assert!(combine_master_frames(&frames, &MasterConfig::default(), &never_cancelled).is_err());
        assert!(combine_master_frames(&[], &MasterConfig::default(), &never_cancelled).is_err());
    }

    #[test]
    fn flat_frames_are_scaled_to_first_median_before_combining() {
        let a = Array2::from_shape_vec((1, 4), vec![10.0, 20.0, 30.0, 40.0]).unwrap();
        let mut frames = vec![a.clone(), a.mapv(|v| v * 2.0), a.mapv(|v| v * 0.25)];
        scale_flats_to_first_median(&mut frames);
        assert_eq!(frames[0], a);
        for frame in &frames[1..] {
            for (x, y) in frame.iter().zip(a.iter()) {
                assert!((x - y).abs() < 1e-4, "{x} vs {y}");
            }
        }
    }

    #[test]
    fn a_cancelled_master_build_stops_with_a_cancellation_error() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<String> = (0..3)
            .map(|i| {
                let path = dir.path().join(format!("frame{i}.fits")).to_str().unwrap().to_string();
                crate::infra::fits::writer::write_fits_mono(&path, &Array2::from_elem((4, 4), 100.0f32), None).unwrap();
                path
            })
            .collect();
        let stop = || true;
        for err in [
            create_master_bias_cancellable(&paths, &stop).unwrap_err(),
            create_master_dark_cancellable(&paths, None, &stop).unwrap_err(),
            create_master_flat_cancellable(&paths, None, None, None, None, &stop).unwrap_err(),
            create_master_flat_dark_cancellable(&paths, &stop).unwrap_err(),
        ] {
            assert!(crate::core::stacking::is_cancellation(&err), "{err:#}");
        }

        let frames = load_matching_frames(&paths, &never_cancelled).unwrap();
        let checks = std::sync::atomic::AtomicUsize::new(0);
        let late = || checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 1;
        let err = combine_master_frames(&frames, &MasterConfig::default(), &late).unwrap_err();
        assert!(crate::core::stacking::is_cancellation(&err), "a cancel raised during the combine was ignored");
        assert!(create_master_bias(&paths).is_ok());
    }

    fn write_frame_with_truncated_data(dir: &tempfile::TempDir, name: &str) -> String {
        let path = dir.path().join(name).to_str().unwrap().to_string();
        crate::infra::fits::writer::write_fits_mono(&path, &Array2::from_elem((48, 40), 100.0f32), None).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let len = file.metadata().unwrap().len();
        file.set_len(len - 2880).unwrap();
        path
    }

    fn write_plain_frame(dir: &tempfile::TempDir, name: &str, level: f32) -> String {
        let path = dir.path().join(name).to_str().unwrap().to_string();
        let frame = Array2::from_shape_fn((48, 40), |(y, x)| level + ((y * 3 + x * 5) % 7) as f32);
        crate::infra::fits::writer::write_fits_mono(&path, &frame, None).unwrap();
        path
    }

    fn memory(physical: u64, commit: u64) -> Option<MemoryInfo> {
        Some(MemoryInfo { physical_available: physical, commit_available: commit })
    }

    #[test]
    fn stack_from_paths_refuses_before_loading_any_frame() {
        let dir = tempfile::tempdir().unwrap();
        let paths = vec![write_plain_frame(&dir, "a.fits", 100.0), write_frame_with_truncated_data(&dir, "b.fits")];
        let config = StackConfig { align: false, ..StackConfig::default() };
        let load_error = stack_from_paths_with_memory(&paths, &config, None, None).unwrap_err();
        assert!(format!("{load_error:#}").contains("Failed to load"), "{load_error:#}");

        let refusal = stack_from_paths_with_memory(&paths, &config, None, memory(1024, 1024)).unwrap_err().to_string();
        assert!(refusal.starts_with("Stacking these 2 frames of 40x48 needs about"), "{refusal}");
        assert!(refusal.contains("but only 0.0 MB is available"), "{refusal}");

        let drizzle = DrizzleConfig { align: false, ..DrizzleConfig::default() };
        let refusal = drizzle_from_paths_with_memory(&paths, &drizzle, None, memory(1024, 1024)).unwrap_err().to_string();
        assert!(refusal.starts_with("Drizzling these 2 frames of 40x48 needs about"), "{refusal}");
    }

    #[test]
    fn stack_and_drizzle_append_the_low_memory_warning_to_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let paths = vec![write_plain_frame(&dir, "a.fits", 100.0), write_plain_frame(&dir, "b.fits", 101.0)];
        let config = StackConfig { align: false, ..StackConfig::default() };
        let tight = memory(1024, u64::MAX);
        let result = stack_from_paths_with_memory(&paths, &config, None, tight).unwrap();
        let paging: Vec<&String> = result.warnings.iter().filter(|w| w.contains("may page to disk")).collect();
        assert_eq!(paging.len(), 1, "{:?}", result.warnings);
        assert!(stack_from_paths_with_memory(&paths, &config, None, None).unwrap().warnings.is_empty());

        let drizzle = DrizzleConfig { align: false, ..DrizzleConfig::default() };
        let result = drizzle_from_paths_with_memory(&paths, &drizzle, None, tight).unwrap();
        assert_eq!(result.warnings.iter().filter(|w| w.contains("may page to disk")).count(), 1, "{:?}", result.warnings);
    }

    #[test]
    fn master_bias_from_paths_uses_rejection_config() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..7 {
            let mut frame = Array2::from_elem((4, 4), 100.0f32);
            if i == 4 {
                frame[[2, 1]] = 60000.0;
            }
            let path = dir.path().join(format!("bias{i}.fits"));
            crate::infra::fits::writer::write_fits_mono(path.to_str().unwrap(), &frame, None).unwrap();
            paths.push(path.to_str().unwrap().to_string());
        }
        let master = create_master_bias(&paths).unwrap();
        assert!((master[[2, 1]] - 100.0).abs() < 1e-3);
        let plain_mean = MasterConfig { rejection: RejectionMethod::None, combine: CombineMethod::Mean, ..MasterConfig::default() };
        let leaked = combine_master_frames(&load_matching_frames(&paths, &never_cancelled).unwrap(), &plain_mean, &never_cancelled).unwrap();
        assert!(leaked[[2, 1]] > 8000.0);
    }

    #[test]
    fn a_flat_chosen_as_the_science_light_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let typed = |name: &str, imagetyp: &str| {
            let mut header = crate::types::header::HduHeader::empty();
            header.set("IMAGETYP", imagetyp.to_string());
            header.set("FILTER", "R".to_string());
            let path = dir.path().join(name).to_str().unwrap().to_string();
            crate::infra::fits::writer::write_fits_mono(&path, &Array2::from_elem((4, 4), 1000.0f32), Some(&header)).unwrap();
            path
        };
        let flat = typed("r_flat_001.fits", "FLAT");
        let darks = vec![typed("dark_001.fits", "DARK"), typed("dark_002.fits", "DARK")];
        let err = calibrate_from_paths(&flat, None, Some(&darks), None, None, None).unwrap_err();
        assert_eq!(format!("{err:#}"), "r_flat_001.fits has IMAGETYP='FLAT' but was given as a light frame.");

        let light = typed("r_light_001.fits", "LIGHT");
        let calibrated = calibrate_from_paths(&light, None, Some(&darks), None, None, None).unwrap();
        assert_eq!(calibrated.image, Array2::from_elem((4, 4), 0.0f32));
    }
}
