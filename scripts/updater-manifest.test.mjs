import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { assetUrl, updaterManifest } from "./updater-manifest.mjs";

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "updater-manifest.mjs");
const REPOSITORY = "samuelkriegerbonini-dev/AstroBurst";
const TAG = "v0.9.8";
const PUB_DATE = "2026-12-18T10:00:00Z";
const NOTES = "### Added\n- An update notice\n";

const SETUP = "AstroBurst_0.9.8_x64-setup.exe";
const MSI = "AstroBurst_0.9.8_x64_en-US.msi";
const APP = "AstroBurst.app.tar.gz";
const APPIMAGE = "AstroBurst_0.9.8_amd64.AppImage";
const DEB = "AstroBurst_0.9.8_amd64.deb";

const RELEASE_ASSETS = [
  SETUP,
  `${SETUP}.sig`,
  MSI,
  `${MSI}.sig`,
  APP,
  `${APP}.sig`,
  "AstroBurst_0.9.8_universal.dmg",
  APPIMAGE,
  `${APPIMAGE}.sig`,
  DEB,
  "AstroBurst-0.9.8-1.x86_64.rpm",
  "astroburst-0.9.8-linux-x86_64.tar.gz",
  "SHA256SUMS-x86_64-pc-windows-msvc.txt",
];

const SIGNATURES = {
  [`${SETUP}.sig`]: "c2lnbmF0dXJlIG9mIHRoZSBzZXR1cA==",
  [`${MSI}.sig`]: "c2lnbmF0dXJlIG9mIHRoZSBtc2k=",
  [`${APP}.sig`]: "c2lnbmF0dXJlIG9mIHRoZSBhcHA=",
  [`${APPIMAGE}.sig`]: "c2lnbmF0dXJlIG9mIHRoZSBhcHBpbWFnZQ==",
};

const url = (name) => `https://github.com/${REPOSITORY}/releases/download/${TAG}/${name}`;
const assets = (names = RELEASE_ASSETS) => names.map((name) => ({ name, url: url(name) }));
const entry = (name) => ({ url: url(name), signature: SIGNATURES[`${name}.sig`] });

function manifest(overrides = {}) {
  return updaterManifest({ tag: TAG, assets: assets(), signatures: SIGNATURES, notes: NOTES, pubDate: PUB_DATE, ...overrides });
}

