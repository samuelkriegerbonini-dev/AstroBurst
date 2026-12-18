import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { DEFAULT_DISPLAY_SETTINGS } from "../../../shared/types/display";
import type { ProcessResult } from "../../../shared/types";
import type { ProcessedResult, ProcessingChain } from "../../../shared/types/preview";
import { fileStore } from "../../../hooks/useFileStore";

const SELECTED = "C:/data/asympsf_topdown.fits";
const SCIENCE = "C:/data/502nmos.fits";
const CALIBRATED = "C:/out/502nmos_calibrated.fits";
const NO_CHAIN: ProcessingChain = { steps: {}, psfKernel: null, base: null };

const CALIBRATED_RECORD: ProcessedResult = {
  fitsPath: CALIBRATED,
  previewUrl: "asset://localhost/502nmos_calibrated.png",
  dimensions: [1600, 1600],
  label: "Calibrated · 502nmos.fits",
  kind: "stacking",
  inputPath: SCIENCE,
};

const screen = vi.hoisted(() => ({ processed: null as ProcessedResult | null, chain: null as ProcessingChain | null, selectedHeader: {} as Record<string, string> }));
const viewports = vi.hoisted(() => [] as { rowOrder?: string }[]);

vi.mock("../../../context/PreviewContext", () => ({
  useFileContext: () => ({
    file: { id: "sel", path: SELECTED, sourcePath: SELECTED, name: "asympsf_topdown.fits", result: { dimensions: [600, 600], previewUrl: "asset://sel.png", header: screen.selectedHeader } },
  }),
  useHistContext: () => ({ stfParams: { shadow: 0, midtone: 0.5, highlight: 1 }, histData: null, histDataPath: null }),
  useCubeContext: () => ({ isCube: false, isSpectralCube: false }),
  useRenderContext: () => ({ processed: screen.processed, chain: screen.chain }),
  useDisplayContext: () => ({ display: DEFAULT_DISPLAY_SETTINGS, limits: null, lut: null, limitsLoading: false }),
  useDisplayedImage: () => ({
    path: screen.processed?.fitsPath ?? SELECTED,
    dimensions: screen.processed?.dimensions ?? [600, 600],
    isProcessed: screen.processed !== null,
    label: screen.processed?.label ?? null,
    previewOnly: false,
    previewUrl: screen.processed?.previewUrl ?? "asset://sel.png",
  }),
}));
vi.mock("../../../context/CompositeContext", () => ({
  useCompositePreview: () => ({ compositePreviewUrl: null }),
  useCompositeStf: () => ({}),
  useCompositeActions: () => ({ setCompositeStf: () => {}, setCompositeStfLinked: () => {} }),
}));
vi.mock("../../../utils/displayMemoryStore", () => ({
  useFileDisplayEntry: () => null,
  displayMemory: { update: () => {}, get: () => null },
}));
vi.mock("../../../context/ComposeWizardContext", () => ({ useWizardCompositeDims: () => null }));
vi.mock("../../../hooks/useRegionKey", () => ({ useRegionKey: () => null }));
vi.mock("../../render/GpuViewport", () => ({
  default: (props: { rowOrder?: string }) => {
    viewports.push({ rowOrder: props.rowOrder });
    return null;
  },
}));
vi.mock("../../render/GpuRenderer", () => ({ default: () => null }));
vi.mock("../../render/GpuRgbRenderer", () => ({ default: () => null }));
vi.mock("../DisplayControls", () => ({ default: () => null }));
vi.mock("../Colorbar", () => ({ default: () => null }));
vi.mock("../../ui/ZoomPanView", () => ({ default: () => null }));

import PreviewTab from "../PreviewTab";

function loadLight(path: string, header: Record<string, string>): void {
  fileStore.addFiles([{ name: path.split("/").pop() as string, path, size: 0 }]);
  const row = fileStore.getFiles().find((f) => f.path === path);
  if (!row) throw new Error(`no row for ${path}`);
  const result: ProcessResult = { png_path: "", previewUrl: `asset://${path}.png`, dimensions: [1600, 1600], elapsed_ms: 1, header };
  fileStore.fileDone(row.id, result);
}

function shownRowOrder(processed: ProcessedResult | null, chain: ProcessingChain = NO_CHAIN): string | undefined {
  screen.processed = processed;
  screen.chain = chain;
  viewports.length = 0;
  renderToStaticMarkup(
    createElement(PreviewTab, {
      useGpu: true,
      rawPixels: { data: new Float32Array(4), width: 2, height: 2, min: 0, max: 1 },
      onBackToFile: () => {},
      starOverlayRef: { current: null },
    }),
  );
  return viewports.at(-1)?.rowOrder;
}

beforeEach(() => {
  fileStore.reset();
  screen.selectedHeader = { ROWORDER: "'TOP-DOWN'" };
  loadLight(SELECTED, screen.selectedHeader);
  loadLight(SCIENCE, { INSTRUME: "WFPC2", FILTNAM1: "F502N" });
});

afterEach(() => {
  fileStore.reset();
});

describe("PreviewTab draws a result with the row order of the image it was computed from", () => {
  it("keeps the selected file's row order for the file itself", () => {
    expect(shownRowOrder(null)).toBe("top-down");
  });

  it("draws a light calibrated from another file bottom-up like that light, not top-down like the selected file", () => {
    expect(shownRowOrder(CALIBRATED_RECORD)).toBe("bottom-up");
  });

  it("follows the light under a processing step run on that calibrated result", () => {
    const background: ProcessedResult = { ...CALIBRATED_RECORD, fitsPath: "C:/out/bg.fits", label: "Background", kind: "processing", inputPath: CALIBRATED };
    const chain: ProcessingChain = { steps: {}, psfKernel: null, base: { path: CALIBRATED, label: CALIBRATED_RECORD.label, previewUrl: CALIBRATED_RECORD.previewUrl, dimensions: [1600, 1600], kind: "stacking", inputPath: SCIENCE } };
    expect(shownRowOrder(background, chain)).toBe("bottom-up");
  });

  it("draws a result computed from a top-down light top-down while a bottom-up file is selected", () => {
    fileStore.reset();
    screen.selectedHeader = {};
    loadLight(SELECTED, screen.selectedHeader);
    loadLight(SCIENCE, { ROWORDER: "'TOP-DOWN'" });
    expect(shownRowOrder(CALIBRATED_RECORD)).toBe("top-down");
  });
});
