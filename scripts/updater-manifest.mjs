import { readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const USAGE = "usage: node scripts/updater-manifest.mjs <tag> <owner/repository> <asset list> <signature folder> <notes file> <output file>";
const SIGNATURE_SUFFIX = ".sig";
const SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;
const REPOSITORY = /^[\w.-]+\/[\w.-]+$/;

const ARTIFACTS = [
  { kind: "nsis", test: (name) => /-setup\.exe$/i.test(name), keys: ["windows-x86_64-nsis"] },
  { kind: "msi", test: (name) => /\.msi$/i.test(name), keys: ["windows-x86_64-msi"] },
  { kind: "app", test: (name) => name.endsWith(".app.tar.gz"), keys: ["darwin-x86_64", "darwin-aarch64", "darwin-x86_64-app", "darwin-aarch64-app"] },
  { kind: "appimage", test: (name) => name.endsWith(".AppImage"), keys: ["linux-x86_64", "linux-x86_64-appimage"] },
];

const WINDOWS_DEFAULT = { key: "windows-x86_64", preference: ["nsis", "msi"] };

class Refused extends Error {}

export function assetUrl(repository, tag, name) {
  return `https://github.com/${repository}/releases/download/${encodeURIComponent(tag)}/${encodeURIComponent(name)}`;
}

function versionOf(tag) {
  const version = tag.replace(/^v/, "");
  if (!SEMVER.test(version)) throw new Refused(`the tag ${tag} is not a semantic version; the updater compares versions by semver`);
  return version;
}

function signedArtifacts(assets, signatures) {
  const byName = new Map(assets.map((asset) => [asset.name, asset]));
  return Object.entries(signatures).map(([signatureName, content]) => {
    const name = signatureName.slice(0, -SIGNATURE_SUFFIX.length);
    const asset = signatureName.endsWith(SIGNATURE_SUFFIX) ? byName.get(name) : undefined;
    if (!asset) throw new Refused(`${signatureName} has no matching asset in the release`);
    const signature = String(content).trim();
    if (!signature) throw new Refused(`${signatureName} is empty`);
    return { name, url: asset.url, signature };
  });
}

function artifactsByKind(signed) {
  const found = new Map();
  for (const artifact of signed) {
    const kind = ARTIFACTS.find((candidate) => candidate.test(artifact.name));
    if (!kind) continue;
    const earlier = found.get(kind.kind);
    if (earlier) throw new Refused(`two signed artifacts for ${kind.keys[0]}: ${earlier.name} and ${artifact.name}`);
    found.set(kind.kind, artifact);
  }
  return found;
}

export function updaterManifest({ tag, assets, signatures, notes, pubDate }) {
  if (Object.keys(signatures).length === 0) return null;
  const version = versionOf(tag);
  const byKind = artifactsByKind(signedArtifacts(assets, signatures));
  if (byKind.size === 0) throw new Refused("the release has signatures but no signed artifact the updater installs");
  const entries = [];
  for (const { kind, keys } of ARTIFACTS) {
    const artifact = byKind.get(kind);
    if (artifact) for (const key of keys) entries.push([key, { url: artifact.url, signature: artifact.signature }]);
  }
  const windows = WINDOWS_DEFAULT.preference.map((kind) => byKind.get(kind)).find(Boolean);
  if (windows) entries.push([WINDOWS_DEFAULT.key, { url: windows.url, signature: windows.signature }]);
  entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  const text = (notes ?? "").trim();
  return {
    version,
    ...(text ? { notes: text } : {}),
    pub_date: pubDate,
    platforms: Object.fromEntries(entries),
  };
}

function readSignatures(folder) {
  return Object.fromEntries(
    readdirSync(folder)
      .filter((name) => name.endsWith(SIGNATURE_SUFFIX))
      .sort()
      .map((name) => [name, readFileSync(join(folder, name), "utf8")]),
  );
}

function main(args) {
  if (args.length !== 6) throw new Refused(USAGE);
  const [tag, repository, assetList, signatureFolder, notesFile, out] = args;
  if (!REPOSITORY.test(repository)) throw new Refused(`the repository "${repository}" is not owner/name`);
  const names = readFileSync(assetList, "utf8").split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  const manifest = updaterManifest({
    tag,
    assets: names.map((name) => ({ name, url: assetUrl(repository, tag, name) })),
    signatures: readSignatures(signatureFolder),
    notes: readFileSync(notesFile, "utf8").replace(/\r\n/g, "\n"),
    pubDate: new Date().toISOString().replace(/\.\d+Z$/, "Z"),
  });
  if (!manifest) return "no signature among the release assets; nothing written";
  writeFileSync(out, `${JSON.stringify(manifest, null, 2)}\n`);
  return `wrote ${out} for ${manifest.version} with ${Object.keys(manifest.platforms).length} platform keys`;
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) {
  try {
    console.log(`updater manifest: ${main(process.argv.slice(2))}`);
  } catch (error) {
    console.error(`updater manifest: ${error instanceof Refused ? error.message : error.stack ?? error}`);
    process.exit(1);
  }
}
