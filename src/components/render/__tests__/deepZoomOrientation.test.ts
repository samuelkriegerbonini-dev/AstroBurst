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
const BASE: Props = { filePath: "C:/data/jw02739_f444w_i2d.fits", composite: false, imageWidth: 300, imageHeight: 200, tileSize: 256 };
const PYRAMID = { tile_size: 256, tile_overlap: 1, original_width: 300, original_height: 200, levels: [{}, {}], base_dir: "C:/out/tiles/slot0" };

function attachContainer(node: ReactNode): void {
  if (Array.isArray(node)) return node.forEach(attachContainer);
  if (!isValidElement<{ ref?: unknown; children?: ReactNode }>(node)) return;
  const ref = node.props.ref as { current: unknown } | undefined;
  if (ref && typeof ref === "object" && ref.current === null) ref.current = {};
  attachContainer(node.props.children);
}

async function optionsFor(props: Props): Promise<{ degrees?: unknown; flipped?: unknown; tileSources?: { tileOverlap?: unknown } }> {
  generateTilesMock.mockResolvedValue(PYRAMID);
  hooks.mount();
  await vi.waitFor(() => {
    attachContainer(hooks.render(Inner, props) as ReactNode);
    expect(osdMock).toHaveBeenCalled();
  });
  return osdMock.mock.calls.at(-1)?.[0] as { degrees?: unknown; flipped?: unknown; tileSources?: { tileOverlap?: unknown } };
}

function shownByTheViewer(degrees: number, flipped: boolean, x: number, y: number, width: number, height: number): { x: number; y: number } {
  const cx = width / 2;
  const cy = height / 2;
  const angle = (degrees * Math.PI) / 180;
  const rx = cx + (x - cx) * Math.cos(angle) - (y - cy) * Math.sin(angle);
  const ry = cy + (x - cx) * Math.sin(angle) + (y - cy) * Math.cos(angle);
  return { x: flipped ? width - rx : rx, y: ry };
}

describe("Deep Zoom orientation", () => {
  afterEach(() => {
    hooks.mount();
    osdMock.mockClear();
  });

  it("turns the stored tile pyramid of a standard FITS image so that row 0 is at the bottom and column 0 stays on the left", async () => {
    const options = await optionsFor({ ...BASE, rowOrder: "bottom-up" });
    expect({ degrees: options.degrees, flipped: options.flipped }).toEqual({ degrees: 180, flipped: true });
    const corner = shownByTheViewer(Number(options.degrees), options.flipped === true, 0.5, 0.5, 300, 200);
    expect(corner.x).toBeCloseTo(0.5, 9);
    expect(corner.y).toBeCloseTo(199.5, 9);
    expect(options.tileSources?.tileOverlap).toBe(1);
  });

  it("treats a file without a row order as a standard FITS image", async () => {
    const options = await optionsFor(BASE);
    expect({ degrees: options.degrees, flipped: options.flipped }).toEqual({ degrees: 180, flipped: true });
  });

  it("shows the tiles of a ROWORDER = 'TOP-DOWN' file as stored, as in 0.9.x", async () => {
    const options = await optionsFor({ ...BASE, rowOrder: "top-down" });
    expect({ degrees: options.degrees, flipped: options.flipped }).toEqual({ degrees: 0, flipped: false });
    const corner = shownByTheViewer(0, false, 0.5, 0.5, 300, 200);
    expect(corner).toEqual({ x: 0.5, y: 0.5 });
  });
});
