use crate::cmd::common::save_auto_stf_preview_png;
use crate::core::stacking::memory::effective_memory;
use crate::infra::progress::ProgressHandle;
use crate::service::stacking::{pipeline_steps, run_pipeline_request_cancellable};
use crate::types::constants::EVENT_PIPELINE_PROGRESS;

pub use crate::service::stacking::PipelineRequest;

#[tauri::command]
pub async fn run_pipeline_cmd(
    app: tauri::AppHandle,
    request: PipelineRequest,
    output_dir: String,
    name: Option<String>,
) -> Result<serde_json::Value, String> {
    let progress = ProgressHandle::new(&app, EVENT_PIPELINE_PROGRESS, pipeline_steps(request.channels.len()));
    tokio::task::spawn_blocking(move || {
        let cancelled = || progress.is_cancelled();
        let report = |current: u64, total: u64, stage: &str| progress.report(current, total, stage);
        let response = run_pipeline_request_cancellable(
            request,
            &output_dir,
            name.as_deref(),
            effective_memory(),
            &cancelled,
            &report,
            &save_auto_stf_preview_png,
        )?;
        progress.emit_complete();
        Ok(response)
    })
    .await
    .map_err(|e| format!("Task panic: {e}"))?
}
