import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { hooks } from "../../../test/hookRuntime";
import { COLORBAR_HEIGHT_PX } from "../../../utils/colorbar";
import { LUT_WITH_NODATA_BYTES, STRETCH_KIND, type DisplayTransfer } from "../../../utils/displayTransfer";

vi.mock("react", async (importOriginal) => {
  const { reactWithFakeHooks } = await import("../../../test/hookRuntime");
  return reactWithFakeHooks(await importOriginal());
});

import Colorbar from "../Colorbar";

interface ColorbarProps {
  transfer: DisplayTransfer;
  lut: Uint8Array;
  unit: string | null;
  pending: boolean;
  centre: number | null;
}

interface PointerEventStub {
  clientX: number;
  currentTarget: { getBoundingClientRect: () => { left: number; width: number } };
}

interface StripProps {
  className?: string;
  style?: Record<string, unknown>;
  children?: ReactNode;
  onMouseMove?: (event: PointerEventStub) => void;
  onMouseLeave?: () => void;
  [data: `data-${string}`]: unknown;
}

const LINEAR: DisplayTransfer = {
  vmin: 0,
  vmax: 1000,
  shadow: 0,
  midtone: 0.5,
  highlight: 1,
  stretchKind: STRETCH_KIND.linear,
  asinhA: 0.1,
  power: 1,
  invert: false,
};

const LUT = new Uint8Array(LUT_WITH_NODATA_BYTES);

const ColorbarView = (Colorbar as unknown as { type: (props: ColorbarProps) => ReactNode }).type;

function draw(unit: string | null): ReactNode {
  return hooks.render(ColorbarView, { transfer: LINEAR, lut: LUT, unit, pending: false, centre: null }) as ReactNode;
}

function findData(node: ReactNode, attribute: `data-${string}`): StripProps | null {
  if (Array.isArray(node)) {
    for (const child of node) {
      const found = findData(child, attribute);
      if (found) return found;
    }
    return null;
  }
  if (!isValidElement<StripProps>(node)) return null;
  if (node.props[attribute] !== undefined) return node.props;
  return findData(node.props.children, attribute);
}

function hover(unit: string | null, clientX: number): void {
  const strip = findData(draw(unit), "data-colorbar-strip");
  strip?.onMouseMove?.({ clientX, currentTarget: { getBoundingClientRect: () => ({ left: 10, width: 200 }) } });
}

beforeEach(() => {
  hooks.mount();
});

afterEach(() => {
  hooks.mount();
});

describe("Colorbar hover marker", () => {
  it("draws a 1px marker over the strip at the hovered fraction, ignoring the pointer", () => {
    hover("MJy/sr", 60);
    const marker = findData(draw("MJy/sr"), "data-colorbar-marker");
    expect(marker).not.toBeNull();
    expect(marker?.style).toEqual({ left: "25%", height: COLORBAR_HEIGHT_PX });
    for (const utility of ["absolute", "top-0", "w-px", "pointer-events-none"]) {
      expect(marker?.className?.split(" ")).toContain(utility);
    }
  });

  it("draws no marker until the pointer is on the strip and removes it when the pointer leaves", () => {
    expect(findData(draw("MJy/sr"), "data-colorbar-marker")).toBeNull();
    hover("MJy/sr", 210);
    expect(findData(draw("MJy/sr"), "data-colorbar-marker")?.style?.left).toBe("100%");
    findData(draw("MJy/sr"), "data-colorbar-strip")?.onMouseLeave?.();
    expect(findData(draw("MJy/sr"), "data-colorbar-marker")).toBeNull();
  });
});

describe("Colorbar readback", () => {
  it("reads back the value and the unit together while hovering", () => {
    hover("MJy/sr", 60);
    const html = renderToStaticMarkup(draw("MJy/sr") as ReactElement);
    expect(html).toMatch(/data-colorbar-readback="[^"]*"[^>]*>250\.0 MJy\/sr<\/span>/);
    expect(html).not.toContain("data-colorbar-unit");
  });

  it("shows the unit alone at rest and the bare value for data without a unit", () => {
    expect(renderToStaticMarkup(draw("MJy/sr") as ReactElement)).toMatch(/data-colorbar-unit="[^"]*"[^>]*>MJy\/sr<\/span>/);
    hooks.mount();
    hover(null, 60);
    const html = renderToStaticMarkup(draw(null) as ReactElement);
    expect(html).toMatch(/data-colorbar-readback="[^"]*"[^>]*>250\.0<\/span>/);
    expect(html).not.toContain("null");
  });
});

