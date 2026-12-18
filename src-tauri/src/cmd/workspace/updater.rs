use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_updater::{Error as UpdaterError, Update, UpdaterExt};

use crate::cmd::common::off_thread;
use crate::infra::config;

pub const UPDATER_PROGRESS_EVENT: &str = "updater-progress";
const AUTOMATIC_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_STEP_BYTES: u64 = 256 * 1024;
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const STAGE_DOWNLOADING: &str = "downloading";
const STAGE_INSTALLING: &str = "installing";

#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<Update>>);

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CheckOutcome {
    Skipped {
        reason: String,
    },
    UpToDate {
        current_version: String,
    },
    Available {
        current_version: String,
        version: String,
        notes: Option<String>,
        date: Option<String>,
        can_install: bool,
        cannot_install_reason: Option<String>,
        release_url: String,
    },
}

#[derive(Debug, PartialEq)]
struct Announced {
    version: String,
    notes: Option<String>,
    date: Option<String>,
}

struct Installation {
    os: &'static str,
    bundle: Option<BundleType>,
    appimage: bool,
    flatpak: bool,
    exe_inside_app_bundle: bool,
}

#[derive(Clone, Copy)]
enum Stage {
    Check,
    Install,
}

#[derive(Clone, Serialize)]
struct UpdateProgress {
    stage: &'static str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
}

fn automatic_check_skip_reason(enabled: bool, last_check: Option<u64>, now: u64) -> Option<String> {
    if !enabled {
        return Some("the automatic update check is off".to_owned());
    }
    match last_check {
        Some(last) if last <= now && now - last < AUTOMATIC_CHECK_INTERVAL_SECS => {
            Some("the last automatic update check was less than 24 hours ago".to_owned())
        }
        _ => None,
    }
}

fn runs_inside_app_bundle(exe: &Path) -> bool {
    let mut parents = exe.ancestors().skip(1);
    let macos = parents.next().and_then(Path::file_name);
    let contents = parents.next().and_then(Path::file_name);
    let bundle = parents.next().and_then(Path::extension);
    macos.is_some_and(|name| name == "MacOS") && contents.is_some_and(|name| name == "Contents") && bundle.is_some_and(|ext| ext == "app")
}

fn install_blocker(installation: &Installation) -> Option<String> {
    let reason = match (installation.os, &installation.bundle) {
        ("windows", Some(BundleType::Nsis | BundleType::Msi)) => return None,
        ("windows", _) => "it was not installed by the AstroBurst installer",
        ("macos", _) if installation.exe_inside_app_bundle => return None,
        ("macos", _) => "it does not run from AstroBurst.app",
        ("linux", _) if installation.flatpak => "it runs in Flatpak, which updates it",
        ("linux", Some(BundleType::AppImage)) if installation.appimage => return None,
        ("linux", Some(BundleType::Deb)) => "it was installed from the .deb package",
        ("linux", Some(BundleType::Rpm)) => "it was installed from the .rpm package",
        ("linux", _) => "it does not run from the AppImage (the tarball or a build from source)",
        _ => "the updater does not support this system",
    };
    Some(reason.to_owned())
}

fn release_url(version: &str) -> String {
    format!("{REPOSITORY}/releases/tag/v{version}")
}

fn outcome(current_version: &str, announced: Option<Announced>, blocker: Option<String>) -> CheckOutcome {
    match announced {
        None => CheckOutcome::UpToDate { current_version: current_version.to_owned() },
        Some(Announced { version, notes, date }) => CheckOutcome::Available {
            current_version: current_version.to_owned(),
            release_url: release_url(&version),
            version,
            notes,
            date,
            can_install: blocker.is_none(),
            cannot_install_reason: blocker,
        },
    }
}

fn published_date(manifest: &serde_json::Value) -> Option<String> {
    manifest.get("pub_date").and_then(serde_json::Value::as_str).map(str::to_owned)
}

fn announced_of(update: &Update) -> Announced {
    Announced { version: update.version.clone(), notes: update.body.clone(), date: published_date(&update.raw_json) }
}

