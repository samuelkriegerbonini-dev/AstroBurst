import { describe, expect, it } from "vitest";
import { rasterFlip, type RowOrder, type ViewerTransform } from "../pixelMapping";
import { regionPointToScreen, type RegionMapping } from "../regionCoords";
import { fitImageToCanvas, fitsPixelToCanvas, imagePointToCanvas } from "../starOverlay";
import { depthCircles } from "../depthOverlay";
import { paintDqMask } from "../dqOverlay";
import { pixelFromRect } from "../../hooks/useMousePixelStore";
import { createContourPainter } from "../../components/viewer/painters/contourPainter";
import { createCatalogPainter } from "../../components/viewer/painters/catalogPainter";
import { apertureScreenGeometry } from "../../components/viewer/painters/aperturePainter";
import { maskAffine } from "../../components/viewer/painters/maskPainter";
import { createCompassPainter } from "../../components/viewer/painters/compassPainter";
import type { OverlayPaintContext } from "../overlayStore";
import type { PlacedCatalogRow } from "../../shared/types/catalog";
import type { Pt } from "../regionGeometry";

interface View {
  transform: ViewerTransform;
  renderW: number;
  renderH: number;
  fitsW: number;
  fitsH: number;
  rowOrder: RowOrder;
}

const SHAPE = { transform: { scale: 2.5, x: 31, y: 23 }, renderW: 64, renderH: 48, fitsW: 128, fitsH: 96 };
const VIEWS: View[] = [
  { ...SHAPE, rowOrder: "bottom-up" },
  { ...SHAPE, rowOrder: "top-down" },
];
const PIXELS: [number, number][] = [
  [0, 0],
  [127, 95],
  [17, 70],
  [100, 3],
];

function scaleYOf(css: string | undefined): number {
  if (css === undefined) return 1;
  const match = /^scaleY\((-?\d+(?:\.\d+)?)\)$/.exec(css);
  if (!match) throw new Error(`unexpected raster transform ${css}`);
  return Number(match[1]);
}

function imageEdgeOnScreen(view: View, ex: number, ey: number): Pt {
  const u = (ex * view.renderW) / view.fitsW;
  const v = (ey * view.renderH) / view.fitsH;
  const centre = view.renderH / 2;
  const shown = centre + scaleYOf(rasterFlip(view.rowOrder)) * (v - centre);
  return { x: view.transform.x + view.transform.scale * u, y: view.transform.y + view.transform.scale * shown };
}

function imagePixelOnScreen(view: View, i: number, j: number): Pt {
  return imageEdgeOnScreen(view, i + 0.5, j + 0.5);
}

function mappingOf(view: View): RegionMapping {
  return { ...view };
}

function expectSamePoint(actual: Pt, expected: Pt): void {
  expect(actual.x).toBeCloseTo(expected.x, 9);
  expect(actual.y).toBeCloseTo(expected.y, 9);
}

function recordingContext() {
  const calls: { name: string; args: number[] }[] = [];
  const ctx: Record<string, unknown> = { strokeStyle: "", lineWidth: 0, fillStyle: "", font: "", textAlign: "", textBaseline: "" };
  for (const name of ["save", "restore", "beginPath", "closePath", "arc", "stroke", "setLineDash", "moveTo", "lineTo", "strokeText", "fillText", "measureText"]) {
    ctx[name] = (...args: unknown[]) => {
      calls.push({ name, args: args.filter((a): a is number => typeof a === "number") });
      return name === "measureText" ? { width: 10 } : undefined;
    };
  }
  return { calls, ctx: ctx as unknown as CanvasRenderingContext2D };
}

function paintContext(view: View, ctx: CanvasRenderingContext2D): OverlayPaintContext {
  return {
    ctx,
    toScreen: (p: Pt) => regionPointToScreen(p, mappingOf(view)),
    width: 4000,
    height: 4000,
    screenPxPerImagePx: (view.transform.scale * view.renderW) / view.fitsW,
  };
}

