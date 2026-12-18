use crate::cmd::common::{blocking_cmd, save_auto_stf_preview_png};
use crate::core::stacking::memory::effective_memory;
use crate::core::stacking::{STAGE_CALIBRATE, STAGE_LOW_MEMORY};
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

    blocking_cmd!({ calibrate_with_progress(&request, &progress, &save_auto_stf_preview_png) })
}

fn calibrate_with_progress(
    request: &stacking::CalibrateRequest,
    progress: &ProgressHandle,
    preview: stacking::PreviewWriter,
) -> anyhow::Result<serde_json::Value> {
    progress.emit_stage(STAGE_CALIBRATE);
    let on_stage = |stage: &str| progress.tick_with_stage(stage);
    let response = stacking::calibrate(request, &on_stage, preview)?;
    progress.emit_complete();
    Ok(response)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::progress::ProgressPayload;
    use std::sync::{Arc, Mutex};

    #[test]
    fn calibrate_progress_starts_at_zero_and_reaches_full_only_after_the_files_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let output_dir = dir.path().to_str().unwrap().replace('\\', "/");
        let science_path = format!("{output_dir}/science.fits");
        crate::infra::fits::writer::write_fits_mono(&science_path, &ndarray::Array2::from_elem((16, 16), 100.0f32), None).unwrap();
        let request = stacking::CalibrateRequest { science_path, output_dir: output_dir.clone(), ..Default::default() };
        let seen: Arc<Mutex<Vec<(u32, String, usize)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = {
            let (seen, output_dir) = (Arc::clone(&seen), output_dir.clone());
            Arc::new(move |p: &ProgressPayload| {
                let written = std::fs::read_dir(&output_dir).unwrap().count() - 1;
                seen.lock().unwrap().push((p.percent, p.stage.clone(), written));
            })
        };
        let progress = ProgressHandle::with_sink(sink, stacking::CALIBRATE_TICK_TOTAL);

        calibrate_with_progress(&request, &progress, &|_, _| Ok(())).unwrap();

        let seen = seen.lock().unwrap().clone();
        let percents: Vec<u32> = seen.iter().map(|(percent, _, _)| *percent).collect();
        assert_eq!(percents, vec![0, 50, 100, 100], "{seen:?}");
        let (_, _, written_before_full) = seen.iter().find(|(percent, _, _)| *percent == 100).unwrap();
        assert!(*written_before_full > 0, "100 percent was shown before the calibrated files were written: {seen:?}");
    }
}
