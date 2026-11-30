import { describe, it, expect } from "vitest";
import {
  screenToImagePixel,
  screenToImageCoord,
  imageCoordToScreen,
  edgeToCentre,
  centreToEdge,
  screenPxPerImagePx,
  rowOrderOf,
  rowFromTop,
  pixelRowFromTop,
  rasterFlip,
  DEFAULT_ROW_ORDER,
  type RowOrder,
  type ViewerTransform,
} from "../pixelMapping";

const rect = { left: 0, top: 0 } as DOMRect;
const identity: ViewerTransform = { scale: 1, x: 0, y: 0 };
const BOTH: RowOrder[] = ["bottom-up", "top-down"];

describe("screenToImagePixel on a standard FITS image (row 0 at the bottom, as in DS9)", () => {
  it("maps a client point inside a 100x100 render to floored pixel coords counted from the bottom", () => {
    expect(screenToImagePixel(10, 20, rect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 10, y: 79 });
    expect(screenToImagePixel(10.9, 20.4, rect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 10, y: 79 });
  });

  it("maps the bottom screen row to FITS row 0 and the top screen row to the last row", () => {
    expect(screenToImagePixel(50, 99.5, rect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 50, y: 0 });
    expect(screenToImagePixel(50, 0.5, rect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 50, y: 99 });
  });

  it("returns null outside [0, renderW) x [0, renderH)", () => {
    expect(screenToImagePixel(-1, 20, rect, identity, 100, 100, 100, 100, "bottom-up")).toBeNull();
    expect(screenToImagePixel(10, -0.5, rect, identity, 100, 100, 100, 100, "bottom-up")).toBeNull();
    expect(screenToImagePixel(100, 20, rect, identity, 100, 100, 100, 100, "bottom-up")).toBeNull();
    expect(screenToImagePixel(10, 100, rect, identity, 100, 100, 100, 100, "bottom-up")).toBeNull();
    expect(screenToImagePixel(99.99, 99.99, rect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 99, y: 0 });
  });

  it("inverts scale and translation of the viewer transform", () => {
    const transform: ViewerTransform = { scale: 2, x: 10, y: 20 };
    expect(screenToImagePixel(30, 60, rect, transform, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 10, y: 79 });
    expect(screenToImagePixel(9, 60, rect, transform, 100, 100, 100, 100, "bottom-up")).toBeNull();
  });

  it("subtracts the container rect origin", () => {
    const offsetRect = { left: 5, top: 7 } as DOMRect;
    expect(screenToImagePixel(15, 27, offsetRect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 10, y: 79 });
  });

  it("scales render coords to FITS coords by the render->fits ratio with floor", () => {
    expect(screenToImagePixel(10, 20, rect, identity, 100, 100, 400, 400, "bottom-up")).toEqual({ x: 40, y: 319 });
    expect(screenToImagePixel(10.3, 20.7, rect, identity, 100, 100, 400, 400, "bottom-up")).toEqual({ x: 41, y: 317 });
    expect(screenToImagePixel(99.9, 99.9, rect, identity, 100, 100, 400, 400, "bottom-up")).toEqual({ x: 399, y: 0 });
  });
});

describe("screenToImagePixel on a ROWORDER = 'TOP-DOWN' file keeps the mapping of 0.9.x", () => {
  it("counts rows from the top of the screen, as before", () => {
    expect(screenToImagePixel(10, 20, rect, identity, 100, 100, 100, 100, "top-down")).toEqual({ x: 10, y: 20 });
    expect(screenToImagePixel(10.9, 20.4, rect, identity, 100, 100, 100, 100, "top-down")).toEqual({ x: 10, y: 20 });
    expect(screenToImagePixel(99.99, 99.99, rect, identity, 100, 100, 100, 100, "top-down")).toEqual({ x: 99, y: 99 });
    expect(screenToImagePixel(30, 60, rect, { scale: 2, x: 10, y: 20 }, 100, 100, 100, 100, "top-down")).toEqual({ x: 10, y: 20 });
    expect(screenToImagePixel(10.3, 20.7, rect, identity, 100, 100, 400, 400, "top-down")).toEqual({ x: 41, y: 82 });
  });
});

