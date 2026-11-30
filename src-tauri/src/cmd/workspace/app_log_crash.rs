use std::path::Path;

use tauri::Manager;

use crate::cmd::common::off_thread;
use crate::cmd::output::OutputOwner;
use crate::infra::app_log::{take_crash_report, CrashReport};

#[tauri::command]
pub async fn previous_session_crash_cmd(app: tauri::AppHandle) -> Result<Option<CrashReport>, String> {
    let holds_instance_lock = app.try_state::<OutputOwner>().is_some();
    let log_dir = app.path().app_log_dir().map_err(|error| format!("the log folder is not known: {error}"))?;
    off_thread(move || Ok(previous_session_crash(&log_dir, holds_instance_lock))).await
}

fn previous_session_crash(log_dir: &Path, holds_instance_lock: bool) -> Option<CrashReport> {
    if holds_instance_lock {
        take_crash_report(log_dir)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::previous_session_crash;

    #[test]
    fn app_log_crash_only_the_instance_holding_the_lock_consumes_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("last-crash.json");
        let text = serde_json::json!({
            "version": "0.9.1",
            "utc_time": "2026-11-26T10:00:00Z",
            "thread": "main",
            "location": "src/lib.rs:1:1",
            "message": "hand written",
            "log_file": null,
        });
        std::fs::write(&marker, text.to_string()).unwrap();
        assert!(previous_session_crash(dir.path(), false).is_none());
        assert!(marker.exists(), "a second instance consumed the crash marker");
        let report = previous_session_crash(dir.path(), true).expect("the instance holding the lock got no report");
        assert_eq!(report.message.as_deref(), Some("hand written"));
        assert!(!marker.exists());
    }
}
