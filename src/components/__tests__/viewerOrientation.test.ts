import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement, createRef, isValidElement, type ComponentProps, type ReactNode } from "react";
import { hooks } from "../../test/hookRuntime";
import GpuViewport from "../render/GpuViewport";
import AdvancedImageViewer from "../viewer/AdvancedImageViewer";
import ZoomPanView from "../ui/ZoomPanView";
import type { ProcessedFile } from "../../shared/types";
import type { ProcessedResult } from "../../shared/types/preview";
import { EMPTY_CHAIN } from "../../utils/processingChain";
import { pointerModeStore } from "../../utils/pointerModeStore";
import { forgetViewerView } from "../../hooks/useViewerTransform";
import { VIEW_SCALE_ATTRIBUTE } from "../../utils/starOverlay";

const viewerContext = vi.hoisted(() => ({ current: null as { file: ProcessedFile; processed: ProcessedResult | null } | null }));

vi.mock("react", async (original) => (await import("../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../context/PreviewContext", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../context/PreviewContext")>();
  return {
    ...actual,
    useFileContext: () => {
      if (viewerContext.current) return { file: viewerContext.current.file };
      return hooks.run.active ? { file: null } : actual.useFileContext();
    },
    useRenderContext: () => {
      if (viewerContext.current) return { processed: viewerContext.current.processed, chain: EMPTY_CHAIN };
      return hooks.run.active ? { processed: null, chain: EMPTY_CHAIN } : actual.useRenderContext();
    },
  };
});

interface Props {
  id?: string;
  className?: string;
  children?: ReactNode;
  style?: Record<string, unknown>;
  ref?: unknown;
  onLoad?: (event: unknown) => void;
  onPointerMove?: (event: unknown) => void;
  [VIEW_SCALE_ATTRIBUTE]?: string;
}

interface Found {
  type: string;
  props: Props;
  inside: Found[];
}

function walk(node: ReactNode, inside: Found[] = []): Found[] {
  if (Array.isArray(node)) return node.flatMap((child) => walk(child, inside));
  if (!isValidElement<Props>(node) || typeof node.type !== "string") {
    return isValidElement<Props>(node) ? walk(node.props.children, inside) : [];
  }
  const found: Found = { type: node.type, props: node.props, inside };
  return [found, ...walk(node.props.children, [...inside, found])];
}

const transformOf = (f: Found | undefined) => f?.props.style?.transform;
const flippedBy = (f: Found) => [f, ...f.inside].some((el) => el.props.style?.transform === "scaleY(-1)");
const canvasDiv = (tree: ReactNode) => walk(tree).find((f) => f.type === "div" && f.props.className === "ab-viewer-canvas");
const isStarCanvas = (f: Found) => f.type === "canvas" && f.props[VIEW_SCALE_ATTRIBUTE] !== undefined;
const isDqCanvas = (f: Found) => f.type === "canvas" && f.props[VIEW_SCALE_ATTRIBUTE] === undefined && f.props.id === undefined;

const FILE_DIMS: [number, number] = [1024, 768];

function file(header: Record<string, string> | null): ProcessedFile {
  const path = "C:/data/jw02739_f444w_i2d.fits";
  return {
    id: "i2d",
    name: "jw02739_f444w_i2d.fits",
    path,
    sourcePath: path,
    imageRef: null,
    size: 1,
    status: "done",
    result: { png_path: `${path}.png`, previewUrl: "asset://i2d.png", dimensions: FILE_DIMS, elapsed_ms: 1, is_rgb: false, header },
    error: null,
    startedAt: null,
    finishedAt: null,
  };
}

const STANDARD = file({ TELESCOP: "JWST", INSTRUME: "NIRCAM" });
const TOP_DOWN = file({ ROWORDER: "TOP-DOWN", BAYERPAT: "RGGB" });

type CpuProps = ComponentProps<typeof AdvancedImageViewer>;
type GpuProps = ComponentProps<typeof GpuViewport>;
const cpuViewer = (AdvancedImageViewer as unknown as { type: (props: CpuProps) => ReactNode }).type;
const gpuViewer = (GpuViewport as unknown as { type: (props: GpuProps) => ReactNode }).type;
const zoomPanView = (ZoomPanView as unknown as { type: (props: ComponentProps<typeof ZoomPanView>) => ReactNode }).type;

function fakeContainer(width: number, height: number) {
  return {
    clientWidth: width,
    clientHeight: height,
    getBoundingClientRect: () => ({ left: 0, top: 0, width, height }),
    addEventListener: () => {},
    removeEventListener: () => {},
  };
}

let frames: (() => void)[] = [];

function flushFrames(): void {
  for (const frame of frames.splice(0)) frame();
}

function mountedCpu(f: ProcessedFile, onMousePixel?: (x: number, y: number) => void): () => ReactNode {
  viewerContext.current = { file: f, processed: null };
  const props: CpuProps = {
    original: { url: "asset://i2d.png", label: "Original", width: FILE_DIMS[0], height: FILE_DIMS[1] },
    processed: null,
    overlayCanvasRef: createRef<HTMLCanvasElement>(),
    dqCanvasRef: createRef<HTMLCanvasElement>(),
    onMousePixel,
  };
  const view = () => hooks.render(cpuViewer, props) as ReactNode;
  (canvasDiv(view())?.props.ref as ((el: unknown) => void) | undefined)?.(fakeContainer(800, 600));
  for (const img of walk(view()).filter((x) => x.type === "img")) img.props.onLoad?.({ currentTarget: { naturalWidth: FILE_DIMS[0], naturalHeight: FILE_DIMS[1] } });
  view();
  flushFrames();
  return view;
}

function mountedGpu(extra: Partial<GpuProps>): () => ReactNode {
  const props: GpuProps = {
    renderW: 800,
    renderH: 600,
    fitsW: 800,
    fitsH: 600,
    crosshairEnabled: true,
    original: { url: "asset://original.png", disabledReason: null },
    overlayCanvasRef: createRef<HTMLCanvasElement>(),
    dqCanvasRef: createRef<HTMLCanvasElement>(),
    children: createElement("canvas", { id: "gpu-raster" }),
    ...extra,
  };
  const view = () => hooks.render(gpuViewer, props) as ReactNode;
  (canvasDiv(view())?.props.ref as ((el: unknown) => void) | undefined)?.(fakeContainer(800, 600));
  view();
  flushFrames();
  return view;
}

beforeEach(() => {
  hooks.mount();
  frames = [];
  vi.stubGlobal("requestAnimationFrame", (frame: () => void) => frames.push(frame));
  vi.stubGlobal("cancelAnimationFrame", () => {});
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  pointerModeStore.set("crosshair");
});

afterEach(() => {
  hooks.mount();
  viewerContext.current = null;
  pointerModeStore.set("pan");
  forgetViewerView();
  vi.unstubAllGlobals();
});

describe("CPU viewer orientation", () => {
  it("mirrors the stored PNG rows of a standard FITS image so that row 0 is drawn at the bottom, DQ raster included", () => {
    const tree = walk(mountedCpu(STANDARD)());
    const images = tree.filter((f) => f.type === "img");
    expect(images.length).toBeGreaterThan(0);
    for (const img of images) expect(transformOf(img)).toBe("scaleY(-1)");
    expect(transformOf(tree.find(isDqCanvas))).toBe("scaleY(-1)");
  });

  it("does not mirror the star canvas, whose labels must stay readable: its painter places the stars", () => {
    const star = walk(mountedCpu(STANDARD)()).find(isStarCanvas);
    expect(star).toBeDefined();
    expect(flippedBy(star!)).toBe(false);
  });

  it("shows a ROWORDER = 'TOP-DOWN' file exactly as 0.9.x did", () => {
    const tree = walk(mountedCpu(TOP_DOWN)());
    expect(tree.some((f) => f.props.style?.transform === "scaleY(-1)")).toBe(false);
  });

  it("reads FITS row 0 under the bottom screen row of a standard image, and the last row on a top-down file", () => {
    const read: [number, number][] = [];
    const onMousePixel = (x: number, y: number) => void read.push([x, y]);
    canvasDiv(mountedCpu(STANDARD, onMousePixel)())?.props.onPointerMove?.({ clientX: 400, clientY: 599.9 });
    hooks.mount();
    canvasDiv(mountedCpu(TOP_DOWN, onMousePixel)())?.props.onPointerMove?.({ clientX: 400, clientY: 599.9 });
    expect(read).toEqual([[512, 0], [512, 767]]);
  });
});

describe("GPU viewer orientation", () => {
  it("mirrors the GPU raster, the held original and the DQ raster of a standard image, not the star canvas", () => {
    const tree = walk(mountedGpu({ rowOrder: "bottom-up" })());
    expect(flippedBy(tree.find((f) => f.props.id === "gpu-raster")!)).toBe(true);
    expect(flippedBy(tree.find((f) => f.type === "img")!)).toBe(true);
    expect(flippedBy(tree.find(isDqCanvas)!)).toBe(true);
    expect(flippedBy(tree.find(isStarCanvas)!)).toBe(false);
  });

  it("treats an image without a row order as a standard FITS image", () => {
    const tree = walk(mountedGpu({})());
    expect(flippedBy(tree.find((f) => f.props.id === "gpu-raster")!)).toBe(true);
  });

  it("keeps a top-down image unmirrored", () => {
    const tree = walk(mountedGpu({ rowOrder: "top-down" })());
    expect(tree.some((f) => f.props.style?.transform === "scaleY(-1)")).toBe(false);
  });

  it("reads FITS row 0 under the bottom screen row of a standard image, and the last row on a top-down image", () => {
    const read: [number, number][] = [];
    const onMousePixel = (x: number, y: number) => void read.push([x, y]);
    canvasDiv(mountedGpu({ rowOrder: "bottom-up", onMousePixel })())?.props.onPointerMove?.({ clientX: 10.5, clientY: 599.5 });
    hooks.mount();
    canvasDiv(mountedGpu({ rowOrder: "top-down", onMousePixel })())?.props.onPointerMove?.({ clientX: 10.5, clientY: 599.5 });
    expect(read).toEqual([[10, 0], [10, 599]]);
  });
});

describe("zoom and pan view (RGB composite on the CPU, compose wizard previews)", () => {
  it("mirrors the image of a standard image but not the star canvas, and leaves a top-down image as stored", () => {
    const render = (rowOrder: "bottom-up" | "top-down") =>
      walk(hooks.render(zoomPanView, { src: "asset://rgb.png", overlayCanvasRef: createRef<HTMLCanvasElement>(), rowOrder }) as ReactNode);
    const up = render("bottom-up");
    expect(transformOf(up.find((f) => f.type === "img"))).toBe("scaleY(-1)");
    expect(flippedBy(up.find((f) => f.type === "canvas")!)).toBe(false);
    hooks.mount();
    expect(transformOf(render("top-down").find((f) => f.type === "img"))).toBeUndefined();
  });
});
