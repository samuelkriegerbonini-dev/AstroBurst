import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactElement, ReactNode } from "react";
import { DEFAULT_DISPLAY_SETTINGS } from "../../../shared/types/display";
import type { RawRgbPixelData, StfParams } from "../../../shared/types";

const RGB = "C:/data/m16_rgb.fits";
const R_STF: StfParams = { shadow: 0.02, midtone: 0.12, highlight: 1 };
const G_STF: StfParams = { shadow: 0.03, midtone: 0.2, highlight: 0.95 };
const B_STF: StfParams = { shadow: 0.01, midtone: 0.25, highlight: 0.9 };

const actions = vi.hoisted(() => ({ setCompositeStf: vi.fn(), setCompositeStfLinked: vi.fn() }));

vi.mock("react", async (original) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../../context/PreviewContext", () => ({
  useFileContext: () => ({
    file: { path: RGB, name: "m16_rgb.fits", result: { dimensions: [64, 64], previewUrl: "asset://m16.png", header: {}, is_rgb: true } },
  }),
  useHistContext: () => ({ stfParams: { shadow: 0, midtone: 0.5, highlight: 1 }, histData: null, histDataPath: null }),
  useCubeContext: () => ({ isCube: false, isSpectralCube: false }),
  useRenderContext: () => ({ processed: null }),
  useDisplayContext: () => ({ display: DEFAULT_DISPLAY_SETTINGS, limits: null, lut: null, limitsLoading: false }),
  useDisplayedImage: () => ({ path: RGB, dimensions: [64, 64], isProcessed: false, label: null, previewOnly: false, previewUrl: "asset://m16.png" }),
}));
vi.mock("../../../context/CompositeContext", () => ({
  useCompositePreview: () => ({ compositePreviewUrl: "asset://m16.png" }),
  useCompositeStf: () => ({
    compositeStfR: R_STF,
    compositeStfG: G_STF,
    compositeStfB: B_STF,
    compositeStfLinked: false,
    compositeAutoStfR: null,
    compositeAutoStfG: null,
    compositeAutoStfB: null,
  }),
  useCompositeActions: () => actions,
}));
vi.mock("../../../utils/displayMemoryStore", () => ({
  useFileDisplayEntry: () => null,
  displayMemory: { update: () => {}, get: () => null },
}));
vi.mock("../../../context/ComposeWizardContext", () => ({ useWizardCompositeDims: () => null }));
vi.mock("../../../hooks/useRegionKey", () => ({ useRegionKey: () => RGB }));

import { hooks } from "../../../test/hookRuntime";
import { elementsOf, textOf } from "../../../test/elementTree";
import PreviewTab from "../PreviewTab";
import Slider from "../../ui/Slider";

type Props = Record<string, unknown> & { children?: ReactNode };

const inner = (PreviewTab as unknown as { type: (props: Record<string, unknown>) => unknown }).type;
const LIVE_PIXELS = { width: 64, height: 64, displayReferred: false } as unknown as RawRgbPixelData;
const PROPS = { useGpu: true, rawPixels: null, rgbRawPixels: LIVE_PIXELS, onBackToFile: () => {}, starOverlayRef: { current: null } };

const render = () => hooks.render(inner, PROPS);

function buttonNamed(tree: unknown, text: string): Props {
  const found = elementsOf<Props>(tree).find((el) => el.type === "button" && textOf(el).trim() === text);
  if (!found) throw new Error(`no ${text} button`);
  return found.props;
}

function sliders(tree: unknown): Props[] {
  return elementsOf<Props>(tree).filter((el) => (el as ReactElement).type === Slider).map((el) => el.props);
}

function openStf(): unknown {
  render();
  (buttonNamed(render(), "STF").onClick as () => void)();
  return render();
}

beforeEach(() => {
  hooks.mount();
  actions.setCompositeStf.mockReset();
  actions.setCompositeStfLinked.mockReset();
});

describe("PreviewTab RGB STF controls", () => {
  it("says whether the live STF controls are open on the STF button", () => {
    expect(buttonNamed(render(), "STF")["aria-pressed"]).toBe(false);
    expect(buttonNamed(openStf(), "STF")["aria-pressed"]).toBe(true);
  });

  it("uses the shared slider with its typed value field and the 0.001 step for every channel parameter", () => {
    const tree = openStf();
    expect(elementsOf<Props>(tree).some((el) => el.type === "input")).toBe(false);
    const shown = sliders(tree).map((s) => ({
      name: s.ariaLabel,
      label: s.label,
      min: s.min,
      max: s.max,
      step: s.step,
      value: s.value,
      text: (s.format as (v: number) => string)(s.value as number),
    }));
    expect(shown).toEqual([
      { name: "R shadow", label: "Shadow", min: 0, max: 1, step: 0.001, value: 0.02, text: "0.020" },
      { name: "R midtone", label: "Midtone", min: 0.001, max: 0.999, step: 0.001, value: 0.12, text: "0.120" },
      { name: "R highlight", label: "Highlight", min: 0, max: 1, step: 0.001, value: 1, text: "1.000" },
      { name: "G shadow", label: "Shadow", min: 0, max: 1, step: 0.001, value: 0.03, text: "0.030" },
      { name: "G midtone", label: "Midtone", min: 0.001, max: 0.999, step: 0.001, value: 0.2, text: "0.200" },
      { name: "G highlight", label: "Highlight", min: 0, max: 1, step: 0.001, value: 0.95, text: "0.950" },
      { name: "B shadow", label: "Shadow", min: 0, max: 1, step: 0.001, value: 0.01, text: "0.010" },
      { name: "B midtone", label: "Midtone", min: 0.001, max: 0.999, step: 0.001, value: 0.25, text: "0.250" },
      { name: "B highlight", label: "Highlight", min: 0, max: 1, step: 0.001, value: 0.9, text: "0.900" },
    ]);
  });

  it("changes only the moved channel parameter", () => {
    const gMidtone = sliders(openStf()).find((s) => s.ariaLabel === "G midtone");
    expect(gMidtone).toBeDefined();
    (gMidtone?.onChange as (v: number) => void)(0.3);
    expect(actions.setCompositeStf).toHaveBeenCalledWith(R_STF, { ...G_STF, midtone: 0.3 }, B_STF);
  });
});
