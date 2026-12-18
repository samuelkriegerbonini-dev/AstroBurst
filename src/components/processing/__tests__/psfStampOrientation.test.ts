import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EmpiricalPsfReport } from "../../../shared/types/processing";
import type { ProcessedFile } from "../../../shared/types";

type Result = {
  kernel: number[][];
  kernel_size: number;
  average_fwhm: number;
  average_ellipticity: number;
  stars_used: { x: number; y: number; fwhm: number; snr: number; ellipticity: number; peak: number; flux: number }[];
  stars_rejected: number;
  spread_pixels: number;
};

const live = vi.hoisted(() => ({ estimate: null as unknown, recipe: null as unknown }));

vi.mock("../../../hooks/useProcessingRun", () => ({
  useProcessingRun: (kind: string) => ({
    running: false,
    blocked: false,
    busyTitle: undefined,
    result: kind === "psf" ? live.estimate : kind === "psfRecipe" ? live.recipe : null,
    error: null,
    run: vi.fn(),
  }),
}));
vi.mock("../../../hooks/useCompositeChain", () => ({ useCompositeChain: () => ({ psfKernel: null }) }));
vi.mock("../../../hooks/useResolutionSettings", () => ({ useWcsPixelScale: () => null }));
vi.mock("../../../services/processing", () => ({ buildEmpiricalPsf: vi.fn(), estimatePsf: vi.fn() }));
vi.mock("../../../services/compositeChain", () => ({ compositeChainState: vi.fn(), compositeEstimatePsf: vi.fn() }));
vi.mock("../../../infrastructure/tauri", () => ({ getOutputDir: vi.fn() }));

import { CompositeProvider } from "../../../context/CompositeContext";
import { PreviewProvider } from "../../../context/PreviewContext";
import PsfPanel from "../PsfPanel";
import EmpiricalPsfResult from "../EmpiricalPsfResult";

const KERNEL = [[0, 0.2, 0], [0.1, 1, 0.1], [0, 0.05, 0]];

const ESTIMATE: Result = {
  kernel: KERNEL,
  kernel_size: 3,
  average_fwhm: 2.1,
  average_ellipticity: 0.05,
  stars_used: [{ x: 10, y: 20, fwhm: 2.1, snr: 80, ellipticity: 0.05, peak: 1, flux: 1 }],
  stars_rejected: 0,
  spread_pixels: 0.4,
};

const REPORT: EmpiricalPsfReport = {
  source: "auto",
  filter: "F444W",
  dataset: "JWST",
  pixel_scale_arcsec: 0.063,
  normalization_radius_px: 20,
  psf_size: 3,
  fwhm_px: 2.2,
  fwhm_arcsec: 0.1386,
  stars_used: 0,
  stars_rejected: 0,
  stars: [],
  kernel: KERNEL,
  profile: [1, 0.2],
  oversampling: 1,
  oversampled_size: null,
  output_path: null,
  oversampled_path: null,
  warnings: [],
  elapsed_ms: 3,
};

function selected(header: Record<string, string>): ProcessedFile {
  const path = "C:/data/jw02739_f444w_i2d.fits";
  return {
    id: "i2d",
    name: "jw02739_f444w_i2d.fits",
    path,
    sourcePath: path,
    imageRef: null,
    size: 1,
    status: "done",
    result: { png_path: `${path}.png`, previewUrl: "asset://i2d.png", dimensions: [64, 48], elapsed_ms: 1, is_rgb: false, header },
    error: null,
    startedAt: null,
    finishedAt: null,
  };
}

function panelHtml(file: ProcessedFile): string {
  const panel = createElement(PsfPanel, { selectedFile: file, fileKey: file.path, compositeMode: false, compositeInput: null, fileName: file.name });
  const preview = createElement(PreviewProvider, { file, doneFiles: [file], children: panel });
  return renderToStaticMarkup(createElement(CompositeProvider, { children: preview }));
}

const canvasesOf = (html: string) => [...html.matchAll(/<canvas [^>]*>/g)].map(([tag]) => tag);

beforeEach(() => {
  live.estimate = ESTIMATE;
  live.recipe = REPORT;
});

describe("PSF kernel stamps follow the row order of the image they were cut from", () => {
  it("draws the estimate and the recipe stamps of a standard FITS image with row 0 at the bottom, like the viewer", () => {
    const canvases = canvasesOf(panelHtml(selected({ TELESCOP: "JWST" })));
    expect(canvases).toHaveLength(2);
    for (const canvas of canvases) expect(canvas).toContain("transform:scaleY(-1)");
  });

  it("draws both stamps of a ROWORDER = 'TOP-DOWN' image as stored, as the viewer shows that file", () => {
    const canvases = canvasesOf(panelHtml(selected({ ROWORDER: "TOP-DOWN" })));
    expect(canvases).toHaveLength(2);
    for (const canvas of canvases) expect(canvas).not.toContain("scaleY(-1)");
  });

  it("the empirical PSF card mirrors its stamp for a bottom-up source and keeps it as stored for a top-down one", () => {
    const bottomUp = canvasesOf(renderToStaticMarkup(createElement(EmpiricalPsfResult, { report: REPORT, rowOrder: "bottom-up" })));
    const topDown = canvasesOf(renderToStaticMarkup(createElement(EmpiricalPsfResult, { report: REPORT, rowOrder: "top-down" })));
    expect(bottomUp[0]).toContain("transform:scaleY(-1)");
    expect(topDown[0]).not.toContain("scaleY(-1)");
  });
});
