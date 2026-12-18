import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ProcessResult } from "../../../shared/types";
import type { ProcessedResult } from "../../../shared/types/preview";
import { fileStore } from "../../../hooks/useFileStore";

const FILE = "C:/heavy/x.fits";

const { current } = vi.hoisted(() => ({
  current: {
    header: {} as Record<string, string>,
    dimensions: undefined as [number, number] | undefined,
    histData: null as { mean: number; median: number; sigma: number } | null,
    histDataPath: null as string | null,
    processed: null as ProcessedResult | null,
    compositePreviewUrl: null as string | null,
    compositeDims: null as [number, number] | null,
    linked: true,
  },
}));

vi.mock("../../../context/PreviewContext", () => ({
  useFileContext: () => ({
    file: { id: "f", name: "x.fits", path: "C:/heavy/x.fits", sourcePath: "C:/heavy/x.fits", result: { header: current.header, dimensions: current.dimensions } },
  }),
  useHistContext: () => ({ histData: current.histData, histDataPath: current.histDataPath, stfParams: { shadow: 0.0011, midtone: 0.5, highlight: 1 } }),
  useRenderContext: () => ({ processed: current.processed, chain: { steps: {}, psfKernel: null, base: null } }),
  useDisplayedImage: () => ({
    path: current.processed?.fitsPath ?? "C:/heavy/x.fits",
    dimensions: current.processed?.dimensions ?? current.dimensions ?? null,
    isProcessed: current.processed !== null,
    label: current.processed?.label ?? null,
    previewOnly: current.processed !== null && current.processed.previewUrl !== null && current.processed.fitsPath === null,
    previewUrl: current.processed?.previewUrl ?? null,
  }),
  useDoneFilesContext: () => ({ doneFiles: [] }),
  useNarrowbandContext: () => ({ narrowbandPalette: null, narrowbandFilters: [] }),
  useRenderActions: () => ({ forgetOutputs: () => {} }),
}));

vi.mock("../../../context/CompositeContext", async (importOriginal) => {
  const r = { shadow: 0.0123, midtone: 0.2345, highlight: 0.9876 };
  const g = { shadow: 0.0456, midtone: 0.3456, highlight: 0.9765 };
  const b = { shadow: 0.0789, midtone: 0.4567, highlight: 0.9654 };
  return {
    ...(await importOriginal<typeof import("../../../context/CompositeContext")>()),
    useCompositePreview: () => ({
      compositePreviewUrl: current.compositePreviewUrl,
      isShowingComposite: current.compositePreviewUrl !== null,
      compositeVersion: 1,
      canShowParked: false,
    }),
    useCompositeStf: () => ({
      compositeStfR: r,
      compositeStfG: g,
      compositeStfB: b,
      compositeStfLinked: current.linked,
      compositeAutoStfR: null,
      compositeAutoStfG: null,
      compositeAutoStfB: null,
      wizardStfR: r,
      wizardStfG: g,
      wizardStfB: b,
      wizardStfLinked: current.linked,
    }),
  };
});

vi.mock("../../../context/ComposeWizardContext", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../../context/ComposeWizardContext")>()),
  useWizardCompositeDims: () => current.compositeDims,
}));

import { MiniInfoBar } from "../ComposeWizard";

function infoBarText(header: Record<string, string>): string {
  current.header = header;
  return renderToStaticMarkup(createElement(MiniInfoBar));
}

function compositeBar(compositeReady: boolean): string {
  return renderToStaticMarkup(createElement(MiniInfoBar, { compositeReady }));
}

function expectFileStats(html: string): void {
  expect(html).not.toContain("Composite");
  expect(html).toContain("S=0.0011");
  expect(html).toContain("mean=1.50");
  expect(html).toContain("100×80");
}

beforeEach(() => {
  current.header = { INSTRUME: "ASI2600", FILTER: "Red" };
  current.dimensions = [100, 80];
  current.histData = { mean: 1.5, median: 1.25, sigma: 0.5 };
  current.histDataPath = FILE;
  current.processed = null;
  current.compositePreviewUrl = null;
  current.compositeDims = null;
  current.linked = true;
});

describe("Compose wizard info bar filter", () => {
  it("names the NIRCam pupil-wheel filter like the file list chip", () => {
    const html = infoBarText({ TELESCOP: "JWST", INSTRUME: "NIRCAM", FILTER: "F444W", PUPIL: "F470N" });
    expect(html).toContain("JWST NIRCAM F470N");
    expect(html).not.toContain("F444W");
  });

  it("keeps the filter wheel when the pupil slot is empty", () => {
    expect(infoBarText({ TELESCOP: "JWST", INSTRUME: "NIRCAM", FILTER: "F444W", PUPIL: "CLEAR" })).toContain("JWST NIRCAM F444W");
  });

  it("names the WFPC2 filter instead of leaving the filter out", () => {
    const html = infoBarText({ TELESCOP: "HST", INSTRUME: "WFPC2", FILTNAM1: "F656N", FILTER1: "31", FILTER2: "0" });
    expect(html).toContain("HST WFPC2 F656N");
  });

  it("keeps an amateur filter name", () => {
    expect(infoBarText({ INSTRUME: "ASI2600", FILTER: "Red" })).toContain("ASI2600 Red");
  });
});

