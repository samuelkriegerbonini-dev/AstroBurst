import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { hooks } from "../../test/hookRuntime";
import { useAnalysisMeasure } from "../useAnalysisMeasure";
import { fileStore } from "../useFileStore";
import type { ProcessedResult } from "../../shared/types/preview";

const P = "C:/data/l2_r.fits";

const view = vi.hoisted(() => ({
  file: { path: "C:/data/l2_r.fits", reloads: 0 } as { path: string; reloads: number; result?: { header: Record<string, string> } },
  target: { path: "C:/data/l2_r.fits", composite: false, rgbPath: null, dimensions: [512, 512] },
  processed: null as ProcessedResult | null,
}));

vi.mock("react", async (importOriginal) => (await import("../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));
vi.mock("../../context/PreviewContext", () => ({
  fileKeyOf: () => "k",
  useFileContext: () => ({ file: view.file }),
  useRenderContext: () => ({ processed: view.processed, processedVersion: 0, chain: { steps: {}, psfKernel: null, base: null } }),
}));
vi.mock("../../context/CompositeContext", () => ({ useCompositePreview: () => ({ compositeVersion: 0 }) }));
vi.mock("../useAnalysisTarget", () => ({ useAnalysisTarget: () => view.target }));
vi.mock("../useRegionKey", () => ({ useRegionKey: () => P }));

const read = () => hooks.render(useAnalysisMeasure as never, undefined) as { measureKey: string | null; detectionScope: string };

beforeEach(() => {
  hooks.mount();
  view.file = { path: P, reloads: 0 };
  view.target = { path: P, composite: false, rgbPath: null, dimensions: [512, 512] };
  view.processed = null;
});

afterEach(() => {
  fileStore.reset();
});

describe("useAnalysisMeasure", () => {
  it("gives a new measure key and a new detection scope after the file is read again", () => {
    const first = read();
    expect(first.measureKey).toBe("C:/data/l2_r.fits");
    view.file = { ...view.file, reloads: 1 };
    const second = read();
    expect(second.measureKey).toBe("C:/data/l2_r.fits#1");
    expect(second.detectionScope).not.toBe(first.detectionScope);
  });

  it("keeps the key while nothing was read again", () => {
    expect(read()).toBe(read());
  });

  it("carries the row order of the selected file: bottom-up for a standard FITS file, top-down for ROWORDER = 'TOP-DOWN'", () => {
    const rowOrder = () => (hooks.render(useAnalysisMeasure as never, undefined) as { rowOrder: string }).rowOrder;
    expect(rowOrder()).toBe("bottom-up");
    view.file = { ...view.file, result: { header: { ROWORDER: "TOP-DOWN" } } };
    expect(rowOrder()).toBe("top-down");
  });

  it("carries the row order of the light a calibrated result came from, and the selected file's for the composite", () => {
    const rowOrder = () => (hooks.render(useAnalysisMeasure as never, undefined) as { rowOrder: string }).rowOrder;
    fileStore.reset();
    fileStore.addFiles([{ name: "502nmos.fits", path: "C:/data/502nmos.fits", size: 0 }]);
    fileStore.fileDone(fileStore.getFiles()[0].id, { png_path: "", previewUrl: "asset://502.png", dimensions: [1600, 1600], elapsed_ms: 1, header: {} });
    view.file = { ...view.file, result: { header: { ROWORDER: "TOP-DOWN" } } };
    view.processed = { fitsPath: "C:/out/502nmos_cal.fits", previewUrl: null, dimensions: [1600, 1600], label: "Calibrated · 502nmos.fits", kind: "stacking", inputPath: "C:/data/502nmos.fits" };
    view.target = { path: "C:/out/502nmos_cal.fits", composite: false, rgbPath: null, dimensions: [1600, 1600] };
    expect(rowOrder()).toBe("bottom-up");
    view.target = { path: "C:/out/502nmos_cal.fits", composite: true, rgbPath: null, dimensions: [1600, 1600] };
    expect(rowOrder()).toBe("top-down");
  });
});
