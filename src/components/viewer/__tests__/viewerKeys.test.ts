import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactElement, ReactNode } from "react";
import type { ProcessedResult } from "../../../shared/types/preview";

const screen = vi.hoisted(() => ({ processed: null as ProcessedResult | null, file: null as { id: string; name: string; path: string; result: null } | null }));

vi.mock("react", async (original) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../../context/PreviewContext", () => ({
  useRenderContext: () => ({ processed: screen.processed, chain: [] }),
  useFileContext: () => ({ file: screen.file }),
}));
vi.mock("../../../hooks/useRegionKey", () => ({ useRegionKey: () => null }));
vi.mock("../../../hooks/useRegionStore", () => ({ useRegionTool: () => "none" }));

import { hooks } from "../../../test/hookRuntime";
import { elementsOf, findElement, textOf } from "../../../test/elementTree";
import { forgetViewerView } from "../../../hooks/useViewerTransform";
import { cubeFrameRequesters, formatFrameLabel } from "../../../utils/cubeNavigation";
import AdvancedImageViewer from "../AdvancedImageViewer";
import GpuViewport from "../../render/GpuViewport";

type Props = Record<string, unknown> & { children?: ReactNode; style?: { transform?: string } };
type Component = (props: Props) => unknown;

const CUBE = "C:/data/jw01266_nirspec_s3d.fits";
const TOTAL = 40;
const innerOf = (memoized: unknown) => (memoized as { type: Component }).type;

const container = {
  clientWidth: 1000,
  clientHeight: 600,
  getBoundingClientRect: () => ({ left: 0, top: 0, width: 1000, height: 600 }),
  addEventListener: () => {},
  removeEventListener: () => {},
};

const VIEWERS: { name: string; component: Component; props: Props }[] = [
  {
    name: "CPU viewer",
    component: innerOf(AdvancedImageViewer),
    props: { processed: { url: "asset://frame.png", label: "frame" } },
  },
  {
    name: "GPU viewer",
    component: innerOf(GpuViewport),
    props: { renderW: 0, renderH: 0, children: null },
  },
];

const request = vi.fn<(idx: number) => void>();
const unregister: (() => void)[] = [];

function cubeFrame(frameIndex: number): ProcessedResult {
  return { fitsPath: null, previewUrl: "asset://frame.png", dimensions: null, label: `ch ${frameIndex}`, kind: "cube", inputPath: CUBE, frameIndex };
}

function showCube(): void {
  screen.processed = cubeFrame(3);
  unregister.push(
    cubeFrameRequesters.register({
      filePath: CUBE,
      totalFrames: TOTAL,
      playing: false,
      failure: null,
      labelFor: (idx) => formatFrameLabel(idx, TOTAL, null, ""),
      stepOrigin: (displayed) => displayed,
      request,
    }),
  );
}

function canvasOf(tree: unknown): ReactElement<Props> {
  const canvas = findElement<Props>(tree, (el) => el.props.className === "ab-viewer-canvas");
  if (!canvas) throw new Error("no viewer canvas");
  return canvas;
}

function layerTransform(tree: unknown): string | undefined {
  return findElement<Props>(canvasOf(tree).props.children, (el) => typeof el.props.style?.transform === "string")?.props.style?.transform;
}

function mounted(component: Component, props: Props): () => unknown {
  const render = () => hooks.render(component, props);
  const attach = canvasOf(render()).props.ref as (el: unknown) => void;
  attach(container);
  render();
  return render;
}

function pressOnCanvas(tree: unknown, key: string): boolean {
  const canvas = canvasOf(tree);
  let prevented = false;
  const event = {
    key,
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    shiftKey: false,
    target: canvas,
    currentTarget: canvas,
    get defaultPrevented() {
      return prevented;
    },
    preventDefault: () => {
      prevented = true;
    },
  };
  (canvas.props.onKeyDown as ((e: unknown) => void) | undefined)?.(event);
  return prevented;
}

beforeEach(() => {
  hooks.mount();
  screen.processed = null;
  screen.file = null;
  request.mockReset();
  vi.stubGlobal("requestAnimationFrame", () => 0);
  vi.stubGlobal("cancelAnimationFrame", () => {});
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
});

afterEach(() => {
  hooks.mount();
  for (const off of unregister.splice(0)) off();
  forgetViewerView();
  vi.unstubAllGlobals();
});

function buttons(tree: unknown): Props[] {
  return elementsOf<Props>(tree).filter((el) => el.type === "button").map((el) => el.props);
}