interface CanvasStub {
  width: number;
  height: number;
  getContext: () => unknown;
}

interface ImageDataStub {
  width: number;
  height: number;
  data: Uint8ClampedArray;
}

function stripAtPixelRatio(dpr: number, cssWidth: number): { canvas: CanvasStub; drawn: ImageDataStub[] } {
  return stripOn({ devicePixelRatio: dpr }, cssWidth);
}

function stripOn(screen: object, cssWidth: number): { canvas: CanvasStub; drawn: ImageDataStub[] } {
  vi.stubGlobal("window", screen);
  const drawn: ImageDataStub[] = [];
  const ctx = {
    setTransform: () => {},
    createImageData: (width: number, height: number): ImageDataStub => ({ width, height, data: new Uint8ClampedArray(width * height * 4) }),
    putImageData: (image: ImageDataStub) => drawn.push(image),
  };
  const canvas: CanvasStub = { width: 0, height: 0, getContext: () => ctx };
  const strip = findData(draw(null), "data-colorbar-strip") as (StripProps & { ref?: { current: unknown } }) | null;
  if (!strip?.ref) throw new Error("colorbar strip has no ref");
  strip.ref.current = canvas;
  const widthCell = hooks.run.cells.find((cell) => cell.set !== undefined && cell.value === 0);
  if (!widthCell?.set) throw new Error("colorbar width state not found");
  widthCell.set(cssWidth);
  draw(null);
  return { canvas, drawn };
}

describe("Colorbar strip resolution", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("fills one canvas pixel per device pixel at 150 percent scaling, so the strip is not resampled", () => {
    const { canvas, drawn } = stripAtPixelRatio(1.5, 200);
    expect(canvas.width).toBe(300);
    expect(canvas.height).toBe(Math.round(COLORBAR_HEIGHT_PX * 1.5));
    expect(drawn.at(-1)?.width).toBe(300);
    expect(drawn.at(-1)?.height).toBe(Math.round(COLORBAR_HEIGHT_PX * 1.5));
  });

  it("keeps one canvas pixel per CSS pixel at 100 percent", () => {
    const { canvas, drawn } = stripAtPixelRatio(1, 200);
    expect(canvas.width).toBe(200);
    expect(canvas.height).toBe(COLORBAR_HEIGHT_PX);
    expect(drawn.at(-1)?.width).toBe(200);
  });
});

interface ResolutionQuery {
  media: string;
  listeners: Set<() => void>;
}

function monitorScreen(dpr: number) {
  const queries: ResolutionQuery[] = [];
  const screen = {
    devicePixelRatio: dpr,
    matchMedia: (media: string) => {
      const query: ResolutionQuery = { media, listeners: new Set() };
      queries.push(query);
      return {
        media,
        matches: true,
        addEventListener: (_type: string, listener: () => void) => query.listeners.add(listener),
        removeEventListener: (_type: string, listener: () => void) => query.listeners.delete(listener),
      };
    },
  };
  return { screen, queries };
}

describe("Colorbar after the window moves to another monitor", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("redraws the strip at the new device pixel ratio when only the ratio changes", () => {
    const { screen, queries } = monitorScreen(1);
    const { canvas, drawn } = stripOn(screen, 200);
    expect(canvas.width).toBe(200);
    const armed = queries.filter((query) => query.listeners.size > 0);
    expect(armed.map((query) => query.media)).toEqual(["(resolution: 1dppx)"]);
    screen.devicePixelRatio = 2;
    for (const listener of [...armed[0].listeners]) listener();
    draw(null);
    expect(canvas.width).toBe(400);
    expect(canvas.height).toBe(COLORBAR_HEIGHT_PX * 2);
    expect(drawn.at(-1)?.width).toBe(400);
  });

  it("listens again at the new ratio and drops the listener of the old one", () => {
    const { screen, queries } = monitorScreen(1);
    stripOn(screen, 200);
    const first = queries.find((query) => query.listeners.size > 0);
    screen.devicePixelRatio = 1.5;
    for (const listener of [...(first?.listeners ?? [])]) listener();
    draw(null);
    expect(first?.listeners.size).toBe(0);
    expect(queries.filter((query) => query.listeners.size > 0).map((query) => query.media)).toEqual(["(resolution: 1.5dppx)"]);
  });
});
