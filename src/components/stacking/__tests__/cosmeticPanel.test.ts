import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ProcessedFile } from "../../../shared/types/fits.types";

const loaded = vi.hoisted(() => ({ files: [] as ProcessedFile[] }));

vi.mock("../../../context/PreviewContext", () => ({
  useDoneFilesContext: () => ({ doneFiles: loaded.files }),
}));
vi.mock("react", async (importOriginal) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));
vi.mock("../../../services/cosmetic", () => ({ cosmeticCorrect: vi.fn(), cosmeticCorrectBatch: vi.fn(), cosmeticDryRun: vi.fn() }));

import CosmeticPanel, { DryRunPreview } from "../CosmeticPanel";
import { cosmeticCorrect, cosmeticDryRun, type CosmeticDryRunResult } from "../../../services/cosmetic";
import type { CosmeticResult } from "../../../shared/types/cosmetic";
import StaleResultNote from "../../analysis/StaleResultNote";
import { hooks } from "../../../test/hookRuntime";
import { findElement } from "../../../test/elementTree";

function frame(name: string, header: Record<string, string>): ProcessedFile {
  return {
    id: name,
    name,
    path: `C:/r6/a1/${name}`,
    sourcePath: `C:/r6/a1/${name}`,
    imageRef: null,
    size: 0,
    status: "done",
    result: { header } as ProcessedFile["result"],
    error: null,
    startedAt: null,
    finishedAt: null,
  };
}

function render(selectedFile: ProcessedFile | null): string {
  return renderToStaticMarkup(createElement(CosmeticPanel, { selectedFile }));
}

function badgeText(html: string): string | null {
  return /<[^>]*data-testid="cosmetic-cfa-badge"[^>]*>([^<]*)</.exec(html)?.[1] ?? null;
}

function cfaToggleChecked(html: string): string | null {
  const tag = /<button[^>]*aria-label="CFA \(Bayer\) data"[^>]*>/.exec(html)?.[0];
  return tag ? /aria-checked="(true|false)"/.exec(tag)?.[1] ?? null : null;
}

describe("CosmeticPanel CFA toggle", () => {
  it("is checked and names the pattern when the selected frame carries BAYERPAT", () => {
    const html = render(frame("cfa_rggb_12.fits", { BAYERPAT: "'RGGB'" }));
    expect(badgeText(html)).toBe("RGGB from header");
    expect(cfaToggleChecked(html)).toBe("true");
  });

  it("is unchecked and says so when the frame has no Bayer card", () => {
    const html = render(frame("mono_12.fits", { INSTRUME: "ASI2600MM" }));
    expect(badgeText(html)).toBe("no Bayer card");
    expect(cfaToggleChecked(html)).toBe("false");
  });

  it("is unchecked with no frame selected", () => {
    const html = render(null);
    expect(badgeText(html)).toBe("no Bayer card");
    expect(cfaToggleChecked(html)).toBe("false");
  });
});

describe("CosmeticPanel batch and IMAGETYP", () => {
  afterEach(() => {
    loaded.files = [];
  });

  it("counts only the lights in Apply to All Loaded Lights and names the frames it leaves out", () => {
    loaded.files = [
      frame("light_1.fits", { IMAGETYP: "LIGHT", FILTER: "R" }),
      frame("flat_1.fits", { IMAGETYP: "FLAT", FILTER: "R" }),
      frame("light_2.fits", { IMAGETYP: "Light Frame" }),
      frame("dark_1.fits", { IMAGETYP: "DARK" }),
      frame("bias_1.fits", { IMAGETYP: "Bias" }),
      frame("light_3.fits", { FILTER: "R" }),
    ];
    const html = render(loaded.files[0]);
    expect(html).toContain("Apply to All Loaded Lights (3)");
    const line = /<p id="([^"]+)"[^>]*data-testid="cosmetic-batch-left-out"[^>]*>([^<]*)<\/p>/.exec(html);
    expect(line?.[2]).toBe("3 frames left out by IMAGETYP: 1 dark, 1 flat, 1 bias");
    expect(html).toMatch(new RegExp(`<button[^>]*aria-describedby="${line?.[1]}"[^>]*>(?:(?!</button>).)*Apply to All Loaded Lights`));
  });

  it("says nothing about IMAGETYP when every loaded frame is a light", () => {
    loaded.files = [frame("light_1.fits", { IMAGETYP: "LIGHT" }), frame("light_2.fits", {})];
    const html = render(loaded.files[0]);
    expect(html).toContain("Apply to All Loaded Lights (2)");
    expect(html).not.toContain("cosmetic-batch-left-out");
  });
});