function withWork(body) {
  const work = mkdtempSync(join(tmpdir(), "updater-manifest-"));
  try {
    return body(work);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

test("the manifest names the version of the tag and gives each platform the signed artifact it installs", () => {
  assert.deepEqual(manifest(), {
    version: "0.9.8",
    notes: "### Added\n- An update notice",
    pub_date: PUB_DATE,
    platforms: {
      "darwin-aarch64": entry(APP),
      "darwin-aarch64-app": entry(APP),
      "darwin-x86_64": entry(APP),
      "darwin-x86_64-app": entry(APP),
      "linux-x86_64": entry(APPIMAGE),
      "linux-x86_64-appimage": entry(APPIMAGE),
      "windows-x86_64": entry(SETUP),
      "windows-x86_64-msi": entry(MSI),
      "windows-x86_64-nsis": entry(SETUP),
    },
  });
});

test("the platform keys come out sorted, so two runs over the same release write the same file", () => {
  const reversed = updaterManifest({ tag: TAG, assets: assets([...RELEASE_ASSETS].reverse()), signatures: SIGNATURES, notes: NOTES, pubDate: PUB_DATE });
  assert.equal(JSON.stringify(reversed), JSON.stringify(manifest()));
  assert.deepEqual(Object.keys(manifest().platforms), [...Object.keys(manifest().platforms)].sort());
});

test("the Windows key without an installer kind takes the MSI when the setup was not signed", () => {
  const signatures = { ...SIGNATURES };
  delete signatures[`${SETUP}.sig`];
  const platforms = manifest({ signatures }).platforms;
  assert.deepEqual(platforms["windows-x86_64"], entry(MSI));
  assert.deepEqual(platforms["windows-x86_64-msi"], entry(MSI));
  assert.equal(platforms["windows-x86_64-nsis"], undefined);
});

test("a platform without a signed artifact is left out and the others stay", () => {
  const signatures = { ...SIGNATURES };
  delete signatures[`${APPIMAGE}.sig`];
  const platforms = manifest({ signatures }).platforms;
  assert.equal(platforms["linux-x86_64"], undefined);
  assert.equal(platforms["linux-x86_64-appimage"], undefined);
  assert.deepEqual(platforms["darwin-aarch64"], entry(APP));
});

test("the signature is the content of the .sig file without surrounding white space", () => {
  const signatures = { ...SIGNATURES, [`${APPIMAGE}.sig`]: `  ${SIGNATURES[`${APPIMAGE}.sig`]}\r\n` };
  assert.equal(manifest({ signatures }).platforms["linux-x86_64"].signature, SIGNATURES[`${APPIMAGE}.sig`]);
});

test("no manifest is built when the release carries no signature at all", () => {
  assert.equal(manifest({ signatures: {} }), null);
});

test("a signature whose artifact is not among the release assets is refused", () => {
  const names = RELEASE_ASSETS.filter((name) => name !== APPIMAGE);
  assert.throws(() => manifest({ assets: assets(names) }), new RegExp(`${APPIMAGE.replace(/\./g, "\\.")}\\.sig has no matching asset`));
});

test("a signature of an artifact the updater does not install is ignored, but alone it gives no manifest", () => {
  const signatures = { ...SIGNATURES, [`${DEB}.sig`]: "c2lnbmF0dXJlIG9mIHRoZSBkZWI=" };
  assert.deepEqual(manifest({ signatures }), manifest());
  assert.throws(() => manifest({ signatures: { [`${DEB}.sig`]: "c2lnbmF0dXJlIG9mIHRoZSBkZWI=" } }), /no signed artifact the updater installs/);
});

test("two signed artifacts for the same platform are refused instead of picking one", () => {
  const other = "AstroBurst_0.9.8_x86_64.AppImage";
  assert.throws(
    () => manifest({ assets: assets([...RELEASE_ASSETS, other, `${other}.sig`]), signatures: { ...SIGNATURES, [`${other}.sig`]: "b3RoZXI=" } }),
    /two signed artifacts for linux-x86_64/,
  );
});

test("an empty signature is refused", () => {
  assert.throws(() => manifest({ signatures: { ...SIGNATURES, [`${MSI}.sig`]: " \n" } }), new RegExp(`${MSI.replace(/\./g, "\\.")}\\.sig is empty`));
});

test("a tag that is not a semantic version is refused, since the updater compares versions by semver", () => {
  for (const tag of ["v1.2.0.1", "latest", "v1.2"]) {
    assert.throws(() => manifest({ tag }), /is not a semantic version/, tag);
  }
  assert.equal(manifest({ tag: "1.0.0-rc.1" }).version, "1.0.0-rc.1");
});

test("the notes are left out when the release has none", () => {
  assert.equal("notes" in manifest({ notes: " \n" }), false);
});

test("an asset URL is the download path of the tag on the repository", () => {
  assert.equal(assetUrl(REPOSITORY, TAG, SETUP), url(SETUP));
  assert.equal(assetUrl(REPOSITORY, TAG, "a b#c.exe"), `https://github.com/${REPOSITORY}/releases/download/${TAG}/a%20b%23c.exe`);
});

function cliFixture(work, signatureNames = Object.keys(SIGNATURES)) {
  const assetList = join(work, "assets.txt");
  writeFileSync(assetList, `${RELEASE_ASSETS.join("\n")}\n`);
  const signatureDir = join(work, "signatures");
  mkdirSync(signatureDir);
  for (const name of signatureNames) writeFileSync(join(signatureDir, name), SIGNATURES[name]);
  const notes = join(work, "notes.md");
  writeFileSync(notes, NOTES);
  return { assetList, signatureDir, notes, out: join(work, "latest.json") };
}

const run = (...args) => spawnSync(process.execPath, [SCRIPT, ...args], { encoding: "utf8" });

test("the command line writes latest.json with the download URLs of the tag", () =>
  withWork((work) => {
    const { assetList, signatureDir, notes, out } = cliFixture(work);
    const written = run(TAG, REPOSITORY, assetList, signatureDir, notes, out);
    assert.equal(written.status, 0, written.stderr);
    assert.match(written.stdout, /updater manifest: wrote .*latest\.json for 0\.9\.8 with 9 platform keys/);
    const parsed = JSON.parse(readFileSync(out, "utf8"));
    assert.equal(parsed.version, "0.9.8");
    assert.equal(parsed.notes, "### Added\n- An update notice");
    assert.match(parsed.pub_date, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/);
    assert.deepEqual(parsed.platforms, manifest().platforms);
  }));

test("the command line writes nothing and exits 0 when the release carries no signature", () =>
  withWork((work) => {
    const { assetList, signatureDir, notes, out } = cliFixture(work, []);
    const skipped = run(TAG, REPOSITORY, assetList, signatureDir, notes, out);
    assert.equal(skipped.status, 0, skipped.stderr);
    assert.match(skipped.stdout, /no signature among the release assets; nothing written/);
    assert.equal(existsSync(out), false);
  }));

test("the command line exits 1 with the reason and writes nothing when it refuses", () =>
  withWork((work) => {
    const { assetList, signatureDir, notes, out } = cliFixture(work);
    writeFileSync(join(signatureDir, "Missing.AppImage.sig"), "c2ln");
    const refused = run(TAG, REPOSITORY, assetList, signatureDir, notes, out);
    assert.equal(refused.status, 1);
    assert.match(refused.stderr, /updater manifest: Missing\.AppImage\.sig has no matching asset/);
    assert.equal(existsSync(out), false);
    const badRepository = run(TAG, "not a repository", assetList, signatureDir, notes, out);
    assert.equal(badRepository.status, 1);
    assert.match(badRepository.stderr, /updater manifest: the repository "not a repository" is not owner\/name/);
    const usage = run(TAG, REPOSITORY);
    assert.equal(usage.status, 1);
    assert.match(usage.stderr, /usage: node scripts\/updater-manifest\.mjs <tag> <owner\/repository> <asset list> <signature folder> <notes file> <output file>/);
  }));
