import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { isValidElement, type ComponentProps, type ReactNode } from "react";
import { hooks } from "../../../test/hookRuntime";
import AdvancedImageViewer from "../AdvancedImageViewer";
import { fileStore } from "../../../hooks/useFileStore";
import type { ProcessedFile } from "../../../shared/types";
import type { ProcessedResult } from "../../../shared/types/preview";
import { EMPTY_CHAIN } from "../../../utils/processingChain";
import { forgetViewerView } from "../../../hooks/useViewerTransform";
import { pointerModeStore } from "../../../utils/pointerModeStore";

const viewerContext = vi.hoisted(() => ({ current: null as { file: ProcessedFile; processed: ProcessedResult | null } | null }));

vi.mock("react", async (original) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../../context/PreviewContext", () => ({
  useFileContext: () => ({ file: viewerContext.current?.file ?? null }),
  useRenderContext: () => ({ processed: viewerContext.current?.processed ?? null, chain: EMPTY_CHAIN }),
}));
vi.mock("../../../hooks/useRegionKey", () => ({ useRegionKey: () => null }));
vi.mock("../../../hooks/useRegionStore", () => ({ useRegionTool: () => "none" }));

interface Props {
  className?: string;
  alt?: string;
  children?: ReactNode;
  style?: Record<string, unknown>;
  onError?: () => void;
  onLoad?: (e: unknown) => void;
  onPointerDown?: (e: unknown) => void;
}

interface Found {
  type: string;
  props: Props;
}

function walk(node: ReactNode): Found[] {
  if (Array.isArray(node)) return node.flatMap((child) => walk(child));
  if (!isValidElement<Props>(node)) return [];
  if (typeof node.type !== "string") return walk(node.props.children);
  return [{ type: node.type, props: node.props }, ...walk(node.props.children)];
}

type CpuProps = ComponentProps<typeof AdvancedImageViewer>;
const cpuViewer = (AdvancedImageViewer as unknown as { type: (props: CpuProps) => ReactNode }).type;

const PIPELINE: ProcessedResult = {
  fitsPath: null,
  previewUrl: "asset://pipeline_sho.png",
  dimensions: [1600, 1600],
  label: "Pipeline SHO · 3 frames · PNG",
  kind: "stacking",
  inputPath: "C:/data/673nmos.fits",
};

const SELECTED: ProcessedFile = {
  id: "sel",
  name: "673nmos.fits",
  path: "C:/data/673nmos.fits",
  sourcePath: "C:/data/673nmos.fits",
  imageRef: null,
  size: 1,
  status: "done",
  result: { png_path: "", previewUrl: "asset://sel.png", dimensions: [1600, 1600], elapsed_ms: 1, header: { INSTRUME: "WFPC2" } },
  error: null,
  startedAt: null,
  finishedAt: null,
};

function viewer(): () => Found[] {
  viewerContext.current = { file: SELECTED, processed: PIPELINE };
  const props: CpuProps = {
    original: { url: "asset://sel.png", label: "Original", width: 1600, height: 1600 },
    processed: { url: PIPELINE.previewUrl ?? "", label: PIPELINE.label, width: 1600, height: 1600 },
  };
  return () => walk(hooks.render(cpuViewer, props) as ReactNode);
}

const shownImage = (tree: Found[]) => tree.find((f) => f.type === "img" && f.props.alt === PIPELINE.label);
const viewerCanvas = (tree: Found[]) => tree.find((f) => f.props.className === "ab-viewer-canvas");
const retryButton = (tree: Found[]) => tree.find((f) => f.props.className === "ab-viewer-retry-btn");

interface FakeElement {
  tagName: string;
  closest: (selector: string) => FakeElement | null;
}

function fakeElement(tagName: string, parent: FakeElement | null): FakeElement {
  const element: FakeElement = {
    tagName,
    closest: (selector) => {
      const wanted = selector.split(",").map((s) => s.trim().toLowerCase());
      if (wanted.includes(tagName)) return element;
      return parent ? parent.closest(selector) : null;
    },
  };
  return element;
}

