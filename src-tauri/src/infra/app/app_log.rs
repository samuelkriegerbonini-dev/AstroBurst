use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::service::cube_preparation::cubeprep_recipe::mark_runs_ended_by_panic;
use crate::service::cube_preparation::process_liveness::process_exists;

const LOG_STEM: &str = "astroburst";
const LOG_EXTENSION: &str = "log";
const KEPT_LOGS: usize = 3;
const SECOND_INSTANCE: &str = "second-instance";
const DEFAULT_FILTER: &str = "warn,astroburst_lib=info";
const CRASH_MARKER: &str = "last-crash.json";
const CRASH_MARKER_DRAFT: &str = "last-crash.json.partial";
const LOG_TAIL_BYTES: u64 = 64 * 1024;
const LOG_TAIL_LINES: usize = 60;

fn log_path(dir: &Path, generation: usize) -> PathBuf {
    match generation {
        0 => dir.join(format!("{LOG_STEM}.{LOG_EXTENSION}")),
        n => dir.join(format!("{LOG_STEM}.{n}.{LOG_EXTENSION}")),
    }
}

fn rotate(dir: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let oldest = log_path(dir, KEPT_LOGS - 1);
    if oldest.exists() {
        fs::remove_file(&oldest)?;
    }
    for generation in (0..KEPT_LOGS - 1).rev() {
        let path = log_path(dir, generation);
        if path.exists() {
            fs::rename(&path, log_path(dir, generation + 1))?;
        }
    }
    follow_rotated_log(dir);
    Ok(log_path(dir, 0))
}

fn session_log(dir: &Path, holds_instance_lock: bool) -> io::Result<PathBuf> {
    session_log_of(dir, holds_instance_lock, std::process::id())
}

fn session_log_of(dir: &Path, holds_instance_lock: bool, process: u32) -> io::Result<PathBuf> {
    if holds_instance_lock {
        let current = rotate(dir)?;
        remove_logs_of_closed_second_windows(dir);
        return Ok(current);
    }
    fs::create_dir_all(dir)?;
    Ok(dir.join(format!("{LOG_STEM}.{SECOND_INSTANCE}.{process}.{LOG_EXTENSION}")))
}

fn second_window_of(name: &str) -> Option<Option<u32>> {
    let middle = name.strip_prefix(LOG_STEM)?.strip_prefix('.')?.strip_suffix(LOG_EXTENSION)?.strip_suffix('.')?.strip_prefix(SECOND_INSTANCE)?;
    match middle.strip_prefix('.') {
        None if middle.is_empty() => Some(None),
        Some(process) => process.parse().ok().map(Some),
        None => None,
    }
}

fn remove_logs_of_closed_second_windows(dir: &Path) {
    let named: Vec<std::ffi::OsString> = [CRASH_MARKER, CRASH_MARKER_DRAFT]
        .into_iter()
        .filter_map(|name| read_crash_marker(&dir.join(name))?.log_file?.file_name().map(ToOwned::to_owned))
        .collect();
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(process) = second_window_of(&name.to_string_lossy()) else { continue };
        if named.contains(&name) || process.is_some_and(process_exists) {
            continue;
        }
        let _ = fs::remove_file(entry.path());
    }
}