fn updater_error_text(error: &UpdaterError, stage: Stage) -> String {
    match (error, stage) {
        (UpdaterError::ReleaseNotFound, _) => "no update information was found for the latest release on github.com".to_owned(),
        (UpdaterError::TargetsNotFound(_) | UpdaterError::TargetNotFound(_), _) => "the latest release has no update for this system".to_owned(),
        (
            UpdaterError::Minisign(_)
            | UpdaterError::Base64(_)
            | UpdaterError::SignatureUtf8(_)
            | UpdaterError::SignedVersionMismatch { .. }
            | UpdaterError::MissingSignedVersion,
            _,
        ) => "the download does not match its signature, so nothing was installed".to_owned(),
        (UpdaterError::Serialization(_) | UpdaterError::Semver(_), Stage::Check) => {
            format!("the update information of the latest release could not be read ({error})")
        }
        (UpdaterError::Reqwest(_), Stage::Check) => format!("github.com could not be reached ({error})"),
        (UpdaterError::Reqwest(_) | UpdaterError::Network(_), _) => format!("the download failed ({error})"),
        (_, Stage::Install) => format!("the update could not be installed ({error})"),
        (_, Stage::Check) => format!("the update check failed ({error})"),
    }
}

fn progress_due(downloaded: u64, last_sent: u64, total: Option<u64>) -> bool {
    downloaded.saturating_sub(last_sent) >= PROGRESS_STEP_BYTES || total == Some(downloaded)
}

