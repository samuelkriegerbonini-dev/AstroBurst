import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactElement, ReactNode } from "react";
import type { FftData } from "../../../shared/types";

vi.mock("react", async (original) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../MeasurementBadge", () => ({ default: () => null }));

import { hooks } from "../../../test/hookRuntime";
import { findElement, textOf } from "../../../test/elementTree";
import FFTPanel from "../FFTPanel";

type Props = Record<string, unknown>;

interface PointerStub {
  clientX: number;
  clientY: number;
  currentTarget: { getBoundingClientRect: () => { left: number; top: number; width: number; height: number } };
}

const panel = (FFTPanel as unknown as { type: (props: Props) => ReactNode }).type;

function spectrum(binCols: number, binRows: number): FftData {
  return {
    pixels: new Uint8Array(16 * 8),
    width: 16,
    height: 8,
    dc_magnitude: 1,
    max_magnitude: 2,
    elapsed_ms: 3,
    grid_width: 4096,
    grid_height: 2048,
    windowed: true,
    downsampled: true,
    image_width: 4096 * binCols,
    image_height: 2048 * binRows,
    bin_cols: binCols,
    bin_rows: binRows,
  };
}

const compute = vi.fn<(path: string) => Promise<FftData>>();
let shownRowOrder: string | undefined;
const show = () => hooks.render(panel, { filePath: "C:/data/mosaic.fits", computeFftSpectrum: compute, rowOrder: shownRowOrder }) as ReactNode;

async function shownCanvas(): Promise<ReactElement<Props>> {
  const analyze = findElement<Props>(show(), (el) => el.type === "button") as ReactElement<Props>;
  (analyze.props.onClick as () => void)();
  await vi.waitFor(() => expect(findElement<Props>(show(), (el) => el.type === "canvas")).toBeDefined());
  return findElement<Props>(show(), (el) => el.type === "canvas") as ReactElement<Props>;
}

async function readoutAtTheBottomRightCorner(): Promise<string> {
  const canvas = await shownCanvas();
  const pointer: PointerStub = {
    clientX: 200,
    clientY: 100,
    currentTarget: { getBoundingClientRect: () => ({ left: 0, top: 0, width: 200, height: 100 }) },
  };
  (canvas.props.onMouseMove as (event: PointerStub) => void)(pointer);
  return textOf(findElement<Props>(show(), (el) => el.type === "span" && textOf(el).startsWith("freq (")));
}

describe("FFTPanel frequency readout", () => {
  beforeEach(() => {
    hooks.mount();
    compute.mockReset();
    shownRowOrder = undefined;
  });

  afterEach(() => hooks.mount());

  it("reads Nyquist of a 1:1 transform as 0.5 cycles per image pixel, negative along y at the bottom of a standard image", async () => {
    compute.mockResolvedValue(spectrum(1, 1));
    expect(await readoutAtTheBottomRightCorner()).toContain("(0.500, -0.500)");
  });

  it("divides the frequency of a block-averaged transform by its bin factor per axis", async () => {
    compute.mockResolvedValue(spectrum(5, 2));
    expect(await readoutAtTheBottomRightCorner()).toContain("(0.100, -0.250)");
  });

  it("draws the spectrum with the rows of the image, frequency y growing upwards, as the viewer draws the image", async () => {
    compute.mockResolvedValue(spectrum(1, 1));
    const canvas = await shownCanvas();
    expect((canvas.props.style as Record<string, unknown>).transform).toBe("scaleY(-1)");
  });

  it("keeps the 0.9.x spectrum and readout on a ROWORDER = 'TOP-DOWN' file", async () => {
    shownRowOrder = "top-down";
    compute.mockResolvedValue(spectrum(1, 1));
    expect(await readoutAtTheBottomRightCorner()).toContain("(0.500, 0.500)");
    const canvas = findElement<Props>(show(), (el) => el.type === "canvas") as ReactElement<Props>;
    expect((canvas.props.style as Record<string, unknown>).transform).toBeUndefined();
  });
});

describe("FFTPanel size label", () => {
  beforeEach(() => {
    hooks.mount();
    compute.mockReset();
  });

  afterEach(() => hooks.mount());

  async function sizeLabel(): Promise<string> {
    const analyze = findElement<Props>(show(), (el) => el.type === "button") as ReactElement<Props>;
    (analyze.props.onClick as () => void)();
    await vi.waitFor(() => expect(findElement<Props>(show(), (el) => el.type === "canvas")).toBeDefined());
    return textOf(findElement<Props>(show(), (el) => el.type === "span" && String(el.props.title ?? "").startsWith("FFT grid")));
  }

  it("says the transform was computed on a block-averaged image and by which factor per axis", async () => {
    compute.mockResolvedValue(spectrum(5, 2));
    expect(await sizeLabel()).toBe("16×8 (from 20480×4096), block-averaged 5×2 before the transform");
  });

  it("says nothing of binning for a 1:1 transform", async () => {
    compute.mockResolvedValue(spectrum(1, 1));
    expect(await sizeLabel()).toBe("16×8 (from 4096×2048)");
  });
});

describe("FFTPanel after the file is rewritten under the same path", () => {
  beforeEach(() => {
    hooks.mount();
    compute.mockReset();
  });

  afterEach(() => hooks.mount());

  const showKeyed = (measureKey: string) =>
    hooks.render(panel, { filePath: "C:/data/mosaic.fits", measureKey, computeFftSpectrum: compute }) as ReactNode;

  it("drops the spectrum of the earlier version once the measure key moves on, and keeps it while the key stays", async () => {
    compute.mockResolvedValue(spectrum(1, 1));
    const analyze = findElement<Props>(showKeyed("v1"), (el) => el.type === "button") as ReactElement<Props>;
    (analyze.props.onClick as () => void)();
    await vi.waitFor(() => expect(findElement<Props>(showKeyed("v1"), (el) => el.type === "canvas")).toBeDefined());
    expect(findElement<Props>(showKeyed("v1"), (el) => el.type === "canvas")).toBeDefined();
    showKeyed("v2");
    expect(findElement<Props>(showKeyed("v2"), (el) => el.type === "canvas")).toBeUndefined();
  });
});
