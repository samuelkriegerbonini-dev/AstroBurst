use ndarray::{Array2, Array3};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use crate::core::stacking::combine::{check_percentile_window, reject_and_combine_with, KernelScratch, Sample};
use crate::core::stacking::consistency::format_sig4;
use crate::core::stacking::{never_cancelled, CancelCheck};
use crate::math::sigma_clip::sigma_clipped_stats;
use crate::types::stacking::{CombineMethod, FrameAlignment, RejectionMethod, RejectionParams};
use crate::core::imaging::cosmetic::{
    apply_cosmetic, defect_map_auto, defect_map_from_dark, defect_map_from_list, merge_maps, CosmeticConfig,
};
use crate::core::imaging::stats::percentile;
use crate::core::imaging::stretch::{arcsinh_stretch_rgb_with_stats, arcsinh_stretch_with_stats};
use crate::infra::image_source::{is_dq_name, list_planes};
use crate::math::median::{exact_mad_mut, median_f32_mut};
use crate::types::constants::MAD_TO_SIGMA;
use crate::types::error::AppError;

const PREVIEW_STRETCH_FACTOR: f32 = 20.0;
pub const DQ_COSMETIC_WARNING: &str = "cosmetic correction applied to data with DQ planes";
const DARK_OPTIMIZE_MAX_SAMPLES: usize = 262_144;
const DARK_OPTIMIZE_SCALE_MAX: f64 = 3.0;
const DARK_OPTIMIZE_TOLERANCE: f64 = 1e-3;
const DARK_OPTIMIZE_MAX_EVALUATIONS: usize = 40;
const DARK_OPTIMIZE_STAR_SIGMA: f32 = 5.0;
const DARK_OPTIMIZE_MIN_GAIN: f64 = 0.05;
const DARK_OPTIMIZE_MIN_PATTERN_RATIO: f64 = 2.0;
const NORMALIZE_MIN_BACKGROUND_SIGMAS: f64 = 3.0;
const GOLDEN_RATIO_INVERSE: f64 = 0.618_033_988_749_895;

