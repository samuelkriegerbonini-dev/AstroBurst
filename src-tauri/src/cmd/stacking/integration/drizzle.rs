use super::combine::report_stage;
use crate::cmd::common::blocking_cmd;
use crate::core::stacking::memory::effective_memory;
use crate::infra::progress::ProgressHandle;
use crate::service::stacking;
use crate::types::constants::EVENT_DRIZZLE_RGB_PROGRESS;

#[tauri::command]
pub async fn drizzle_rgb_cmd(
    app: tauri::AppHandle,
    r_paths: Option<Vec<String>>,
    g_paths: Option<Vec<String>>,
    b_paths: Option<Vec<String>>,
    output_dir: String,
    scale: Option<f64>,
    pixfrac: Option<f64>,
    kernel: Option<String>,
    sigma_low: Option<f32>,
    sigma_high: Option<f32>,
    rejection: Option<String>,
    align: Option<bool>,
    alignment_method: Option<String>,
    wb_mode: Option<String>,
    wb_r: Option<f64>,
    wb_g: Option<f64>,
    wb_b: Option<f64>,
    scnr_enabled: Option<bool>,
    scnr_method: Option<String>,
    scnr_amount: Option<f64>,
    save_fits: Option<bool>,
) -> Result<serde_json::Value, String> {
    let request = stacking::DrizzleRgbRequest {
        r_paths,
        g_paths,
        b_paths,
        output_dir,
        scale,
        pixfrac,
        kernel,
        sigma_low,
        sigma_high,
        rejection,
        align,
        alignment_method,
        wb_mode,
        wb_r,
        wb_g,
        wb_b,
        scnr_enabled,
        scnr_method,
        scnr_amount,
        save_fits,
    };
    let progress = ProgressHandle::new(&app, EVENT_DRIZZLE_RGB_PROGRESS, request.tick_total());

    blocking_cmd!({
        let cancelled = || progress.is_cancelled();
        let on_stage = |stage: &str| report_stage(&progress, stage);
        let run = stacking::StackingRun { cancelled: &cancelled, on_stage: &on_stage, memory: effective_memory() };
        let response = stacking::drizzle_rgb(&request, &run)?;
        progress.emit_complete();
        Ok(response)
    })
}
