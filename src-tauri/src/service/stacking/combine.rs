use std::path::Path;
use std::time::Instant;

use anyhow::Context;
use ndarray::Array2;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::core::cube::cache::GLOBAL_CUBE_CACHE;
use crate::core::ops::OutputValues;
use crate::infra::cache::GLOBAL_IMAGE_CACHE;
use crate::infra::fits::writer::{filter_header, write_fits_mono, write_fits_mono_with_extensions, HduData, ImageHdu};
use crate::service::common::{cached_header, derived_output_header};
use crate::service::image_files::{invalidate_written, output_stem};
use super::cards::{frame_note, stack_output_cards, DrizzleCards, Provenance, StackCards};
use super::parse;
use crate::core::metadata::units::rescale_per_pixel_calibration;
use crate::core::imaging::stats::compute_image_stats;
use crate::core::stacking::calibration::calibrate_from_paths;
use crate::core::stacking::calibration::drizzle_from_paths_cancellable;
use crate::core::stacking::calibration::stack_from_paths_cancellable;
use crate::core::stacking::calibration::CalibratedFrame;
use crate::core::stacking::drizzle::drizzle_wcs_updates;
use crate::core::stacking::memory::MemoryInfo;
use crate::core::stacking::{CancelCheck, StageCallback};
use crate::types::constants::{
    DEFAULT_DRIZZLE_PIXFRAC, DEFAULT_DRIZZLE_SCALE, HEADER_BUNIT, STAGE_RENDER, STAGE_SAVE,
    RES_CONFIDENCE, RES_DARK_SCALE, RES_DIMENSIONS, RES_DX, RES_DY, RES_ELAPSED_MS, RES_FITS_PATH, RES_FRAME_COUNT,
    RES_HAS_BIAS, RES_HAS_DARK, RES_HAS_FLAT, RES_HAS_FLAT_DARK, RES_MAX, RES_MEAN, RES_METHOD_USED, RES_MIN,
    RES_OFFSETS, RES_PATH, RES_PNG_PATH, RES_REJECTED_PIXELS, RES_SCALE, RES_SIGMA, RES_STAR_MATCH_REJECTION,
    RES_STATS, RES_WARNINGS, RES_WEIGHTS_APPLIED,
};
use crate::types::header::HduHeader;
use crate::types::image::ImageStats;
use crate::types::stacking::{
    CombineMethod, DrizzleConfig, DrizzleResult, FrameAlignment, NormalizationMethod, ProductPlanes,
    RejectionNormalization, StackConfig, StackResult, PRODUCT_ERROR_EXTNAME, PRODUCT_WEIGHT_EXTNAME, WEIGHT_KIND_CARD,
};

const ABPROC_CALIBRATED: &str = "calibrated";
pub(super) const ABPROC_STACKED: &str = "stacked";
const ABPROC_DRIZZLED: &str = "drizzled";
const ABPROC_REJECTION: &str = "rejection";

pub const RES_REJECTION: &str = "rejection";
pub const RES_COMBINE: &str = "combine";
pub const RES_NORMALIZATION: &str = "normalization";
pub const RES_REJECTION_NORMALIZATION: &str = "rejection_normalization";
pub const RES_REJECTION_LOW_FITS: &str = "rejection_low_fits";
pub const RES_REJECTION_HIGH_FITS: &str = "rejection_high_fits";
pub const RES_NORMALIZATION_APPLIED: &str = "normalization_applied";
pub const RES_COMPANION_PLANES: &str = "companion_planes";
const RES_ALIGNMENT: &str = "alignment";
const RES_INCLUDED: &str = "included";
const RES_MATCHED_STARS: &str = "matched_stars";
const RES_INLIERS: &str = "inliers";
const RES_RESIDUAL_PX: &str = "residual_px";

pub type PreviewWriter<'a> = &'a dyn Fn(&Array2<f32>, &str) -> anyhow::Result<()>;

pub struct StackingRun<'a> {
    pub cancelled: CancelCheck<'a>,
    pub on_stage: StageCallback<'a>,
    pub memory: Option<MemoryInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExcludedFrame {
    pub path: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

pub struct StackingProduct {
    pub name: String,
    pub image: Array2<f32>,
    pub fits_path: Option<String>,
}

pub struct StackingOutcome {
    pub result: serde_json::Value,
    pub frames_combined: usize,
    pub frames_excluded: Vec<ExcludedFrame>,
    pub warnings: Vec<String>,
    pub products: Vec<StackingProduct>,
}

pub(super) fn exclusion_reason(frame: &FrameAlignment) -> String {
    let confidence = frame.confidence.map(|c| format!(", confidence {c:.2}")).unwrap_or_default();
    let refusal = frame.rejection.as_deref().map(|reason| format!(": {reason}")).unwrap_or_default();
    format!("could not be aligned to frame 1 ({}{confidence}){refusal}", frame.method)
}

fn excluded_frames(paths: &[String], alignment: &[FrameAlignment]) -> Vec<ExcludedFrame> {
    paths
        .iter()
        .zip(alignment)
        .filter(|(_, frame)| !frame.included)
        .map(|(path, frame)| ExcludedFrame { path: path.clone(), reason: exclusion_reason(frame), channel: None })
        .collect()
}

pub fn run_tick_total(frames: usize, align: bool) -> u64 {
    let aligns = if align { frames.saturating_sub(1) } else { 0 };
    (frames + aligns + 1 + 2) as u64
}

pub fn preview_path(output_dir: &str, stem: &str) -> String {
    format!("{}/{}.png", output_dir, stem)
}

pub fn ensure_output_dir(output_dir: &str) -> anyhow::Result<String> {
    let path = Path::new(output_dir);
    if !path.is_dir() {
        std::fs::create_dir_all(path).with_context(|| format!("Failed to create output directory: {}", output_dir))?;
    }
    Ok(output_dir.to_string())
}

pub(super) fn write_product_fits(path: &str, image: &Array2<f32>, header: Option<&HduHeader>) -> anyhow::Result<()> {
    GLOBAL_CUBE_CACHE.invalidate(path);
    let written = write_fits_mono(path, image, header);
    invalidate_written(path);
    written
}

pub fn output_name(name: Option<&str>, default: &str) -> String {
    let mut out = String::new();
    let mut replaced = false;
    for c in name.unwrap_or("").chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            out.push(c);
            replaced = false;
        } else if !replaced {
            out.push('_');
            replaced = true;
        }
    }
    let trimmed = out.trim_start_matches('.');
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    }
}

fn alignment_json(paths: &[String], alignment: &[FrameAlignment]) -> Vec<serde_json::Value> {
    paths
        .iter()
        .zip(alignment)
        .map(|(path, frame)| {
            json!({
                RES_PATH: path,
                RES_METHOD_USED: frame.method,
                RES_CONFIDENCE: frame.confidence,
                RES_INCLUDED: frame.included,
                RES_STAR_MATCH_REJECTION: frame.rejection,
                RES_MATCHED_STARS: frame.star_fit.map(|fit| fit.matched_stars),
                RES_INLIERS: frame.star_fit.map(|fit| fit.inliers),
                RES_RESIDUAL_PX: frame.star_fit.map(|fit| fit.residual_px),
            })
        })
        .collect()
}

pub(super) fn reference_header(paths: &[String]) -> Option<HduHeader> {
    paths.first().and_then(|p| cached_header(&GLOBAL_IMAGE_CACHE, p).ok())
}

fn calibrated_stem(science_path: &str) -> String {
    format!("{}_calibrated", output_stem(science_path))
}

pub fn save_calibrated(calibrated: &Array2<f32>, science_path: &str, output_dir: &str) -> anyhow::Result<(String, Option<String>)> {
    let source = cached_header(&GLOBAL_IMAGE_CACHE, science_path).ok();
    let header = derived_output_header(source.as_ref(), ABPROC_CALIBRATED, OutputValues::Linear);
    let name = calibrated_stem(science_path);
    let fits_path = format!("{}/{}.fits", output_dir, name);
    write_product_fits(&fits_path, calibrated, Some(&header))?;
    Ok((preview_path(output_dir, &name), Some(fits_path)))
}