#[derive(Debug, Clone, PartialEq)]
pub struct DarkGroup {
    pub temp_c: Option<f64>,
    pub exposure_s: Option<f64>,
    pub frames: usize,
    pub master: Array2<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct CalibrationMasters {
    pub dark: Option<Array2<f32>>,
    pub flat: Option<Array2<f32>>,
    pub bias: Option<Array2<f32>>,
    pub dark_groups: Vec<DarkGroup>,
}

#[derive(Debug, Clone)]
pub struct ChannelInput {
    pub lights: Vec<Array2<f32>>,
    pub label: String,
    pub dark_scales: Vec<f32>,
    pub cfa: bool,
    pub dark_group: Vec<Option<usize>>,
    pub light_temp_c: Vec<Option<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DarkGroupStats {
    pub temp_c: Option<f64>,
    pub frames: usize,
}

#[derive(Debug, Clone)]
pub struct BatchStackConfig {
    pub sigma_low: f32,
    pub sigma_high: f32,
    pub max_iterations: usize,
    pub normalize_before_stack: bool,
    pub rejection: RejectionMethod,
    pub combine: CombineMethod,
}

impl Default for BatchStackConfig {
    fn default() -> Self {
        Self {
            sigma_low: 2.5,
            sigma_high: 3.0,
            max_iterations: 5,
            normalize_before_stack: true,
            rejection: RejectionMethod::SigmaClip,
            combine: CombineMethod::Mean,
        }
    }
}

impl BatchStackConfig {
    pub fn rejection_params(&self) -> RejectionParams {
        RejectionParams {
            rejection: self.rejection,
            combine: self.combine,
            sigma_low: self.sigma_low,
            sigma_high: self.sigma_high,
            max_iterations: self.max_iterations,
            ..RejectionParams::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct BatchPipelineConfig {
    pub stack: BatchStackConfig,
    pub align: bool,
    pub cosmetic: Option<CosmeticConfig>,
    pub dark_optimize: bool,
}

impl Default for BatchPipelineConfig {
    fn default() -> Self {
        Self {
            stack: BatchStackConfig::default(),
            align: true,
            cosmetic: None,
            dark_optimize: false,
        }
    }
}

#[derive(Debug)]
pub struct BatchPipelineResult {
    pub master_channels: Vec<(String, Array2<f32>)>,
    pub rgb: Option<Array3<f32>>,
    pub stats: BatchPipelineStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchPipelineStats {
    pub darks_combined: usize,
    pub flats_combined: usize,
    pub bias_combined: usize,
    #[serde(default)]
    pub flat_darks_combined: usize,
    #[serde(default)]
    pub dark_groups: Vec<DarkGroupStats>,
    pub channels: Vec<BatchChannelStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchChannelStats {
    pub label: String,
    pub lights_input: usize,
    pub lights_after_rejection: Vec<usize>,
    pub mean: f64,
    pub stddev: f64,
    #[serde(default)]
    pub cosmetic_replaced: Option<u64>,
    #[serde(default)]
    pub dark_scale_min: Option<f32>,
    #[serde(default)]
    pub dark_scale_max: Option<f32>,
    #[serde(default)]
    pub dark_scale_mean: Option<f32>,
    #[serde(default)]
    pub dark_group_temp_c: Option<f64>,
    #[serde(default)]
    pub dark_temp_delta_max_c: Option<f64>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub excluded_frames: Vec<usize>,
    #[serde(default)]
    pub normalized: bool,
    #[serde(default)]
    pub sky_reference: Option<f64>,
    #[serde(default)]
    pub sky_levels: Vec<Option<f64>>,
    #[serde(default)]
    pub dark_scales: Vec<f32>,
    #[serde(default)]
    pub rejected_pixels_per_light: Vec<Option<usize>>,
    #[serde(skip)]
    pub dark_group_of: Vec<Option<usize>>,
    #[serde(skip)]
    pub alignment: Vec<FrameAlignment>,
}

fn dark_for(masters: &CalibrationMasters, dark_group: Option<usize>) -> Option<&Array2<f32>> {
    dark_group
        .and_then(|g| masters.dark_groups.get(g))
        .map(|g| &g.master)
        .or(masters.dark.as_ref())
}

fn master_slice(master: Option<&Array2<f32>>, npix: usize) -> Option<&[f32]> {
    master
        .map(|m| m.as_slice().expect("contiguous"))
        .filter(|s| s.len() == npix)
}

fn apply_masters(
    light: &Array2<f32>,
    bias: Option<&[f32]>,
    dark: Option<&[f32]>,
    flat: Option<&[f32]>,
    dark_scale: f32,
) -> Array2<f32> {
    let (rows, cols) = light.dim();
    let src = light.as_slice().expect("contiguous");

    let result: Vec<f32> = (0..rows * cols)
        .into_par_iter()
        .map(|i| {
            let mut v = src[i];
            if let Some(b) = bias {
                v -= b[i];
            }
            if let Some(d) = dark {
                v -= d[i] * dark_scale;
            }
            if let Some(f) = flat {
                let fv = f[i];
                if fv.is_finite() && fv.abs() > 1e-4 {
                    v /= fv;
                }
            }
            v
        })
        .collect();

    Array2::from_shape_vec((rows, cols), result).unwrap()
}

pub fn calibrate_light(
    light: &Array2<f32>,
    masters: &CalibrationMasters,
    dark_scale: f32,
    dark_group: Option<usize>,
) -> Array2<f32> {
    let npix = light.len();
    apply_masters(
        light,
        master_slice(masters.bias.as_ref(), npix),
        master_slice(dark_for(masters, dark_group), npix),
        master_slice(masters.flat.as_ref(), npix),
        dark_scale,
    )
}

pub fn calibrate_light_with_cosmetic(
    light: &Array2<f32>,
    masters: &CalibrationMasters,
    dark_scale: f32,
    dark_group: Option<usize>,
    cosmetic: Option<&ChannelCosmetic>,
) -> (Array2<f32>, usize) {
    let Some(cosmetic) = cosmetic else {
        return (calibrate_light(light, masters, dark_scale, dark_group), 0);
    };
    let npix = light.len();
    let bias = master_slice(masters.bias.as_ref(), npix);
    let dark = master_slice(dark_for(masters, dark_group), npix);
    let flat = master_slice(masters.flat.as_ref(), npix);

    let dark_subtracted = apply_masters(light, bias, dark, None, dark_scale);
    let (corrected, replaced) = cosmetic.correct(&dark_subtracted);
    let calibrated = match flat {
        Some(_) => apply_masters(&corrected, None, None, flat, dark_scale),
        None => corrected,
    };
    (calibrated, replaced)
}

pub fn validate_cosmetic_config(config: &CosmeticConfig) -> Result<(), String> {
    config.validate().map_err(|e| format!("Cosmetic correction: {:#}", e))
}

struct DarkOptimizeSample {
    light_minus_bias: Vec<f32>,
    dark: Vec<f32>,
}

fn dark_optimize_sample(light: &[f32], bias: Option<&[f32]>, dark: &[f32]) -> DarkOptimizeSample {
    let npix = light.len();
    let stride = npix.div_ceil(DARK_OPTIMIZE_MAX_SAMPLES).max(1);
    let capacity = npix / stride + 1;
    let mut light_values = Vec::with_capacity(capacity);
    let mut light_minus_bias = Vec::with_capacity(capacity);
    let mut dark_values = Vec::with_capacity(capacity);
    for i in (0..npix).step_by(stride) {
        let l = light[i];
        let d = dark[i];
        let b = bias.map_or(0.0, |b| b[i]);
        if !(l.is_finite() && d.is_finite() && b.is_finite()) {
            continue;
        }
        light_values.push(l);
        light_minus_bias.push(l - b);
        dark_values.push(d);
    }
    if light_values.is_empty() {
        return DarkOptimizeSample { light_minus_bias, dark: dark_values };
    }
    let mut work = light_values.clone();
    let median = median_f32_mut(&mut work);
    let sigma = exact_mad_mut(&mut work, median) * MAD_TO_SIGMA as f32;
    let ceiling = if sigma > 0.0 { median + DARK_OPTIMIZE_STAR_SIGMA * sigma } else { f32::INFINITY };
    let mut background = DarkOptimizeSample {
        light_minus_bias: Vec::with_capacity(light_values.len()),
        dark: Vec::with_capacity(light_values.len()),
    };
    for ((&l, &lb), &d) in light_values.iter().zip(&light_minus_bias).zip(&dark_values) {
        if l <= ceiling {
            background.light_minus_bias.push(lb);
            background.dark.push(d);
        }
    }
    background
}

fn robust_sigma_of(work: &mut [f32]) -> f64 {
    let median = median_f32_mut(work);
    exact_mad_mut(work, median) as f64 * MAD_TO_SIGMA
}

fn residual_robust_sigma(light_minus_bias: &[f32], dark: &[f32], scale: f32, work: &mut Vec<f32>) -> f64 {
    work.clear();
    work.extend(light_minus_bias.iter().zip(dark).map(|(&l, &d)| l - scale * d));
    robust_sigma_of(work)
}

fn golden_section_minimum(
    mut lo: f64,
    mut hi: f64,
    tolerance: f64,
    max_evaluations: usize,
    mut objective: impl FnMut(f64) -> f64,
) -> f64 {
    let mut c = hi - GOLDEN_RATIO_INVERSE * (hi - lo);
    let mut d = lo + GOLDEN_RATIO_INVERSE * (hi - lo);
    let mut fc = objective(c);
    let mut fd = objective(d);
    let mut evaluations = 2;
    while hi - lo > tolerance && evaluations < max_evaluations {
        if fc <= fd {
            hi = d;
            d = c;
            fd = fc;
            c = hi - GOLDEN_RATIO_INVERSE * (hi - lo);
            fc = objective(c);
        } else {
            lo = c;
            c = d;
            fc = fd;
            d = lo + GOLDEN_RATIO_INVERSE * (hi - lo);
            fd = objective(d);
        }
        evaluations += 1;
    }
    0.5 * (lo + hi)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RefusedDarkFit {
    pub fitted: f32,
    pub pattern_sigma: f32,
    pub residual_sigma: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DarkScaleFit {
    pub scale: f32,
    pub refused: Option<RefusedDarkFit>,
}

impl DarkScaleFit {
    fn kept(scale: f32) -> Self {
        Self { scale, refused: None }
    }
}

pub fn optimize_dark_scale(
    light: &Array2<f32>,
    bias: Option<&Array2<f32>>,
    dark: &Array2<f32>,
    fallback: f32,
) -> DarkScaleFit {
    let npix = light.len();
    let (Some(dark_slice), Some(light_slice)) = (master_slice(Some(dark), npix), light.as_slice()) else {
        return DarkScaleFit::kept(fallback);
    };
    let sample = dark_optimize_sample(light_slice, master_slice(bias, npix), dark_slice);
    if sample.dark.len() < 2 {
        return DarkScaleFit::kept(fallback);
    }
    let mut work = Vec::with_capacity(sample.dark.len());
    let mut objective = |k: f64| residual_robust_sigma(&sample.light_minus_bias, &sample.dark, k as f32, &mut work);
    let scale = golden_section_minimum(
        0.0,
        DARK_OPTIMIZE_SCALE_MAX,
        DARK_OPTIMIZE_TOLERANCE,
        DARK_OPTIMIZE_MAX_EVALUATIONS,
        &mut objective,
    );
    let optimized = objective(scale);
    let kept = objective(fallback as f64);
    if !(kept.is_finite() && optimized.is_finite() && kept > optimized * (1.0 + DARK_OPTIMIZE_MIN_GAIN)) {
        return DarkScaleFit::kept(fallback);
    }
    work.clear();
    work.extend_from_slice(&sample.dark);
    let pattern_sigma = robust_sigma_of(&mut work);
    if pattern_sigma >= DARK_OPTIMIZE_MIN_PATTERN_RATIO * optimized {
        return DarkScaleFit::kept(scale as f32);
    }
    DarkScaleFit {
        scale: fallback,
        refused: Some(RefusedDarkFit {
            fitted: scale as f32,
            pattern_sigma: pattern_sigma as f32,
            residual_sigma: optimized as f32,
        }),
    }
}

fn channel_dark_scales(
    channel: &ChannelInput,
    masters: &CalibrationMasters,
    optimize: bool,
    cancelled: CancelCheck,
) -> Option<Vec<DarkScaleFit>> {
    let provided = |i: usize| channel.dark_scales.get(i).copied().unwrap_or(1.0);
    let group_of = |i: usize| channel.dark_group.get(i).copied().flatten();
    match masters.dark.as_ref() {
        Some(_) if optimize && masters.bias.is_some() => channel
            .lights
            .par_iter()
            .enumerate()
            .map(|(i, light)| {
                (!cancelled()).then(|| match dark_for(masters, group_of(i)) {
                    Some(dark) => optimize_dark_scale(light, masters.bias.as_ref(), dark, provided(i)),
                    None => DarkScaleFit::kept(provided(i)),
                })
            })
            .collect(),
        dark => {
            if optimize && dark.is_some() {
                log::warn!(
                    "Channel '{}': dark optimisation skipped because there is no master bias, so the master dark still contains the bias level; using the provided dark scales",
                    channel.label
                );
            }
            Some((0..channel.lights.len()).map(|i| DarkScaleFit::kept(provided(i))).collect())
        }
    }
}

fn refused_dark_fit_warning(label: &str, fits: &[DarkScaleFit]) -> Option<String> {
    let refused: Vec<(f32, &RefusedDarkFit)> =
        fits.iter().filter_map(|fit| fit.refused.as_ref().map(|r| (fit.scale, r))).collect();
    let &(ratio, first) = refused.first()?;
    Some(format!(
        "Channel '{}': dark optimisation was not applied to {} of {} frames: the master dark shows no pattern at least twice the calibrated noise (pattern sigma {:.1}, calibrated noise {:.1} at the fitted scale {:.2}), so the exposure ratio {:.2} was used. If the master dark was built from few frames, its noise can hide the pattern; more darks lower it.",
        label,
        refused.len(),
        fits.len(),
        first.pattern_sigma,
        first.residual_sigma,
        first.fitted,
        ratio
    ))
}

fn cancelled_error() -> String {
    AppError::Cancelled.to_string()
}

fn stop_if_cancelled(cancelled: CancelCheck) -> Result<(), String> {
    if cancelled() {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

fn channel_dark_group_summary(channel: &ChannelInput, masters: &CalibrationMasters) -> (Option<f64>, Option<f64>) {
    let groups = &masters.dark_groups;
    let Some(largest) = groups.iter().enumerate().rev().max_by_key(|(_, g)| g.frames).map(|(i, _)| i) else {
        return (None, None);
    };
    let group_of = |i: usize| channel.dark_group.get(i).copied().flatten().filter(|g| *g < groups.len()).unwrap_or(largest);
    let mut counts = vec![0usize; groups.len()];
    for i in 0..channel.lights.len() {
        counts[group_of(i)] += 1;
    }
    let used = counts.iter().enumerate().rev().max_by_key(|(_, n)| **n).map(|(i, _)| i).unwrap_or(largest);
    let delta_max = (0..channel.lights.len())
        .filter_map(|i| {
            let group_temp = groups[group_of(i)].temp_c?;
            let light_temp = channel.light_temp_c.get(i).copied().flatten()?;
            Some((light_temp - group_temp).abs())
        })
        .fold(None, |acc: Option<f64>, d| Some(acc.map_or(d, |a| a.max(d))));
    (groups[used].temp_c, delta_max)
}

fn dark_scale_summary(scales: &[f32], has_dark: bool) -> (Option<f32>, Option<f32>, Option<f32>) {
    if !has_dark || scales.is_empty() {
        return (None, None, None);
    }
    let min = scales.iter().copied().fold(f32::INFINITY, f32::min);
    let max = scales.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mean = scales.iter().map(|&s| s as f64).sum::<f64>() / scales.len() as f64;
    (Some(min), Some(max), Some(mean as f32))
}

#[derive(Debug, Clone)]
pub struct CosmeticPlan {
    config: CosmeticConfig,
    dark_map: Option<Array2<u8>>,
}

#[derive(Debug, Clone)]
pub struct ChannelCosmetic {
    config: CosmeticConfig,
    base_map: Option<Array2<u8>>,
    cfa: bool,
}

impl CosmeticPlan {
    pub fn build(config: &CosmeticConfig, master_dark: Option<&Array2<f32>>) -> Result<Self, String> {
        validate_cosmetic_config(config)?;
        let dark_map = match master_dark {
            Some(dark) if config.use_master_dark => {
                Some(defect_map_from_dark(dark, config.dark_hot_sigma, config.dark_cold_sigma))
            }
            _ => None,
        };
        Ok(Self { config: config.clone(), dark_map })
    }

    pub fn for_dims(&self, dims: (usize, usize)) -> Result<ChannelCosmetic, String> {
        self.for_channel(dims, self.config.cfa.unwrap_or(false))
    }

    pub fn for_channel(&self, dims: (usize, usize), cfa: bool) -> Result<ChannelCosmetic, String> {
        let mut maps: Vec<Array2<u8>> = Vec::new();
        if let Some(dark_map) = self.dark_map.as_ref().filter(|m| m.dim() == dims) {
            maps.push(dark_map.clone());
        }
        if !self.config.defects.is_empty() {
            let list_map = defect_map_from_list(&self.config.defects, dims.0, dims.1)
                .map_err(|e| format!("Cosmetic defect list: {:#}", e))?;
            maps.push(list_map);
        }
        let base_map = match maps.len() {
            0 => None,
            1 => maps.pop(),
            _ => Some(merge_maps(&maps.iter().collect::<Vec<_>>())),
        };
        Ok(ChannelCosmetic { config: self.config.clone(), base_map, cfa })
    }
}

impl ChannelCosmetic {
    fn auto_enabled(&self) -> bool {
        self.config.auto_hot_sigma.is_some() || self.config.auto_cold_sigma.is_some()
    }

    pub fn correct(&self, image: &Array2<f32>) -> (Array2<f32>, usize) {
        let auto_map = self.auto_enabled().then(|| {
            defect_map_auto(image, self.config.auto_hot_sigma, self.config.auto_cold_sigma, self.cfa)
        });
        let merged;
        let map: &Array2<u8> = match (self.base_map.as_ref(), auto_map.as_ref()) {
            (Some(base), Some(auto)) => {
                merged = merge_maps(&[base, auto]);
                &merged
            }
            (Some(base), None) => base,
            (None, Some(auto)) => auto,
            (None, None) => return (image.clone(), 0),
        };
        apply_cosmetic(image, map, self.config.replacement, self.config.amount, self.cfa)
    }
}

pub fn carries_dq_plane(path: &str) -> bool {
    match list_planes(path) {
        Ok((planes, _)) => planes
            .iter()
            .any(|plane| plane.extname.as_deref().is_some_and(is_dq_name)),
        Err(_) => false,
    }
}

pub fn lights_with_dq_planes<'a>(paths: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    paths.into_iter().filter(|p| carries_dq_plane(p)).cloned().collect()
}

pub fn run_batch_pipeline(
    channels: Vec<ChannelInput>,
    masters: &CalibrationMasters,
    config: &BatchPipelineConfig,
) -> Result<BatchPipelineResult, String> {
    run_batch_pipeline_cancellable(channels, masters, config, &never_cancelled)
}

pub fn run_batch_pipeline_cancellable(
    channels: Vec<ChannelInput>,
    masters: &CalibrationMasters,
    config: &BatchPipelineConfig,
    cancelled: CancelCheck,
) -> Result<BatchPipelineResult, String> {
    run_batch_pipeline_with_rejection(channels, masters, config, &config.stack.rejection_params(), cancelled)
}

pub fn run_batch_pipeline_with_rejection(
    channels: Vec<ChannelInput>,
    masters: &CalibrationMasters,
    config: &BatchPipelineConfig,
    rejection: &RejectionParams,
    cancelled: CancelCheck,
) -> Result<BatchPipelineResult, String> {
    if channels.is_empty() {
        return Err("No channels provided".into());
    }

    for ch in &channels {
        if ch.lights.is_empty() {
            return Err(format!("Channel '{}' has no lights", ch.label));
        }
        let ref_dim = ch.lights[0].dim();
        for (i, l) in ch.lights.iter().enumerate().skip(1) {
            if l.dim() != ref_dim {
                return Err(format!(
                    "Channel '{}': frame {} has shape {:?} but frame 0 has {:?}. All frames must match.",
                    ch.label, i, l.dim(), ref_dim
                ));
            }
        }
        let master_dims = [
            ("bias", masters.bias.as_ref().map(|m| m.dim())),
            ("dark", masters.dark.as_ref().map(|m| m.dim())),
            ("flat", masters.flat.as_ref().map(|m| m.dim())),
        ];
        let group_dims = masters.dark_groups.iter().map(|g| ("dark", Some(g.master.dim())));
        for (name, dim) in master_dims.into_iter().chain(group_dims) {
            if let Some(d) = dim {
                if d != ref_dim {
                    return Err(format!(
                        "Master {} has shape {:?} but channel '{}' lights have {:?}. Calibration masters must match light dimensions.",
                        name, d, ch.label, ref_dim
                    ));
                }
            }
        }
    }

    let mut pipeline_stats = BatchPipelineStats {
        darks_combined: if masters.dark.is_some() { 1 } else { 0 },
        flats_combined: if masters.flat.is_some() { 1 } else { 0 },
        bias_combined: if masters.bias.is_some() { 1 } else { 0 },
        flat_darks_combined: 0,
        dark_groups: masters
            .dark_groups
            .iter()
            .map(|g| DarkGroupStats { temp_c: g.temp_c, frames: g.frames })
            .collect(),
        channels: Vec::new(),
    };

    let mut master_channels: Vec<(String, Array2<f32>)> = Vec::new();

    let cosmetic_plan = match &config.cosmetic {
        Some(cfg) => Some(CosmeticPlan::build(cfg, masters.dark.as_ref())?),
        None => None,
    };

    for channel in &channels {
        stop_if_cancelled(cancelled)?;
        let channel_cosmetic = match &cosmetic_plan {
            Some(plan) => Some(plan.for_channel(channel.lights[0].dim(), plan.config.cfa.unwrap_or(channel.cfa))?),
            None => None,
        };
        let dark_fits =
            channel_dark_scales(channel, masters, config.dark_optimize, cancelled).ok_or_else(cancelled_error)?;
        let dark_scales: Vec<f32> = dark_fits.iter().map(|fit| fit.scale).collect();
        let (dark_scale_min, dark_scale_max, dark_scale_mean) =
            dark_scale_summary(&dark_scales, masters.dark.is_some());
        let (dark_group_temp_c, dark_temp_delta_max_c) = channel_dark_group_summary(channel, masters);
        let (calibrated, replaced_counts): (Vec<Array2<f32>>, Vec<usize>) = channel
            .lights
            .par_iter()
            .enumerate()
            .map(|(i, l)| {
                (!cancelled()).then(|| {
                    let group = channel.dark_group.get(i).copied().flatten();
                    calibrate_light_with_cosmetic(l, masters, dark_scales[i], group, channel_cosmetic.as_ref())
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(cancelled_error)?
            .into_iter()
            .unzip();
        let cosmetic_replaced = channel_cosmetic
            .as_ref()
            .map(|_| replaced_counts.iter().map(|&n| n as u64).sum());

        let mut warnings: Vec<String> = refused_dark_fit_warning(&channel.label, &dark_fits).into_iter().collect();
        let mut excluded_frames: Vec<usize> = Vec::new();
        let mut alignment: Vec<FrameAlignment> = std::iter::once(FrameAlignment::reference())
            .chain(std::iter::repeat_with(FrameAlignment::unaligned).take(calibrated.len().saturating_sub(1)))
            .collect();
        let registered = if config.align && calibrated.len() > 1 {
            let (rows, cols) = calibrated[0].dim();
            let total = calibrated.len();
            let reference = calibrated[0].clone();
            let rest: Vec<(Result<(Array2<f32>, Option<String>), String>, FrameAlignment)> = {
                let align_reference = crate::core::alignment::pair::AlignReference::with_stars(&reference);
                calibrated[1..]
                    .par_iter()
                    .map(|target| (!cancelled()).then(|| align_to_reference(&align_reference, target, rows, cols)))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(cancelled_error)?
            };
            let mut frames = Vec::with_capacity(total);
            frames.push(reference);
            for (index, (outcome, record)) in (1..).zip(rest) {
                alignment[index] = record;
                match outcome {
                    Ok((aligned, refused_star_match)) => {
                        if let Some(refused) = refused_star_match {
                            let message = format!(
                                "Channel '{}': frame {} of {} was stacked on a {}",
                                channel.label,
                                index + 1,
                                total,
                                refused
                            );
                            log::warn!("{}", message);
                            warnings.push(message);
                        }
                        frames.push(aligned)
                    }
                    Err(reason) => {
                        let message = format!(
                            "Channel '{}': frame {} of {} was left out of the stack: it could not be aligned to frame 1 ({})",
                            channel.label,
                            index + 1,
                            total,
                            reason
                        );
                        log::warn!("{}", message);
                        warnings.push(message);
                        excluded_frames.push(index);
                    }
                }
            }
            if frames.len() < 2 {
                return Err(format!(
                    "Channel '{}': no frame could be aligned to the reference frame (frame 1); if the frames are already registered, run the pipeline with alignment off. {}",
                    channel.label,
                    warnings.join(" ")
                ));
            }
            frames
        } else {
            calibrated
        };

        stop_if_cancelled(cancelled)?;
        let kept: Vec<usize> = (0..channel.lights.len()).filter(|i| !excluded_frames.contains(i)).collect();
        let (normalized, sky_divisors) = if config.stack.normalize_before_stack {
            let (frames, divisors, skipped) = normalize_frames(&registered, &kept, &channel.label);
            warnings.extend(skipped);
            (frames, divisors)
        } else {
            (registered, None)
        };

        check_percentile_window(normalized[0].view(), normalized.len(), rejection)
            .map_err(|e| format!("Channel '{}': {:#}", channel.label, e))?;
        let (mut stacked, rejection_counts) =
            reject_and_combine_stack(&normalized, rejection, cancelled).ok_or_else(cancelled_error)?;
        let sky_reference = sky_divisors.as_ref().and_then(|divisors| divisors.first().copied());
        if let Some(sky) = sky_reference {
            stacked.par_mapv_inplace(|v| v * sky);
        }
        let mut sky_levels: Vec<Option<f64>> = Vec::new();
        if let Some(divisors) = &sky_divisors {
            sky_levels = vec![None; channel.lights.len()];
            for (&input, &divisor) in kept.iter().zip(divisors) {
                sky_levels[input] = Some(f64::from(divisor));
            }
        }
        let mut rejected_pixels_per_light: Vec<Option<usize>> = vec![None; channel.lights.len()];
        for (&input, &count) in kept.iter().zip(&rejection_counts) {
            rejected_pixels_per_light[input] = Some(count);
        }

        let mean_val = stacked.iter().map(|&v| v as f64).sum::<f64>() / stacked.len() as f64;
        let var: f64 = stacked
            .iter()
            .map(|&v| ((v as f64) - mean_val).powi(2))
            .sum::<f64>()
            / stacked.len() as f64;

        pipeline_stats.channels.push(BatchChannelStats {
            label: channel.label.clone(),
            lights_input: channel.lights.len(),
            lights_after_rejection: rejection_counts,
            mean: mean_val,
            stddev: var.sqrt(),
            cosmetic_replaced,
            dark_scale_min,
            dark_scale_max,
            dark_scale_mean,
            dark_group_temp_c,
            dark_temp_delta_max_c,
            warnings,
            excluded_frames,
            normalized: sky_reference.is_some(),
            sky_reference: sky_reference.map(f64::from),
            sky_levels,
            dark_scales: if masters.dark.is_some() { dark_scales } else { Vec::new() },
            rejected_pixels_per_light,
            dark_group_of: channel.dark_group.clone(),
            alignment,
        });

        master_channels.push((channel.label.clone(), stacked));
    }

    let rgb = match sky_equalised_masters(&master_channels, &pipeline_stats.channels) {
        Some(equalised) => compose_rgb_from_masters(&equalised),
        None => compose_rgb_from_masters(&master_channels),
    };

    Ok(BatchPipelineResult {
        master_channels,
        rgb,
        stats: pipeline_stats,
    })
}

pub fn sky_equalised_masters(
    masters: &[(String, Array2<f32>)],
    channels: &[BatchChannelStats],
) -> Option<Vec<(String, Array2<f32>)>> {
    if rgb_preview_palette(masters).is_none() || !channels.iter().any(|stats| stats.sky_reference.is_some()) {
        return None;
    }
    Some(
        masters
            .iter()
            .zip(channels)
            .map(|((label, master), stats)| {
                let equalised = match stats.sky_reference {
                    Some(sky) => {
                        let sky = sky as f32;
                        master.mapv(|v| v / sky)
                    }
                    None => master.clone(),
                };
                (label.clone(), equalised)
            })
            .collect(),
    )
}

fn star_alignment_record(result: &crate::core::alignment::affine::AffineAlignResult, included: bool) -> FrameAlignment {
    FrameAlignment {
        method: result.method.to_string(),
        confidence: Some(result.confidence),
        included,
        rejection: result.rejection.clone(),
        transform: included.then(|| result.transform.terms()),
        rejection_terms: None,
        star_fit: result.star_fit(),
    }
}

fn align_to_reference(
    reference: &crate::core::alignment::pair::AlignReference,
    target: &Array2<f32>,
    rows: usize,
    cols: usize,
) -> (Result<(Array2<f32>, Option<String>), String>, FrameAlignment) {
    use crate::core::alignment::affine::{warp_image, AffineTransform};
    use crate::core::alignment::pair::{register_shift_or_stars, shift_image_subpixel, Registration};
    match register_shift_or_stars(reference, target, rows, cols) {
        Registration::Shift { dy, dx, confidence, rejection } => {
            let unshifted = dy.abs() < 0.05 && dx.abs() < 0.05;
            let aligned = if unshifted { target.clone() } else { shift_image_subpixel(target, dy, dx) };
            let applied = if unshifted { AffineTransform::identity() } else { AffineTransform::translation(dx, dy) };
            let record = FrameAlignment {
                method: "phase_correlation".into(),
                confidence: Some(confidence),
                included: true,
                rejection: rejection.clone(),
                transform: Some(applied.terms()),
                ..FrameAlignment::unaligned()
            };
            (Ok((aligned, refused_star_match("phase_correlation", confidence, rejection))), record)
        }
        Registration::Warp(result) => {
            let record = star_alignment_record(&result, true);
            let aligned = warp_image(target, &result.transform, rows, cols);
            (Ok((aligned, refused_star_match(&result.method.to_string(), result.confidence, result.rejection))), record)
        }
        Registration::Failed(result) => (Err(unregistered_reason(&result)), star_alignment_record(&result, false)),
    }
}

fn refused_star_match(method: &str, confidence: f64, rejection: Option<String>) -> Option<String> {
    rejection.map(|reason| format!("{method} shift (confidence {confidence:.2}) after its star match was refused: {reason}"))
}

fn unregistered_reason(result: &crate::core::alignment::affine::AffineAlignResult) -> String {
    match result.rejection.as_deref() {
        Some(reason) => format!("{}, confidence {:.2}: {}", result.method, result.confidence, reason),
        None => format!("{}, confidence {:.2}", result.method, result.confidence),
    }
}

struct PreviewPalette {
    name: &'static str,
    sources: [&'static str; 3],
    luminance: bool,
}

static PREVIEW_PALETTES: [PreviewPalette; 3] = [
    PreviewPalette { name: "RGB", sources: ["R", "G", "B"], luminance: true },
    PreviewPalette { name: "SHO", sources: ["SII", "Ha", "OIII"], luminance: false },
    PreviewPalette { name: "HOO", sources: ["Ha", "OIII", "OIII"], luminance: false },
];

fn find_master<'a>(masters: &'a [(String, Array2<f32>)], label: &str) -> Option<&'a Array2<f32>> {
    masters.iter().find(|(l, _)| l.eq_ignore_ascii_case(label)).map(|(_, arr)| arr)
}

fn preview_sources(masters: &[(String, Array2<f32>)]) -> Option<(&'static PreviewPalette, [&Array2<f32>; 3])> {
    PREVIEW_PALETTES.iter().find_map(|palette| {
        let [r, g, b] = palette.sources.map(|label| find_master(masters, label));
        Some((palette, [r?, g?, b?]))
    })
}

pub fn rgb_preview_palette(masters: &[(String, Array2<f32>)]) -> Option<&'static str> {
    preview_sources(masters).map(|(palette, _)| palette.name)
}

fn compose_rgb_from_masters(masters: &[(String, Array2<f32>)]) -> Option<Array3<f32>> {
    let (palette, [r, g, b]) = preview_sources(masters)?;
    let (h, w) = r.dim();

    if g.dim() != (h, w) || b.dim() != (h, w) {
        let min_h = h.min(g.dim().0).min(b.dim().0);
        let min_w = w.min(g.dim().1).min(b.dim().1);
        let (r_n, g_n, b_n) = stretch_rgb_shared(
            &r.slice(ndarray::s![..min_h, ..min_w]).to_owned(),
            &g.slice(ndarray::s![..min_h, ..min_w]).to_owned(),
            &b.slice(ndarray::s![..min_h, ..min_w]).to_owned(),
        );

        let rs = r_n.as_slice().unwrap();
        let gs = g_n.as_slice().unwrap();
        let bs = b_n.as_slice().unwrap();

        let pixels: Vec<f32> = (0..min_h)
            .into_par_iter()
            .flat_map(|y| {
                let base = y * min_w;
                (0..min_w).flat_map(move |x| {
                    let i = base + x;
                    [rs[i], gs[i], bs[i]]
                }).collect::<Vec<f32>>()
            })
            .collect();

        return Some(Array3::from_shape_vec((min_h, min_w, 3), pixels).unwrap());
    }

    let luminance = if palette.luminance { find_master(masters, "L") } else { None };
    let (r_norm, g_norm, b_norm) = match luminance {
        Some(lum) if lum.dim() == (h, w) => {
            let (r_n, g_n, b_n) = stretch_rgb_shared(r, g, b);
            let l_n = stretch_mono_robust(lum);
            apply_luminance_rgb(&r_n, &g_n, &b_n, &l_n)
        }
        _ => stretch_rgb_shared(r, g, b),
    };

    let rs = r_norm.as_slice().unwrap();
    let gs = g_norm.as_slice().unwrap();
    let bs = b_norm.as_slice().unwrap();

    let pixels: Vec<f32> = (0..h)
        .into_par_iter()
        .flat_map(|y| {
            let base = y * w;
            (0..w).flat_map(move |x| {
                let i = base + x;
                [rs[i], gs[i], bs[i]]
            }).collect::<Vec<f32>>()
        })
        .collect();

    Some(Array3::from_shape_vec((h, w, 3), pixels).unwrap())
}

fn apply_luminance_rgb(
    r: &Array2<f32>,
    g: &Array2<f32>,
    b: &Array2<f32>,
    lum: &Array2<f32>,
) -> (Array2<f32>, Array2<f32>, Array2<f32>) {
    let (h, w) = r.dim();
    let npix = h * w;

    let r_s = r.as_slice().unwrap();
    let g_s = g.as_slice().unwrap();
    let b_s = b.as_slice().unwrap();
    let l_s = lum.as_slice().unwrap();

    let mut out_r = vec![0.0f32; npix];
    let mut out_g = vec![0.0f32; npix];
    let mut out_b = vec![0.0f32; npix];

    out_r
        .par_iter_mut()
        .zip(out_g.par_iter_mut())
        .zip(out_b.par_iter_mut())
        .enumerate()
        .for_each(|(i, ((or, og), ob))| {
            let rgb_lum = 0.2126 * r_s[i] + 0.7152 * g_s[i] + 0.0722 * b_s[i];
            let scale = if rgb_lum > 1e-10 { l_s[i] / rgb_lum } else { 1.0 };
            *or = (r_s[i] * scale).clamp(0.0, 1.0);
            *og = (g_s[i] * scale).clamp(0.0, 1.0);
            *ob = (b_s[i] * scale).clamp(0.0, 1.0);
        });

    (
        Array2::from_shape_vec((h, w), out_r).unwrap(),
        Array2::from_shape_vec((h, w), out_g).unwrap(),
        Array2::from_shape_vec((h, w), out_b).unwrap(),
    )
}

fn robust_stretch_bounds(channels: &[&Array2<f32>]) -> Option<(f32, f32)> {
    let mut samples: Vec<f32> = Vec::new();
    for ch in channels {
        let stride = (ch.len() / 65536).max(1);
        samples.extend(ch.iter().step_by(stride).copied().filter(|v| v.is_finite()));
    }
    if samples.is_empty() {
        return None;
    }
    let hi_pct = percentile(&mut samples, 0.999);
    let max_val = samples.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let (bg, sigma) = sigma_clipped_stats(&mut samples, 3.0, 3);
    let lo = (bg - 2.0 * sigma) as f32;
    let hi = if hi_pct > lo { hi_pct } else { max_val };
    let range = hi - lo;
    if !range.is_finite() || range < 1e-10 {
        return None;
    }
    Some((lo, hi))
}

fn stretch_rgb_shared(
    r: &Array2<f32>,
    g: &Array2<f32>,
    b: &Array2<f32>,
) -> (Array2<f32>, Array2<f32>, Array2<f32>) {
    match robust_stretch_bounds(&[r, g, b]) {
        Some((lo, hi)) => {
            arcsinh_stretch_rgb_with_stats(r, g, b, Some(lo), Some(hi), PREVIEW_STRETCH_FACTOR, 1.0)
        }
        None => (
            Array2::zeros(r.dim()),
            Array2::zeros(g.dim()),
            Array2::zeros(b.dim()),
        ),
    }
}

fn stretch_mono_robust(ch: &Array2<f32>) -> Array2<f32> {
    match robust_stretch_bounds(&[ch]) {
        Some((lo, hi)) => arcsinh_stretch_with_stats(ch, lo, hi, PREVIEW_STRETCH_FACTOR, 1.0),
        None => Array2::zeros(ch.dim()),
    }
}

fn pixel_noise_sigma(frame: &Array2<f32>, stride: usize) -> f64 {
    let (rows, cols) = frame.dim();
    let mut diffs: Vec<f32> = (0..rows * cols)
        .step_by(stride)
        .filter(|&i| i % cols + 1 < cols)
        .map(|i| frame[[i / cols, i % cols + 1]] - frame[[i / cols, i % cols]])
        .filter(|d| d.is_finite())
        .collect();
    if diffs.is_empty() {
        return 0.0;
    }
    robust_sigma_of(&mut diffs) / std::f64::consts::SQRT_2
}

fn normalize_frames(
    frames: &[Array2<f32>],
    input_index: &[usize],
    label: &str,
) -> (Vec<Array2<f32>>, Option<Vec<f32>>, Option<String>) {
    let backgrounds: Vec<(f64, f64)> = frames
        .par_iter()
        .map(|frame| {
            let stride = (frame.len() / 65536).max(1);
            let mut samples: Vec<f32> = frame
                .iter()
                .step_by(stride)
                .copied()
                .filter(|v| v.is_finite())
                .collect();
            let (background, _) = sigma_clipped_stats(&mut samples, 3.0, 3);
            (background, pixel_noise_sigma(frame, stride))
        })
        .collect();
    let near_zero = backgrounds
        .iter()
        .position(|&(background, noise)| !(background > 0.0 && background > NORMALIZE_MIN_BACKGROUND_SIGMAS * noise));
    if let Some(index) = near_zero {
        let (background, noise) = backgrounds[index];
        let warning = format!(
            "Normalize before stack was skipped for channel '{}': frame {}'s background ({}) is not above {} sigma of the pixel noise (sigma {}), as in sky-subtracted or pedestal-free data.",
            label,
            input_index[index] + 1,
            format_sig4(background),
            NORMALIZE_MIN_BACKGROUND_SIGMAS,
            format_sig4(noise)
        );
        return (frames.to_vec(), None, Some(warning));
    }
    let divisors: Vec<f32> = backgrounds.iter().map(|&(background, _)| background as f32).collect();
    let scaled = frames
        .par_iter()
        .zip(divisors.par_iter())
        .map(|(frame, &divisor)| {
            let inv_bg = 1.0 / divisor;
            frame.mapv(|v| v * inv_bg)
        })
        .collect();
    (scaled, Some(divisors), None)
}

fn reject_and_combine_stack(
    frames: &[Array2<f32>],
    params: &RejectionParams,
    cancelled: CancelCheck,
) -> Option<(Array2<f32>, Vec<usize>)> {
    let (h, w) = frames[0].dim();
    let n = frames.len();
    let mut result = Array2::<f32>::zeros((h, w));
    let mut rejection_counts = vec![0usize; n];

    let frame_slices: Vec<&[f32]> = frames.iter()
        .map(|f| f.as_slice().expect("contiguous"))
        .collect();

    let rows: Vec<usize> = (0..h).collect();
    let row_data: Vec<(Vec<f32>, Vec<usize>)> = rows.par_iter().map(|&y| {
        if cancelled() {
            return None;
        }
        let mut row = vec![0.0f32; w];
        let mut local_rejected = vec![0usize; n];
        let mut samples: Vec<Sample> = Vec::with_capacity(n);
        let mut scratch = KernelScratch::default();

        let base = y * w;

        for x in 0..w {
            samples.clear();
            let idx = base + x;
            for (i, slice) in frame_slices.iter().enumerate() {
                let v = slice[idx];
                if v.is_finite() {
                    samples.push(Sample::plain(v, i as u16));
                }
            }

            let out = reject_and_combine_with(&mut samples, None, params, &mut scratch);
            for rejected in &samples[out.kept..] {
                local_rejected[rejected.frame as usize] += 1;
            }
            row[x] = out.value;
        }
        Some((row, local_rejected))
    }).collect::<Option<Vec<_>>>()?;

    for (y, (row, local_rej)) in row_data.into_iter().enumerate() {
        for (x, val) in row.into_iter().enumerate() { result[[y, x]] = val; }
        for (i, count) in local_rej.into_iter().enumerate() { rejection_counts[i] += count; }
    }
    Some((result, rejection_counts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::imaging::cosmetic::Defect;
    use crate::infra::fits::reader::test_fixtures::sci_err_dq_mef;
    use crate::infra::fits::writer::write_fits_mono;

    fn frame_with_stars(sky: f32, n_bright: usize) -> Array2<f32> {
        let mut a = Array2::from_elem((40, 40), sky);
        for i in 0..n_bright {
            a[[i, i]] = 1000.0;
        }
        a
    }

    #[test]
    fn normalize_uses_robust_background_not_mean() {
        let a = frame_with_stars(10.0, 30);
        let b = frame_with_stars(10.0, 0);
        let (out, _, skipped) = normalize_frames(&[a, b], &[0, 1], "L");
        assert_eq!(skipped, None);
        let sky_a = out[0][[39, 0]];
        let sky_b = out[1][[39, 0]];
        assert!((sky_a - sky_b).abs() < 0.05, "sky levels diverged: {} vs {}", sky_a, sky_b);
        assert!((sky_a - 1.0).abs() < 0.1, "sky not normalized to ~1: {}", sky_a);
    }

    fn master_with_nebula(sky: f32, nebula: f32, star: f32) -> Array2<f32> {
        let mut a = Array2::from_elem((40, 40), sky);
        for y in 10..14 {
            for x in 10..14 {
                a[[y, x]] = nebula;
            }
        }
        a[[30, 30]] = star;
        a
    }

    #[test]
    fn rgb_preview_uses_shared_robust_stretch() {
        let masters = vec![
            ("R".to_string(), master_with_nebula(1.0, 2.0, 131.0)),
            ("G".to_string(), master_with_nebula(1.0, 2.0, 262.0)),
            ("B".to_string(), master_with_nebula(1.0, 2.0, 50.0)),
        ];
        let rgb = compose_rgb_from_masters(&masters).expect("rgb composed");
        let nr = rgb[[11, 11, 0]];
        let ng = rgb[[11, 11, 1]];
        assert!(nr > 0.2, "nebula R too dark: {}", nr);
        assert!(ng > 0.2, "nebula G too dark: {}", ng);
        assert!(
            (nr - ng).abs() < 0.05 * nr.max(ng),
            "channel balance lost: R={} G={}",
            nr,
            ng
        );
        assert!(rgb[[0, 0, 0]] < nr, "sky not below nebula");
        assert!(rgb[[30, 30, 0]] >= nr, "star not at or above nebula");
    }

    fn lanes(masters: &[(&str, &Array2<f32>)]) -> Vec<(String, Array2<f32>)> {
        masters.iter().map(|(label, master)| (label.to_string(), (*master).clone())).collect()
    }

    fn interleaved_bits(channels: (Array2<f32>, Array2<f32>, Array2<f32>)) -> Option<Array3<u32>> {
        let (r, g, b) = channels;
        Some(Array3::from_shape_fn((r.nrows(), r.ncols(), 3), |(y, x, c)| [&r, &g, &b][c][[y, x]].to_bits()))
    }

    fn composed_bits(masters: &[(String, Array2<f32>)]) -> Option<Array3<u32>> {
        compose_rgb_from_masters(masters).map(|rgb| rgb.mapv(f32::to_bits))
    }

    fn ramp(slope: f32) -> Array2<f32> {
        Array2::from_shape_fn((40, 40), |(y, x)| 1.0 + slope * (x as f32 + 0.5 * y as f32))
    }

    #[test]
    fn narrowband_lanes_give_an_sho_preview() {
        let sii = ramp(0.05);
        let ha = ramp(0.2);
        let oiii = ramp(0.1);

        let sho = interleaved_bits(stretch_rgb_shared(&sii, &ha, &oiii));
        assert_eq!(composed_bits(&lanes(&[("Ha", &ha), ("OIII", &oiii), ("SII", &sii)])), sho);
        assert_eq!(composed_bits(&lanes(&[("sii", &sii), ("HA", &ha), ("oiii", &oiii)])), sho);
        assert_eq!(composed_bits(&lanes(&[("L", &ha), ("Ha", &ha), ("OIII", &oiii), ("SII", &sii)])), sho);

        let hoo = interleaved_bits(stretch_rgb_shared(&ha, &oiii, &oiii));
        assert_eq!(composed_bits(&lanes(&[("Ha", &ha), ("OIII", &oiii)])), hoo);
        assert_ne!(hoo, sho);

        for partial in [lanes(&[("Ha", &ha)]), lanes(&[("SII", &sii), ("OIII", &oiii)]), lanes(&[("Mono", &ha)])] {
            assert_eq!(composed_bits(&partial), None);
        }
    }

    #[test]
    fn rgb_lane_preview_is_bit_identical() {
        let r = master_with_nebula(1.0, 2.0, 131.0);
        let g = master_with_nebula(1.0, 2.0, 262.0);
        let b = master_with_nebula(1.0, 2.0, 50.0);
        let l = ramp(0.1);
        let (rn, gn, bn) = stretch_rgb_shared(&r, &g, &b);

        let rgb = interleaved_bits((rn.clone(), gn.clone(), bn.clone()));
        assert_eq!(composed_bits(&lanes(&[("R", &r), ("G", &g), ("B", &b)])), rgb);
        assert_eq!(composed_bits(&lanes(&[("R", &r), ("G", &g), ("B", &b), ("Ha", &l), ("OIII", &b), ("SII", &r)])), rgb);
        let small_l = l.slice(ndarray::s![..20, ..20]).to_owned();
        assert_eq!(composed_bits(&lanes(&[("L", &small_l), ("R", &r), ("G", &g), ("B", &b)])), rgb);

        let lrgb = interleaved_bits(apply_luminance_rgb(&rn, &gn, &bn, &stretch_mono_robust(&l)));
        assert_ne!(lrgb, rgb);
        assert_eq!(composed_bits(&lanes(&[("L", &l), ("R", &r), ("G", &g), ("B", &b)])), lrgb);
        assert_eq!(composed_bits(&lanes(&[("l", &l), ("r", &r), ("g", &g), ("b", &b), ("Ha", &l), ("OIII", &b), ("SII", &r)])), lrgb);

        let crop = |master: &Array2<f32>| master.slice(ndarray::s![..30, ..36]).to_owned();
        let cropped = interleaved_bits(stretch_rgb_shared(&crop(&r), &crop(&g), &crop(&b)));
        assert_eq!(composed_bits(&lanes(&[("R", &r), ("G", &crop(&g)), ("B", &b), ("L", &l)])), cropped);
    }

    fn frames_1x1(values: &[f32]) -> Vec<Array2<f32>> {
        values.iter().map(|&v| Array2::from_elem((1, 1), v)).collect()
    }

    #[test]
    fn sigma_clip_rejects_lone_outlier_over_tied_background() {
        let frames = frames_1x1(&[1000.0, 1000.0, 1000.0, 1000.0, 60000.0]);
        let config = BatchStackConfig { normalize_before_stack: false, ..Default::default() };
        let (stacked, rejections) = reject_and_combine_stack(&frames, &config.rejection_params(), &|| false).unwrap();
        assert!((stacked[[0, 0]] - 1000.0).abs() < 1e-3, "outlier leaked: {}", stacked[[0, 0]]);
        assert_eq!(rejections, vec![0, 0, 0, 0, 1]);
    }

    #[test]
    fn sigma_clip_keeps_quantized_noise_around_tied_background() {
        let frames = frames_1x1(&[1000.0, 1000.0, 1000.0, 999.0, 1001.0]);
        let config = BatchStackConfig { normalize_before_stack: false, ..Default::default() };
        let (stacked, rejections) = reject_and_combine_stack(&frames, &config.rejection_params(), &|| false).unwrap();
        assert!((stacked[[0, 0]] - 1000.0).abs() < 1e-3);
        assert_eq!(rejections, vec![0, 0, 0, 0, 0]);
    }

    #[test]
    fn batch_stack_config_defaults_to_sigma_clip_mean() {
        let c = BatchStackConfig::default();
        assert_eq!(c.rejection, RejectionMethod::SigmaClip);
        assert_eq!(c.combine, CombineMethod::Mean);
        assert_eq!((c.sigma_low, c.sigma_high), (2.5, 3.0));
    }

    #[test]
    fn reject_and_combine_stack_honours_rejection_and_combine_choice() {
        let frames = frames_1x1(&[1000.0, 1000.0, 1000.0, 1000.0, 60000.0]);
        let config = BatchStackConfig {
            normalize_before_stack: false,
            rejection: RejectionMethod::WinsorizedSigmaClip,
            combine: CombineMethod::Median,
            ..Default::default()
        };
        let (stacked, rejections) = reject_and_combine_stack(&frames, &config.rejection_params(), &|| false).unwrap();
        assert!((stacked[[0, 0]] - 1000.0).abs() < 1e-3, "outlier leaked: {}", stacked[[0, 0]]);
        assert_eq!(rejections, vec![0, 0, 0, 0, 1]);

        let frames = frames_1x1(&[1.0, 2.0, 3.0, 4.0, 100.0]);
        let config = BatchStackConfig {
            normalize_before_stack: false,
            rejection: RejectionMethod::None,
            combine: CombineMethod::Median,
            ..Default::default()
        };
        let (stacked, rejections) = reject_and_combine_stack(&frames, &config.rejection_params(), &|| false).unwrap();
        assert_eq!(stacked[[0, 0]], 3.0);
        assert_eq!(rejections, vec![0; 5]);
    }

    fn pseudo_noise(y: usize, x: usize) -> f32 {
        let h = (y as u32).wrapping_mul(2654435761) ^ (x as u32).wrapping_mul(40503);
        (h % 11) as f32 * 0.3
    }

    fn dark_with_hot_pixel() -> Array2<f32> {
        let mut dark = Array2::from_shape_fn((16, 16), |(y, x)| 10.0 + pseudo_noise(y, x));
        dark[[5, 5]] = 1000.0;
        dark
    }

    fn light_with_hot_pixel() -> Array2<f32> {
        let mut light = Array2::from_shape_fn((16, 16), |(y, x)| 110.0 + pseudo_noise(y, x));
        light[[5, 5]] = 5000.0;
        light
    }

    fn dark_hot_config() -> CosmeticConfig {
        CosmeticConfig { use_master_dark: true, dark_hot_sigma: Some(5.0), ..Default::default() }
    }

    fn dark_only_masters() -> CalibrationMasters {
        CalibrationMasters { dark: Some(dark_with_hot_pixel()), flat: None, bias: None, dark_groups: Vec::new() }
    }

    #[test]
    fn cosmetic_step_repairs_hot_pixel_flagged_by_the_master_dark() {
        let masters = dark_only_masters();
        let light = light_with_hot_pixel();
        let plan = CosmeticPlan::build(&dark_hot_config(), masters.dark.as_ref()).unwrap();
        let channel = plan.for_dims(light.dim()).unwrap();

        let untouched = calibrate_light(&light, &masters, 1.0, None);
        assert!((untouched[[5, 5]] - 4000.0).abs() < 1e-3);

        let (corrected, replaced) = calibrate_light_with_cosmetic(&light, &masters, 1.0, None, Some(&channel));
        assert_eq!(replaced, 1);
        assert!((corrected[[5, 5]] - 100.0).abs() < 1.0, "hot pixel survived: {}", corrected[[5, 5]]);
        for (pos, &v) in untouched.indexed_iter() {
            if pos != (5, 5) {
                assert_eq!(corrected[pos], v);
            }
        }

        let (plain, replaced) = calibrate_light_with_cosmetic(&light, &masters, 1.0, None, None);
        assert_eq!(replaced, 0);
        assert_eq!(plain, untouched);
    }

    #[test]
    fn cosmetic_step_runs_after_dark_subtraction_and_before_flat_division() {
        let mut flat = Array2::from_elem((16, 16), 2.0f32);
        flat[[5, 5]] = 4.0;
        let masters = CalibrationMasters { flat: Some(flat), ..dark_only_masters() };
        let light = light_with_hot_pixel();
        let plan = CosmeticPlan::build(&dark_hot_config(), masters.dark.as_ref()).unwrap();
        let channel = plan.for_dims(light.dim()).unwrap();

        let (corrected, replaced) = calibrate_light_with_cosmetic(&light, &masters, 1.0, None, Some(&channel));
        assert_eq!(replaced, 1);
        assert!((corrected[[5, 5]] - 25.0).abs() < 0.5, "expected neighbour median / flat: {}", corrected[[5, 5]]);
        assert!((corrected[[0, 0]] - 50.0).abs() < 0.5);
    }

    #[test]
    fn run_batch_pipeline_counts_cosmetic_replacements_and_is_off_by_default() {
        let masters = dark_only_masters();
        let channel = ChannelInput {
            lights: (0..3).map(|_| light_with_hot_pixel()).collect(),
            label: "L".into(),
            dark_scales: vec![1.0; 3],
            cfa: false,
            dark_group: Vec::new(),
            light_temp_c: Vec::new(),
        };
        let stack = BatchStackConfig {
            normalize_before_stack: false,
            rejection: RejectionMethod::None,
            ..Default::default()
        };

        let with_cosmetic = BatchPipelineConfig {
            stack: stack.clone(),
            align: false,
            cosmetic: Some(dark_hot_config()),
            dark_optimize: false,
        };
        let res = run_batch_pipeline(vec![channel.clone()], &masters, &with_cosmetic).unwrap();
        assert_eq!(res.stats.channels[0].cosmetic_replaced, Some(3));
        assert!((res.master_channels[0].1[[5, 5]] - 100.0).abs() < 1.0);

        let default_config = BatchPipelineConfig { stack, align: false, ..Default::default() };
        assert!(default_config.cosmetic.is_none());
        let res = run_batch_pipeline(vec![channel], &masters, &default_config).unwrap();
        assert_eq!(res.stats.channels[0].cosmetic_replaced, None);
        assert!((res.master_channels[0].1[[5, 5]] - 4000.0).abs() < 1e-2);
    }

    #[test]
    fn cosmetic_plan_merges_defect_list_and_auto_map_and_skips_a_missing_dark() {
        let cfg = CosmeticConfig {
            use_master_dark: true,
            auto_hot_sigma: Some(5.0),
            defects: vec![Defect::Point { x: 2, y: 3 }],
            ..Default::default()
        };
        let plan = CosmeticPlan::build(&cfg, None).unwrap();
        let mut light = Array2::from_shape_fn((16, 16), |(y, x)| 100.0 + pseudo_noise(y, x));
        light[[9, 9]] = 5000.0;
        let channel = plan.for_dims(light.dim()).unwrap();
        let masters = CalibrationMasters { dark: None, flat: None, bias: None, dark_groups: Vec::new() };

        let (corrected, replaced) = calibrate_light_with_cosmetic(&light, &masters, 1.0, None, Some(&channel));
        assert_eq!(replaced, 2);
        assert!(corrected[[9, 9]] < 104.0, "auto hot pixel survived: {}", corrected[[9, 9]]);
        assert!((corrected[[3, 2]] - light[[3, 2]]).abs() < 4.0);
        assert_ne!(corrected[[3, 2]], light[[3, 2]]);

        let outside = CosmeticConfig {
            use_master_dark: false,
            defects: vec![Defect::Point { x: 40, y: 0 }],
            ..Default::default()
        };
        let plan = CosmeticPlan::build(&outside, None).unwrap();
        assert!(plan.for_dims((16, 16)).is_err());

        let nothing = CosmeticConfig { use_master_dark: false, ..Default::default() };
        let plan = CosmeticPlan::build(&nothing, None).unwrap();
        let channel = plan.for_dims(light.dim()).unwrap();
        let (same, replaced) = calibrate_light_with_cosmetic(&light, &masters, 1.0, None, Some(&channel));
        assert_eq!(replaced, 0);
        assert_eq!(same, light);
    }

    #[test]
    fn cosmetic_plan_rejects_invalid_sigma_and_amount() {
        let zero_sigma = CosmeticConfig { dark_hot_sigma: Some(0.0), ..Default::default() };
        assert!(CosmeticPlan::build(&zero_sigma, None).is_err());
        let nan_sigma = CosmeticConfig { auto_cold_sigma: Some(f32::NAN), ..Default::default() };
        assert!(validate_cosmetic_config(&nan_sigma).is_err());
        let bad_amount = CosmeticConfig { amount: 1.5, ..Default::default() };
        assert!(validate_cosmetic_config(&bad_amount).is_err());
        assert!(validate_cosmetic_config(&CosmeticConfig::default()).is_ok());
    }

    #[test]
    fn carries_dq_plane_detects_dq_extensions_only() {
        let dir = tempfile::tempdir().unwrap();
        let mef = dir.path().join("mef.fits");
        sci_err_dq_mef(&mef, 4, 4, vec![0i32; 16]);
        let mef_path = mef.to_str().unwrap().to_string();
        let plain = dir.path().join("plain.fits");
        let plain_path = plain.to_str().unwrap().to_string();
        write_fits_mono(&plain_path, &Array2::from_elem((4, 4), 1.0f32), None).unwrap();

        assert!(carries_dq_plane(&mef_path));
        assert!(carries_dq_plane(&format!("{}#hdu=1", mef_path)));
        assert!(!carries_dq_plane(&plain_path));
        assert!(!carries_dq_plane("C:/definitely/missing/light.fits"));
    }

    fn seeded_uniform(rows: usize, cols: usize, amplitude: f32, seed: u32) -> Array2<f32> {
        let mut state = seed;
        Array2::from_shape_fn((rows, cols), |_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as f32 / (1u32 << 24) as f32 * amplitude
        })
    }

    fn seeded_gaussian(rows: usize, cols: usize, sigma: f32, seed: u64) -> Array2<f32> {
        use rand::rngs::StdRng;
        use rand::{Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(seed);
        Array2::from_shape_fn((rows, cols), |_| {
            let u1: f64 = rng.gen::<f64>().max(1e-30);
            let u2: f64 = rng.gen::<f64>();
            ((-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()) as f32 * sigma
        })
    }

    fn robust_sigma(frame: &Array2<f32>) -> f32 {
        let mut values: Vec<f32> = frame.iter().copied().filter(|v| v.is_finite()).collect();
        let median = median_f32_mut(&mut values);
        exact_mad_mut(&mut values, median) * MAD_TO_SIGMA as f32
    }

    fn scaled_dark_scene(noise_seed: u64) -> (Array2<f32>, Array2<f32>, Array2<f32>) {
        let bias = Array2::from_shape_fn((128, 128), |(y, x)| 300.0 + ((x + y) % 3) as f32);
        let dark_pattern = seeded_uniform(128, 128, 300.0, 99);
        let noise = seeded_gaussian(128, 128, 5.0, noise_seed);
        let mut light = &bias + &dark_pattern.mapv(|d| 0.7 * d) + 500.0 + &noise;
        light[[10, 10]] = 60000.0;
        light[[50, 60]] = 40000.0;
        light[[51, 60]] = 45000.0;
        (light, bias, dark_pattern)
    }

    #[test]
    fn dark_optimization_recovers_the_scale_and_lowers_the_calibrated_noise() {
        let (light, bias, dark) = scaled_dark_scene(7);

        let fit = optimize_dark_scale(&light, Some(&bias), &dark, 1.0);
        assert_eq!(fit.refused, None);
        let k = fit.scale;
        assert!((k - 0.7).abs() <= 0.05, "recovered dark scale {k}");

        let masters = CalibrationMasters { dark: Some(dark), flat: None, bias: Some(bias), dark_groups: Vec::new() };
        let optimized = robust_sigma(&calibrate_light(&light, &masters, k, None));
        let unit = robust_sigma(&calibrate_light(&light, &masters, 1.0, None));
        assert!(optimized < unit, "optimized sigma {optimized} not below unit-scale sigma {unit}");
        assert!(optimized < 7.0, "optimized sigma {optimized} far from the injected 5.0");
    }

    #[test]
    fn golden_section_finds_a_quadratic_minimum_within_tolerance_and_budget() {
        let mut evaluations = 0usize;
        let k = golden_section_minimum(0.0, 3.0, 1e-3, 40, |x| {
            evaluations += 1;
            (x - 1.234).powi(2)
        });
        assert!((k - 1.234).abs() < 1e-3, "minimum {k}");
        assert!(evaluations <= 40, "{evaluations} evaluations");
    }

    #[test]
    fn dark_optimization_sample_drops_stars_and_falls_back_without_a_dark() {
        let light: Vec<f32> = (0..1000).map(|i| if i == 500 { 1e6 } else { 100.0 + (i % 7) as f32 }).collect();
        let dark: Vec<f32> = (0..1000).map(|i| (i % 5) as f32).collect();
        let sample = dark_optimize_sample(&light, None, &dark);
        assert_eq!(sample.dark.len(), 999);
        assert!(sample.light_minus_bias.iter().all(|&v| v < 1e5));

        let mismatched = Array2::from_elem((4, 4), 1.0f32);
        assert_eq!(
            optimize_dark_scale(&Array2::from_elem((8, 8), 5.0f32), None, &mismatched, 0.4),
            DarkScaleFit { scale: 0.4, refused: None }
        );
    }

    fn single_light_run(light: Array2<f32>, masters: &CalibrationMasters) -> BatchPipelineResult {
        let channel = ChannelInput { lights: vec![light], label: "L".into(), dark_scales: vec![1.0], cfa: false, dark_group: Vec::new(), light_temp_c: Vec::new() };
        let config = BatchPipelineConfig {
            stack: BatchStackConfig { normalize_before_stack: false, rejection: RejectionMethod::None, ..Default::default() },
            align: false,
            cosmetic: None,
            dark_optimize: true,
        };
        run_batch_pipeline(vec![channel], masters, &config).unwrap()
    }

    fn master_median(res: &BatchPipelineResult) -> f32 {
        let mut values: Vec<f32> = res.master_channels[0].1.iter().copied().collect();
        median_f32_mut(&mut values)
    }

    #[test]
    fn dark_optimization_is_refused_without_a_master_bias() {
        let (light, bias, pattern) = scaled_dark_scene(5);
        let dark_with_bias = &bias + &pattern;
        let masters = CalibrationMasters { dark: Some(dark_with_bias), flat: None, bias: None, dark_groups: Vec::new() };
        let res = single_light_run(light.clone(), &masters);
        let stats = &res.stats.channels[0];
        assert_eq!((stats.dark_scale_min, stats.dark_scale_max, stats.dark_scale_mean), (Some(1.0), Some(1.0), Some(1.0)));
        let unit = calibrate_light(&light, &masters, 1.0, None);
        assert_eq!(res.master_channels[0].1, unit, "a (1 - k) * bias pedestal was left in the light");
    }

    #[test]
    fn dark_optimization_keeps_the_provided_scale_when_the_dark_has_no_pattern() {
        let n = 512;
        let dark_noise = seeded_gaussian(n, n, 1.0, 21);
        let light_noise = seeded_gaussian(n, n, 10.0, 22);
        let hot = |y: usize, x: usize| if (y * 31 + x * 17) % 997 == 0 { 500.0f32 } else { 0.0 };
        let bias = Array2::from_elem((n, n), 300.0f32);
        let dark = Array2::from_shape_fn((n, n), |(y, x)| 40.0 + hot(y, x) + dark_noise[[y, x]]);
        let light = Array2::from_shape_fn((n, n), |(y, x)| 300.0 + 1000.0 + 40.0 + hot(y, x) + light_noise[[y, x]]);
        let masters = CalibrationMasters { dark: Some(dark), flat: None, bias: Some(bias), dark_groups: Vec::new() };
        let res = single_light_run(light, &masters);
        assert_eq!(res.stats.channels[0].dark_scale_mean, Some(1.0));
        assert!(res.stats.channels[0].warnings.is_empty(), "{:?}", res.stats.channels[0].warnings);
        let sky = master_median(&res);
        assert!((sky - 1000.0).abs() < 1.0, "dark pedestal left in the sky: {}", sky);
    }

    fn sparse_hot(y: usize, x: usize) -> f32 {
        if (y * 31 + x * 17) % 997 == 0 {
            500.0
        } else {
            0.0
        }
    }

    fn level_with_hot(n: usize, level: f32, noise: f32, seed: u64) -> Array2<f32> {
        Array2::from_shape_fn((n, n), |(y, x)| level + sparse_hot(y, x)) + seeded_gaussian(n, n, noise, seed)
    }

    fn mean_frame(frames: &[Array2<f32>]) -> Array2<f32> {
        let mut sum = Array2::<f32>::zeros(frames[0].dim());
        for frame in frames {
            sum += frame;
        }
        sum / frames.len() as f32
    }

    fn assert_dark_fit_refused(res: &BatchPipelineResult) {
        let stats = &res.stats.channels[0];
        assert_eq!(stats.dark_scale_mean, Some(1.0), "{:?}", stats.warnings);
        let sky = master_median(res);
        assert!((sky - 20.0).abs() < 2.0, "dark pedestal left in the sky: {sky}");
        assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
        let warning = &stats.warnings[0];
        assert!(warning.starts_with("Channel 'L': dark optimisation was not applied to 1 of 1 frames: "), "{warning}");
        assert!(warning.contains("shows no pattern at least twice the calibrated noise"), "{warning}");
        assert!(!warning.contains("probably too noisy"), "{warning}");
        assert!(warning.contains("so the exposure ratio 1.00 was used"), "{warning}");
    }

    #[test]
    fn dark_optimization_keeps_the_exposure_ratio_when_a_noisy_master_dark_drives_k_to_zero() {
        let n = 256;
        let bias = Array2::from_elem((n, n), 300.0f32);
        let darks: Vec<Array2<f32>> = (0..3).map(|i| level_with_hot(n, 36.0, 8.0, 40 + i)).collect();
        let light = level_with_hot(n, 300.0 + 20.0 + 36.0, 5.0, 50);
        let masters = CalibrationMasters { dark: Some(mean_frame(&darks)), flat: None, bias: Some(bias), dark_groups: Vec::new() };
        assert_dark_fit_refused(&single_light_run(light, &masters));
    }

    #[test]
    fn dark_optimization_falls_back_with_a_noisy_shared_master_bias() {
        let n = 256;
        let bias_frames: Vec<Array2<f32>> = (0..3).map(|i| seeded_gaussian(n, n, 8.0, 60 + i) + 300.0).collect();
        let master_bias = mean_frame(&bias_frames);
        let darks: Vec<Array2<f32>> = (0..3).map(|i| level_with_hot(n, 336.0, 8.0, 70 + i)).collect();
        let master_dark = mean_frame(&darks) - &master_bias;
        let light = level_with_hot(n, 356.0, 5.0, 80);
        let masters = CalibrationMasters { dark: Some(master_dark), flat: None, bias: Some(master_bias), dark_groups: Vec::new() };
        assert_dark_fit_refused(&single_light_run(light, &masters));
    }

    #[test]
    fn run_batch_pipeline_reports_dark_scale_stats_and_only_optimizes_when_asked() {
        let (light_a, bias, dark) = scaled_dark_scene(11);
        let (light_b, _, _) = scaled_dark_scene(12);
        let masters = CalibrationMasters { dark: Some(dark), flat: None, bias: Some(bias), dark_groups: Vec::new() };
        let channel = ChannelInput {
            lights: vec![light_a, light_b],
            label: "L".into(),
            dark_scales: vec![1.0; 2],
            cfa: false,
            dark_group: Vec::new(),
            light_temp_c: Vec::new(),
        };
        let stack = BatchStackConfig { normalize_before_stack: false, rejection: RejectionMethod::None, ..Default::default() };

        let plain = BatchPipelineConfig { stack: stack.clone(), align: false, ..Default::default() };
        assert!(!plain.dark_optimize);
        let res = run_batch_pipeline(vec![channel.clone()], &masters, &plain).unwrap();
        let stats = &res.stats.channels[0];
        assert_eq!((stats.dark_scale_min, stats.dark_scale_max, stats.dark_scale_mean), (Some(1.0), Some(1.0), Some(1.0)));
        let unit_sigma = robust_sigma(&res.master_channels[0].1);

        let optimized = BatchPipelineConfig { stack: stack.clone(), align: false, dark_optimize: true, ..Default::default() };
        let res = run_batch_pipeline(vec![channel.clone()], &masters, &optimized).unwrap();
        let stats = &res.stats.channels[0];
        let mean = stats.dark_scale_mean.expect("dark scale reported");
        assert!((mean - 0.7).abs() <= 0.05, "mean dark scale {mean}");
        assert!(stats.dark_scale_min.unwrap() <= mean && mean <= stats.dark_scale_max.unwrap());
        let optimized_sigma = robust_sigma(&res.master_channels[0].1);
        assert!(optimized_sigma < unit_sigma, "{optimized_sigma} vs {unit_sigma}");
        assert!(stats.warnings.is_empty(), "{:?}", stats.warnings);

        let no_dark = CalibrationMasters { dark: None, flat: None, bias: masters.bias.clone(), dark_groups: Vec::new() };
        let res = run_batch_pipeline(vec![channel], &no_dark, &optimized).unwrap();
        let stats = &res.stats.channels[0];
        assert_eq!((stats.dark_scale_min, stats.dark_scale_max, stats.dark_scale_mean), (None, None, None));
    }

    fn three_frame_channel() -> ChannelInput {
        ChannelInput {
            lights: (0..3).map(|_| light_with_hot_pixel()).collect(),
            label: "L".into(),
            dark_scales: vec![1.0; 3],
            cfa: false,
            dark_group: Vec::new(),
            light_temp_c: Vec::new(),
        }
    }

    #[test]
    fn cancellable_pipeline_polls_per_frame_and_per_row_and_matches_the_plain_run() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let masters = dark_only_masters();
        let config = BatchPipelineConfig { align: false, ..Default::default() };
        let calls = AtomicUsize::new(0);
        let never = || {
            calls.fetch_add(1, Ordering::SeqCst);
            false
        };
        let polled = run_batch_pipeline_cancellable(vec![three_frame_channel()], &masters, &config, &never).unwrap();
        let plain = run_batch_pipeline(vec![three_frame_channel()], &masters, &config).unwrap();
        assert_eq!(polled.master_channels, plain.master_channels);
        let (frames, rows) = (3, 16);
        assert!(calls.load(Ordering::SeqCst) >= frames + rows, "hook polled {} times", calls.load(Ordering::SeqCst));
    }

    #[test]
    fn cancellable_pipeline_stops_inside_the_combine_with_a_cancel_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let masters = dark_only_masters();
        let config = BatchPipelineConfig { align: false, ..Default::default() };
        let checks_before_combine = 1 + 3 + 1;
        let calls = AtomicUsize::new(0);
        let cancel_in_combine = || calls.fetch_add(1, Ordering::SeqCst) >= checks_before_combine;
        let err = run_batch_pipeline_cancellable(vec![three_frame_channel()], &masters, &config, &cancel_in_combine)
            .unwrap_err();
        assert!(err.to_lowercase().contains("cancel"), "{err}");
        assert!(calls.load(Ordering::SeqCst) > checks_before_combine);

        let err = run_batch_pipeline_cancellable(vec![three_frame_channel()], &masters, &config, &|| true).unwrap_err();
        assert!(err.to_lowercase().contains("cancel"), "{err}");
    }

    type ResultBits = (Vec<(String, Array2<u32>)>, Option<Array3<u32>>, serde_json::Value);

    fn result_bits(result: &BatchPipelineResult) -> ResultBits {
        let masters = result.master_channels.iter().map(|(label, master)| (label.clone(), master.mapv(f32::to_bits))).collect();
        (masters, result.rgb.as_ref().map(|rgb| rgb.mapv(f32::to_bits)), serde_json::to_value(&result.stats).unwrap())
    }

    fn outlier_channel(label: &str, seed: u64) -> ChannelInput {
        let lights: Vec<Array2<f32>> = (0..7u64)
            .map(|i| {
                let mut light = seeded_gaussian(24, 24, 3.0, seed + i) + (1000.0 + 4.0 * i as f32);
                if i == 2 {
                    light[[3, 4]] = 60000.0;
                }
                if i == 5 {
                    light[[10, 10]] = 0.0;
                }
                light
            })
            .collect();
        ChannelInput { label: label.into(), ..light_channel(lights) }
    }

    fn sx02_levels() -> ChannelInput {
        light_channel([100.0f32, 101.0, 102.0, 103.0, 104.0, 1000.0, 2000.0].iter().map(|&v| Array2::from_elem((8, 8), v)).collect())
    }

    #[test]
    fn cancellable_entry_equals_the_rejection_entry_with_default_params() {
        let none = CalibrationMasters::default();
        let rgb = || vec![outlier_channel("R", 10), outlier_channel("G", 20), outlier_channel("B", 30)];
        let methods = [
            RejectionMethod::None,
            RejectionMethod::SigmaClip,
            RejectionMethod::WinsorizedSigmaClip,
            RejectionMethod::LinearFitClip,
            RejectionMethod::PercentileClip,
            RejectionMethod::MinMax,
        ];
        for rejection in methods {
            for combine in [CombineMethod::Mean, CombineMethod::Median] {
                let config = BatchPipelineConfig {
                    stack: BatchStackConfig { rejection, combine, ..Default::default() },
                    align: false,
                    ..Default::default()
                };
                let cancellable = run_batch_pipeline_cancellable(rgb(), &none, &config, &never_cancelled).unwrap();
                let defaults = config.stack.rejection_params();
                let with_rejection = run_batch_pipeline_with_rejection(rgb(), &none, &config, &defaults, &never_cancelled).unwrap();
                assert_eq!(result_bits(&cancellable), result_bits(&with_rejection), "{rejection:?} {combine:?}");
            }
        }

        let min_max = plain_stack(RejectionMethod::MinMax, false);
        let one_one = run_batch_pipeline_cancellable(vec![sx02_levels()], &none, &min_max, &never_cancelled).unwrap();
        assert!(one_one.master_channels[0].1.iter().all(|&v| v == 282.0), "{:?}", one_one.master_channels[0].1);
        let two_two = RejectionParams { minmax_low: 2, minmax_high: 2, ..min_max.stack.rejection_params() };
        let trimmed = run_batch_pipeline_with_rejection(vec![sx02_levels()], &none, &min_max, &two_two, &never_cancelled).unwrap();
        assert!(trimmed.master_channels[0].1.iter().all(|&v| v == 103.0), "{:?}", trimmed.master_channels[0].1);
        assert_eq!(trimmed.stats.channels[0].lights_after_rejection, vec![64, 64, 0, 0, 0, 64, 64]);

        let percentile = plain_stack(RejectionMethod::PercentileClip, false);
        let pedestal = || light_channel((0..5).map(|i| seeded_gaussian(64, 64, 1.0, 90 + i) + 1000.0).collect());
        assert!(run_batch_pipeline_cancellable(vec![pedestal()], &none, &percentile, &never_cancelled).is_ok());
        let narrow = RejectionParams { percentile_low: 0.0001, percentile_high: 0.0001, ..percentile.stack.rejection_params() };
        let err = run_batch_pipeline_with_rejection(vec![pedestal()], &none, &percentile, &narrow, &never_cancelled).unwrap_err();
        assert!(err.starts_with("Channel 'L': Percentile clipping keeps samples within 0.01% below and 0.01% above"), "{err}");
    }

    fn blob_light(cy: f32, cx: f32) -> Array2<f32> {
        Array2::from_shape_fn((300, 300), |(y, x)| {
            let dy = y as f32 - cy;
            let dx = x as f32 - cx;
            100.0 + 1000.0 * (-(dy * dy + dx * dx) / 18.0).exp()
        })
    }

    fn light_channel(lights: Vec<Array2<f32>>) -> ChannelInput {
        let n = lights.len();
        ChannelInput {
            lights,
            label: "L".into(),
            dark_scales: vec![1.0; n],
            cfa: false,
            dark_group: Vec::new(),
            light_temp_c: Vec::new(),
        }
    }

    fn aligned_mean_stack() -> BatchPipelineConfig {
        BatchPipelineConfig {
            stack: BatchStackConfig {
                normalize_before_stack: false,
                rejection: RejectionMethod::None,
                ..Default::default()
            },
            align: true,
            ..Default::default()
        }
    }

    #[test]
    fn pipeline_leaves_out_a_frame_it_cannot_register_and_names_it() {
        let reference = blob_light(150.0, 50.0);
        let channel = light_channel(vec![reference.clone(), reference, blob_light(150.0, 250.0)]);
        let res = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &aligned_mean_stack()).unwrap();
        let master = &res.master_channels[0].1;
        let stats = &res.stats.channels[0];
        assert!((master[[150, 250]] - 100.0).abs() < 1e-3, "the unregistered blob was stacked: {}", master[[150, 250]]);
        assert!((master[[150, 50]] - 1100.0).abs() < 1e-2, "the reference blob was diluted: {}", master[[150, 50]]);
        assert_eq!(stats.lights_input, 3);
        assert_eq!(stats.lights_after_rejection.len(), 2);
        assert_eq!(stats.excluded_frames, vec![2]);
        assert_eq!(
            stats.warnings,
            vec![
                "Channel 'L': frame 3 of 3 was left out of the stack: it could not be aligned to frame 1 (identity, confidence 0.00)"
                    .to_string()
            ]
        );
    }

    #[test]
    fn the_pipeline_checks_a_confident_phase_shift_against_the_star_match() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let reference = a1_reference(A1_SIZE, A1_STARS);
        let peak = reference.indexed_iter().max_by(|a, b| a.1.total_cmp(b.1)).map(|(idx, _)| idx).unwrap();
        let channel = light_channel(vec![
            reference.clone(),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0)),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Mirrored),
        ]);
        let res = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &aligned_mean_stack()).unwrap();
        let stats = &res.stats.channels[0];
        assert_eq!(stats.excluded_frames, vec![2], "{:?}", stats.warnings);
        assert_eq!(stats.lights_after_rejection.len(), 2);
        assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
        assert!(stats.warnings[0].contains("reflection"), "{:?}", stats.warnings);
        let master = &res.master_channels[0].1;
        assert!(
            master[peak] >= reference[peak] * 0.75,
            "the rotated frame diluted the star: {} vs {}",
            master[peak],
            reference[peak]
        );
    }

    #[test]
    fn the_pipeline_leaves_out_a_frame_whose_wide_rotation_fit_is_too_weak_to_trust() {
        use crate::core::alignment::triangles::{a1_frame, a1_jittered_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let channel = light_channel(vec![
            a1_reference(A1_SIZE, A1_STARS),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Rotated(0.0)),
            a1_jittered_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0), 1.2),
        ]);
        let res = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &aligned_mean_stack()).unwrap();
        let stats = &res.stats.channels[0];
        assert_eq!(stats.excluded_frames, vec![2], "{:?}", stats.warnings);
        assert_eq!(stats.lights_after_rejection.len(), 2);
        assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
        assert!(
            stats.warnings[0].starts_with(
                "Channel 'L': frame 3 of 3 was left out of the stack: it could not be aligned to frame 1 (identity, confidence 0.00: rotation "
            ),
            "{}",
            stats.warnings[0]
        );
        assert!(stats.warnings[0].contains("needs at least"), "{}", stats.warnings[0]);
    }

    #[test]
    fn the_pipeline_names_a_frame_that_kept_its_shift_after_the_star_match_was_refused() {
        use crate::core::alignment::triangles::{a1_frame, a1_reference, FrameView};
        let channel = light_channel(vec![
            a1_reference(1000, 6),
            a1_frame(1000, 6, FrameView::Dithered { deg: 0.6, shift: (6.0, -4.0) }),
        ]);
        let res = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &aligned_mean_stack()).unwrap();
        let stats = &res.stats.channels[0];
        assert!(stats.excluded_frames.is_empty(), "{:?}", stats.warnings);
        assert_eq!(stats.lights_after_rejection.len(), 2);
        assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
        assert!(
            stats.warnings[0].starts_with("Channel 'L': frame 2 of 2 was stacked on a phase_correlation shift (confidence "),
            "{}",
            stats.warnings[0]
        );
        assert!(
            stats.warnings[0].contains(") after its star match was refused: the star match disagrees with the (")
                && stats.warnings[0].contains(") px shift but is not decisive: 6 of 6 inliers at RMS "),
            "{}",
            stats.warnings[0]
        );
    }

    #[test]
    fn the_pipeline_registers_a_rotated_frame_with_a_small_dither_through_the_star_transform() {
        use crate::core::alignment::triangles::{a1_brightest_outer_star, a1_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let reference = a1_reference(A1_SIZE, A1_STARS);
        let corner_star = a1_brightest_outer_star(A1_SIZE, A1_STARS);
        let channel = light_channel(vec![
            reference.clone(),
            a1_frame(A1_SIZE, A1_STARS, FrameView::Dithered { deg: 0.3, shift: (4.0, 0.0) }),
        ]);
        let res = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &aligned_mean_stack()).unwrap();
        let stats = &res.stats.channels[0];
        assert!(stats.excluded_frames.is_empty(), "{:?}", stats.warnings);
        assert!(stats.warnings.is_empty(), "{:?}", stats.warnings);
        let master = &res.master_channels[0].1;
        assert!(
            master[corner_star] >= reference[corner_star] * 0.75,
            "the outer star at {corner_star:?} was diluted: {} vs {}",
            master[corner_star],
            reference[corner_star]
        );
    }

    #[test]
    fn unregistered_reason_carries_the_star_match_rejection() {
        use crate::core::alignment::affine::{AffineAlignMethod, AffineAlignResult, AffineTransform};
        let unregistered = |rejection: Option<&str>| AffineAlignResult {
            transform: AffineTransform::identity(),
            matched_stars: 60,
            inliers: 41,
            residual_px: 0.01,
            rms_px: 0.01,
            method: AffineAlignMethod::Identity,
            confidence: 0.0,
            rejection: rejection.map(str::to_string),
        };
        assert_eq!(unregistered_reason(&unregistered(None)), "identity, confidence 0.00");
        assert_eq!(
            unregistered_reason(&unregistered(Some("reflection (det=-1.000) rejected"))),
            "identity, confidence 0.00: reflection (det=-1.000) rejected"
        );
    }

    fn plain_stack(rejection: RejectionMethod, normalize_before_stack: bool) -> BatchPipelineConfig {
        BatchPipelineConfig {
            stack: BatchStackConfig { normalize_before_stack, rejection, ..Default::default() },
            align: false,
            ..Default::default()
        }
    }

    #[test]
    fn pipeline_refuses_percentile_clip_on_sky_subtracted_lights() {
        let lights: Vec<Array2<f32>> = (0..5).map(|i| seeded_gaussian(64, 64, 1.0, 90 + i)).collect();
        let err = run_batch_pipeline(
            vec![light_channel(lights)],
            &CalibrationMasters::default(),
            &plain_stack(RejectionMethod::PercentileClip, false),
        )
        .expect_err("percentile clipping ran on sky-subtracted lights");
        assert!(err.starts_with("Channel 'L': Percentile clipping keeps samples"), "{err}");
        assert!(err.contains("sigma clipping"), "{err}");

        let pedestal: Vec<Array2<f32>> = (0..5).map(|i| seeded_gaussian(64, 64, 1.0, 90 + i) + 1000.0).collect();
        let res = run_batch_pipeline(
            vec![light_channel(pedestal)],
            &CalibrationMasters::default(),
            &plain_stack(RejectionMethod::PercentileClip, false),
        );
        assert!(res.is_ok(), "{:?}", res.err());
    }

    #[test]
    fn normalize_skips_every_frame_when_one_background_is_within_three_sigma_of_zero() {
        let clear = seeded_gaussian(64, 64, 1.0, 101) + 100.0;
        let near_zero = seeded_gaussian(64, 64, 1.0, 102) + 0.012;
        let frames = vec![clear, near_zero];
        let (out, _, skipped) = normalize_frames(&frames, &[0, 1], "L");
        assert_eq!(out, frames, "a frame was scaled although one background is not above 3 sigma");
        let warning = skipped.expect("no warning for a skipped normalisation");
        assert!(
            warning.starts_with("Normalize before stack was skipped for channel 'L': frame 2's background ("),
            "{warning}"
        );
        assert!(warning.contains(") is not above 3 sigma of the pixel noise (sigma "), "{warning}");
        assert!(warning.ends_with("), as in sky-subtracted or pedestal-free data."), "{warning}");

        let lights: Vec<Array2<f32>> = (0..4)
            .map(|i| seeded_gaussian(64, 64, 1.0, 110 + i as u64) + 0.01 * (i + 1) as f32)
            .collect();
        let res = run_batch_pipeline(
            vec![light_channel(lights)],
            &CalibrationMasters::default(),
            &plain_stack(RejectionMethod::SigmaClip, true),
        )
        .unwrap();
        let warnings = &res.stats.channels[0].warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("Normalize before stack was skipped for channel 'L': frame 1's"), "{warnings:?}");
    }

