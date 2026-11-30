import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";

const { computeHistogram } = vi.hoisted(() => ({ computeHistogram: vi.fn() }));

vi.mock("react", async (importOriginal) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));
vi.mock("../../../services/analysis", () => ({ computeHistogram }));

import { hooks } from "../../../test/hookRuntime";
import { elementsOf, textOf } from "../../../test/elementTree";
import StfHistogram from "../StfHistogram";

const CHANNELS = [{ key: "__composite_r", color: "#ef4444" }];

const view = (height?: number) => hooks.render(StfHistogram, { channels: CHANNELS, shadow: 0.01, midtone: 0.25, highlight: 1, height }) as ReactNode;
const heightOf = (tree: ReactNode) => (elementsOf<{ style?: { height?: number } }>(tree)[0]?.props.style ?? {}).height;

beforeEach(() => {
  hooks.mount();
  computeHistogram.mockReset();
});

describe("StfHistogram placeholder", () => {
  it("keeps its height while the histogram loads", () => {
    computeHistogram.mockReturnValue(new Promise(() => {}));
    const tree = view(32);
    expect(tree).not.toBeNull();
    expect(heightOf(tree)).toBe(32);
  });

  it("says the histogram is unavailable at the same height when reading it fails", async () => {
    computeHistogram.mockRejectedValue(new Error("no cache entry"));
    view();
    await vi.waitFor(() => expect(textOf(view())).toBe("Histogram unavailable"));
    expect(heightOf(view())).toBe(44);
  });

  it("draws the curve once the histogram arrives", async () => {
    computeHistogram.mockResolvedValue({ bins: [1, 4, 2], data_min: 0, data_max: 1 });
    view();
    await vi.waitFor(() => expect(elementsOf(view()).some((el) => el.type === "polyline")).toBe(true));
  });
});