pub struct StackOutputs {
    pub png_path: String,
    pub fits_path: Option<String>,
    pub rejection_low_fits: Option<String>,
    pub rejection_high_fits: Option<String>,
}

fn included_paths<'a>(paths: &'a [String], alignment: &[FrameAlignment]) -> Vec<&'a str> {
    paths
        .iter()
        .zip(alignment)
        .filter(|(_, frame)| frame.included)
        .map(|(path, _)| path.as_str())
        .collect()
}

fn stack_frame_notes(result: &StackResult, paths: &[String], config: &StackConfig) -> Vec<String> {
    paths
        .iter()
        .zip(&result.alignment)
        .enumerate()
        .map(|(i, (path, frame))| {
            let mut tokens = Vec::new();
            if let Some(weight) = result.weights_applied.get(i).copied().flatten() {
                tokens.push(format!("weight={weight}"));
            }
            if config.normalization != NormalizationMethod::None {
                if let Some(&(offset, scale)) = result.normalization_applied.get(i) {
                    tokens.push(format!("norm_offset={}", offset as f32));
                    tokens.push(format!("norm_scale={}", scale as f32));
                }
            }
            frame_note(i, path, frame, tokens)
        })
        .collect()
}

fn plane_header(image_header: &HduHeader, card: (&str, Option<&str>)) -> HduHeader {
    let mut header = filter_header(image_header, true, false).unwrap_or_else(HduHeader::empty);
    if let (key, Some(value)) = card {
        header.set(key, value.to_string());
        if let Some(keys) = header.string_keys.as_mut() {
            keys.insert(key.to_string());
        }
    }
    header
}

fn save_product(
    image: &Array2<f32>,
    planes: Option<&ProductPlanes>,
    output_dir: &str,
    stem: &str,
    header: &HduHeader,
) -> anyhow::Result<(String, Option<String>)> {
    let png_path = preview_path(output_dir, stem);
    let fits_path = format!("{}/{}.fits", output_dir, stem);
    let Some(planes) = planes else {
        write_product_fits(&fits_path, image, Some(header))?;
        return Ok((png_path, Some(fits_path)));
    };
    let error_header = plane_header(header, (HEADER_BUNIT, header.get(HEADER_BUNIT).map(str::trim)));
    let weight_header = plane_header(header, (WEIGHT_KIND_CARD, Some(planes.weight_kind.name())));
    let mut extensions = Vec::with_capacity(2);
    if let Some(error) = planes.error.as_ref() {
        extensions.push(ImageHdu { data: HduData::F32(error), header: Some(&error_header), extname: PRODUCT_ERROR_EXTNAME, extver: 1 });
    }
    extensions.push(ImageHdu { data: HduData::F32(&planes.weight), header: Some(&weight_header), extname: PRODUCT_WEIGHT_EXTNAME, extver: 1 });
    GLOBAL_CUBE_CACHE.invalidate(&fits_path);
    let written = write_fits_mono_with_extensions(&fits_path, image, Some(header), &extensions);
    invalidate_written(&fits_path);
    written?;
    Ok((png_path, Some(fits_path)))
}

pub fn save_stack(
    result: &StackResult,
    paths: &[String],
    output_dir: &str,
    stem: &str,
    config: &StackConfig,
) -> anyhow::Result<StackOutputs> {
    let reference = reference_header(paths);
    let mut header = derived_output_header(reference.as_ref(), ABPROC_STACKED, OutputValues::Linear);
    let included = included_paths(paths, &result.alignment);
    let rejection = config.rejection_params();
    let notes = stack_frame_notes(result, paths, config);
    stack_output_cards(
        &mut header,
        &StackCards {
            included_paths: &included,
            combine: config.combine,
            rejection: config.rejection.name(),
            normalization: Some(config.normalization.name()),
            drizzle: None,
            provenance: Some(Provenance {
                rejection: &rejection,
                rejection_normalization: config.rejection_normalization.name(),
                sky_reference: None,
                notes: &notes,
            }),
        },
    );
    let (png_path, fits_path) = save_product(&result.image, result.planes.as_ref(), output_dir, stem, &header)?;
    let map_header = derived_output_header(reference.as_ref(), ABPROC_REJECTION, OutputValues::Rescaled);
    let write_map = |map: &Array2<u16>, side: &str| write_rejection_map(map, output_dir, stem, side, &map_header);
    Ok(StackOutputs {
        png_path,
        fits_path,
        rejection_low_fits: result.rejection_low.as_ref().map(|map| write_map(map, "low")).transpose()?,
        rejection_high_fits: result.rejection_high.as_ref().map(|map| write_map(map, "high")).transpose()?,
    })
}

fn drizzled_header(reference: Option<&HduHeader>, scale: f64) -> HduHeader {
    let mut header = derived_output_header(reference, ABPROC_DRIZZLED, OutputValues::Linear);
    for (key, value) in drizzle_wcs_updates(&header, scale) {
        header.set_f64(&key, value);
    }
    rescale_per_pixel_calibration(&mut header, 1.0 / (scale * scale));
    header
}

pub fn save_drizzle(
    result: &DrizzleResult,
    paths: &[String],
    output_dir: &str,
    stem: &str,
    config: &DrizzleConfig,
) -> anyhow::Result<(String, Option<String>)> {
    let mut header = drizzled_header(reference_header(paths).as_ref(), result.output_scale);
    let included = included_paths(paths, &result.alignment);
    let rejection = config.rejection_params();
    let notes: Vec<String> = paths
        .iter()
        .zip(&result.alignment)
        .enumerate()
        .map(|(i, (path, frame))| frame_note(i, path, frame, Vec::new()))
        .collect();
    stack_output_cards(
        &mut header,
        &StackCards {
            included_paths: &included,
            combine: CombineMethod::Mean,
            rejection: config.rejection.name(),
            normalization: None,
            drizzle: Some(DrizzleCards {
                scale: result.output_scale,
                pixfrac: config.pixfrac.clamp(0.1, 1.0),
                kernel: config.kernel.name(),
            }),
            provenance: Some(Provenance {
                rejection: &rejection,
                rejection_normalization: RejectionNormalization::ScaleOffset.name(),
                sky_reference: None,
                notes: &notes,
            }),
        },
    );
    save_product(&result.image, result.planes.as_ref(), output_dir, stem, &header)
}

struct CalibrateInputs<'a> {
    bias: Option<&'a [String]>,
    dark: Option<&'a [String]>,
    flat: Option<&'a [String]>,
    flat_dark: Option<&'a [String]>,
}

