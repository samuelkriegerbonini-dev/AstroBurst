# Version the settings file and read it field by field

The desktop settings live in `config.json` in the `astroburst` folder under the system configuration folder (`src-tauri/src/infra/app/config.rs`). Settings are added, retired and retyped between releases, and the file outlives the app: an older file meets a newer app, a newer file meets an older app after a downgrade, and a file cut short by a crash during a write meets any of them. The settings must survive each of these cases, and the user must be told when a stored value was not used.

## Decision

- `config.json` carries a `version` field (`CONFIG_VERSION` in `src-tauri/src/types/settings/config.rs`, 1 today). A file without it is version 0. The app writes the current version with every save, and the field is managed by the app: `update_config` refuses to set it (`the_settings_version_is_written_and_cannot_be_set_from_the_interface`).
- Migrations are a table of steps indexed by version (`MIGRATIONS`, one entry per version). Loading runs every step from the stored version up to the current one. The only step today, from version 0 to 1, changes nothing: version 1 only added the field (`a_config_without_a_version_is_migrated_to_the_current_one`).
- After the migrations the stored values are laid over the defaults one field at a time:
  - a known field is kept when the whole settings still deserialize with it; otherwise that field alone falls back to its default, with the warning `setting <name> could not be read (...); its default is used`, and the other fields are kept (`a_mistyped_field_falls_back_alone_and_keeps_the_data_folder`);
  - an unknown field is dropped with the warning `setting <name> is not known to this version and is ignored`, except the retired fields (`RETIRED_FIELDS`: `default_output_dir`, `plate_solve_max_stars`, `auto_stretch_target_bg`, `auto_stretch_shadow_k`, `astrometry_api_key`, `mast_token_transport`), which are dropped without a warning and not written back (`a_stored_config_with_retired_settings_still_loads`, `a_config_that_still_carries_the_mast_token_transport_loads_and_drops_it`).
- A file written by a newer version (stored version above `CONFIG_VERSION`) is read the same way: what this version knows is kept, the rest is ignored, and a warning names both versions (`a_config_from_a_newer_version_keeps_what_this_version_reads_and_says_so`).
- A file that cannot be read at all (not JSON, or not a JSON object) is moved aside to `config.json.bad`, or to the first free `config.json.bad.<n>` when that name is taken, so an earlier backup is never overwritten, and the defaults are used. The warning names the file, the parse error and the backup; if the file cannot be moved, the warning says so and the defaults are still used (`a_truncated_config_is_set_aside_and_the_app_keeps_working`, `a_second_unreadable_config_keeps_the_first_backup`).
- Warnings are logged once each (`settings: ...`) and returned by `get_config` in `warnings`. The Settings panel shows them in a notice that names the settings file version and says that some settings were not read as saved.
- Loading does not rewrite the file; the file is written only when a setting is changed, and then with the current version. A missing file is created with the defaults. Every write goes to a temporary file in the same folder, is flushed to disk and then replaces `config.json`, so a crash during a write leaves either the old file or the new one (`saving_replaces_the_file_through_a_temporary_and_leaves_no_residue`).

## Consequences

- One unreadable or mistyped setting no longer costs the others, and a torn file is kept for inspection instead of being overwritten.
- A downgrade keeps the settings the older version knows; the newer settings are dropped from the file at the next change of a setting in the older version.
- A setting that changes meaning or type needs a new version and a migration step; renaming or retyping a field without one turns stored values into defaults with a warning.
- Retiring a setting means adding its name to `RETIRED_FIELDS`, so files that still carry it load without a warning.
- API keys are not part of `config.json`: the astrometry.net key is a separate file (`astrometry_api_key.txt`) and has no version.

## Alternatives considered

- Reject the whole file when one field fails: simple, but one bad value would cost every setting. Rejected.
- Rewrite the file with the current version at every load: keeps files current, but after a downgrade the settings of the newer version would be dropped at start-up, before the user changed anything. Rejected; the file changes only when a setting is changed.
- A schema library with declared migrations: a new dependency for one small file. Rejected.
