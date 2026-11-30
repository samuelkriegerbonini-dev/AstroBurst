use crate::cmd::common::{blocking_cmd, save_auto_stf_preview_png};
use crate::core::stacking::memory::effective_memory;
use crate::core::stacking::STAGE_LOW_MEMORY;
use crate::infra::progress::ProgressHandle;
use crate::service::stacking;
use crate::types::constants::{EVENT_CALIBRATE_PROGRESS, EVENT_STACK_PROGRESS};

pub use crate::service::stacking::output_name;

#[tauri::command]
pub async fn calibrate(
    app: tauri::AppHandle,
    science_path: String,
    output_dir: String,
    bias_paths: Option<Vec<String>>,
    dark_paths: Option<Vec<String>>,
    flat_paths: Option<Vec<String>>,
    flat_dark_paths: Option<Vec<String>>,
    dark_exposure_ratio: Option<f32>,
) -> Result<serde_json::Value, String> {
    let request = stacking::CalibrateRequest {
        science_path,
        output_dir,
        bias_paths,
        dark_paths,
        flat_paths,
        flat_dark_paths,
        dark_exposure_ratio,
    };
    let progress = ProgressHandle::new(&app, EVENT_CALIBRATE_PROGRESS, stacking::CALIBRATE_TICK_TOTAL);

    blocking_cmd!({
        let on_stage = |stage: &str| progress.tick_with_stage(stage);
        let response = stacking::calibrate(&request, &on_stage, &save_auto_stf_preview_png)?;
        progress.emit_complete();
        Ok(response)
    })
}

pub(super) fn report_stage(progress: &ProgressHandle, stage: &str) {
    if stage == STAGE_LOW_MEMORY {
        progress.emit_stage(stage);
    } else {
        progress.tick_with_stage(stage);
    }
}

#[tauri::command]
pub async fn stack(
    app: tauri::AppHandle,
    paths: Vec<String>,
    output_dir: String,
    sigma_low: Option<f32>,
    sigma_high: Option<f32>,
    max_iterations: Option<usize>,
    align: Option<bool>,
    align_method: Option<String>,
    name: Option<String>,
    weights: Option<Vec<f64>>,
    rejection: Option<String>,
    combine: Option<String>,
    normalization: Option<String>,
    rejection_normalization: Option<String>,
    winsor_cutoff: Option<f32>,
    percentile_low: Option<f32>,
    percentile_high: Option<f32>,
    minmax_low: Option<usize>,
    minmax_high: Option<usize>,
    rejection_maps: Option<bool>,
) -> Result<serde_json::Value, String> {
    let request = stacking::StackRequest {
        paths,
        output_dir,
        sigma_low,
        sigma_high,
        max_iterations,
        align,
        align_method,
        name,
        weights,
        rejection,
        combine,
        normalization,
        rejection_normalization,
        winsor_cutoff,
        percentile_low,
        percentile_high,
        minmax_low,
        minmax_high,
        rejection_maps,
    };
    let progress = ProgressHandle::new(&app, EVENT_STACK_PROGRESS, request.tick_total());

    blocking_cmd!({
        let cancelled = || progress.is_cancelled();
        let on_stage = |stage: &str| report_stage(&progress, stage);
        let run = stacking::StackingRun { cancelled: &cancelled, on_stage: &on_stage, memory: effective_memory() };
        let response = stacking::stack(&request, &run, &save_auto_stf_preview_png)?;
        progress.emit_complete();
        Ok(response)
    })
}

#[tauri::command]
pub async fn drizzle_stack(
    app: tauri::AppHandle,
    paths: Vec<String>,
    output_dir: String,
    scale: Option<f64>,
    pixfrac: Option<f64>,
    kernel: Option<String>,
    align: Option<bool>,
    name: Option<String>,
    rejection: Option<String>,
    sigma_low: Option<f32>,
    sigma_high: Option<f32>,
) -> Result<serde_json::Value, String> {
    let request = stacking::DrizzleRequest {
        paths,
        output_dir,
        scale,
        pixfrac,
        kernel,
        align,
        name,
        rejection,
        sigma_low,
        sigma_high,
    };
    let progress = ProgressHandle::new(&app, EVENT_STACK_PROGRESS, request.tick_total());

    blocking_cmd!({
        let cancelled = || progress.is_cancelled();
        let on_stage = |stage: &str| report_stage(&progress, stage);
        let run = stacking::StackingRun { cancelled: &cancelled, on_stage: &on_stage, memory: effective_memory() };
        let response = stacking::drizzle_stack(&request, &run, &save_auto_stf_preview_png)?;
        progress.emit_complete();
        Ok(response)
    })
}
