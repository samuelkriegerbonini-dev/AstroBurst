import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ProcessResult } from "../../shared/types";
import type { ProcessedResult } from "../../shared/types/preview";
import { fileStore } from "../../hooks/useFileStore";

const SELECTED = "C:/data/asympsf_topdown.fits";
const SCIENCE = "C:/data/502nmos.fits";

interface ScreenFile {
  id: string;
  path: string;
  sourcePath: string;
  name: string;
  result: { is_rgb: boolean; previewUrl: string; dimensions: [number, number]; header: Record<string, string>; elapsed_ms: number };
}

const screen = vi.hoisted(() => ({ file: null as ScreenFile | null, processed: null as ProcessedResult | null }));

vi.mock("../../infrastructure/gpu/GpuSingleton", () => ({
  probeGpu: () => Promise.resolve(null),
  isGpuAvailable: () => false,
  onGpuLost: () => () => {},
  getGpuReason: () => null,
}));
vi.mock("../../services/header", () => ({ getHeader: () => new Promise(() => {}) }));
vi.mock("../../utils/gpuPreference", () => ({ loadGpuPreference: () => false, saveGpuPreference: () => {} }));
vi.mock("../../hooks/useCpuStfPreview", () => ({ useCpuStfPreview: () => {} }));
vi.mock("../../hooks/useHistory", () => ({ useHistoryController: () => ({ revert: async () => {} }) }));
vi.mock("../../hooks/useRampStore", () => ({ useRampIntegration: () => 0 }));
vi.mock("../../hooks/useMousePixelStore", () => ({
  useMousePixelActions: () => ({ handleLeave: () => {}, reset: () => {} }),
  setMousePixel: () => {},
  emitPixelClick: () => {},
  usePixelClick: () => null,
}));
vi.mock("../../context/ComposeWizardContext", () => ({ useComposeWizardContext: () => ({ state: { compositeReady: false } }) }));
vi.mock("../../context/CompositeContext", () => ({
  useCompositePreview: () => ({ compositePreviewUrl: null, compositeVersion: 0, canShowParked: false }),
  useCompositeActions: () => ({
    initRgb: () => {},
    setCompositePreviewUrl: () => {},
    clearComposite: async () => {},
    resetComposite: () => {},
    setCompositeStf: () => {},
    setCompositeAutoStf: () => {},
    setCompositeStfLinked: () => {},
    park: () => {},
    replaceParked: () => {},
    showParkedComposite: async () => {},
  }),
}));
vi.mock("../../context/PreviewContext", () => ({
  fileKeyOf: (file: ScreenFile | null) => (file ? `${file.id}|${file.path}` : null),
  seedRgbFileView: () => {},
  useFileContext: () => ({ file: screen.file }),
  useCubeContext: () => ({ isCube: false, isSpectralCube: false, isSpectrum: false, ramp: null }),
  useDisplayedImage: () => {
    const processed = screen.processed;
    const file = screen.file;
    return {
      path: processed?.fitsPath ?? file?.path ?? null,
      dimensions: processed?.dimensions ?? file?.result.dimensions ?? null,
      isProcessed: processed !== null,
      label: processed?.label ?? null,
      previewOnly: processed !== null && processed.previewUrl !== null && processed.fitsPath === null,
      previewUrl: processed?.previewUrl ?? file?.result.previewUrl ?? null,
    };
  },
  useHistContext: () => ({ histData: null, histDataPath: null, stfParams: { shadow: 0, midtone: 0.5, highlight: 1 } }),
  useRawPixelsContext: () => ({
    rawPixels: null,
    rawPixelsLoading: false,
    rawPixelsError: null,
    rawPixelsSource: null,
    loadRawPixels: () => {},
    clearRawPixels: () => {},
    rgbRawPixels: null,
    rgbRawPixelsLoading: false,
    loadRgbRawPixels: () => {},
    clearRgbRawPixels: () => {},
  }),
  useRenderActions: () => ({ currentFileKey: () => null, setStfPreviewUrl: () => {} }),
  useRenderContext: () => ({ processed: screen.processed, processedVersion: 1, stfPreviewUrl: null, chain: { steps: {}, psfKernel: null, base: null } }),
  useStarOverlayContext: () => ({ starOverlayRef: { current: null } }),
}));
vi.mock("../viewer/AdvancedImageViewer", () => ({ default: () => null }));
vi.mock("../history/HistoryShortcuts", () => ({ default: () => null }));
vi.mock("../preview/DqControls", () => ({ default: () => null }));
vi.mock("../preview/DqOverlayCanvas", () => ({ default: () => null }));
vi.mock("../preview/ViewerStatusStrip", () => ({ default: () => null }));
vi.mock("../preview/DisplayControls", () => ({ default: () => null }));
vi.mock("../preview/PreviewTab", () => ({ default: () => null }));

import PreviewPanel from "../PreviewPanel";

function loadLight(path: string, header: Record<string, string>): void {
  fileStore.addFiles([{ name: path.split("/").pop() as string, path, size: 0 }]);
  const row = fileStore.getFiles().find((f) => f.path === path);
  if (!row) throw new Error(`no row for ${path}`);
  const result: ProcessResult = { png_path: "", previewUrl: `asset://${path}.png`, dimensions: [1600, 1600], elapsed_ms: 1, header };
  fileStore.fileDone(row.id, result);
}

function header(processed: ProcessedResult | null): string {
  screen.file = {
    id: "sel",
    path: SELECTED,
    sourcePath: SELECTED,
    name: "asympsf_topdown.fits",
    result: { is_rgb: false, previewUrl: "asset://sel.png", dimensions: [600, 600], header: { ROWORDER: "'TOP-DOWN'" }, elapsed_ms: 10 },
  };
  screen.processed = processed;
  return renderToStaticMarkup(createElement(PreviewPanel));
}

const CALIBRATED: ProcessedResult = {
  fitsPath: "C:/out/502nmos_calibrated.fits",
  previewUrl: "asset://calibrated.png",
  dimensions: [1600, 1600],
  label: "Calibrated · 502nmos.fits",
  kind: "stacking",
  inputPath: SCIENCE,
};

beforeEach(() => {
  fileStore.reset();
  loadLight(SELECTED, { ROWORDER: "'TOP-DOWN'" });
  loadLight(SCIENCE, { INSTRUME: "WFPC2" });
});

afterEach(() => {
  fileStore.reset();
});

describe("PreviewPanel names the image a result was computed from", () => {
  it("names the calibrated light as Source, not the file selected in Files", () => {
    const html = header(CALIBRATED);
    expect(html).toContain(`title="${SCIENCE}">Source: 502nmos.fits</span>`);
    expect(html).not.toContain("Source: asympsf_topdown.fits");
  });

  it("names the Pipeline composite's reference light, even after that light left Files", () => {
    fileStore.reset();
    loadLight(SELECTED, { ROWORDER: "'TOP-DOWN'" });
    const composite: ProcessedResult = { fitsPath: null, previewUrl: "asset://sho.png", dimensions: [1600, 1600], label: "Pipeline SHO · 4 frames", kind: "stacking", inputPath: "C:/data/673nmos.fits" };
    const html = header(composite);
    expect(html).toContain(`title="C:/data/673nmos.fits">Source: 673nmos.fits</span>`);
    expect(html).not.toContain("Source: asympsf_topdown.fits");
  });

  it("keeps the selected file as Source for a step run on it", () => {
    const html = header({ ...CALIBRATED, label: "Background", kind: "processing", inputPath: SELECTED });
    expect(html).toContain(`title="${SELECTED}">Source: asympsf_topdown.fits</span>`);
  });
});