describe("screenToImageCoord / imageCoordToScreen", () => {
  it("returns continuous edge-based coordinates counted from the bottom and null outside the render area", () => {
    expect(screenToImageCoord(10.4, 20.25, rect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 10.4, y: 79.75 });
    expect(screenToImageCoord(10.4, 20.25, rect, identity, 100, 100, 100, 100, "top-down")).toEqual({ x: 10.4, y: 20.25 });
    expect(screenToImageCoord(-0.01, 20, rect, identity, 100, 100, 100, 100, "bottom-up")).toBeNull();
    expect(screenToImageCoord(100, 20, rect, identity, 100, 100, 100, 100, "bottom-up")).toBeNull();
    expect(screenToImageCoord(10, 100, rect, identity, 100, 100, 100, 100, "bottom-up")).toBeNull();
  });

  it("draws the bottom edge of FITS row 0 on the bottom edge of the rendered image", () => {
    const t: ViewerTransform = { scale: 2, x: 10, y: 20 };
    expect(imageCoordToScreen(0, 0, t, 100, 50, 400, 200, "bottom-up")).toEqual({ x: 10, y: 120 });
    expect(imageCoordToScreen(0, 200, t, 100, 50, 400, 200, "bottom-up")).toEqual({ x: 10, y: 20 });
    expect(imageCoordToScreen(0, 0, t, 100, 50, 400, 200, "top-down")).toEqual({ x: 10, y: 20 });
  });

  it("round-trips through imageCoordToScreen for identity, scaled+offset and render/fits ratio, in both row orders", () => {
    const cases: { t: ViewerTransform; renderW: number; fitsW: number }[] = [
      { t: identity, renderW: 100, fitsW: 100 },
      { t: { scale: 2, x: 10, y: 20 }, renderW: 100, fitsW: 100 },
      { t: identity, renderW: 100, fitsW: 400 },
      { t: { scale: 0.25, x: -3.5, y: 7.25 }, renderW: 100, fitsW: 400 },
    ];
    for (const rowOrder of BOTH) {
      for (const { t, renderW, fitsW } of cases) {
        const p = { x: 10.3 + t.x, y: 17.7 + t.y };
        const img = screenToImageCoord(p.x, p.y, rect, t, renderW, renderW, fitsW, fitsW, rowOrder);
        expect(img).not.toBeNull();
        const back = imageCoordToScreen(img!.x, img!.y, t, renderW, renderW, fitsW, fitsW, rowOrder);
        expect(Math.abs(back.x - p.x)).toBeLessThan(1e-9);
        expect(Math.abs(back.y - p.y)).toBeLessThan(1e-9);
      }
    }
  });

  it("subtracts the container rect origin", () => {
    const offsetRect = { left: 5, top: 7 } as DOMRect;
    expect(screenToImageCoord(15.5, 27.5, offsetRect, identity, 100, 100, 100, 100, "bottom-up")).toEqual({ x: 10.5, y: 79.5 });
  });
});