    #[test]
    fn normalize_still_scales_frames_with_a_clear_background() {
        let frames = vec![seeded_gaussian(64, 64, 1.0, 121) + 100.0, seeded_gaussian(64, 64, 1.0, 122) + 200.0];
        let (out, _, skipped) = normalize_frames(&frames, &[0, 1], "L");
        assert_eq!(skipped, None);
        for frame in &out {
            let mut values: Vec<f32> = frame.iter().copied().collect();
            let sky = median_f32_mut(&mut values);
            assert!((sky - 1.0).abs() < 0.01, "sky not normalised to 1: {sky}");
        }
    }

    #[test]
    fn normalize_warning_numbers_the_frame_by_its_input_position_when_alignment_left_one_out() {
        let reference = blob_light(150.0, 50.0);
        let pedestal_free = reference.mapv(|v| v - 100.0);
        let channel = light_channel(vec![reference.clone(), blob_light(150.0, 250.0), reference, pedestal_free]);
        let config = BatchPipelineConfig {
            stack: BatchStackConfig { normalize_before_stack: true, rejection: RejectionMethod::None, ..Default::default() },
            align: true,
            ..Default::default()
        };
        let res = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &config).unwrap();
        let stats = &res.stats.channels[0];
        assert_eq!(stats.excluded_frames, vec![1]);
        assert_eq!(stats.warnings.len(), 2, "{:?}", stats.warnings);
        assert!(
            stats.warnings[0].starts_with("Channel 'L': frame 2 of 4 was left out of the stack"),
            "{:?}",
            stats.warnings
        );
        assert!(
            stats.warnings[1]
                .starts_with("Normalize before stack was skipped for channel 'L': frame 4's background (0) is not above 3 sigma"),
            "{:?}",
            stats.warnings
        );
    }

