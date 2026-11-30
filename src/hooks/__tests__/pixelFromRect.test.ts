import { describe, it, expect } from "vitest";
import { pixelFromRect } from "../useMousePixelStore";

const DIMS: [number, number] = [4000, 3000];

describe("pixelFromRect", () => {
  it("maps a point inside the element to a FITS pixel of the given dimensions, row 0 at the bottom of a standard image", () => {
    const rect = { left: 100, top: 50, width: 400, height: 300 };
    expect(pixelFromRect(300, 200, rect, DIMS, "bottom-up")).toEqual({ x: 2000, y: 1499 });
    expect(pixelFromRect(100, 50, rect, DIMS, "bottom-up")).toEqual({ x: 0, y: 2999 });
    expect(pixelFromRect(100, 349.99, rect, DIMS, "bottom-up")).toEqual({ x: 0, y: 0 });
  });

  it("keeps the 0.9.x mapping, row 0 at the top, on a ROWORDER = 'TOP-DOWN' file", () => {
    const rect = { left: 100, top: 50, width: 400, height: 300 };
    expect(pixelFromRect(300, 200, rect, DIMS, "top-down")).toEqual({ x: 2000, y: 1500 });
    expect(pixelFromRect(100, 50, rect, DIMS, "top-down")).toEqual({ x: 0, y: 0 });
  });

  it("returns null outside the element", () => {
    const rect = { left: 100, top: 50, width: 400, height: 300 };
    expect(pixelFromRect(99, 60, rect, DIMS, "bottom-up")).toBeNull();
    expect(pixelFromRect(500, 60, rect, DIMS, "bottom-up")).toBeNull();
    expect(pixelFromRect(200, 350, rect, DIMS, "bottom-up")).toBeNull();
  });

  it("returns null for a hidden element with an empty rect instead of a non-finite coordinate", () => {
    const hidden = { left: 0, top: 0, width: 0, height: 0 };
    expect(pixelFromRect(10, 10, hidden, DIMS, "bottom-up")).toBeNull();
    expect(pixelFromRect(0, 0, hidden, DIMS, "bottom-up")).toBeNull();
  });

  it("returns null without dimensions", () => {
    expect(pixelFromRect(10, 10, { left: 0, top: 0, width: 100, height: 100 }, null, "bottom-up")).toBeNull();
  });
});