describe("edgeToCentre / centreToEdge", () => {
  it("shifts by half a pixel and inverts", () => {
    expect(edgeToCentre(10.5)).toBe(10);
    expect(centreToEdge(edgeToCentre(10.5))).toBe(10.5);
    expect(centreToEdge(10)).toBe(10.5);
  });

  it("agrees with screenToImagePixel at the screen centre of pixel (10,10), in both row orders", () => {
    const t: ViewerTransform = { scale: 4, x: 12, y: -6 };
    for (const rowOrder of BOTH) {
      const centre = imageCoordToScreen(centreToEdge(10), centreToEdge(10), t, 100, 100, 100, 100, rowOrder);
      const probe = screenToImagePixel(centre.x, centre.y, rect, t, 100, 100, 100, 100, rowOrder);
      expect(probe).toEqual({ x: 10, y: 10 });
      const cont = screenToImageCoord(centre.x, centre.y, rect, t, 100, 100, 100, 100, rowOrder)!;
      expect(edgeToCentre(cont.x)).toBeCloseTo(10, 9);
      expect(edgeToCentre(cont.y)).toBeCloseTo(10, 9);
    }
    expect(imageCoordToScreen(centreToEdge(10), centreToEdge(10), t, 100, 100, 100, 100, "bottom-up").y).toBe(352);
  });

  it("round-trips every pixel of a small image screen -> pixel -> screen in both row orders", () => {
    const t: ViewerTransform = { scale: 3, x: -7, y: 5 };
    for (const rowOrder of BOTH) {
      for (let y = 0; y < 6; y++) {
        for (let x = 0; x < 4; x++) {
          const s = imageCoordToScreen(centreToEdge(x), centreToEdge(y), t, 8, 12, 4, 6, rowOrder);
          expect(screenToImagePixel(s.x, s.y, rect, t, 8, 12, 4, 6, rowOrder)).toEqual({ x, y });
        }
      }
    }
  });
});

describe("row order of an image", () => {
  it("is bottom-up for a standard FITS header, a missing header and BOTTOM-UP", () => {
    expect(DEFAULT_ROW_ORDER).toBe("bottom-up");
    expect(rowOrderOf(null)).toBe("bottom-up");
    expect(rowOrderOf(undefined)).toBe("bottom-up");
    expect(rowOrderOf({ NAXIS: "2", TELESCOP: "JWST" })).toBe("bottom-up");
    expect(rowOrderOf({ ROWORDER: "BOTTOM-UP" })).toBe("bottom-up");
    expect(rowOrderOf({ ROWORDER: "LEFT-RIGHT" })).toBe("bottom-up");
    expect(rowOrderOf({ ROWORDER: 3 })).toBe("bottom-up");
  });

  it("is top-down for ROWORDER = 'TOP-DOWN', quoted or not, in any case, with padding", () => {
    expect(rowOrderOf({ ROWORDER: "TOP-DOWN" })).toBe("top-down");
    expect(rowOrderOf({ ROWORDER: "'TOP-DOWN'" })).toBe("top-down");
    expect(rowOrderOf({ ROWORDER: "'TOP-DOWN  '" })).toBe("top-down");
    expect(rowOrderOf({ ROWORDER: " top-down " })).toBe("top-down");
  });

  it("flips rows for a bottom-up image and leaves a top-down image as stored", () => {
    expect(rowFromTop(0, 100, "bottom-up")).toBe(100);
    expect(rowFromTop(100, 100, "bottom-up")).toBe(0);
    expect(rowFromTop(37.25, 100, "top-down")).toBe(37.25);
    expect(pixelRowFromTop(0, 100, "bottom-up")).toBe(99);
    expect(pixelRowFromTop(99, 100, "bottom-up")).toBe(0);
    expect(pixelRowFromTop(12, 100, "top-down")).toBe(12);
    for (const rowOrder of BOTH) {
      expect(rowFromTop(rowFromTop(12.5, 40, rowOrder), 40, rowOrder)).toBe(12.5);
      expect(pixelRowFromTop(pixelRowFromTop(7, 40, rowOrder), 40, rowOrder)).toBe(7);
    }
  });

  it("mirrors the stored raster vertically only for a bottom-up image", () => {
    expect(rasterFlip("bottom-up")).toBe("scaleY(-1)");
    expect(rasterFlip("top-down")).toBeUndefined();
  });
});

describe("screenPxPerImagePx", () => {
  it("multiplies the scale by the render/fits ratio", () => {
    expect(screenPxPerImagePx({ scale: 2, x: 0, y: 0 }, 100, 400)).toBe(0.5);
    expect(screenPxPerImagePx(identity, 100, 100)).toBe(1);
  });
});