pub fn install(dir: &Path, holds_instance_lock: bool) -> anyhow::Result<PathBuf> {
    let path = session_log(dir, holds_instance_lock)?;
    let file = fs::File::create(&path)?;
    install_panic_hook(dir.to_path_buf(), path.clone());
    env_logger::Builder::new()
        .parse_filters(DEFAULT_FILTER)
        .parse_env(env_logger::Env::default())
        .format_timestamp_millis()
        .write_style(env_logger::WriteStyle::Never)
        .target(env_logger::Target::Pipe(Box::new(file)))
        .try_init()?;
    log::info!("AstroBurst {} started", env!("CARGO_PKG_VERSION"));
    if !holds_instance_lock {
        log::info!("another AstroBurst window holds the instance lock; this window writes {} and leaves the other logs alone", path.display());
    }
    Ok(path)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CrashReport {
    pub version: String,
    pub utc_time: Option<String>,
    pub thread: Option<String>,
    pub location: Option<String>,
    pub message: Option<String>,
    pub log_file: Option<PathBuf>,
    pub log_tail: Vec<String>,
    pub marker_readable: bool,
    pub os: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CrashMarker {
    version: String,
    utc_time: String,
    thread: String,
    location: String,
    message: String,
    log_file: Option<PathBuf>,
}

fn install_panic_hook(dir: PathBuf, log_file: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("unnamed").to_owned();
        let location = info
            .location()
            .map_or_else(|| "unknown".to_owned(), |at| format!("{}:{}:{}", at.file(), at.line(), at.column()));
        let message = panic_message(info.payload());
        if !PANIC_RECORDED.swap(true, Ordering::SeqCst) {
            let marker = CrashMarker {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                utc_time: utc_stamp(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())),
                thread: thread.clone(),
                location: location.clone(),
                message: message.clone(),
                log_file: Some(log_file.clone()),
            };
            if let Err(error) = write_crash_marker(&dir, &marker) {
                log::error!("the crash marker in {} could not be written: {error}", dir.display());
            }
        }
        mark_runs_ended_by_panic(&message);
        let backtrace = std::backtrace::Backtrace::force_capture();
        log::error!("internal error: thread '{thread}' panicked at {location}: {message}\nbacktrace:\n{backtrace}");
        previous(info);
    }));
}

static PANIC_RECORDED: AtomicBool = AtomicBool::new(false);

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a text message".to_owned())
}

fn write_crash_marker(dir: &Path, marker: &CrashMarker) -> io::Result<()> {
    let text = serde_json::to_string_pretty(marker).map_err(io::Error::other)?;
    let draft = dir.join(CRASH_MARKER_DRAFT);
    fs::write(&draft, text)?;
    fs::rename(draft, dir.join(CRASH_MARKER))
}

fn read_crash_marker(path: &Path) -> Option<CrashMarker> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn follow_rotated_log(dir: &Path) {
    for name in [CRASH_MARKER, CRASH_MARKER_DRAFT] {
        let path = dir.join(name);
        let Some(mut marker) = read_crash_marker(&path) else { continue };
        let Some(generation) = marker
            .log_file
            .as_deref()
            .and_then(|file| (0..KEPT_LOGS).find(|&generation| log_path(dir, generation) == file))
        else {
            continue;
        };
        marker.log_file = (generation + 1 < KEPT_LOGS).then(|| log_path(dir, generation + 1));
        if let Ok(text) = serde_json::to_string_pretty(&marker) {
            let _ = fs::write(&path, text);
        }
    }
}

fn log_tail(path: &Path) -> Vec<String> {
    let Ok(mut file) = fs::File::open(path) else { return Vec::new() };
    let length = file.metadata().map_or(0, |meta| meta.len());
    let start = length.saturating_sub(LOG_TAIL_BYTES);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).and_then(|_| file.read_to_end(&mut bytes)).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let skipped = lines.len().saturating_sub(LOG_TAIL_LINES);
    lines[skipped..].iter().map(|line| (*line).to_owned()).collect()
}

pub fn take_crash_report(dir: &Path) -> Option<CrashReport> {
    let marker_path = dir.join(CRASH_MARKER);
    let draft_path = dir.join(CRASH_MARKER_DRAFT);
    let found = [&marker_path, &draft_path].into_iter().find(|path| path.exists())?;
    let marker = read_crash_marker(found);
    let _ = fs::remove_file(&marker_path);
    let _ = fs::remove_file(&draft_path);
    let log_file = match &marker {
        Some(marker) => marker.log_file.clone(),
        None => Some(log_path(dir, 1)),
    }
    .filter(|path| path.is_file());
    let log_tail = log_file.as_deref().map(log_tail).unwrap_or_default();
    Some(CrashReport {
        version: marker.as_ref().map_or_else(|| env!("CARGO_PKG_VERSION").to_owned(), |marker| marker.version.clone()),
        utc_time: marker.as_ref().map(|marker| marker.utc_time.clone()),
        thread: marker.as_ref().map(|marker| marker.thread.clone()),
        location: marker.as_ref().map(|marker| marker.location.clone()),
        message: marker.as_ref().map(|marker| marker.message.clone()),
        log_file,
        log_tail,
        marker_readable: marker.is_some(),
        os: format!("{} {} ({})", std::env::consts::OS, std::env::consts::ARCH, std::env::consts::FAMILY),
    })
}

