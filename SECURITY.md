# Security Policy

## Supported Versions

Only the latest release receives security fixes. A fix ships as a new release of the current line; earlier releases are not patched, so update to the latest release from the [Releases page](https://github.com/samuelkriegerbonini-dev/AstroBurst/releases).

| Version                     | Supported          |
|-----------------------------|--------------------|
| 0.9.x, latest release only  | :white_check_mark: |
| Earlier 0.9.x releases      | :x:                |
| 0.8.x and older             | :x:                |

## Reporting a Vulnerability

If you discover a security vulnerability in AstroBurst, please report it responsibly.

**Do NOT open a public GitHub issue for security vulnerabilities.**

Instead, email **samuel.kriegerb@gmail.com** with:

- Description of the vulnerability
- Steps to reproduce
- Impact assessment
- Suggested fix (if any)

You can expect an acknowledgment within 48 hours and a resolution timeline within 7 days.

## Scope

AstroBurst processes astronomical data files (FITS and ASDF formats) which can contain arbitrary binary data. Security considerations include:

- **FITS parsing** -- Malformed headers, data segments, or crafted NAXIS/BITPIX values that could cause out-of-bounds reads via memory mapping
- **ASDF parsing** -- Malformed YAML trees, invalid block headers, decompression bombs (zlib/bzip2/lz4 blocks with extreme compression ratios), and crafted ndarray shapes that could cause excessive memory allocation
- **Memory mapping** -- Large file handling via `memmap2` with sequential and random access patterns
- **ZIP extraction** -- Nested ZIP traversal (capped at depth 4) for FITS-in-ZIP workflows; path traversal and zip bombs
- **Decompression** -- ASDF blocks support zlib (`flate2`), bzip2, and lz4 (`lz4_flex`) decompression, and tile-compressed FITS images are decoded (RICE_1, GZIP_1, GZIP_2, HCOMPRESS_1, PLIO_1); crafted blocks or tiles could trigger excessive memory use
- **Network requests** -- see [Outbound connections](#outbound-connections) below
- **File system access** -- Read/write operations scoped by Tauri capabilities; output directories created on demand; the API key files in the configuration folder are denied to the file system plugin and to the asset protocol
- **Configuration storage** -- see [What is stored on disk](#what-is-stored-on-disk) below
- **Headless server** -- see [Headless server](#headless-server) below

## Outbound connections

The desktop app has no telemetry and no crash upload. The update check is the only connection it makes without being asked, and Settings > Updates turns it off. The interface itself makes no network request: its content security policy allows connections to the app only. Every outbound connection below is made over HTTPS by the Rust backend, except the last row, which R makes. The MAST, VizieR, catalogue and sample data clients send the user agent `AstroBurst/<version>` and follow a redirect only to the hosts listed for their service, over HTTPS, and at most three times; the astrometry.net client uses the defaults of its HTTP library for both. The update check and the update download go through the client of the Tauri updater plugin, which sends the user agent `tauri-plugin-updater/<version>` and follows redirects with the defaults of its HTTP library; GitHub answers release files with a redirect to its file hosts. Links such as the astrometry.net page, the CRAN archive or the MAST data use terms open in the system browser, not in the app.

| Host | When | What is sent |
|------|------|--------------|
| `mast.stsci.edu` | Archive mode: searches, name lookup, thumbnails, previews, product lists and downloads, only when you use them | The search terms (target name, coordinates, programme or dataset id, filters), the dataset and file names asked for. No token or account: the MAST token was removed in 0.9.3 |
| `stpubdata.s3.us-east-1.amazonaws.com`, `roman-hlpp-arch-stor-<n>-ops.s3.us-east-1.amazonaws.com` | Only as redirects from MAST, for previews and downloads it hands over to its storage buckets (Roman files among them) | The signed address MAST gives; nothing else |
| `vizier.cds.unistra.fr`, then `vizier.cfa.harvard.edu` if the first cannot be reached | Gaia DR3 cone searches (table `I/355/gaiadr3`): the catalogue overlay, photometric zero points, colour calibration (SPCC), the Gaia astrometric refinement, mosaics that tie to Gaia, and the online tier of the local plate solver in Auto mode | The cone centre and radius in degrees, the columns, a row limit and a magnitude limit. No pixels |
| `nova.astrometry.net` (or the HTTPS address set in Settings) | Only when you choose the astrometry.net solver | Your astrometry.net API key (to open a session) and a temporary single-plane FITS file holding the image pixels, downsampled if you ask, without the header of the original file, with the position and scale hints when known; the upload is marked not public, no commercial use, no modifications |
| `github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com` | Settings > Catalogs, when you install the optional 2MASS catalogue (release `catalogs-v1` of this repository); the sample data sets of release `data-v1`, when you ask for them | A file request. Every file has a pinned size and SHA-256 and is refused if it does not match |
| `raw.githubusercontent.com` | The M16 sample data set, when you ask for it (a pinned commit of this repository) | A file request; pinned size and SHA-256 |
| `zenodo.org` | Settings > Catalogs, only after you confirm the download of the Siril Gaia extract (record 14692304, about 1.1 GB) | A request for the record metadata and the file; the archive is checked against the SHA-256 the record publishes |
| `github.com`, then the GitHub file hosts it redirects to (`objects.githubusercontent.com`, `release-assets.githubusercontent.com`) | The update check: on its own at most once every 24 hours, a few seconds after the app starts, unless Settings > Updates > Check for updates automatically is off; and whenever you choose Check for updates in the command palette or Check now in Settings. The update itself is downloaded only after you click Install and restart | The check is one request for `latest.json` of the latest release of this repository (`https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/latest/download/latest.json`); the address carries no version, platform or identifier. The download is the installer or archive that `latest.json` names for your platform; it is installed only when its signature verifies against the public key built into the app, otherwise it is discarded and the installed version stays |
| `cloud.r-project.org` and GitHub (`RafaelSdeSouza/sagui`) | Only when you install the private SAGUI runtime; the R process you selected (Rscript) downloads the R packages from CRAN and SAGUI at a pinned commit through the R package `remotes` | Package requests made by R itself, with R's own client |

Developer overrides (`ASTROBURST_MAST_URL`, `ASTROBURST_VIZIER_URL`, `ASTROBURST_CATALOG_BASE_URL`, `ASTROBURST_ZENODO_RECORD_URL`, `ASTROBURST_SAMPLE_BASE_URL`) point these services at another address for tests. They are read from the environment at start-up and are not settings of the interface.

Release builds fetch the bundled Tycho-2 catalogue at build time (`scripts/fetch-tier0.mjs`, pinned size and SHA-256); the installed app does not download it.

## What is stored on disk

The configuration folder is `astroburst` under the system configuration folder (`%APPDATA%\astroburst` on Windows, `~/Library/Application Support/astroburst` on macOS, `~/.config/astroburst` on Linux).

- `config.json`: the settings (the astrometry.net address, timeouts, the data folder, the MAST quota, catalogue paths, custom filters, whether the update check runs on its own and when it last did). It holds no secret.
- `astrometry_api_key.txt`: the astrometry.net API key, in plain text, written only when you save a key. On Linux and macOS the file is created with mode `0600`; on Windows it relies on the permissions of the user profile folder. The interface can save it and is shown only a hint (its first and last four characters), never the whole key; the file system plugin and the asset protocol refuse the file.
- No MAST token is stored: since 0.9.3 the app has none, and a token saved by an earlier version is deleted at start-up.

The application log (`astroburst.log`, the two previous ones and `last-crash.json` after an internal error) is in the log folder of the app (`%LOCALAPPDATA%\com.astroburst.desktop\logs` on Windows, `~/Library/Logs/com.astroburst.desktop` on macOS, `~/.local/share/com.astroburst.desktop/logs` on Linux). It records file paths and messages, not keys.

## Headless server

`astroburst-server` (the `server` feature) is a separate binary; the desktop app does not start it. Its full guard is described in [docs/server-api.md](docs/server-api.md), section 4.

- It listens on `127.0.0.1:8080` by default (`ASTROBURST_BIND`). On a loopback bind it needs no token, and any file the process can read can be opened; the `Host` and `Origin` checks still refuse requests from other web pages (DNS rebinding).
- On any other bind every request needs `Authorization: Bearer` with the value of `ASTROBURST_TOKEN` (without it every request answers `503`), the `Host` and `Origin` checks apply, and every file path a request sends must resolve inside `ASTROBURST_SERVER_ROOT`, `ASTROBURST_OUTPUT_ROOT` or the MAST download folder after `..`, links and junctions are resolved; on Windows a path that names another machine or a device is refused before the file system is asked.
- No server route makes an outbound connection today.
- Prefer the loopback bind and an SSH tunnel for remote use.