    fn nebula_filled_frame(seed: u64) -> Array2<f32> {
        let n = 128;
        Array2::from_shape_fn((n, n), |(y, x)| 220.0 + 200.0 * ((x + 2 * y) as f32 / 30.0).sin())
            + seeded_gaussian(n, n, 2.0, seed)
    }

    #[test]
    fn normalize_scales_frames_whose_nebulosity_fills_the_field() {
        let frames = vec![nebula_filled_frame(131), nebula_filled_frame(132) * 1.5];
        let (out, _, skipped) = normalize_frames(&frames, &[0, 1], "Ha");
        assert_eq!(skipped, None, "a 220 ADU background with pixel noise 2 was treated as near zero");
        for frame in &out {
            let mut values: Vec<f32> = frame.iter().copied().collect();
            let level = median_f32_mut(&mut values);
            assert!((level - 1.0).abs() < 0.05, "frame not normalised to 1: {level}");
        }
    }

    #[test]
    fn refused_dark_fit_warning_states_the_two_sigma_rule_for_a_weak_but_real_pattern() {
        let weak_pattern = DarkScaleFit {
            scale: 1.0,
            refused: Some(RefusedDarkFit { fitted: 0.7, pattern_sigma: 50.0, residual_sigma: 30.0 }),
        };
        assert_eq!(
            refused_dark_fit_warning("L", &[weak_pattern, DarkScaleFit::kept(1.0)]).as_deref(),
            Some(
                "Channel 'L': dark optimisation was not applied to 1 of 2 frames: the master dark shows no pattern at least twice the calibrated noise (pattern sigma 50.0, calibrated noise 30.0 at the fitted scale 0.70), so the exposure ratio 1.00 was used. If the master dark was built from few frames, its noise can hide the pattern; more darks lower it."
            )
        );
    }