function pressOn(target: FakeElement) {
  const setPointerCapture = vi.fn();
  return {
    event: { target, currentTarget: { setPointerCapture }, pointerId: 7, button: 0, clientX: 40, clientY: 50 },
    setPointerCapture,
  };
}

function failUntilRetriesRunOut(view: () => Found[]) {
  view();
  for (let attempt = 0; attempt < 4; attempt++) {
    shownImage(view())?.props.onError?.();
    view();
    vi.advanceTimersByTime(2000);
  }
}

const spinner = (tree: Found[]) => tree.find((f) => f.props.className === "ab-viewer-loading-overlay");

beforeEach(() => {
  hooks.mount();
  vi.useFakeTimers();
  vi.stubGlobal("requestAnimationFrame", () => 0);
  vi.stubGlobal("cancelAnimationFrame", () => {});
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  fileStore.reset();
});

afterEach(() => {
  hooks.mount();
  viewerContext.current = null;
  fileStore.reset();
  forgetViewerView();
  pointerModeStore.set("pan");
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("CPU viewer while a failed preview is retried", () => {
  it("mirrors the bottom-up picture before any failure", () => {
    const view = viewer();
    view();
    expect(shownImage(view())?.props.style?.transform).toBe("scaleY(-1)");
  });

  it("hides the broken picture, keeps it upright and shows the loading spinner while a retry is pending", () => {
    const view = viewer();
    view();
    shownImage(view())?.props.onError?.();
    const tree = view();
    const img = shownImage(tree);
    expect(img).toBeDefined();
    expect(img?.props.style?.transform).toBeUndefined();
    expect(img?.props.style?.visibility).toBe("hidden");
    expect(spinner(tree)).toBeDefined();
  });

  it("stays hidden and upright on the next failed attempt", () => {
    const view = viewer();
    view();
    shownImage(view())?.props.onError?.();
    view();
    vi.advanceTimersByTime(250);
    shownImage(view())?.props.onError?.();
    const img = shownImage(view());
    expect(img?.props.style?.transform).toBeUndefined();
    expect(img?.props.style?.visibility).toBe("hidden");
  });

  it("shows and mirrors the picture again once a retry loads", () => {
    const view = viewer();
    view();
    shownImage(view())?.props.onError?.();
    view();
    vi.advanceTimersByTime(250);
    shownImage(view())?.props.onLoad?.({ currentTarget: { naturalWidth: 1600, naturalHeight: 1600 } });
    const img = shownImage(view());
    expect(img?.props.style?.transform).toBe("scaleY(-1)");
    expect(img?.props.style?.visibility).toBeUndefined();
  });

  it("drops the picture for the failed message once the retries run out", () => {
    const view = viewer();
    view();
    for (let attempt = 0; attempt < 4; attempt++) {
      shownImage(view())?.props.onError?.();
      view();
      vi.advanceTimersByTime(2000);
    }
    const tree = view();
    expect(shownImage(tree)).toBeUndefined();
    expect(tree.some((f) => f.type === "span" && f.props.children === "Preview failed to load")).toBe(true);
  });
});

describe("CPU viewer pointer press on the failed preview", () => {
  it("does not capture the pointer when the press starts on the Retry button in pan mode", () => {
    const view = viewer();
    failUntilRetriesRunOut(view);
    const tree = view();
    expect(retryButton(tree)).toBeDefined();
    const canvas = fakeElement("div", null);
    const button = fakeElement("button", fakeElement("div", canvas));
    const icon = fakeElement("svg", button);
    for (const target of [button, icon]) {
      const press = pressOn(target);
      viewerCanvas(view())?.props.onPointerDown?.(press.event);
      expect(press.setPointerCapture).not.toHaveBeenCalled();
    }
    expect(viewerCanvas(view())?.props.style?.cursor).toBe("grab");
  });

  it("still captures the pointer and starts a pan when the press starts on the image in pan mode", () => {
    const view = viewer();
    view();
    const image = fakeElement("img", fakeElement("div", fakeElement("div", null)));
    const press = pressOn(image);
    viewerCanvas(view())?.props.onPointerDown?.(press.event);
    expect(press.setPointerCapture).toHaveBeenCalledWith(7);
    expect(viewerCanvas(view())?.props.style?.cursor).toBe("grabbing");
  });
});