fn pending_version_matches(pending: Option<&str>, requested: &str) -> Result<(), String> {
    match pending {
        Some(version) if version == requested => Ok(()),
        Some(version) => Err(format!("the update found by the last check is {version}, not {requested}; check again")),
        None => Err("no update is waiting to be installed; use Check for updates first".to_owned()),
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
}

fn installation_of(app: &AppHandle) -> Installation {
    let env = tauri::Manager::env(app);
    #[cfg(target_os = "linux")]
    let appimage = env.appimage.is_some();
    #[cfg(not(target_os = "linux"))]
    let appimage = {
        let _ = env;
        false
    };
    Installation {
        os: std::env::consts::OS,
        bundle: tauri::utils::platform::bundle_type(),
        appimage,
        flatpak: std::env::var_os("FLATPAK_ID").is_some(),
        exe_inside_app_bundle: std::env::current_exe().is_ok_and(|exe| runs_inside_app_bundle(&exe)),
    }
}

fn emit_progress(app: &AppHandle, stage: &'static str, downloaded_bytes: u64, total_bytes: Option<u64>) {
    if let Err(error) = app.emit(UPDATER_PROGRESS_EVENT, UpdateProgress { stage, downloaded_bytes, total_bytes }) {
        log::warn!("the update progress could not be sent to the window: {error}");
    }
}

async fn automatic_check_skipped() -> Result<Option<String>, String> {
    let now = unix_now();
    off_thread(move || {
        let settings = config::load_config()?;
        if let Some(reason) = automatic_check_skip_reason(settings.updater_auto_check, settings.updater_last_auto_check, now) {
            return Ok(Some(reason));
        }
        if let Err(error) = config::record_automatic_update_check(now) {
            log::warn!("the time of the automatic update check could not be saved: {error:#}");
        }
        Ok(None)
    })
    .await
}

#[tauri::command]
pub async fn updater_check_cmd(app: AppHandle, pending: State<'_, PendingUpdate>, automatic: bool) -> Result<CheckOutcome, String> {
    if automatic {
        match automatic_check_skipped().await {
            Ok(Some(reason)) => return Ok(CheckOutcome::Skipped { reason }),
            Ok(None) => {}
            Err(error) => {
                log::warn!("the automatic update check could not read the settings: {error}");
                return Err(error);
            }
        }
    }
    let checked = match app.updater_builder().timeout(CHECK_TIMEOUT).build() {
        Ok(updater) => updater.check().await,
        Err(error) => Err(error),
    };
    match checked {
        Ok(found) => {
            let announced = found.as_ref().map(announced_of);
            *pending.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = found;
            let current_version = app.package_info().version.to_string();
            Ok(outcome(&current_version, announced, install_blocker(&installation_of(&app))))
        }
        Err(error) => {
            log::warn!("{} update check failed: {error}", if automatic { "the automatic" } else { "the" });
            Err(updater_error_text(&error, Stage::Check))
        }
    }
}

#[tauri::command]
pub async fn updater_install_cmd(app: AppHandle, pending: State<'_, PendingUpdate>, version: String) -> Result<(), String> {
    if let Some(reason) = install_blocker(&installation_of(&app)) {
        return Err(format!("this copy cannot update itself: {reason}"));
    }
    let update = pending.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    pending_version_matches(update.as_ref().map(|found| found.version.as_str()), &version)?;
    let Some(update) = update else {
        return Err("no update is waiting to be installed; use Check for updates first".to_owned());
    };
    let downloaded = AtomicU64::new(0);
    let mut last_sent = 0;
    let installed = update
        .download_and_install(
            |chunk, total| {
                let now = downloaded.fetch_add(chunk as u64, Ordering::Relaxed) + chunk as u64;
                if progress_due(now, last_sent, total) {
                    last_sent = now;
                    emit_progress(&app, STAGE_DOWNLOADING, now, total);
                }
            },
            || {
                let done = downloaded.load(Ordering::Relaxed);
                emit_progress(&app, STAGE_INSTALLING, done, Some(done));
            },
        )
        .await;
    match installed {
        Ok(()) => {
            log::info!("AstroBurst {version} was installed; restarting");
            app.restart()
        }
        Err(error) => {
            log::warn!("the update to {version} could not be installed: {error}");
            Err(updater_error_text(&error, Stage::Install))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tauri::utils::config::BundleType;

    use super::{
        automatic_check_skip_reason, install_blocker, outcome, pending_version_matches, progress_due, published_date, release_url,
        runs_inside_app_bundle, updater_error_text, Announced, CheckOutcome, Installation, Stage, AUTOMATIC_CHECK_INTERVAL_SECS,
        PROGRESS_STEP_BYTES,
    };

    const NOW: u64 = 1_766_052_000;

    #[test]
    fn the_automatic_check_runs_at_most_once_every_24_hours_and_never_when_it_is_off() {
        assert_eq!(automatic_check_skip_reason(true, None, NOW), None);
        assert!(automatic_check_skip_reason(false, None, NOW).unwrap().contains("off"));
        assert!(automatic_check_skip_reason(false, Some(NOW - 2 * AUTOMATIC_CHECK_INTERVAL_SECS), NOW).unwrap().contains("off"));
        assert!(automatic_check_skip_reason(true, Some(NOW - 3600), NOW).unwrap().contains("24 hours"));
        assert!(automatic_check_skip_reason(true, Some(NOW - AUTOMATIC_CHECK_INTERVAL_SECS + 1), NOW).is_some());
        assert_eq!(automatic_check_skip_reason(true, Some(NOW - AUTOMATIC_CHECK_INTERVAL_SECS), NOW), None);
        assert_eq!(automatic_check_skip_reason(true, Some(NOW), NOW + AUTOMATIC_CHECK_INTERVAL_SECS + 5), None);
    }

    #[test]
    fn a_last_check_in_the_future_does_not_block_the_automatic_check() {
        assert_eq!(automatic_check_skip_reason(true, Some(NOW + 365 * AUTOMATIC_CHECK_INTERVAL_SECS), NOW), None);
    }

    fn installation(os: &'static str, bundle: Option<BundleType>) -> Installation {
        Installation { os, bundle, appimage: false, flatpak: false, exe_inside_app_bundle: false }
    }

    #[test]
    fn windows_installs_from_the_nsis_or_msi_installer_only() {
        assert_eq!(install_blocker(&installation("windows", Some(BundleType::Nsis))), None);
        assert_eq!(install_blocker(&installation("windows", Some(BundleType::Msi))), None);
        let reason = install_blocker(&installation("windows", None)).unwrap();
        assert!(reason.contains("not installed by the AstroBurst installer"), "{reason}");
    }

    #[test]
    fn macos_installs_only_when_running_from_the_app_bundle() {
        let inside = Installation { exe_inside_app_bundle: true, ..installation("macos", Some(BundleType::App)) };
        assert_eq!(install_blocker(&inside), None);
        let reason = install_blocker(&installation("macos", Some(BundleType::App))).unwrap();
        assert!(reason.contains("AstroBurst.app"), "{reason}");
        assert!(runs_inside_app_bundle(Path::new("/Applications/AstroBurst.app/Contents/MacOS/astroburst")));
        assert!(!runs_inside_app_bundle(Path::new("/Users/a/astrokit/src-tauri/target/debug/astroburst")));
        assert!(!runs_inside_app_bundle(Path::new("/Volumes/x/Contents/MacOS/astroburst")));
    }

    #[test]
    fn linux_installs_only_from_a_running_appimage() {
        let appimage = Installation { appimage: true, ..installation("linux", Some(BundleType::AppImage)) };
        assert_eq!(install_blocker(&appimage), None);
        for (bundle, expected) in [
            (Some(BundleType::Deb), ".deb package"),
            (Some(BundleType::Rpm), ".rpm package"),
            (Some(BundleType::AppImage), "does not run from the AppImage"),
            (None, "does not run from the AppImage"),
        ] {
            let reason = install_blocker(&installation("linux", bundle.clone())).unwrap();
            assert!(reason.contains(expected), "{bundle:?}: {reason}");
        }
        let flatpak = Installation { flatpak: true, appimage: true, ..installation("linux", Some(BundleType::AppImage)) };
        assert!(install_blocker(&flatpak).unwrap().contains("Flatpak"));
        assert!(install_blocker(&installation("freebsd", None)).is_some());
    }

    fn announced() -> Announced {
        Announced { version: "0.9.9".into(), notes: Some("### Fixed\n- A crash".into()), date: Some("2026-12-20T10:00:00Z".into()) }
    }

    #[test]
    fn an_answer_without_a_newer_version_is_up_to_date() {
        assert_eq!(outcome("0.9.8", None, None), CheckOutcome::UpToDate { current_version: "0.9.8".into() });
        assert_eq!(
            serde_json::to_value(outcome("0.9.8", None, Some("x".into()))).unwrap(),
            serde_json::json!({ "status": "up_to_date", "current_version": "0.9.8" })
        );
    }

    #[test]
    fn a_newer_version_carries_its_notes_date_release_page_and_whether_this_copy_can_install_it() {
        assert_eq!(
            serde_json::to_value(outcome("0.9.8", Some(announced()), None)).unwrap(),
            serde_json::json!({
                "status": "available",
                "current_version": "0.9.8",
                "version": "0.9.9",
                "notes": "### Fixed\n- A crash",
                "date": "2026-12-20T10:00:00Z",
                "can_install": true,
                "cannot_install_reason": null,
                "release_url": "https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/tag/v0.9.9",
            })
        );
        let blocked = serde_json::to_value(outcome("0.9.8", Some(announced()), Some("it was installed from the .deb package".into()))).unwrap();
        assert_eq!(blocked["can_install"], serde_json::json!(false));
        assert_eq!(blocked["cannot_install_reason"], serde_json::json!("it was installed from the .deb package"));
        assert_eq!(
            serde_json::to_value(CheckOutcome::Skipped { reason: "the automatic update check is off".into() }).unwrap(),
            serde_json::json!({ "status": "skipped", "reason": "the automatic update check is off" })
        );
    }

    #[test]
    fn the_release_page_is_the_tag_of_the_version_in_this_repository() {
        assert_eq!(release_url("1.0.0"), "https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/tag/v1.0.0");
    }

    #[test]
    fn the_date_is_the_pub_date_of_the_manifest_when_it_has_one() {
        assert_eq!(published_date(&serde_json::json!({ "pub_date": "2026-12-20T10:00:00Z" })).as_deref(), Some("2026-12-20T10:00:00Z"));
        assert_eq!(published_date(&serde_json::json!({ "version": "0.9.9" })), None);
        assert_eq!(published_date(&serde_json::json!({ "pub_date": 5 })), None);
    }

    #[test]
    fn plugin_errors_become_sentences_the_user_can_act_on() {
        use tauri_plugin_updater::Error;
        let missing = updater_error_text(&Error::ReleaseNotFound, Stage::Check);
        assert!(missing.contains("no update information"), "{missing}");
        let platform = updater_error_text(&Error::TargetsNotFound(vec!["linux-x86_64-deb".into(), "linux-x86_64".into()]), Stage::Check);
        assert!(platform.contains("no update for this system"), "{platform}");
        let mismatch = updater_error_text(&Error::SignedVersionMismatch { signed: "0.9.8".into(), announced: "0.9.9".into() }, Stage::Install);
        assert!(mismatch.contains("does not match its signature") && mismatch.contains("nothing was installed"), "{mismatch}");
        let undecodable = updater_error_text(&Error::SignatureUtf8("@@".into()), Stage::Install);
        assert!(undecodable.contains("does not match its signature"), "{undecodable}");
        let failed = updater_error_text(&Error::Network("Download request failed with status: 404 Not Found".into()), Stage::Install);
        assert!(failed.starts_with("the download failed") && failed.contains("404"), "{failed}");
        let io = updater_error_text(&Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied")), Stage::Install);
        assert!(io.contains("could not be installed") && io.contains("denied"), "{io}");
        let other = updater_error_text(&Error::EmptyEndpoints, Stage::Check);
        assert!(other.contains("endpoints"), "{other}");
    }

    #[test]
    fn progress_is_sent_in_steps_and_at_the_end() {
        assert!(!progress_due(PROGRESS_STEP_BYTES - 1, 0, Some(10 * PROGRESS_STEP_BYTES)));
        assert!(progress_due(PROGRESS_STEP_BYTES, 0, Some(10 * PROGRESS_STEP_BYTES)));
        assert!(!progress_due(PROGRESS_STEP_BYTES + 10, PROGRESS_STEP_BYTES, None));
        assert!(progress_due(500, 0, Some(500)));
    }

    #[test]
    fn only_the_version_the_notice_showed_is_installed() {
        assert_eq!(pending_version_matches(Some("0.9.9"), "0.9.9"), Ok(()));
        assert!(pending_version_matches(Some("0.9.10"), "0.9.9").unwrap_err().contains("0.9.10"));
        assert!(pending_version_matches(None, "0.9.9").unwrap_err().contains("Check for updates"));
    }

    #[test]
    fn the_plugin_reads_the_manifest_the_release_script_writes_for_every_installer_kind() {
        let entry = |name: &str| serde_json::json!({ "url": format!("https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/download/v0.9.9/{name}"), "signature": format!("sig of {name}") });
        let manifest = serde_json::json!({
            "version": "0.9.9",
            "notes": "### Fixed\n- A crash",
            "pub_date": "2026-12-20T10:00:00Z",
            "platforms": {
                "darwin-aarch64": entry("AstroBurst.app.tar.gz"),
                "darwin-aarch64-app": entry("AstroBurst.app.tar.gz"),
                "darwin-x86_64": entry("AstroBurst.app.tar.gz"),
                "darwin-x86_64-app": entry("AstroBurst.app.tar.gz"),
                "linux-x86_64": entry("AstroBurst_0.9.9_amd64.AppImage"),
                "linux-x86_64-appimage": entry("AstroBurst_0.9.9_amd64.AppImage"),
                "windows-x86_64": entry("AstroBurst_0.9.9_x64-setup.exe"),
                "windows-x86_64-msi": entry("AstroBurst_0.9.9_x64_en-US.msi"),
                "windows-x86_64-nsis": entry("AstroBurst_0.9.9_x64-setup.exe"),
            },
        });
        let release: tauri_plugin_updater::RemoteRelease = serde_json::from_value(manifest).unwrap();
        assert_eq!(release.version.to_string(), "0.9.9");
        assert!(release.pub_date.is_some());
        for (key, file) in [
            ("windows-x86_64-nsis", "AstroBurst_0.9.9_x64-setup.exe"),
            ("windows-x86_64-msi", "AstroBurst_0.9.9_x64_en-US.msi"),
            ("darwin-aarch64-app", "AstroBurst.app.tar.gz"),
            ("darwin-x86_64", "AstroBurst.app.tar.gz"),
            ("linux-x86_64-appimage", "AstroBurst_0.9.9_amd64.AppImage"),
        ] {
            assert!(release.download_url(key).unwrap().as_str().ends_with(file), "{key}");
            assert_eq!(release.signature(key).unwrap(), &format!("sig of {file}"));
        }
    }

    #[test]
    fn the_plugin_config_points_at_this_repository_and_keeps_the_signing_switch_out_of_local_builds() {
        use base64::Engine;
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
        let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let updater = &config["plugins"]["updater"];
        assert_eq!(
            updater["endpoints"],
            serde_json::json!([format!("{}/releases/latest/download/latest.json", env!("CARGO_PKG_REPOSITORY"))])
        );
        let key = base64::engine::general_purpose::STANDARD.decode(updater["pubkey"].as_str().unwrap()).unwrap();
        assert!(String::from_utf8(key).unwrap().starts_with("untrusted comment: minisign public key"));
        assert!(config["bundle"].get("createUpdaterArtifacts").is_none());
    }
}