    #[test]
    #[ignore = "reads the WFPC2 mosaics at C:/astrokit/exampleFits/sample-data"]
    fn real_data_normalize_scales_the_wfpc2_nebula_mosaics() {
        let paths = [
            "C:/astrokit/exampleFits/sample-data/502nmos.fits",
            "C:/astrokit/exampleFits/sample-data/656nmos.fits",
            "C:/astrokit/exampleFits/sample-data/673nmos.fits",
        ];
        if paths.iter().any(|p| !std::path::Path::new(p).exists()) {
            return;
        }
        let frames: Vec<Array2<f32>> =
            paths.iter().map(|p| crate::infra::fits::reader::load_fits_image(p).unwrap()).collect();
        let (_, _, skipped) = normalize_frames(&frames, &[0, 1, 2], "L");
        assert_eq!(skipped, None);
    }

    #[test]
    fn pipeline_refuses_a_channel_when_no_frame_registers_to_the_reference() {
        let channel = light_channel(vec![blob_light(150.0, 50.0), blob_light(150.0, 250.0)]);
        let err = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &aligned_mean_stack())
            .expect_err("a channel with a single registered frame was stacked");
        assert!(err.starts_with("Channel 'L': no frame could be aligned to the reference frame (frame 1)"), "{err}");
        assert!(err.contains("frame 2 of 2 was left out of the stack"), "{err}");
        assert!(err.contains("alignment off"), "{err}");
    }