fn utc_stamp(unix_seconds: u64) -> String {
    let days = (unix_seconds / 86_400) as i64;
    let seconds = unix_seconds % 86_400;
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3_600,
        seconds % 3_600 / 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use super::{rotate, session_log, session_log_of, take_crash_report, utc_stamp};

    const CHILD_LOG_DIR: &str = "ASTROBURST_CRASH_CHILD_LOG_DIR";

    #[test]
    #[ignore = "child process of the crash log test, run by it with ASTROBURST_CRASH_CHILD_LOG_DIR set"]
    fn crashing_session_child() {
        let Some(dir) = std::env::var_os(CHILD_LOG_DIR) else { return };
        super::install(Path::new(&dir), true).unwrap();
        let probe = std::thread::Builder::new().name("crash-probe".into()).spawn(|| panic!("probe failure 42")).unwrap();
        assert!(probe.join().is_err());
    }

    fn crashed_session(logs: &Path) {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "infra::app::app_log::tests::crashing_session_child", "--ignored", "--test-threads=1"])
            .env(CHILD_LOG_DIR, logs)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "the crashing session did not run: {status}");
    }

    #[test]
    fn app_log_crash_a_panic_leaves_a_marker_and_logs_message_location_thread_and_backtrace() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        crashed_session(&logs);
        let text = std::fs::read_to_string(logs.join("last-crash.json")).expect("the panic left no crash marker");
        let marker: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(marker["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(marker["thread"], "crash-probe");
        assert_eq!(marker["message"], "probe failure 42");
        assert_eq!(marker["log_file"].as_str().map(PathBuf::from), Some(logs.join("astroburst.log")));
        let stamp = marker["utc_time"].as_str().unwrap();
        assert!(stamp.len() == 20 && stamp.ends_with('Z'), "not a UTC stamp: {stamp}");
        let location = marker["location"].as_str().unwrap();
        assert!(location.contains("app_log.rs:"), "the location is {location}");
        let log = std::fs::read_to_string(logs.join("astroburst.log")).unwrap();
        for piece in ["probe failure 42", "crash-probe", location, "crashing_session_child"] {
            assert!(log.contains(piece), "the log lacks {piece}:\n{log}");
        }
    }

    #[test]
    fn app_log_crash_the_next_start_reports_the_rotated_log_and_consumes_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        crashed_session(&logs);
        rotate(&logs).unwrap();
        let report = take_crash_report(&logs).expect("the next start found no crash report");
        assert_eq!(report.log_file, Some(logs.join("astroburst.1.log")));
        assert!(report.marker_readable);
        assert_eq!(report.message.as_deref(), Some("probe failure 42"));
        assert_eq!(report.thread.as_deref(), Some("crash-probe"));
        assert_eq!(report.version, env!("CARGO_PKG_VERSION"));
        assert!(report.log_tail.iter().any(|line| line.contains("probe failure 42")), "{:?}", report.log_tail);
        assert!(take_crash_report(&logs).is_none(), "the same crash was reported twice");
    }

    fn hand_written_marker(logs: &Path) {
        std::fs::create_dir_all(logs).unwrap();
        let marker = serde_json::json!({
            "version": "0.9.1",
            "utc_time": "2026-11-26T10:00:00Z",
            "thread": "main",
            "location": "src/lib.rs:1:1",
            "message": "hand written",
            "log_file": logs.join("astroburst.log"),
        });
        std::fs::write(logs.join("last-crash.json"), marker.to_string()).unwrap();
        std::fs::write(logs.join("astroburst.log"), "the session that crashed\n").unwrap();
    }

    #[test]
    fn app_log_crash_the_marker_follows_its_log_through_later_starts_until_the_log_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        hand_written_marker(&logs);
        rotate(&logs).unwrap();
        rotate(&logs).unwrap();
        let report = take_crash_report(&logs).expect("two starts later the crash was not reported");
        assert_eq!(report.version, "0.9.1");
        assert_eq!(report.log_file, Some(logs.join("astroburst.2.log")));
        assert_eq!(report.log_tail, vec!["the session that crashed".to_owned()]);
        hand_written_marker(&logs);
        for _ in 0..3 {
            rotate(&logs).unwrap();
        }
        let report = take_crash_report(&logs).expect("three starts later the crash was not reported");
        assert_eq!(report.log_file, None, "the report names a log that rotation already dropped");
        assert!(report.log_tail.is_empty());
    }

    #[test]
    fn app_log_crash_an_unreadable_marker_still_reports_the_crash_with_the_previous_log() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("last-crash.json"), "{\"version\": \"0.9").unwrap();
        let previous: Vec<String> = (1..=500).map(|n| format!("line {n}")).collect();
        std::fs::write(logs.join("astroburst.1.log"), previous.join("\n")).unwrap();
        let report = take_crash_report(&logs).expect("an unreadable marker hid the crash");
        assert!(!report.marker_readable);
        assert_eq!(report.message, None);
        assert_eq!(report.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(report.log_file, Some(logs.join("astroburst.1.log")));
        assert_eq!(report.log_tail.len(), 60);
        assert_eq!(report.log_tail.first().map(String::as_str), Some("line 441"));
        assert_eq!(report.log_tail.last().map(String::as_str), Some("line 500"));
        assert!(!logs.join("last-crash.json").exists(), "the unreadable marker was kept");
    }

    #[test]
    fn app_log_crash_a_marker_left_half_written_by_a_panic_is_reported_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("last-crash.json.partial"), "{\"version\": \"0.9.1\", \"thr").unwrap();
        let report = take_crash_report(&logs).expect("a half written marker hid the crash");
        assert!(!report.marker_readable);
        assert!(!logs.join("last-crash.json.partial").exists());
        assert!(take_crash_report(&logs).is_none());
    }

    #[test]
    fn app_log_crash_utc_stamps_follow_the_gregorian_calendar() {
        assert_eq!(utc_stamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_stamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_stamp(1_764_201_599), "2025-11-26T23:59:59Z");
        assert_eq!(utc_stamp(4_107_542_400), "2100-03-01T00:00:00Z");
    }

    #[test]
    fn app_log_crash_a_second_instance_leaves_the_log_of_the_first_window_where_its_marker_points() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let first = session_log(&logs, true).unwrap();
        std::fs::write(&first, "first window, live\n").unwrap();
        std::fs::write(logs.join("astroburst.1.log"), "the session before\n").unwrap();

        let second = session_log(&logs, false).unwrap();
        std::fs::write(&second, "second window\n").unwrap();
        let read = |name: &str| std::fs::read_to_string(logs.join(name)).ok();
        assert_eq!(read("astroburst.log").as_deref(), Some("first window, live\n"), "a second instance moved the live log of the first window aside");
        assert_eq!(read("astroburst.1.log").as_deref(), Some("the session before\n"), "a second instance rotated the older logs");
        assert!(second.starts_with(&logs) && second != first, "the second instance logs to {}", second.display());

        let marker = serde_json::json!({
            "version": "0.9.1",
            "utc_time": "2026-11-29T10:00:00Z",
            "thread": "main",
            "location": "src/lib.rs:1:1",
            "message": "the first window crashed",
            "log_file": first,
        });
        std::fs::write(logs.join("last-crash.json"), marker.to_string()).unwrap();
        session_log(&logs, false).unwrap();
        assert_eq!(read("astroburst.log").as_deref(), Some("first window, live\n"), "another second instance moved the log of the crash aside");

        session_log(&logs, true).unwrap();
        let report = take_crash_report(&logs).expect("the next first window found no crash report");
        assert_eq!(report.message.as_deref(), Some("the first window crashed"));
        assert_eq!(report.log_file, Some(logs.join("astroburst.1.log")));
        assert_eq!(report.log_tail, vec!["first window, live".to_owned()], "the crash report shows the log of another window");
    }

    fn finished_process_id() -> u32 {
        let mut child = Command::new(std::env::current_exe().unwrap()).arg("--list").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn app_log_crash_each_second_window_keeps_its_own_log_until_its_crash_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let (crashed, closed, open) = (finished_process_id(), finished_process_id(), std::process::id());
        assert_ne!(crashed, closed, "two finished children got the same process id");
        let first = session_log_of(&logs, true, open).unwrap();
        std::fs::write(&first, "first window\n").unwrap();

        let crashed_log = session_log_of(&logs, false, crashed).unwrap();
        std::fs::write(&crashed_log, "second window, crashed\n").unwrap();
        let marker = serde_json::json!({
            "version": "0.9.7",
            "utc_time": "2026-12-18T10:00:00Z",
            "thread": "main",
            "location": "src/lib.rs:1:1",
            "message": "the second window crashed",
            "log_file": crashed_log,
        });
        std::fs::write(logs.join("last-crash.json"), marker.to_string()).unwrap();
        let closed_log = session_log_of(&logs, false, closed).unwrap();
        std::fs::write(&closed_log, "another second window\n").unwrap();
        let open_log = session_log_of(&logs, false, open).unwrap();
        std::fs::write(&open_log, "a second window still open\n").unwrap();
        let older_release_log = logs.join("astroburst.second-instance.log");
        std::fs::write(&older_release_log, "a second window of 0.9.7\n").unwrap();

        let read = |path: &Path| std::fs::read_to_string(path).ok();
        let names = [&first, &crashed_log, &closed_log, &open_log, &older_release_log];
        assert!(names.iter().enumerate().all(|(i, a)| names[i + 1..].iter().all(|b| a != b)), "two windows share a log: {names:?}");
        assert!(names.iter().all(|path| path.starts_with(&logs)), "{names:?}");
        assert_eq!(read(&crashed_log).as_deref(), Some("second window, crashed\n"), "a later second window replaced the log of the crash");

        session_log_of(&logs, true, open).unwrap();
        assert!(crashed_log.exists(), "the log named by the crash marker was removed before the notice read it");
        assert!(open_log.exists(), "the log of a second window that is still open was removed");
        assert!(!closed_log.exists() && !older_release_log.exists(), "the logs of closed second windows pile up");
        let report = take_crash_report(&logs).expect("the next first window found no crash report");
        assert_eq!(report.log_file.as_ref(), Some(&crashed_log));
        assert_eq!(report.log_tail, vec!["second window, crashed".to_owned()], "the crash notice shows the log of another window");

        session_log_of(&logs, true, open).unwrap();
        assert!(!crashed_log.exists(), "the log of a reported crash stays after the notice was shown");
        assert!(open_log.exists());
    }

    #[test]
    fn each_start_keeps_the_two_previous_logs_and_drops_older_ones() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        for run in ["first", "second", "third", "fourth"] {
            let current = rotate(&logs).unwrap();
            assert_eq!(current, logs.join("astroburst.log"));
            assert!(!current.exists(), "the log before the {run} run was not moved aside");
            std::fs::write(&current, run).unwrap();
        }
        let read = |name: &str| std::fs::read_to_string(logs.join(name)).ok();
        assert_eq!(read("astroburst.log").as_deref(), Some("fourth"));
        assert_eq!(read("astroburst.1.log").as_deref(), Some("third"));
        assert_eq!(read("astroburst.2.log").as_deref(), Some("second"));
        assert_eq!(std::fs::read_dir(&logs).unwrap().count(), 3);
    }
}
