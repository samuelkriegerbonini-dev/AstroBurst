import { existsSync, readdirSync, readFileSync } from "node:fs";
import { posix } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const repoPath = (path: string) => fileURLToPath(new URL(`../../${path}`, import.meta.url));

const workflow = (file: string) => readFileSync(repoPath(`.github/workflows/${file}`), "utf8").replace(/\r\n/g, "\n");

const tauriConfig = () => JSON.parse(readFileSync(repoPath("src-tauri/tauri.conf.json"), "utf8"));

function jobs(text: string): Map<string, string> {
  const body = text.slice(text.indexOf("\njobs:\n") + "\njobs:\n".length);
  return new Map([...body.matchAll(/^ {2}([\w-]+):\n([\s\S]*?)(?=^ {2}[\w-]+:\n|(?![\s\S]))/gm)].map((match) => [match[1], match[2]]));
}

function steps(job: string | undefined): string[] {
  return (job ?? "").split(/^ {6}- /m).slice(1);
}

function tarballStep(): string {
  const found = steps(jobs(workflow("release.yml")).get("build")).filter((step) => step.includes("tar czf"));
  expect(found).toHaveLength(1);
  return found[0];
}

const withoutTrailingSlash = (path: string) => path.replace(/\/+$/, "");

const SIGNING_FLAG = "UPDATER_SIGNING";

const UPDATER_CONFIG = "src-tauri/tauri.updater.conf.json";

function appImageRebuildStep(): string {
  const found = steps(jobs(workflow("release.yml")).get("build")).filter((step) => step.includes("pnpm tauri bundle --bundles appimage"));
  expect(found).toHaveLength(1);
  return found[0];
}

function manifestStep(): string {
  const found = steps(jobs(workflow("release.yml")).get("publish")).filter((step) => step.includes("node scripts/updater-manifest.mjs"));
  expect(found).toHaveLength(1);
  return found[0];
}

