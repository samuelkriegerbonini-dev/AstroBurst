# Keep panic = "abort" in the desktop build and make a panic diagnosable

The desktop release profile (`[profile.release]` in `src-tauri/Cargo.toml`) builds with `panic = "abort"`; only the `release-server` profile unwinds. In the shipped desktop binary a panic therefore ends the process at once: no `catch_unwind` catches it and no `Drop` runs. Until 0.9.1 nothing recorded it either. No panic hook was installed, the application log (`src-tauri/src/infra/app/app_log.rs`) is rotated at every start, so the log of the session that crashed is renamed before anyone looks at it, and at the next start the app said nothing. The 1.0 review found this through the Cube Prep runner (CUBEPREP-04): its `catch_unwind` around `run_recipe` only works in builds that unwind, and a recipe that panics in the desktop build leaves a folder that nothing reads.

## Decision

The desktop release profile keeps `panic = "abort"`. Stopping at once is safer for scientific state than continuing after an invariant broke, and a panic that unwinds into the window event loop would abort the process anyway.

A panic is made diagnosable instead:

- `app_log::install` installs a panic hook together with the log. The hook writes the message, the location, the thread and a forced backtrace to the log, then calls the previous hook.
- The first panic of a session also leaves a crash marker, `last-crash.json`, in the log folder: version, UTC time, thread, location, message and the path of the log file. The marker is written to `last-crash.json.partial` and renamed, so a panic while it is being written leaves either a whole marker or a partial file, never a torn `last-crash.json`.
- Rotation at the next start moves the log aside, and it updates the marker so that it names the rotated file (`astroburst.1.log`, then `astroburst.2.log`); once rotation drops that log the marker says so.
- The Tauri command `previous_session_crash_cmd` returns the report of the previous session (the marker, the last 60 lines of its log and the operating system) and consumes the marker. Only the instance that holds the instance lock (D-INSTANCE) consumes it; a second window gets nothing and leaves it for the first. The lock is taken before the log is opened, so only that instance rotates the logs and writes `astroburst.log`; a second window writes `astroburst.second-instance.log` (replaced by the next second window) and never renames the log of the first, so the marker of a crash of the first window still names its own log. An unreadable or half written marker is still reported, with the previous log as the probable one.
- At the next start the app shell shows that the previous session ended with an internal error and where its log is, with a button that copies a diagnostic text: version, operating system, WebView, GPU adapter (asked from WebGPU by the frontend), the panic, the log path and the last lines of the log.
- The `catch_unwind` around `run_recipe` stays: it works in the server profile, which unwinds, and in tests.

## Consequences

- A user who meets a crash sees it at the next start and can send a diagnostic text without looking for the log folder.
- The release binary is stripped (`strip = true`), so a backtrace in the log carries addresses without symbol names. The message, the location (file, line and column) and the thread are always there.
- In builds that unwind (debug builds, tests) the hook also writes the marker, even when a panic is caught later; the next start then reports an internal error of the previous session, which is still true for a developer build.
- Folders that a crashed Cube Prep run leaves behind (its lock with a dead process id) are cleaned up by the Cube Prep side, not by this hook.
- The marker keeps the log path of the first panic only; later panics of the same session are logged but do not overwrite the marker.

## Alternatives considered

- Build the desktop with `panic = "unwind"`: larger binary, and the app would keep running after a panic with state that may be half updated (open cubes, caches, history); a panic on the window thread would still abort. Rejected.
- Run risky work (recipes) in a child process of the same executable and let the parent record the failure: robust, but a large change of the process model for 1.0, with new IPC and lifecycle code. Not now.
- A hook that walks a registry of active recipe runs and writes their `failure.json`: covers only Cube Prep, and the registry is shared mutable state touched from inside a panic. The general marker plus the dead process check of the Cube Prep lock covers the same case.
- A crash reporter that uploads reports: needs a network service, a new dependency and the user's consent. Rejected; the user copies the diagnostic text when they want to.

## Amendment of 2026-12-18

Two points of this record changed after 0.9.7; the rest stands.

- Logs of second windows. A second window now writes `astroburst.second-instance.<process id>.log` instead of the single `astroburst.second-instance.log`, so a second window that opens after another one crashed no longer replaces the log its crash notice points to. The instance that holds the instance lock removes these logs once their process has ended and no pending crash marker names them; the fixed-name log left by 0.9.7 or earlier is removed under the same rule.
- Cube Prep runs. The alternative listed above as not taken, a hook that marks the active recipe runs, was adopted in a limited form. A running preparation registers its run folder and its current stage in `RUNNING_PREPARATIONS` (`src-tauri/src/service/cube_preparation/cubeprep_recipe.rs`), and the panic hook calls `mark_runs_ended_by_panic`, which writes `failure.json` with the code `panic` in the existing schema. The registry is read with `try_lock` only, so a lock held by the panicking thread cannot hang the hook; a run it could not mark is still closed as abandoned by the next preparation beside it, as before. In the release build, which aborts, every registered run is marked; in builds that unwind, only the runs of the panicking thread, because a panic caught elsewhere must not fail a run that goes on, and there the `catch_unwind` around `run_recipe` replaces the marker with its own, which carries the warnings.
