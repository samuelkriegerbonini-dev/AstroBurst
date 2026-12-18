import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("react", async (importOriginal) => (await import("../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));

import { useRasterFlip, type RasterFlip } from "../useRasterFlip";
import { hooks } from "../../test/hookRuntime";

const flipOf = (flip: string | undefined, src: string | undefined) =>
  hooks.render((p: { flip: string | undefined; src: string | undefined }) => useRasterFlip(p.flip, p.src), { flip, src }) as RasterFlip;

describe("useRasterFlip", () => {
  beforeEach(() => hooks.mount());

  it("mirrors a bottom-up preview", () => {
    expect(flipOf("scaleY(-1)", "asset://map.png").transform).toBe("scaleY(-1)");
  });

  it("draws a failed image upright, so its alt text and broken image icon read the right way up", () => {
    flipOf("scaleY(-1)", "asset://missing.png").onError();
    expect(flipOf("scaleY(-1)", "asset://missing.png").transform).toBeUndefined();
  });

  it("mirrors the next image again once the source changes", () => {
    flipOf("scaleY(-1)", "asset://missing.png").onError();
    expect(flipOf("scaleY(-1)", "asset://retry.png").transform).toBe("scaleY(-1)");
  });

  it("reports the failure of the current image only, so a view can say it in words", () => {
    expect(flipOf("scaleY(-1)", "asset://missing.png").failed).toBe(false);
    flipOf("scaleY(-1)", "asset://missing.png").onError();
    expect(flipOf("scaleY(-1)", "asset://missing.png").failed).toBe(true);
    expect(flipOf("scaleY(-1)", "asset://retry.png").failed).toBe(false);
  });

  it("leaves a top-down preview alone", () => {
    expect(flipOf(undefined, "asset://map.png").transform).toBeUndefined();
  });
});

const flippedImageFiles = [
  "../../components/stacking/CosmeticPanel.tsx",
  "../../components/ui/CompareView.tsx",
  "../../components/compose/SmartChannelMapper.tsx",
  "../../components/processing/GeometryPanel.tsx",
  "../../components/processing/BackgroundPanel.tsx",
  "../../components/ui/ZoomPanView.tsx",
];

describe("images mirrored by rasterFlip", () => {
  it.each(flippedImageFiles)("%s drops the mirror of an image that failed to load", (rel) => {
    const source = readFileSync(fileURLToPath(new URL(rel, import.meta.url)), "utf8");
    const flipped = [...source.matchAll(/<img\b[\s\S]*?\/>/g)].map(([tag]) => tag).filter((tag) => /transform\s*:/.test(tag));
    expect(flipped.length).toBeGreaterThan(0);
    for (const tag of flipped) {
      expect(tag, tag).toMatch(/transform\s*:\s*\w+\.transform\b/);
      expect(tag, tag).toMatch(/onError=\{/);
    }
  });
});