describe("Compose wizard info bar with the composite on screen", () => {
  it("shows the composite size and its linked STF, not the selected file's", () => {
    current.compositePreviewUrl = "asset://localhost/rgb_composite_1.png";
    current.compositeDims = [4000, 3000];
    const html = compositeBar(true);
    expect(html).toContain("Composite");
    expect(html).toContain("4000×3000");
    expect(html).toContain("S=0.0123");
    expect(html).toContain("M=0.2345");
    expect(html).toContain("H=0.9876");
    expect(html).not.toContain("S=0.0011");
    expect(html).not.toContain("mean=");
    expect(html).not.toContain("100×80");
    expect(html).not.toContain("ASI2600 Red");
  });

  it("says per-channel instead of one channel's STF when the channels are unlinked", () => {
    current.compositePreviewUrl = "asset://localhost/rgb_composite_1.png";
    current.linked = false;
    const html = compositeBar(true);
    expect(html).toContain("Composite");
    expect(html).toContain("per-channel STF");
    expect(html).not.toContain("S=0.0123");
  });

  it("keeps the selected file's stats when the composite is built but not on screen", () => {
    expectFileStats(compositeBar(true));
  });

  it("keeps the selected file's stats when the wizard has not built the composite", () => {
    current.compositePreviewUrl = "asset://localhost/rgb_composite_1.png";
    expectFileStats(compositeBar(false));
  });
});

const SCIENCE = "C:/heavy/502nmos.fits";
const CALIBRATED: ProcessedResult = {
  fitsPath: "C:/out/502nmos_calibrated.fits",
  previewUrl: "asset://calibrated.png",
  dimensions: [1600, 1600],
  label: "Calibrated · 502nmos.fits",
  kind: "stacking",
  inputPath: SCIENCE,
};

function loadLight(path: string, header: Record<string, string>): void {
  fileStore.addFiles([{ name: path.split("/").pop() as string, path, size: 0 }]);
  const row = fileStore.getFiles().find((f) => f.path === path);
  if (!row) throw new Error(`no row for ${path}`);
  const result: ProcessResult = { png_path: "", previewUrl: `asset://${path}.png`, dimensions: [1600, 1600], elapsed_ms: 1, header };
  fileStore.fileDone(row.id, result);
}

describe("Compose wizard info bar with a result on screen", () => {
  beforeEach(() => {
    fileStore.reset();
    loadLight(FILE, current.header);
    loadLight(SCIENCE, { TELESCOP: "HST", INSTRUME: "WFPC2", FILTNAM1: "F502N" });
  });

  afterEach(() => {
    fileStore.reset();
  });

  it("describes a light calibrated from another file: its size, its statistics and its filter", () => {
    current.processed = CALIBRATED;
    current.histData = { mean: 4.27, median: 4.7, sigma: 5.95 };
    current.histDataPath = CALIBRATED.fitsPath;
    const html = renderToStaticMarkup(createElement(MiniInfoBar));
    expect(html).toContain("1600×1600");
    expect(html).toContain("mean=4.27");
    expect(html).toContain("HST WFPC2 F502N");
    expect(html).not.toContain("100×80");
    expect(html).not.toContain("ASI2600 Red");
  });

  it("shows no statistics while the histogram on hand is the selected file's", () => {
    current.processed = CALIBRATED;
    const html = renderToStaticMarkup(createElement(MiniInfoBar));
    expect(html).toContain("1600×1600");
    expect(html).not.toContain("mean=");
    expect(html).not.toContain("S=0.0011");
  });

  it("shows no statistics or STF for a PNG-only result, whose pixels are not measured", () => {
    current.processed = { ...CALIBRATED, fitsPath: null, label: "Pipeline SHO · 4 frames" };
    const html = renderToStaticMarkup(createElement(MiniInfoBar));
    expect(html).toContain("1600×1600");
    expect(html).not.toContain("mean=");
    expect(html).not.toContain("S=0.0011");
    expect(html).toContain("HST WFPC2 F502N");
  });

  it("names no instrument when the light of the result is no longer in Files", () => {
    fileStore.reset();
    loadLight(FILE, current.header);
    current.processed = CALIBRATED;
    const html = renderToStaticMarkup(createElement(MiniInfoBar));
    expect(html).not.toContain("ASI2600 Red");
    expect(html).not.toContain("WFPC2");
  });

  it("keeps the selected file's instrument for a step run on that file and shows the result's size", () => {
    current.processed = { ...CALIBRATED, fitsPath: "C:/out/crop.fits", dimensions: [60, 40], label: "Crop", kind: "processing", inputPath: FILE };
    current.histDataPath = "C:/out/crop.fits";
    const html = renderToStaticMarkup(createElement(MiniInfoBar));
    expect(html).toContain("60×40");
    expect(html).toContain("mean=1.50");
    expect(html).toContain("ASI2600 Red");
  });
});