    fn mean_of(image: &Array2<f32>) -> f64 {
        image.iter().map(|&v| v as f64).sum::<f64>() / image.len() as f64
    }

    #[test]
    fn pipeline_master_keeps_negative_background_noise() {
        let lights: Vec<Array2<f32>> = (0..3).map(|i| seeded_gaussian(64, 64, 1.0, 300 + i)).collect();
        let res = run_batch_pipeline(
            vec![light_channel(lights)],
            &CalibrationMasters::default(),
            &plain_stack(RejectionMethod::SigmaClip, false),
        )
        .unwrap();
        let master = &res.master_channels[0].1;
        let mean = mean_of(master);
        assert!(
            mean.abs() < 0.05,
            "master mean {mean} for three frames of zero mean noise: clamping the negatives gives 0.399 of the master sigma"
        );
        assert!((res.stats.channels[0].mean - mean).abs() < 1e-6, "{} vs {mean}", res.stats.channels[0].mean);
    }

    #[test]
    fn sky_normalized_master_is_in_the_units_of_the_first_frame() {
        let lights = vec![seeded_gaussian(64, 64, 1.0, 141) + 100.0, seeded_gaussian(64, 64, 1.0, 142) + 200.0];
        let res = run_batch_pipeline(
            vec![light_channel(lights)],
            &CalibrationMasters::default(),
            &plain_stack(RejectionMethod::SigmaClip, true),
        )
        .unwrap();
        let mut values: Vec<f32> = res.master_channels[0].1.iter().copied().collect();
        let sky = median_f32_mut(&mut values);
        assert!((sky - 100.0).abs() < 1.0, "master sky {sky}, the first frame has 100");
        let stats = serde_json::to_value(&res.stats.channels[0]).unwrap();
        assert_eq!(stats["normalized"], true, "{stats}");
        assert!((stats["mean"].as_f64().unwrap() - 100.0).abs() < 1.0, "{stats}");
    }

