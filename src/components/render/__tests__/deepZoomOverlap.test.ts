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

function attachContainer(node: ReactNode): void {
  if (Array.isArray(node)) return node.forEach(attachContainer);
  if (!isValidElement<{ ref?: unknown; children?: ReactNode }>(node)) return;
  const ref = node.props.ref as { current: unknown } | undefined;
  if (ref && typeof ref === "object" && ref.current === null) ref.current = {};
  attachContainer(node.props.children);
}

function tileOverlapGivenToTheViewer(): unknown {
  const options = osdMock.mock.calls.at(-1)?.[0] as { tileSources?: { tileOverlap?: unknown } } | undefined;
  return options?.tileSources?.tileOverlap;
}

async function openWith(result: unknown): Promise<void> {
  generateTilesMock.mockResolvedValue(result);
  hooks.mount();
  await vi.waitFor(() => {
    attachContainer(hooks.render(Inner, PROPS) as ReactNode);
    expect(osdMock).toHaveBeenCalled();
  });
}

describe("Deep Zoom tile overlap", () => {
  afterEach(() => {
    hooks.mount();
    osdMock.mockClear();
  });

  it("tells the tile viewer the one pixel overlap the backend wrote into the tiles, so no seam shows between them", async () => {
    await openWith({ tile_size: 256, tile_overlap: 1, original_width: 300, original_height: 200, levels: [{}, {}], base_dir: "C:/out/tiles/slot0" });
    expect(tileOverlapGivenToTheViewer()).toBe(1);
  });

  it("keeps no overlap for tiles written without one", async () => {
    await openWith({ tile_size: 256, original_width: 300, original_height: 200, levels: [{}, {}], base_dir: "C:/out/tiles/slot0" });
    expect(tileOverlapGivenToTheViewer()).toBe(0);
  });
});