describe.each(VIEWERS)("$name toolbar", ({ component, props }) => {
  it("names every icon button and marks the zoom preset in use as pressed", () => {
    const tree = mounted(component, { ...props, crosshairEnabled: true })();
    const all = buttons(tree);
    for (const button of all) expect(typeof button["aria-label"] === "string" || typeof button.children === "string").toBe(true);
    const named = all.map((button) => button["aria-label"]);
    expect(named).toEqual(expect.arrayContaining(["Pan", "Crosshair", "One FITS pixel per screen pixel"]));
    const presets = all.filter((button) => String(button.className).includes("ab-viewer-zoom-preset"));
    expect(presets.map((button) => button["aria-pressed"])).toEqual([false, false, true, false, false, false]);
  });
});

describe("CPU viewer with nothing to show", () => {
  it("tells how to open a file in readable text, without a key cap for something that is not a key", () => {
    const tree = hooks.render(innerOf(AdvancedImageViewer), { original: null, processed: null });
    expect(textOf(tree)).toBe("Select a file to previewor pick one in Files");
    expect(elementsOf<Props>(tree).some((el) => el.type === "kbd")).toBe(false);
    const text = findElement<Props>(tree, (el) => textOf(el) === "Select a file to preview" && el.type === "span");
    expect(text?.props.className).toContain("text-[var(--ab-text-3)]");
    expect(elementsOf<Props>(tree).some((el) => String(el.props.className ?? "").includes("opacity-40") && el.type === "div")).toBe(false);
  });
});

describe("CPU viewer before and after button", () => {
  it("has a name and says whether the comparison is on", () => {
    const render = mounted(innerOf(AdvancedImageViewer), {
      original: { url: "asset://original.png", label: "original" },
      processed: { url: "asset://processed.png", label: "processed" },
    });
    const compare = () => buttons(render()).find((button) => button.title === "Before / After comparison");
    expect(compare()?.["aria-label"]).toBe("Before and after comparison");
    expect(compare()?.["aria-pressed"]).toBe(false);
    (compare()?.onClick as () => void)();
    expect(compare()?.["aria-pressed"]).toBe(true);
  });
});

describe.each(VIEWERS)("$name keyboard", ({ component, props }) => {
  it("takes keyboard focus on its canvas and names the keys it answers", () => {
    const canvas = canvasOf(mounted(component, props)());
    expect(canvas.props.tabIndex).toBe(0);
    expect(canvas.props["aria-keyshortcuts"]).toBe("+ = - 0 1 ArrowLeft ArrowRight ArrowUp ArrowDown");
  });

  it("names the frame keys on its canvas while it shows a cube frame, and only then", () => {
    showCube();
    const render = mounted(component, props);
    expect(canvasOf(render()).props["aria-keyshortcuts"]).toBe(
      "+ = - 0 1 ArrowUp ArrowDown ArrowLeft ArrowRight Shift+ArrowLeft Shift+ArrowRight",
    );
    screen.processed = { ...cubeFrame(3), kind: "processing", frameIndex: undefined };
    expect(canvasOf(render()).props["aria-keyshortcuts"]).toBe("+ = - 0 1 ArrowLeft ArrowRight ArrowUp ArrowDown");
  });

  it("pans the image by a tenth of the viewer on ArrowRight through the viewer zoom and pan state", () => {
    const render = mounted(component, props);
    expect(layerTransform(render())).toBe("translate(0px, 0px) scale(1)");
    expect(pressOnCanvas(render(), "ArrowRight")).toBe(true);
    expect(layerTransform(render())).toBe("translate(-100px, 0px) scale(1)");
    pressOnCanvas(render(), "ArrowUp");
    expect(layerTransform(render())).toBe("translate(-100px, 60px) scale(1)");
  });

  it("keeps ArrowRight for the cube frame stepper on a cube frame, so it steps the frame and does not pan", () => {
    showCube();
    const render = mounted(component, props);
    expect(pressOnCanvas(render(), "ArrowRight")).toBe(true);
    expect(request).toHaveBeenCalledWith(4);
    expect(layerTransform(render())).toBe("translate(0px, 0px) scale(1)");
    pressOnCanvas(render(), "ArrowDown");
    expect(layerTransform(render())).toBe("translate(0px, -60px) scale(1)");
  });

  it("steps frames from channel 0 on a freshly selected cube whose frame navigation shows ch 0, and names those keys", () => {
    showCube();
    screen.processed = null;
    screen.file = { id: "cube", name: "jw01266_nirspec_s3d.fits", path: CUBE, result: null };
    const render = mounted(component, props);
    expect(canvasOf(render()).props["aria-keyshortcuts"]).toBe(
      "+ = - 0 1 ArrowUp ArrowDown ArrowLeft ArrowRight Shift+ArrowLeft Shift+ArrowRight",
    );
    expect(pressOnCanvas(render(), "ArrowRight")).toBe(true);
    expect(request).toHaveBeenCalledWith(1);
    expect(layerTransform(render())).toBe("translate(0px, 0px) scale(1)");
  });
});