    #[test]
    fn a_skipped_sky_normalization_is_reported_as_not_applied() {
        let lights: Vec<Array2<f32>> = (0..4).map(|i| seeded_gaussian(64, 64, 1.0, 150 + i)).collect();
        let res = run_batch_pipeline(
            vec![light_channel(lights)],
            &CalibrationMasters::default(),
            &plain_stack(RejectionMethod::SigmaClip, true),
        )
        .unwrap();
        let stats = serde_json::to_value(&res.stats.channels[0]).unwrap();
        assert_eq!(stats["normalized"], false, "{stats}");
        assert_eq!(res.stats.channels[0].warnings.len(), 1, "{:?}", res.stats.channels[0].warnings);
    }

    #[test]
    fn rejected_pixels_are_reported_by_input_light_when_alignment_left_one_out() {
        let reference = blob_light(150.0, 50.0) + seeded_gaussian(300, 300, 5.0, 160);
        let mut struck = reference.clone();
        struck[[10, 10]] = 400.0;
        let channel = light_channel(vec![reference.clone(), blob_light(150.0, 250.0), reference.clone(), reference, struck]);
        let config = BatchPipelineConfig { align: true, ..plain_stack(RejectionMethod::SigmaClip, false) };
        let res = run_batch_pipeline(vec![channel], &CalibrationMasters::default(), &config).unwrap();
        let stats = &res.stats.channels[0];
        assert_eq!(stats.excluded_frames, vec![1], "{:?}", stats.warnings);
        let struck_pixels = stats.lights_after_rejection[3];
        assert!(struck_pixels >= 1 && stats.lights_after_rejection[..3] == [0, 0, 0], "{:?}", stats.lights_after_rejection);
        let by_light = serde_json::to_value(stats).unwrap();
        assert_eq!(by_light["rejected_pixels_per_light"], serde_json::json!([0, null, 0, 0, struck_pixels]), "{by_light}");
    }
}