describe("the image itself", () => {
  it("draws FITS row 0 at the bottom of a standard image and at the top of a ROWORDER = 'TOP-DOWN' file", () => {
    const [up, down] = VIEWS;
    expect(imagePixelOnScreen(up, 0, 0).y).toBeGreaterThan(imagePixelOnScreen(up, 0, 95).y);
    expect(imagePixelOnScreen(down, 0, 0).y).toBeLessThan(imagePixelOnScreen(down, 0, 95).y);
    expect(imagePixelOnScreen(up, 0, 0).x).toBe(imagePixelOnScreen(down, 0, 0).x);
  });
});

describe("every overlay draws a known image pixel under the same screen point as the image", () => {
  it("regions", () => {
    for (const view of VIEWS) for (const [i, j] of PIXELS) expectSamePoint(regionPointToScreen({ x: i, y: j }, mappingOf(view)), imagePixelOnScreen(view, i, j));
  });

  it("contours", () => {
    for (const view of VIEWS) {
      const { calls, ctx } = recordingContext();
      const polyline = PIXELS.map(([i, j]) => [i, j] as [number, number]);
      const painter = createContourPainter({
        levels: [{ value: 1, polylines: [polyline], closed: [false], n_points: polyline.length }],
        hidden: new Set(),
        highlightIndex: null,
        colourMode: "single",
        lineWidth: 1,
      });
      painter(paintContext(view, ctx));
      const drawn = calls.filter((c) => c.name === "moveTo" || c.name === "lineTo").map((c) => ({ x: c.args[0], y: c.args[1] }));
      expect(drawn).toHaveLength(PIXELS.length);
      drawn.forEach((p, k) => expectSamePoint(p, imagePixelOnScreen(view, PIXELS[k][0], PIXELS[k][1])));
    }
  });

  it("catalogue markers", () => {
    for (const view of VIEWS) {
      const { calls, ctx } = recordingContext();
      const rows = PIXELS.map(([i, j], k) => ({ id: `gaia-${k}`, x: i, y: j, g: 12, on_image: true }) as unknown as PlacedCatalogRow);
      createCatalogPainter({ rows, matchedIds: new Set(), labels: false, highlightId: null })(paintContext(view, ctx));
      const centres = calls.filter((c) => c.name === "arc").map((c) => ({ x: c.args[0], y: c.args[1] }));
      expect(centres).toHaveLength(PIXELS.length);
      centres.forEach((p, k) => expectSamePoint(p, imagePixelOnScreen(view, PIXELS[k][0], PIXELS[k][1])));
    }
  });

  it("apertures", () => {
    for (const view of VIEWS) {
      const { toScreen, screenPxPerImagePx } = paintContext(view, recordingContext().ctx);
      for (const [i, j] of PIXELS) {
        const g = apertureScreenGeometry({ x: i, y: j, rAp: 4, skyIn: 6, skyOut: 9, label: "" }, toScreen, screenPxPerImagePx);
        expectSamePoint({ x: g.cx, y: g.cy }, imagePixelOnScreen(view, i, j));
      }
    }
  });

  it("depth apertures", () => {
    for (const view of VIEWS) {
      const { toScreen, screenPxPerImagePx } = paintContext(view, recordingContext().ctx);
      const apertures = PIXELS.map(([i, j]) => ({ x: i, y: j, sum: 0, formal_err: null, usable: true }));
      const circles = depthCircles(apertures, 3, toScreen, screenPxPerImagePx, 4000, 4000);
      expect(circles).toHaveLength(PIXELS.length);
      circles.forEach((c, k) => expectSamePoint({ x: c.cx, y: c.cy }, imagePixelOnScreen(view, PIXELS[k][0], PIXELS[k][1])));
    }
  });

  it("masks, including a mask grid downsampled by two", () => {
    for (const view of VIEWS) {
      const { toScreen } = paintContext(view, recordingContext().ctx);
      for (const grid of [{ width: 128, height: 96 }, { width: 64, height: 48 }]) {
        const [a, b, c, d, e, f] = maskAffine(toScreen, [view.fitsW, view.fitsH], grid);
        const step = view.fitsW / grid.width;
        for (const [i, j] of PIXELS) {
          const col = Math.floor(i / step);
          const row = Math.floor(j / step);
          const X = col + 0.5;
          const Y = row + 0.5;
          expectSamePoint({ x: a * X + c * Y + e, y: b * X + d * Y + f }, imageEdgeOnScreen(view, (col + 0.5) * step, (row + 0.5) * step));
        }
      }
    }
  });

  it("DQ overlay: a flagged cell is painted at its stored index, the raster the viewer flips like the image", () => {
    const width = 4;
    const height = 3;
    const cells = new Uint8Array(width * height);
    cells[2 * width + 1] = 1;
    const out = new Uint8ClampedArray(width * height * 4);
    paintDqMask(cells, width, height, [255, 0, 0], 1, out);
    const painted = Array.from({ length: width * height }, (_, k) => out[k * 4 + 3] > 0);
    expect(painted.indexOf(true)).toBe(2 * width + 1);
    expect(painted.lastIndexOf(true)).toBe(2 * width + 1);
  });

  it("star canvas of the plate solve (stars at 0-based centroids, annotations at 1-based FITS pixels)", () => {
    for (const view of VIEWS) {
      const canvasW = view.renderW * 2;
      const canvasH = view.renderH * 2;
      const fit = fitImageToCanvas(canvasW, canvasH, view.fitsW, view.fitsH, view.rowOrder);
      const onLayer = (p: Pt): Pt => ({
        x: view.transform.x + view.transform.scale * ((p.x * view.renderW) / canvasW),
        y: view.transform.y + view.transform.scale * ((p.y * view.renderH) / canvasH),
      });
      for (const [i, j] of PIXELS) {
        expectSamePoint(onLayer(imagePointToCanvas(i, j, fit)), imagePixelOnScreen(view, i, j));
        expectSamePoint(onLayer(fitsPixelToCanvas(i + 1, j + 1, fit)), imagePixelOnScreen(view, i, j));
      }
    }
  });

  it("the pixel readout of the RGB composite view reads back the pixel the image draws there", () => {
    for (const view of VIEWS) {
      const box = { left: view.transform.x, top: view.transform.y, width: view.renderW * view.transform.scale, height: view.renderH * view.transform.scale };
      for (const [i, j] of PIXELS) {
        const p = imagePixelOnScreen(view, i, j);
        expect(pixelFromRect(p.x, p.y, box, [view.fitsW, view.fitsH], view.rowOrder)).toEqual({ x: i, y: j });
      }
    }
  });
});

describe("compass on a north up, east left JWST i2d (north toward +y, east toward -x in pixels)", () => {
  function arrowTips(view: View) {
    const { calls, ctx } = recordingContext();
    createCompassPainter({ northVec: [0, 1], eastVec: [-1, 0], pixelScaleArcsec: 0.031, imageCentre: { x: 63.5, y: 47.5 } })(paintContext(view, ctx));
    const lines = calls.filter((c) => c.name === "moveTo" || c.name === "lineTo").map((c) => ({ x: c.args[0], y: c.args[1] }));
    return { origin: lines[0], north: lines[1], east: lines[7] };
  }

  it("points North up and East left, as in DS9", () => {
    const { origin, north, east } = arrowTips(VIEWS[0]);
    expect(north.y).toBeLessThan(origin.y);
    expect(north.x).toBeCloseTo(origin.x, 9);
    expect(east.x).toBeLessThan(origin.x);
    expect(east.y).toBeCloseTo(origin.y, 9);
  });

  it("keeps the 0.9.x arrows on a ROWORDER = 'TOP-DOWN' file, where +y is drawn downwards", () => {
    const { origin, north } = arrowTips(VIEWS[1]);
    expect(north.y).toBeGreaterThan(origin.y);
  });
});