describe("release pipeline", () => {
  it("lays the Linux tarball out so the extracted binary resolves the bundled tier 0", () => {
    const config = tauriConfig();
    const script = tarballStep().replace(/\$\{VERSION\}/g, "VERSION");
    const binaryName = posix.basename(/^\s*BIN=(\S+)$/m.exec(script)?.[1] ?? "");
    const binaryDest = /cp "\$BIN" (\S+)/.exec(script)?.[1] ?? "";
    const catalogueDest = /cp -r src-tauri\/resources\/catalogs (\S+)/.exec(script)?.[1] ?? "";
    const verified = /node scripts\/fetch-tier0\.mjs --verify (\S+)/.exec(script)?.[1] ?? "";
    expect([binaryName, binaryDest, catalogueDest, verified].every(Boolean), script).toBe(true);
    const binary = binaryDest.endsWith("/") ? `${binaryDest}${binaryName}` : binaryDest;
    const linuxResourceDir = posix.join(posix.dirname(binary), "..", "lib", config.productName);
    const probed = posix.join(linuxResourceDir, withoutTrailingSlash(config.bundle.resources["resources/catalogs/"]));
    expect(posix.join(catalogueDest, "catalogs")).toBe(probed);
    const created = (/mkdir -p (.+)/.exec(script)?.[1] ?? "").split(/\s+/).map(withoutTrailingSlash);
    expect(created).toContain(withoutTrailingSlash(catalogueDest));
    expect(withoutTrailingSlash(posix.normalize(verified))).toBe(probed);
    expect(script.indexOf("--verify")).toBeLessThan(script.indexOf("tar czf"));
  });

  it("names the tarball step after what it builds", () => {
    expect(tarballStep()).toMatch(/^name: Create Linux tarball\n/);
  });

  it("builds the release with the exact Rust release that CI tests", () => {
    const pins = ["release.yml", "ci.yml"].flatMap((file) =>
      [...workflow(file).matchAll(/dtolnay\/rust-toolchain@([\w.-]+)/g)].map((match) => `${file} ${match[1]}`),
    );
    expect(pins.length).toBeGreaterThanOrEqual(3);
    const releases = new Set(pins.map((pin) => pin.split(" ")[1]));
    expect([...releases], pins.join(", ")).toHaveLength(1);
    expect([...releases][0]).toMatch(/^\d+\.\d+\.\d+$/);
  });

  it("runs the release jobs on the Node release that CI tests", () => {
    const versions = (file: string) => [...new Set([...workflow(file).matchAll(/node-version: (\S+)/g)].map((match) => match[1]))];
    expect(versions("ci.yml")).toHaveLength(1);
    expect(versions("release.yml")).toEqual(versions("ci.yml"));
  });

  it("runs the node:test files of scripts/ in the CI frontend job", () => {
    const manifest = JSON.parse(readFileSync(repoPath("package.json"), "utf8"));
    expect(manifest.scripts["test:scripts"]).toBe("node --test scripts/*.test.mjs");
    expect(readdirSync(repoPath("scripts")).filter((file) => file.endsWith(".test.mjs")).length).toBeGreaterThan(0);
    expect(steps(jobs(workflow("ci.yml")).get("frontend-tests"))).toContain("run: pnpm test:scripts\n");
  });

  it("checks the tag against the version fields and builds the release notes before the draft release exists", () => {
    const create = steps(jobs(workflow("release.yml")).get("create-release"));
    const notes = create.findIndex((step) => /run: node scripts\/release-notes\.mjs "\$\{GITHUB_REF_NAME\}" \S+\n/.test(step));
    const draft = create.findIndex((step) => step.includes("softprops/action-gh-release"));
    expect(notes).toBeGreaterThan(-1);
    expect(notes).toBeLessThan(draft);
    const out = /release-notes\.mjs "\$\{GITHUB_REF_NAME\}" (\S+)\n/.exec(create[notes])?.[1];
    expect(create[draft]).toContain(`body_path: ${out}\n`);
    expect(workflow("release.yml")).not.toMatch(/^\s+body:/m);
  });

  it("keeps the release token out of the checkouts and the build steps, and gives it only to the update manifest step", () => {
    const text = workflow("release.yml");
    const checkouts = [...text.matchAll(/uses: actions\/checkout@\S+\n((?: {8}.*\n)*)/g)];
    expect(checkouts.length).toBeGreaterThan(0);
    for (const [, options] of checkouts) expect(options).toMatch(/^ {10}persist-credentials: false$/m);
    expect(text).not.toMatch(/secrets\.GITHUB_TOKEN/);
    expect([...text.matchAll(/github\.token/g)]).toHaveLength(1);
    expect(manifestStep()).toMatch(/^ {10}GH_TOKEN: \$\{\{ github\.token \}\}$/m);
  });

  it("signs the update artifacts only when the signing key secret is set, so a release without the secrets still builds", () => {
    const build = jobs(workflow("release.yml")).get("build") ?? "";
    expect(build).toMatch(new RegExp(`^ {4}env:\\n {6}${SIGNING_FLAG}: \\$\\{\\{ secrets\\.TAURI_SIGNING_PRIVATE_KEY != '' \\}\\}\\n`, "m"));
    const tauriBuild = steps(build).filter((step) => step.includes("uses: tauri-apps/tauri-action@"));
    expect(tauriBuild).toHaveLength(1);
    const args = /^ {10}args: (.+)$/m.exec(tauriBuild[0])?.[1] ?? "";
    expect(args).toContain(`env.${SIGNING_FLAG} == 'true' && ' --config ${UPDATER_CONFIG}' || ''`);
    expect(args.match(/--config/g)).toHaveLength(1);
    const rebuild = appImageRebuildStep();
    expect(rebuild).toContain(`if [ "$${SIGNING_FLAG}" = "true" ]; then UPDATER_CONFIG=(--config ${UPDATER_CONFIG}); fi`);
    expect(rebuild).toMatch(/pnpm tauri bundle --bundles appimage [^\n]*"\$\{UPDATER_CONFIG\[@\]\}"\n/);
    for (const step of [tauriBuild[0], rebuild]) {
      expect(step).toContain(`TAURI_SIGNING_PRIVATE_KEY: \${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}\n`);
      expect(step).toContain(`TAURI_SIGNING_PRIVATE_KEY_PASSWORD: \${{ secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD }}\n`);
    }
    const text = workflow("release.yml");
    expect([...text.matchAll(/secrets\.TAURI_SIGNING_PRIVATE_KEY\b(?!_)/g)]).toHaveLength(3);
    expect([...text.matchAll(/secrets\.TAURI_SIGNING_PRIVATE_KEY_PASSWORD/g)]).toHaveLength(2);
  });

  it("keeps the update signing switch out of tauri.conf.json and in the file the release merges with --config", () => {
    const config = tauriConfig();
    expect(config.bundle.createUpdaterArtifacts).toBeUndefined();
    expect(JSON.parse(readFileSync(repoPath(UPDATER_CONFIG), "utf8"))).toEqual({ bundle: { createUpdaterArtifacts: true } });
    expect(config.plugins.updater.endpoints).toEqual(["https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/latest/download/latest.json"]);
    expect(Buffer.from(config.plugins.updater.pubkey, "base64").toString("utf8")).toMatch(/^untrusted comment: minisign public key: [0-9A-F]{16}\n\S+\n$/);
  });

  it("signs the final AppImage: the signature of the first build is removed before the AppImage is rebuilt", () => {
    const rebuild = appImageRebuildStep();
    const removed = rebuild.indexOf("rm -f src-tauri/target/x86_64-unknown-linux-gnu/release/bundle/appimage/*.AppImage.sig\n");
    expect(removed).toBeGreaterThan(-1);
    expect(removed).toBeLessThan(rebuild.indexOf("pnpm tauri bundle"));
  });

  it("uploads the update signatures and the macOS update archive with the installers", () => {
    const upload = steps(jobs(workflow("release.yml")).get("build")).find((step) => step.startsWith("name: Upload artifacts to release\n")) ?? "";
    expect(upload).toContain("            src-tauri/target/**/release/bundle/**/*.sig\n");
    expect(upload).toContain("            src-tauri/target/**/release/bundle/**/*.app.tar.gz\n");
  });

  it("builds latest.json from the draft release before it is published, and never holds the release back", () => {
    const publish = steps(jobs(workflow("release.yml")).get("publish"));
    const manifest = publish.findIndex((step) => step.includes("node scripts/updater-manifest.mjs"));
    const release = publish.findIndex((step) => step.includes("softprops/action-gh-release") && step.includes("draft: false"));
    expect(manifest).toBeGreaterThan(-1);
    expect(manifest).toBeLessThan(release);
    const step = publish[manifest];
    expect(step).toMatch(/^ {8}continue-on-error: true$/m);
    expect(step).not.toMatch(/^ {8}if:/m);
    expect(step).toContain(
      'node scripts/updater-manifest.mjs "$GITHUB_REF_NAME" "$GITHUB_REPOSITORY" updater-manifest/assets.txt updater-manifest/signatures updater-manifest/notes.md updater-manifest/latest.json\n',
    );
    expect(step).toContain('gh release view "$GITHUB_REF_NAME" --repo "$GITHUB_REPOSITORY" --json assets --jq \'.assets[].name\' > updater-manifest/assets.txt\n');
    expect(step).toContain('gh release download "$GITHUB_REF_NAME" --repo "$GITHUB_REPOSITORY" --pattern \'*.sig\' --dir updater-manifest/signatures\n');
    expect(step).toContain('gh release upload "$GITHUB_REF_NAME" updater-manifest/latest.json --repo "$GITHUB_REPOSITORY" --clobber\n');
    expect(existsSync(repoPath("scripts/updater-manifest.mjs"))).toBe(true);
  });

  it("fetches tier 0 before the frontend build, so an offline build stops before vite runs", () => {
    const commands = tauriConfig().build.beforeBuildCommand.split("&&").map((command: string) => command.trim());
    expect(commands).toEqual(["node scripts/fetch-tier0.mjs", "npm run build"]);
  });
});
