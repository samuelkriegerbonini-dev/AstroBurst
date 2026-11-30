import { afterEach, describe, expect, it, vi } from "vitest";
import { isValidElement, type ReactNode } from "react";

const osdMock = vi.hoisted(() => vi.fn((_options: Record<string, unknown>) => ({ addHandler: vi.fn(), destroy: vi.fn() })));
const generateTilesMock = vi.hoisted(() => vi.fn());

vi.mock("react", async (importOriginal) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));
vi.mock("openseadragon", () => ({ default: osdMock }));
vi.mock("../../../services/tiles", () => ({ generateTiles: generateTilesMock, generateTilesRgb: vi.fn() }));
vi.mock("../../../infrastructure/tauri", () => ({
  getOutputDirTiles: async () => "C:/out/tiles",
  getPreviewUrl: async (dir: string) => `http://asset.localhost/${encodeURIComponent(dir)}`,
}));

import { hooks } from "../../../test/hookRuntime";
import DeepZoomViewer from "../DeepZoomviewer";

type Props = Parameters<typeof DeepZoomViewer>[0];
const Inner = (DeepZoomViewer as unknown as { type: (props: Props) => ReactNode }).type;
const PROPS: Props = { filePath: "C:/data/f444w_i2d.fits", composite: false, imageWidth: 300, imageHeight: 200, tileSize: 256 };
const PYRAMID = { tile_size: 256, tile_overlap: 1, original_width: 300, original_height: 200, levels: [{}, {}], base_dir: "C:/out/tiles/slot0" };

function attachContainer(node: ReactNode): void {
  if (Array.isArray(node)) return node.forEach(attachContainer);
  if (!isValidElement<{ ref?: unknown; children?: ReactNode }>(node)) return;
  const ref = node.props.ref as { current: unknown } | undefined;
  if (ref && typeof ref === "object" && ref.current === null) ref.current = {};
  attachContainer(node.props.children);
}

function motionGivenToTheViewer(): { animationTime: unknown; blendTime: unknown; springStiffness: unknown } {
  const options = osdMock.mock.calls.at(-1)?.[0] ?? {};
  return { animationTime: options.animationTime, blendTime: options.blendTime, springStiffness: options.springStiffness };
}

async function openWithReducedMotion(reduce: boolean): Promise<void> {
  vi.stubGlobal("window", {
    matchMedia: (query: string) => ({ matches: reduce && query === "(prefers-reduced-motion: reduce)" }),
  });
  generateTilesMock.mockResolvedValue(PYRAMID);
  hooks.mount();
  await vi.waitFor(() => {
    attachContainer(hooks.render(Inner, PROPS) as ReactNode);
    expect(osdMock).toHaveBeenCalled();
  });
}

describe("Deep Zoom motion", () => {
  afterEach(() => {
    hooks.mount();
    osdMock.mockClear();
    vi.unstubAllGlobals();
  });

  it("jumps straight to the new view, with no zoom animation or tile blend, when the system asks for reduced motion", async () => {
    await openWithReducedMotion(true);
    const motion = motionGivenToTheViewer();
    expect(motion.animationTime).toBe(0);
    expect(motion.blendTime).toBe(0);
    expect(motion.springStiffness as number).toBeGreaterThan(12);
  });

  it("keeps the short zoom animation and tile blend otherwise", async () => {
    await openWithReducedMotion(false);
    expect(motionGivenToTheViewer()).toEqual({ animationTime: 0.3, blendTime: 0.15, springStiffness: 12 });
  });
});