fn calibrate_json(
    frame: &CalibratedFrame,
    inputs: &CalibrateInputs,
    png_path: String,
    fits_path: Option<String>,
    elapsed_ms: u64,
) -> serde_json::Value {
    let (rows, cols) = frame.image.dim();
    let stats = compute_image_stats(&frame.image);
    json!({
        RES_PNG_PATH: png_path,
        RES_FITS_PATH: fits_path,
        RES_DIMENSIONS: [cols, rows],
        RES_HAS_BIAS: inputs.bias.is_some(),
        RES_HAS_DARK: inputs.dark.is_some(),
        RES_HAS_FLAT: inputs.flat.is_some(),
        RES_HAS_FLAT_DARK: inputs.flat_dark.is_some_and(|p| !p.is_empty()),
        RES_DARK_SCALE: frame.dark_scale,
        RES_WARNINGS: frame.warnings,
        RES_ELAPSED_MS: elapsed_ms,
        RES_STATS: {
            RES_MIN: stats.min,
            RES_MAX: stats.max,
            RES_MEAN: stats.mean,
            RES_SIGMA: stats.sigma,
        },
    })
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CalibrateRequest {
    pub science_path: String,
    pub output_dir: String,
    pub bias_paths: Option<Vec<String>>,
    pub dark_paths: Option<Vec<String>>,
    pub flat_paths: Option<Vec<String>>,
    pub flat_dark_paths: Option<Vec<String>>,
    pub dark_exposure_ratio: Option<f32>,
}

pub const CALIBRATE_TICK_TOTAL: u64 = 2;

pub fn calibrate(request: &CalibrateRequest, on_stage: StageCallback, preview: PreviewWriter) -> anyhow::Result<serde_json::Value> {
    let t0 = Instant::now();
    ensure_output_dir(&request.output_dir)?;

    let inputs = CalibrateInputs {
        bias: request.bias_paths.as_deref(),
        dark: request.dark_paths.as_deref(),
        flat: request.flat_paths.as_deref(),
        flat_dark: request.flat_dark_paths.as_deref(),
    };
    let calibrated = calibrate_from_paths(
        &request.science_path,
        inputs.bias,
        inputs.dark,
        inputs.flat,
        inputs.flat_dark,
        request.dark_exposure_ratio,
    )?;

    on_stage(STAGE_RENDER);

    preview(&calibrated.image, &preview_path(&request.output_dir, &calibrated_stem(&request.science_path)))?;
    let (png_path, fits_path) = save_calibrated(&calibrated.image, &request.science_path, &request.output_dir)?;
    on_stage(STAGE_SAVE);

    Ok(calibrate_json(&calibrated, &inputs, png_path, fits_path, t0.elapsed().as_millis() as u64))
}

fn write_rejection_map(
    map: &Array2<u16>,
    output_dir: &str,
    stem: &str,
    side: &str,
    header: &HduHeader,
) -> anyhow::Result<String> {
    let path = format!("{}/{}_rejection_{}.fits", output_dir, stem, side);
    let counts = map.mapv(|v| v as f32);
    write_product_fits(&path, &counts, Some(header))?;
    Ok(path)
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StackRequest {
    pub paths: Vec<String>,
    #[serde(default)]
    pub output_dir: String,
    pub sigma_low: Option<f32>,
    pub sigma_high: Option<f32>,
    pub max_iterations: Option<usize>,
    pub align: Option<bool>,
    pub align_method: Option<String>,
    pub name: Option<String>,
    pub weights: Option<Vec<f64>>,
    pub rejection: Option<String>,
    pub combine: Option<String>,
    pub normalization: Option<String>,
    pub rejection_normalization: Option<String>,
    pub winsor_cutoff: Option<f32>,
    pub percentile_low: Option<f32>,
    pub percentile_high: Option<f32>,
    pub minmax_low: Option<usize>,
    pub minmax_high: Option<usize>,
    pub rejection_maps: Option<bool>,
}

impl StackRequest {
    pub fn tick_total(&self) -> u64 {
        run_tick_total(self.paths.len(), self.align.unwrap_or(true))
    }

    pub fn config(&self) -> anyhow::Result<StackConfig> {
        let defaults = StackConfig::default();
        Ok(StackConfig {
            sigma_low: self.sigma_low.unwrap_or(defaults.sigma_low),
            sigma_high: self.sigma_high.unwrap_or(defaults.sigma_high),
            max_iterations: self.max_iterations.unwrap_or(defaults.max_iterations),
            align: self.align.unwrap_or(true),
            align_method: parse::parse_align_method_checked(self.align_method.as_deref())?,
            weights: self.weights.clone(),
            rejection: parse::parse_rejection_method(self.rejection.as_deref())?,
            combine: parse::parse_combine_method(self.combine.as_deref())?,
            normalization: parse::parse_normalization_method(self.normalization.as_deref())?,
            rejection_normalization: parse::parse_rejection_normalization(self.rejection_normalization.as_deref())?,
            winsor_cutoff: self.winsor_cutoff.unwrap_or(defaults.winsor_cutoff),
            percentile_low: self.percentile_low.unwrap_or(defaults.percentile_low),
            percentile_high: self.percentile_high.unwrap_or(defaults.percentile_high),
            minmax_low: self.minmax_low.unwrap_or(defaults.minmax_low),
            minmax_high: self.minmax_high.unwrap_or(defaults.minmax_high),
            rejection_maps: self.rejection_maps.unwrap_or(false),
        })
    }
}

pub fn stack(request: &StackRequest, run: &StackingRun, preview: PreviewWriter) -> anyhow::Result<serde_json::Value> {
    stack_outcome(request, run, preview).map(|outcome| outcome.result)
}

pub fn stack_outcome(request: &StackRequest, run: &StackingRun, preview: PreviewWriter) -> anyhow::Result<StackingOutcome> {
    let t0 = Instant::now();
    ensure_output_dir(&request.output_dir)?;

    let config = request.config()?;

    let result = stack_from_paths_cancellable(&request.paths, &config, run.memory, run.cancelled, run.on_stage)?;

    (run.on_stage)(STAGE_RENDER);

    let stem = output_name(request.name.as_deref(), "stacked");

    preview(&result.image, &preview_path(&request.output_dir, &stem))?;
    let saved = save_stack(&result, &request.paths, &request.output_dir, &stem, &config)?;
    let fits_path = saved.fits_path.clone();

    let stats = compute_image_stats(&result.image);

    (run.on_stage)(STAGE_SAVE);

    let json = stack_json(&result, &config, &request.paths, saved, &stats, t0.elapsed().as_millis() as u64);
    Ok(StackingOutcome {
        result: json,
        frames_combined: result.frame_count,
        frames_excluded: excluded_frames(&request.paths, &result.alignment),
        warnings: result.warnings,
        products: vec![StackingProduct { name: stem, image: result.image, fits_path }],
    })
}

pub fn stack_json(
    result: &StackResult,
    config: &StackConfig,
    paths: &[String],
    saved: StackOutputs,
    stats: &ImageStats,
    elapsed_ms: u64,
) -> serde_json::Value {
    let (rows, cols) = result.image.dim();
    json!({
        RES_PNG_PATH: saved.png_path,
        RES_FITS_PATH: saved.fits_path,
        RES_DIMENSIONS: [cols, rows],
        RES_FRAME_COUNT: result.frame_count,
        RES_REJECTED_PIXELS: result.rejected_pixels,
        RES_OFFSETS: result.offsets.iter().map(|(dy, dx)| json!({RES_DY: dy, RES_DX: dx})).collect::<Vec<_>>(),
        RES_REJECTION: config.rejection.name(),
        RES_COMBINE: config.combine.name(),
        RES_NORMALIZATION: config.normalization.name(),
        RES_REJECTION_NORMALIZATION: config.rejection_normalization.name(),
        RES_NORMALIZATION_APPLIED: result.normalization_applied.iter().map(|(offset, scale)| json!({"offset": offset, "scale": scale})).collect::<Vec<_>>(),
        RES_ALIGNMENT: alignment_json(paths, &result.alignment),
        RES_WEIGHTS_APPLIED: result.weights_applied,
        RES_WARNINGS: result.warnings,
        RES_REJECTION_LOW_FITS: saved.rejection_low_fits,
        RES_REJECTION_HIGH_FITS: saved.rejection_high_fits,
        RES_COMPANION_PLANES: result.planes.as_ref().map(ProductPlanes::summary),
        RES_ELAPSED_MS: elapsed_ms,
        RES_STATS: {
            RES_MIN: stats.min,
            RES_MAX: stats.max,
            RES_MEAN: stats.mean,
            RES_SIGMA: stats.sigma,
        },
    })
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DrizzleRequest {
    pub paths: Vec<String>,
    #[serde(default)]
    pub output_dir: String,
    pub scale: Option<f64>,
    pub pixfrac: Option<f64>,
    pub kernel: Option<String>,
    pub align: Option<bool>,
    pub name: Option<String>,
    pub rejection: Option<String>,
    pub sigma_low: Option<f32>,
    pub sigma_high: Option<f32>,
}

impl DrizzleRequest {
    pub fn tick_total(&self) -> u64 {
        run_tick_total(self.paths.len(), self.align.unwrap_or(true))
    }

    pub fn config(&self) -> anyhow::Result<DrizzleConfig> {
        let defaults = DrizzleConfig::default();
        Ok(DrizzleConfig {
            scale: self.scale.unwrap_or(DEFAULT_DRIZZLE_SCALE),
            pixfrac: self.pixfrac.unwrap_or(DEFAULT_DRIZZLE_PIXFRAC),
            kernel: parse::parse_drizzle_kernel(self.kernel.as_deref())?,
            align: self.align.unwrap_or(true),
            rejection: parse::parse_rejection_method(self.rejection.as_deref())?,
            sigma_low: self.sigma_low.unwrap_or(defaults.sigma_low),
            sigma_high: self.sigma_high.unwrap_or(defaults.sigma_high),
            ..defaults
        })
    }
}

pub fn drizzle_stack(request: &DrizzleRequest, run: &StackingRun, preview: PreviewWriter) -> anyhow::Result<serde_json::Value> {
    drizzle_outcome(request, run, preview).map(|outcome| outcome.result)
}

pub fn drizzle_outcome(request: &DrizzleRequest, run: &StackingRun, preview: PreviewWriter) -> anyhow::Result<StackingOutcome> {
    let t0 = Instant::now();
    ensure_output_dir(&request.output_dir)?;

    let config = request.config()?;

    let result = drizzle_from_paths_cancellable(&request.paths, &config, run.memory, run.cancelled, run.on_stage)?;

    (run.on_stage)(STAGE_RENDER);

    let stem = output_name(request.name.as_deref(), "drizzled");

    preview(&result.image, &preview_path(&request.output_dir, &stem))?;
    let saved = save_drizzle(&result, &request.paths, &request.output_dir, &stem, &config)?;
    let fits_path = saved.1.clone();

    let stats = compute_image_stats(&result.image);

    (run.on_stage)(STAGE_SAVE);

    let json = drizzle_json(&result, &request.paths, saved, &stats, t0.elapsed().as_millis() as u64);
    Ok(StackingOutcome {
        result: json,
        frames_combined: result.frame_count,
        frames_excluded: excluded_frames(&request.paths, &result.alignment),
        warnings: result.warnings,
        products: vec![StackingProduct { name: stem, image: result.image, fits_path }],
    })
}

pub fn drizzle_json(
    result: &DrizzleResult,
    paths: &[String],
    (png_path, fits_path): (String, Option<String>),
    stats: &ImageStats,
    elapsed_ms: u64,
) -> serde_json::Value {
    let (rows, cols) = result.image.dim();
    json!({
        RES_PNG_PATH: png_path,
        RES_FITS_PATH: fits_path,
        RES_DIMENSIONS: [cols, rows],
        RES_FRAME_COUNT: result.frame_count,
        RES_REJECTED_PIXELS: result.rejected_pixels,
        RES_SCALE: result.output_scale,
        RES_ALIGNMENT: alignment_json(paths, &result.alignment),
        RES_WARNINGS: result.warnings,
        RES_COMPANION_PLANES: result.planes.as_ref().map(ProductPlanes::summary),
        RES_ELAPSED_MS: elapsed_ms,
        RES_STATS: {
            RES_MIN: stats.min,
            RES_MAX: stats.max,
            RES_MEAN: stats.mean,
            RES_SIGMA: stats.sigma,
        },
    })
}

#[cfg(test)]
#[path = "companion_planes_tests.rs"]
mod companion_planes_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::stacking::calibration::{drizzle_from_paths, stack_from_paths};
    use crate::types::constants::{
        HEADER_COMBINE_METHOD, HEADER_DRIZZLE_SCALE, HEADER_NCOMBINE, HEADER_NORMALIZATION_METHOD,
        HEADER_REJECTION_METHOD, HEADER_TOTEXP,
    };

    #[test]
    fn output_names_stay_inside_the_output_directory() {
        assert_eq!(output_name(Some("../evil"), "stacked"), "_evil");
        assert_eq!(output_name(Some("a b/c\\d"), "stacked"), "a_b_c_d");
        assert_eq!(output_name(Some(".."), "stacked"), "stacked");
        assert_eq!(output_name(Some(""), "drizzled"), "drizzled");
        assert_eq!(output_name(None, "drizzled"), "drizzled");
        assert_eq!(output_name(Some("M31_stack3_20260924-101010-123"), "stacked"), "M31_stack3_20260924-101010-123");
    }

    #[test]
    fn alignment_report_names_each_input_path() {
        let paths = vec!["a.fits".to_string(), "b.fits".to_string()];
        let alignment = vec![
            FrameAlignment::reference(),
            FrameAlignment {
                method: "phase_correlation_identity".into(),
                confidence: Some(2.5),
                included: false,
                ..FrameAlignment::unaligned()
            },
        ];
        let report = alignment_json(&paths, &alignment);
        assert_eq!(report.len(), 2);
        assert_eq!(report[0][RES_PATH], "a.fits");
        assert_eq!(report[0][RES_CONFIDENCE], serde_json::Value::Null);
        assert_eq!(report[1][RES_METHOD_USED], "phase_correlation_identity");
        assert_eq!(report[1][RES_INCLUDED], false);
        assert_eq!(report[1][RES_CONFIDENCE], 2.5);
    }

    #[test]
    fn alignment_report_carries_the_star_match_rejection() {
        let paths = vec!["a.fits".to_string(), "b.fits".to_string()];
        let alignment = vec![
            FrameAlignment::reference(),
            FrameAlignment {
                method: "identity".into(),
                confidence: Some(0.0),
                included: false,
                rejection: Some("reflection (det=-1.000) rejected".into()),
                ..FrameAlignment::unaligned()
            },
        ];
        let report = alignment_json(&paths, &alignment);
        assert_eq!(report[0]["star_match_rejection"], serde_json::Value::Null, "{report:?}");
        assert_eq!(report[1]["star_match_rejection"], "reflection (det=-1.000) rejected", "{report:?}");
    }

    #[test]
    fn rejection_map_is_written_as_float_counts_next_to_the_stack() {
        let dir = tempfile::tempdir().unwrap();
        let map = Array2::from_shape_vec((2, 3), vec![0u16, 1, 2, 65535, 4, 5]).unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let header = derived_output_header(None, ABPROC_REJECTION, OutputValues::Rescaled);
        let path = write_rejection_map(&map, &out, "stacked", "high", &header).unwrap();
        assert!(path.ends_with("/stacked_rejection_high.fits"));
        let back = crate::infra::fits::reader::load_fits_image(&path).unwrap();
        assert_eq!(back.dim(), (2, 3));
        let mut values: Vec<f32> = back.iter().copied().collect();
        values.sort_by(crate::math::median::f32_cmp);
        assert_eq!(values, vec![0.0, 1.0, 2.0, 4.0, 5.0, 65535.0]);
    }

    fn solved_header(crpix1: &str) -> HduHeader {
        let mut header = HduHeader::empty();
        for (key, value) in [
            ("CTYPE1", "RA---TAN"),
            ("CTYPE2", "DEC--TAN"),
            ("CRVAL1", "83.8"),
            ("CRVAL2", "-5.4"),
            ("CRPIX1", crpix1),
            ("CRPIX2", "4.5"),
            ("CD1_1", "-0.0001"),
            ("CD1_2", "0.0"),
            ("CD2_1", "0.0"),
            ("CD2_2", "0.0001"),
            ("EXPTIME", "300"),
            ("BUNIT", "MJy/sr"),
            ("PIXAR_SR", "2.0E-13"),
            ("SATURATE", "60000"),
        ] {
            header.set(key, value.to_string());
        }
        header
    }

    fn write_frame(dir: &tempfile::TempDir, name: &str, level: f32, header: &HduHeader) -> String {
        let path = dir.path().join(name).to_str().unwrap().replace('\\', "/");
        let frame = Array2::from_shape_fn((8, 8), |(y, x)| level + ((y * 3 + x * 5) % 7) as f32);
        crate::infra::fits::writer::write_fits_mono(&path, &frame, Some(header)).unwrap();
        path
    }

    fn write_constant(dir: &tempfile::TempDir, name: &str, value: f32, cards: &[(&str, &str)]) -> String {
        let path = dir.path().join(name).to_str().unwrap().replace('\\', "/");
        let mut header = HduHeader::empty();
        for (k, v) in cards {
            header.set(k, (*v).to_string());
        }
        let frame = Array2::from_elem((8, 8), value);
        crate::infra::fits::writer::write_fits_mono(&path, &frame, Some(&header)).unwrap();
        path
    }

    fn exposure_header(exptime: &str) -> HduHeader {
        let mut header = solved_header("3.5");
        header.set("EXPTIME", exptime.to_string());
        header
    }

    fn written_header(path: Option<&str>) -> HduHeader {
        crate::infra::fits::reader::read_primary_header(path.expect("a FITS path")).unwrap()
    }

    fn text<'a>(header: &'a HduHeader, key: &str) -> Option<&'a str> {
        header.get(key).map(str::trim)
    }

    fn history(header: &HduHeader) -> Vec<String> {
        header.cards.iter().filter(|(k, _)| k.trim() == "HISTORY").map(|(_, v)| v.clone()).collect()
    }

    fn calibrate(
        science: &str,
        bias: &[String],
        darks: &[String],
        ratio: Option<f32>,
    ) -> anyhow::Result<CalibratedFrame> {
        let some = |paths: &[String]| (!paths.is_empty()).then(|| paths.to_vec());
        calibrate_from_paths(science, some(bias).as_deref(), some(darks).as_deref(), None, None, ratio)
    }

    #[test]
    fn the_drizzle_request_and_the_engine_share_one_pair_of_defaults() {
        let request = DrizzleRequest::default().config().unwrap();
        let engine = DrizzleConfig::default();
        assert_eq!((request.scale, request.pixfrac), (DEFAULT_DRIZZLE_SCALE, DEFAULT_DRIZZLE_PIXFRAC));
        assert_eq!((engine.scale, engine.pixfrac), (DEFAULT_DRIZZLE_SCALE, DEFAULT_DRIZZLE_PIXFRAC));
        assert_eq!((DEFAULT_DRIZZLE_SCALE, DEFAULT_DRIZZLE_PIXFRAC), (2.0, 0.7));
    }

    #[test]
    fn calibrate_marks_every_step_its_progress_announces() {
        let dir = tempfile::tempdir().unwrap();
        let output_dir = dir.path().to_str().unwrap().replace('\\', "/");
        let science_path = write_frame(&dir, "science.fits", 100.0, &solved_header("3.5"));
        let marked = std::sync::Mutex::new(Vec::new());
        let on_stage = |stage: &str| marked.lock().unwrap().push(stage.to_string());
        let request = CalibrateRequest { science_path, output_dir, ..CalibrateRequest::default() };

        super::calibrate(&request, &on_stage, &|_, _| Ok(())).unwrap();

        let marked = marked.into_inner().unwrap();
        assert_eq!(marked.len() as u64, CALIBRATE_TICK_TOTAL, "the progress bar announces {CALIBRATE_TICK_TOTAL} steps and Calibrate marks {marked:?}");
    }

    #[test]
    fn calibrated_fits_keeps_the_science_wcs_and_units() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let science = write_frame(&dir, "science.fits", 100.0, &solved_header("3.5"));
        let calibrated = calibrate_from_paths(&science, None, None, None, None, None).unwrap().image;

        let (_, fits) = save_calibrated(&calibrated, &science, &out).unwrap();
        let header = written_header(fits.as_deref());
        assert_eq!(text(&header, "CTYPE1"), Some("RA---TAN"), "WCS dropped from the calibrated frame");
        assert_eq!(header.get_f64("CRPIX1"), Some(3.5));
        assert_eq!(header.get_f64("EXPTIME"), Some(300.0));
        assert_eq!(text(&header, "BUNIT"), Some("MJy/sr"));
        assert_eq!(text(&header, "ABPROC"), Some(ABPROC_CALIBRATED));
    }

    #[test]
    fn stacked_fits_and_rejection_maps_carry_the_reference_frame_wcs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths = vec![
            write_frame(&dir, "a.fits", 100.0, &solved_header("3.5")),
            write_frame(&dir, "b.fits", 102.0, &solved_header("9.5")),
            write_frame(&dir, "c.fits", 101.0, &solved_header("9.5")),
        ];
        let config = StackConfig { align: false, rejection_maps: true, ..StackConfig::default() };
        let result = stack_from_paths(&paths, &config, None).unwrap();

        let saved = save_stack(&result, &paths, &out, "stacked", &config).unwrap();
        let stacked = written_header(saved.fits_path.as_deref());
        assert_eq!(stacked.get_f64("CRPIX1"), Some(3.5), "the stack must carry the reference frame's WCS");
        assert_eq!(text(&stacked, "CTYPE2"), Some("DEC--TAN"));
        assert_eq!(text(&stacked, "BUNIT"), Some("MJy/sr"));
        assert_eq!(text(&stacked, "ABPROC"), Some(ABPROC_STACKED));

        for map in [saved.rejection_low_fits.as_deref(), saved.rejection_high_fits.as_deref()] {
            let header = written_header(map);
            assert_eq!(header.get_f64("CRPIX1"), Some(3.5));
            assert!(header.get("BUNIT").is_none(), "a count map is not in the frame's flux unit");
            assert_eq!(text(&header, "ABPROC"), Some(ABPROC_REJECTION));
        }
    }

    #[test]
    fn drizzled_header_rescales_the_wcs_and_the_per_pixel_calibration() {
        let mut source = solved_header("3.5");
        source.set("ZP", "25.0".to_string());
        source.set("ZPTMAG", "24.0".to_string());
        let header = drizzled_header(Some(&source), 2.0);
        let area_shift = 2.5 * 4f64.log10();
        assert!(header.get_f64("ZP").is_some_and(|zp| (zp - (25.0 + area_shift)).abs() < 1e-9), "ZP {:?}", header.get("ZP"));
        assert!(header.get_f64("ZPTMAG").is_some_and(|zp| (zp - (24.0 + area_shift)).abs() < 1e-9), "ZPTMAG {:?}", header.get("ZPTMAG"));
        assert_eq!(header.get_f64("CRPIX1"), Some(6.5));
        assert_eq!(header.get_f64("CRPIX2"), Some(8.5));
        assert_eq!(header.get_f64("CD1_1"), Some(-0.00005));
        assert_eq!(header.get_f64("CD2_2"), Some(0.00005));
        assert_eq!(header.get_f64("CRVAL1"), Some(83.8));
        assert_eq!(header.get_f64("PIXAR_SR"), Some(5.0e-14));
        assert!(header.get("SATURATE").is_none());
        assert_eq!(text(&header, "BUNIT"), Some("MJy/sr"));
        assert_eq!(text(&header, "ABPROC"), Some(ABPROC_DRIZZLED));
    }

    #[test]
    fn drizzled_fits_uses_the_applied_scale_for_its_wcs() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths = vec![
            write_frame(&dir, "d1.fits", 100.0, &solved_header("3.5")),
            write_frame(&dir, "d2.fits", 100.0, &solved_header("3.5")),
        ];
        let config = DrizzleConfig { scale: 1.5, align: false, ..DrizzleConfig::default() };
        let result = drizzle_from_paths(&paths, &config, None).unwrap();

        let (_, fits) = save_drizzle(&result, &paths, &out, "drizzled", &config).unwrap();
        let header = written_header(fits.as_deref());
        assert_eq!(result.output_dims, (12, 12));
        assert_eq!(header.get_f64("CRPIX1"), Some(5.0));
        assert_eq!(text(&header, "CTYPE1"), Some("RA---TAN"));
        assert_eq!(text(&header, "ABPROC"), Some(ABPROC_DRIZZLED));
    }

    #[test]
    fn stacked_fits_carries_ncombine_totexp_and_combine_cards() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths = vec![
            write_frame(&dir, "a.fits", 100.0, &exposure_header("300")),
            write_frame(&dir, "b.fits", 102.0, &exposure_header("300")),
            write_frame(&dir, "c.fits", 101.0, &exposure_header("300")),
        ];
        let config = StackConfig { align: false, ..StackConfig::default() };
        let result = stack_from_paths(&paths, &config, None).unwrap();

        let saved = save_stack(&result, &paths, &out, "stacked", &config).unwrap();
        let header = written_header(saved.fits_path.as_deref());
        assert_eq!(header.get_i64(HEADER_NCOMBINE), Some(3));
        assert_eq!(header.get_f64(HEADER_TOTEXP), Some(900.0));
        assert_eq!(header.get_f64("EXPTIME"), Some(300.0));
        assert_eq!(text(&header, HEADER_COMBINE_METHOD), Some("mean"));
        assert_eq!(text(&header, HEADER_REJECTION_METHOD), Some("sigma_clip"));
        assert_eq!(text(&header, HEADER_NORMALIZATION_METHOD), Some("additive_scaling"));
        assert_eq!(header.get(HEADER_DRIZZLE_SCALE), None);
        let notes = history(&header);
        assert!(notes.iter().any(|h| h.starts_with("AstroBurst stack: 3 frames")), "{notes:?}");
    }

    #[test]
    fn totexp_sums_only_included_frames() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths = vec![
            write_frame(&dir, "a.fits", 100.0, &exposure_header("300")),
            write_frame(&dir, "b.fits", 102.0, &exposure_header("300")),
            write_frame(&dir, "c.fits", 101.0, &exposure_header("300")),
        ];
        let result = StackResult {
            image: Array2::from_elem((8, 8), 100.0),
            frame_count: 2,
            rejected_pixels: 0,
            offsets: vec![(0, 0); 3],
            rejection_low: None,
            rejection_high: None,
            normalization_applied: Vec::new(),
            weights_applied: vec![None; 3],
            alignment: vec![
                FrameAlignment::reference(),
                FrameAlignment {
                    method: "phase_correlation".into(),
                    confidence: Some(0.1),
                    included: false,
                    ..FrameAlignment::unaligned()
                },
                FrameAlignment { method: "phase_correlation".into(), confidence: Some(0.9), ..FrameAlignment::unaligned() },
            ],
            warnings: Vec::new(),
            planes: None,
        };
        let config = StackConfig::default();

        let saved = save_stack(&result, &paths, &out, "stacked", &config).unwrap();
        let header = written_header(saved.fits_path.as_deref());
        assert_eq!(header.get_i64(HEADER_NCOMBINE), Some(2));
        assert_eq!(header.get_f64(HEADER_TOTEXP), Some(600.0));
        assert!(history(&header).iter().any(|h| h.starts_with("AstroBurst stack: 2 frames")), "{:?}", history(&header));
    }

    #[test]
    fn drizzled_fits_carries_ncombine_abcomb_mean_and_abdrzscl() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths: Vec<String> = (0..4)
            .map(|i| write_frame(&dir, &format!("d{i}.fits"), 100.0, &exposure_header("300")))
            .collect();
        let config = DrizzleConfig { scale: 2.0, align: false, ..DrizzleConfig::default() };
        let result = drizzle_from_paths(&paths, &config, None).unwrap();

        let (_, fits) = save_drizzle(&result, &paths, &out, "drizzled", &config).unwrap();
        let header = written_header(fits.as_deref());
        assert_eq!(header.get_i64(HEADER_NCOMBINE), Some(4));
        assert_eq!(text(&header, HEADER_COMBINE_METHOD), Some("mean"));
        assert_eq!(header.get_f64(HEADER_DRIZZLE_SCALE), Some(2.0));
        assert_eq!(header.get(HEADER_NORMALIZATION_METHOD), None);
        assert_eq!(header.get_f64(HEADER_TOTEXP), Some(1200.0));
        let notes = history(&header);
        assert!(
            notes.iter().any(|h| *h == "AstroBurst drizzle: 4 frames, scale 2, pixfrac 0.7, square"),
            "{notes:?}"
        );
    }

    #[test]
    fn calibration_tab_derives_the_dark_scale_from_exposures_with_bias() {
        let dir = tempfile::tempdir().unwrap();
        let science = write_frame(&dir, "light.fits", 1000.0, &exposure_header("120"));
        let darks: Vec<String> = (0..2)
            .map(|i| write_constant(&dir, &format!("dark{i}.fits"), 500.0, &[("EXPTIME", "300"), ("IMAGETYP", "Dark")]))
            .collect();
        let bias: Vec<String> = (0..2)
            .map(|i| write_constant(&dir, &format!("bias{i}.fits"), 100.0, &[("EXPTIME", "0"), ("IMAGETYP", "Bias")]))
            .collect();

        let frame = calibrate(&science, &bias, &darks, None).unwrap();
        assert_eq!(frame.dark_scale, 0.4);
        assert!(frame.warnings.is_empty(), "{:?}", frame.warnings);
        let raw = crate::infra::fits::reader::load_fits_image(&science).unwrap();
        for (calibrated, raw) in frame.image.iter().zip(raw.iter()) {
            let expected = raw - 100.0 - 0.4 * (500.0 - 100.0);
            assert!((calibrated - expected).abs() < 1e-3, "{calibrated} vs {expected}");
        }

        let inputs = CalibrateInputs { bias: Some(&bias), dark: Some(&darks), flat: None, flat_dark: Some(&[]) };
        let json = calibrate_json(&frame, &inputs, "out.png".into(), None, 3);
        let reported = json[RES_DARK_SCALE].as_f64().expect("dark_scale is a number");
        assert!((reported - 0.4).abs() < 1e-6, "{reported}");
        assert_eq!(json[RES_WARNINGS], json!([]));
        assert_eq!(json[RES_HAS_FLAT_DARK], false);
        assert_eq!(json[RES_HAS_DARK], true);
    }

    #[test]
    fn calibration_tab_refuses_a_manual_ratio_without_bias() {
        let dir = tempfile::tempdir().unwrap();
        let science = write_frame(&dir, "light.fits", 1000.0, &exposure_header("120"));
        let darks = vec![write_constant(&dir, "dark0.fits", 500.0, &[("EXPTIME", "300")])];

        let err = calibrate(&science, &[], &darks, Some(0.4)).unwrap_err().to_string();
        assert_eq!(
            err,
            "A dark exposure ratio of 0.4 needs a master bias: without one the master dark still contains the bias level and cannot be scaled. Add bias frames or leave the ratio at 1."
        );
        assert_eq!(calibrate(&science, &[], &darks, Some(1.0)).unwrap().dark_scale, 1.0);
    }

    #[test]
    fn calibration_tab_warns_when_light_and_dark_exposures_differ_without_bias() {
        let dir = tempfile::tempdir().unwrap();
        let science = write_frame(&dir, "light.fits", 1000.0, &exposure_header("120"));
        let darks: Vec<String> = (0..2)
            .map(|i| write_constant(&dir, &format!("dark{i}.fits"), 500.0, &[("EXPTIME", "300")]))
            .collect();

        let frame = calibrate(&science, &[], &darks, None).unwrap();
        assert_eq!(frame.dark_scale, 1.0);
        assert_eq!(
            frame.warnings,
            vec!["lights are 120 s but the darks are 300 s and there is no master bias, so the dark cannot be scaled; the lights get the unscaled 300 s dark. Add bias frames or darks of 120 s.".to_string()]
        );
        for (calibrated, raw) in frame.image.iter().zip(crate::infra::fits::reader::load_fits_image(&science).unwrap().iter()) {
            assert!((calibrated - (raw - 500.0)).abs() < 1e-3, "{calibrated} vs {}", raw - 500.0);
        }

        let same = write_frame(&dir, "light300.fits", 1000.0, &exposure_header("300"));
        assert!(calibrate(&same, &[], &darks, None).unwrap().warnings.is_empty());
    }

    #[test]
    fn calibration_tab_subtracts_the_dark_group_nearest_the_science_temperature() {
        let dir = tempfile::tempdir().unwrap();
        let science = write_constant(&dir, "light.fits", 500.0, &[("EXPTIME", "120"), ("CCD-TEMP", "-9.5")]);
        let darks: Vec<String> = (0..10)
            .map(|i| {
                let (level, temp) = if i < 5 { (20.0, "-20.0") } else { (60.0, "-10.0") };
                write_constant(&dir, &format!("dark{i}.fits"), level, &[("EXPTIME", "120"), ("CCD-TEMP", temp)])
            })
            .collect();

        let frame = calibrate(&science, &[], &darks, None).unwrap();
        assert_eq!(frame.dark_scale, 1.0);
        assert!(frame.warnings.is_empty(), "{:?}", frame.warnings);
        for &v in frame.image.iter() {
            assert!((v - 440.0).abs() < 5.0, "pixel {v}: the -9.5 C science frame must get the -10 C dark group (level 60)");
        }
    }

    #[test]
    fn stack_response_reports_the_effective_weights() {
        let result = StackResult {
            image: Array2::from_elem((2, 2), 1.0),
            frame_count: 2,
            rejected_pixels: 0,
            offsets: vec![(0, 0); 3],
            rejection_low: None,
            rejection_high: None,
            normalization_applied: vec![(0.0, 1.0), (0.0, 2.0)],
            weights_applied: vec![Some(0.4), None, Some(1.6)],
            alignment: vec![
                FrameAlignment::reference(),
                FrameAlignment {
                    method: "phase_correlation".into(),
                    confidence: Some(0.1),
                    included: false,
                    ..FrameAlignment::unaligned()
                },
                FrameAlignment::unaligned(),
            ],
            warnings: Vec::new(),
            planes: None,
        };
        let paths = vec!["a.fits".to_string(), "b.fits".to_string(), "c.fits".to_string()];
        let saved = StackOutputs {
            png_path: "stacked.png".into(),
            fits_path: Some("stacked.fits".into()),
            rejection_low_fits: None,
            rejection_high_fits: None,
        };
        let stats = compute_image_stats(&result.image);
        let json = stack_json(&result, &StackConfig::default(), &paths, saved, &stats, 5);
        assert_eq!(json[RES_WEIGHTS_APPLIED], json!([0.4, null, 1.6]));
        assert_eq!(json[RES_FRAME_COUNT], 2);
        assert_eq!(json[RES_ALIGNMENT][1][RES_INCLUDED], false);
    }

    const WFPC2_MOSAICS: [&str; 3] = [
        "C:/astrokit/exampleFits/sample-data/502nmos.fits",
        "C:/astrokit/exampleFits/sample-data/656nmos.fits",
        "C:/astrokit/exampleFits/sample-data/673nmos.fits",
    ];

    #[test]
    #[ignore = "reads the WFPC2 mosaics at C:/astrokit/exampleFits/sample-data"]
    fn real_data_wfpc2_stack_writes_ncombine_and_totexp() {
        if WFPC2_MOSAICS.iter().any(|p| !std::path::Path::new(p).exists()) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths: Vec<String> = WFPC2_MOSAICS.iter().map(|p| p.to_string()).collect();
        let config = StackConfig { align: false, ..StackConfig::default() };
        let result = stack_from_paths(&paths, &config, None).unwrap();
        assert_eq!(result.frame_count, 3);

        let saved = save_stack(&result, &paths, &out, "wfpc2_stack", &config).unwrap();
        let header = written_header(saved.fits_path.as_deref());
        assert_eq!(header.get_i64(HEADER_NCOMBINE), Some(3), "the input NCOMBINE=2 has no ABCOMB and must be overwritten");
        assert_eq!(header.get_f64(HEADER_TOTEXP), Some(3300.0));
        assert_eq!(header.get_f64("EXPTIME"), Some(1100.0));
        assert_eq!(text(&header, HEADER_COMBINE_METHOD), Some("mean"));
    }

    fn write_blob_frames(dir: &tempfile::TempDir, count: usize) -> Vec<String> {
        (0..count)
            .map(|i| {
                let path = dir.path().join(format!("blob{i}.fits")).to_str().unwrap().to_string();
                let frame = Array2::from_shape_fn((96, 96), |(y, x)| {
                    let d2 = (y as f32 - 40.0).powi(2) + (x as f32 - 52.0).powi(2);
                    100.0 + i as f32 + 1000.0 * (-d2 / 18.0).exp()
                });
                crate::infra::fits::writer::write_fits_mono(&path, &frame, None).unwrap();
                path
            })
            .collect()
    }

    #[test]
    fn tick_totals_cover_every_tick() {
        use crate::core::stacking::calibration::{drizzle_frames_staged, stack_frames_staged};
        use crate::core::stacking::never_cancelled;
        use std::sync::atomic::{AtomicU64, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let paths = write_blob_frames(&dir, 4);
        for align in [true, false] {
            let ticks = AtomicU64::new(0);
            let count = |_: &str| {
                ticks.fetch_add(1, Ordering::Relaxed);
            };
            let config = StackConfig { align, ..StackConfig::default() };
            let stacked = stack_frames_staged(&paths, &config, &never_cancelled, &count).unwrap();
            assert_eq!(stacked.frame_count, 4, "align {align}");
            assert_eq!(run_tick_total(4, align), ticks.swap(0, Ordering::Relaxed) + 2, "stack, align {align}");

            let config = DrizzleConfig { align, scale: 1.0, ..DrizzleConfig::default() };
            let drizzled = drizzle_frames_staged(&paths, &config, &never_cancelled, &count).unwrap();
            assert_eq!(drizzled.frame_count, 4, "align {align}");
            assert_eq!(run_tick_total(4, align), ticks.load(Ordering::Relaxed) + 2, "drizzle, align {align}");
        }
    }

    #[test]
    fn min_max_counts_are_refused_before_any_frame_is_loaded() {
        let paths = vec!["missing_1.fits".to_string(), "missing_2.fits".to_string(), "missing_3.fits".to_string()];
        let minmax = |low, high| StackConfig {
            rejection: crate::types::stacking::RejectionMethod::MinMax,
            minmax_low: low,
            minmax_high: high,
            ..StackConfig::default()
        };
        let err = stack_from_paths(&paths, &minmax(usize::MAX, 1), None).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");
        let err = stack_from_paths(&paths, &minmax(2, 1), None).unwrap_err().to_string();
        assert!(err.contains("needs more than 3 frames"), "{err}");
        let err = stack_from_paths(&paths, &minmax(1, 1), None).unwrap_err().to_string();
        assert!(!err.contains("Min/max"), "{err}");
    }

    const RECORD_DERIVED_HEADER_FIXTURES: &str = "ASTROBURST_WRITE_DERIVED_HEADER_FIXTURES";

    fn golden_frame_header() -> HduHeader {
        let mut header = exposure_header("300");
        for (key, value) in [
            ("EXTNAME", "SCI"),
            ("DATAMIN", "0"),
            ("WCSAXES", "3"),
            ("CTYPE3", "WAVE"),
            ("CD3_3", "1.0E-09"),
            ("PC1_3", "0.0"),
            ("PV2_1", "45.0"),
            ("TELESCOP", "JWST"),
            ("FILTER", "F200W"),
            ("PHOTMJSR", "1.5"),
            ("ZP", "25.0"),
            ("ZPTMAG", "24.0"),
            ("EGAIN", "0.25"),
            ("NCOMBINE", "2"),
            ("CHECKSUM", "abc"),
        ] {
            header.set(key, value.to_string());
        }
        header.cards.push(("HISTORY".to_string(), "flat-fielded".to_string()));
        header
    }

    fn fits_cards(path: Option<&str>) -> Vec<String> {
        let version = format!("AstroBurst {}", env!("CARGO_PKG_VERSION"));
        std::fs::read(path.expect("a FITS path"))
            .unwrap()
            .chunks(80)
            .map(|card| String::from_utf8_lossy(card).trim_end().replace(&version, "AstroBurst {version}"))
            .take_while(|card| card != "END")
            .collect()
    }

    #[test]
    fn stack_and_drizzle_fits_cards_equal_the_cards_captured_before_the_derived_header_move() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths = vec![
            write_frame(&dir, "a.fits", 100.0, &golden_frame_header()),
            write_frame(&dir, "b.fits", 102.0, &golden_frame_header()),
            write_frame(&dir, "c.fits", 101.0, &golden_frame_header()),
        ];
        let config = StackConfig { align: false, rejection_maps: true, ..StackConfig::default() };
        let stacked = stack_from_paths(&paths, &config, None).unwrap();
        let saved = save_stack(&stacked, &paths, &out, "stacked", &config).unwrap();
        let drizzle = DrizzleConfig { scale: 2.0, align: false, ..DrizzleConfig::default() };
        let drizzled = drizzle_from_paths(&paths, &drizzle, None).unwrap();
        let (_, drizzled_fits) = save_drizzle(&drizzled, &paths, &out, "drizzled", &drizzle).unwrap();

        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/derived_header");
        let record = std::env::var_os(RECORD_DERIVED_HEADER_FIXTURES).is_some_and(|value| value == "1");
        let mut missing = Vec::new();
        for (name, fits) in [
            ("stack.txt", saved.fits_path),
            ("stack_rejection_low.txt", saved.rejection_low_fits),
            ("drizzle.txt", drizzled_fits),
        ] {
            let actual = fits_cards(fits.as_deref());
            let path = fixtures.join(name);
            match std::fs::read_to_string(&path) {
                Ok(expected) => assert_eq!(expected.lines().collect::<Vec<_>>(), actual, "{name}"),
                Err(_) => {
                    if record {
                        std::fs::create_dir_all(&fixtures).unwrap();
                        std::fs::write(&path, actual.join("\n") + "\n").unwrap();
                    }
                    missing.push(name);
                }
            }
        }
        let next_step = if record {
            "wrote the cards of this run, run again to compare".to_owned()
        } else {
            format!("restore it from version control, or record the cards of this run with {RECORD_DERIVED_HEADER_FIXTURES}=1")
        };
        assert!(missing.is_empty(), "no fixture for {missing:?}: {next_step}");
    }

    fn dark_and_bias_frames(dir: &tempfile::TempDir, dark_exposure: &str) -> (Vec<String>, Vec<String>) {
        let darks = (0..2)
            .map(|i| write_constant(dir, &format!("dark{i}.fits"), 500.0, &[("EXPTIME", dark_exposure), ("IMAGETYP", "Dark")]))
            .collect();
        let bias = (0..2)
            .map(|i| write_constant(dir, &format!("bias{i}.fits"), 100.0, &[("EXPTIME", "0"), ("IMAGETYP", "Bias")]))
            .collect();
        (darks, bias)
    }

    #[test]
    fn calibration_tab_scales_a_long_dark_down_to_a_short_light_by_the_exposure_ratio() {
        let dir = tempfile::tempdir().unwrap();
        let science = write_frame(&dir, "light.fits", 1000.0, &exposure_header("10"));
        let (darks, bias) = dark_and_bias_frames(&dir, "300");

        let frame = calibrate(&science, &bias, &darks, None).unwrap();
        let ratio = 10.0f32 / 300.0;
        assert!((frame.dark_scale - ratio).abs() < 1e-6, "dark scale {} for a 10 s light and 300 s darks", frame.dark_scale);
        assert!(frame.warnings.is_empty(), "{:?}", frame.warnings);
        let raw = crate::infra::fits::reader::load_fits_image(&science).unwrap();
        for (calibrated, raw) in frame.image.iter().zip(raw.iter()) {
            let expected = raw - 100.0 - ratio * (500.0 - 100.0);
            assert!((calibrated - expected).abs() < 1e-3, "{calibrated} vs {expected}");
        }
    }

    #[test]
    fn calibration_tab_warns_when_the_dark_scale_is_limited() {
        let dir = tempfile::tempdir().unwrap();
        let science = write_frame(&dir, "light.fits", 30000.0, &exposure_header("1800"));
        let (darks, bias) = dark_and_bias_frames(&dir, "60");

        let frame = calibrate(&science, &bias, &darks, None).unwrap();
        assert_eq!(frame.dark_scale, 20.0);
        assert!(
            frame.warnings.iter().any(|w| w.contains("exposure ratio 30") && w.contains("limited to 20")),
            "{:?}",
            frame.warnings
        );
    }

    fn history_text(header: &HduHeader) -> String {
        history(header).join(" ")
    }

    #[test]
    fn stacked_fits_records_the_rejection_parameters_weights_and_normalization_terms() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths = vec![
            write_frame(&dir, "a.fits", 100.0, &exposure_header("300")),
            write_frame(&dir, "b.fits", 102.0, &exposure_header("300")),
            write_frame(&dir, "c.fits", 101.0, &exposure_header("300")),
        ];
        let config = StackConfig {
            align: false,
            sigma_low: 2.0,
            sigma_high: 2.5,
            weights: Some(vec![1.0, 2.0, 3.0]),
            normalization: crate::types::stacking::NormalizationMethod::Additive,
            ..StackConfig::default()
        };
        let result = stack_from_paths(&paths, &config, None).unwrap();

        let saved = save_stack(&result, &paths, &out, "stacked", &config).unwrap();
        let header = written_header(saved.fits_path.as_deref());
        assert_eq!(header.get_f64("ABSIGLO"), Some(2.0));
        assert_eq!(header.get_f64("ABSIGHI"), Some(2.5));
        assert_eq!(header.get_i64("ABREJITR"), Some(5));
        assert_eq!(text(&header, "ABREJNRM"), Some("scale_offset"));
        let notes = history_text(&header);
        for expected in [
            "AstroBurst frame 1: a.fits weight=1 norm_offset=0 norm_scale=1 align=reference",
            "AstroBurst frame 2: b.fits weight=2 norm_offset=-2 norm_scale=1 align=none",
            "AstroBurst frame 3: c.fits weight=3 norm_offset=-1 norm_scale=1 align=none",
        ] {
            assert!(notes.contains(expected), "missing {expected:?} in {notes}");
        }
    }

    #[test]
    fn drizzled_fits_records_the_rejection_parameters_and_each_frame() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap().replace('\\', "/");
        let paths: Vec<String> = (0..3)
            .map(|i| write_frame(&dir, &format!("d{i}.fits"), 100.0, &exposure_header("300")))
            .collect();
        let config = DrizzleConfig { scale: 2.0, align: false, sigma_low: 2.5, ..DrizzleConfig::default() };
        let result = drizzle_from_paths(&paths, &config, None).unwrap();

        let (_, fits) = save_drizzle(&result, &paths, &out, "drizzled", &config).unwrap();
        let header = written_header(fits.as_deref());
        assert_eq!(header.get_f64("ABSIGLO"), Some(2.5));
        assert_eq!(header.get_f64("ABSIGHI"), Some(3.0));
        assert_eq!(header.get_i64("ABREJITR"), Some(5));
        assert_eq!(text(&header, "ABREJNRM"), Some("scale_offset"));
        assert_eq!(header.get_f64("ABDRZPXF"), Some(0.7));
        assert_eq!(text(&header, "ABDRZKRN"), Some("square"));
        let notes = history_text(&header);
        for expected in ["AstroBurst frame 1: d0.fits align=reference", "AstroBurst frame 3: d2.fits align=none"] {
            assert!(notes.contains(expected), "missing {expected:?} in {notes}");
        }
    }

    #[test]
    fn alignment_report_carries_the_quality_of_a_star_fit() {
        use crate::core::alignment::pair::star_field;
        let images = vec![star_field(400, 0.0, 21), star_field(400, 3.0, 22)];
        let config = StackConfig {
            align_method: crate::types::compose::AlignMethod::Affine,
            rejection: crate::types::stacking::RejectionMethod::None,
            normalization: crate::types::stacking::NormalizationMethod::None,
            ..StackConfig::default()
        };
        let result = crate::core::stacking::combine::stack_images(&images, &config).unwrap();
        assert!(result.alignment[1].included, "{:?}", result.alignment[1]);
        let paths = vec!["a.fits".to_string(), "b.fits".to_string()];
        let report = alignment_json(&paths, &result.alignment);
        assert_eq!(report[0]["inliers"], serde_json::Value::Null, "{report:?}");
        let inliers = report[1]["inliers"].as_u64().unwrap_or(0);
        let matched = report[1]["matched_stars"].as_u64().unwrap_or(0);
        assert!(inliers >= 3 && matched >= inliers, "{report:?}");
        assert!(report[1]["residual_px"].as_f64().is_some_and(|px| (0.0..2.0).contains(&px)), "{report:?}");
    }
}