describe("CosmeticPanel dry run", () => {
  it("offers a Dry run button next to the correction", () => {
    const html = render(frame("light_120s.fits", {}));
    expect(html).toMatch(/<button[^>]*>(?:(?!<\/button>).)*Dry run(?:(?!<\/button>).)*<\/button>/);
  });

  it("shows the defect preview and says which pixels would be replaced", () => {
    const result: CosmeticDryRunResult = {
      dry_run: true,
      path: "C:/r7/b3/cosmetic_stars_hot.fits",
      png_path: "C:/out/cosmetic_stars_hot_defects.png",
      previewUrl: "asset://localhost/C%3A/out/cosmetic_stars_hot_defects.png?v=1",
      dimensions: [256, 256],
      counts: { flagged: 93, replaced: 0, hot: 88, cold: 5, listed: 0 },
      defects: [[10, 20, "hot"]],
      defects_total: 93,
      dq_present: false,
      warning: null,
      cfa_applied: false,
      cfa_source: "none",
      elapsed_ms: 12,
    };
    const html = renderToStaticMarkup(createElement(DryRunPreview, { result }));
    expect(html).toContain('src="asset://localhost/C%3A/out/cosmetic_stars_hot_defects.png?v=1"');
    expect(html).toMatch(/<img[^>]*data-testid="cosmetic-dry-run-preview"/);
    expect(html).toContain("Red marks: pixels that would be replaced (88 hot, 5 cold)");
    const listed = renderToStaticMarkup(
      createElement(DryRunPreview, { result: { ...result, counts: { ...result.counts, listed: 2 } } }),
    );
    expect(listed).toContain("Red marks: pixels that would be replaced (88 hot, 5 cold, 2 listed)");
  });

  it("dims the defect preview under the stale note when it is marked stale", () => {
    const html = renderToStaticMarkup(createElement(DryRunPreview, { result: DRY_RUN, stale: true }));
    expect(html).toContain("Stale: inputs changed since this result. Run again to update.");
    expect(html).toMatch(/<div[^>]*data-testid="cosmetic-dry-run"[^>]*class="[^"]*opacity-60/);
    const fresh = renderToStaticMarkup(createElement(DryRunPreview, { result: DRY_RUN }));
    expect(fresh).not.toContain("Stale:");
    expect(fresh).not.toContain("opacity-60");
  });
});

const LIGHT = frame("light_120s.fits", {});

const DRY_RUN: CosmeticDryRunResult = {
  dry_run: true,
  path: LIGHT.path!,
  png_path: "C:/out/light_120s_defects.png",
  dimensions: [256, 256],
  counts: { flagged: 9, replaced: 0, hot: 9, cold: 0, listed: 0 },
  defects: [],
  defects_total: 9,
  dq_present: false,
  warning: null,
  cfa_applied: false,
  cfa_source: "none",
  elapsed_ms: 12,
};

const CORRECTED = {
  path: LIGHT.path!,
  png_path: "C:/out/light_120s_cosmetic.png",
  fits_path: "C:/out/light_120s_cosmetic.fits",
  dimensions: [256, 256],
  counts: { flagged: 9, replaced: 9, hot: 9, cold: 0, listed: 0 },
  dq_present: false,
  warning: null,
  elapsed_ms: 15,
} as unknown as CosmeticResult;

type Props = Record<string, unknown> & { label?: string; className?: string; "data-testid"?: string };

describe("CosmeticPanel results after the options change", () => {
  const render = () => hooks.render(CosmeticPanel, { selectedFile: LIGHT });
  const byLabel = (label: string) => findElement<Props>(render(), (el) => el.props.label === label)!.props;
  const dryRunShown = () => findElement<Props>(render(), (el) => el.type === DryRunPreview)?.props;
  const resultShown = () => findElement<Props>(render(), (el) => el.props["data-testid"] === "cosmetic-result");

  beforeEach(() => {
    hooks.mount();
    vi.mocked(cosmeticDryRun).mockReset().mockResolvedValue(DRY_RUN);
    vi.mocked(cosmeticCorrect).mockReset().mockResolvedValue(CORRECTED);
  });

  afterEach(() => hooks.mount());

  function autoDetectOnly(): void {
    (byLabel("Use master dark").onChange as (v: boolean) => void)(false);
    (byLabel("Auto detect").onChange as (v: boolean) => void)(true);
  }

  it("marks the dry run stale when the sigma, a switch or the defect list changes, and fresh again when they are back", async () => {
    autoDetectOnly();
    await (byLabel("Dry run").onClick as () => Promise<void>)();
    expect(dryRunShown()?.stale).toBe(false);
    (byLabel("Hot sigma").onChange as (v: number) => void)(4.5);
    expect(dryRunShown()?.stale).toBe(true);
    (byLabel("Hot sigma").onChange as (v: number) => void)(3.0);
    expect(dryRunShown()?.stale).toBe(false);
    (byLabel("Cold pixels").onChange as (v: boolean) => void)(true);
    expect(dryRunShown()?.stale).toBe(true);
    (byLabel("Cold pixels").onChange as (v: boolean) => void)(false);
    (byLabel("Defect list").onChange as (v: boolean) => void)(true);
    expect(dryRunShown()?.stale).toBe(true);
  });

  it("dims the correction result with the stale note when the options change after the run", async () => {
    autoDetectOnly();
    await (byLabel("Run Cosmetic Correction").onClick as () => Promise<void>)();
    expect(resultShown()).toBeDefined();
    expect(findElement(resultShown(), (el) => el.type === StaleResultNote)).toBeUndefined();
    expect(resultShown()!.props.className).not.toContain("opacity-60");
    (byLabel("Amount").onChange as (v: number) => void)(0.5);
    expect(findElement(resultShown(), (el) => el.type === StaleResultNote)).toBeDefined();
    expect(resultShown()!.props.className).toContain("opacity-60");
  });
});
