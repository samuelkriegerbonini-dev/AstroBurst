import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { isValidElement, type ComponentProps, type ReactNode } from "react";
import { hooks } from "../../../test/hookRuntime";
import AdvancedImageViewer from "../AdvancedImageViewer";
import { fileStore } from "../../../hooks/useFileStore";
import type { ProcessedFile, ProcessResult } from "../../../shared/types";
import type { ProcessedResult } from "../../../shared/types/preview";
import { EMPTY_CHAIN } from "../../../utils/processingChain";
import { forgetViewerView } from "../../../hooks/useViewerTransform";

const SELECTED = "C:/data/asympsf_topdown.fits";
const SCIENCE = "C:/data/502nmos.fits";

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
  onClick?: () => void;
  "aria-label"?: string;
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

const CALIBRATED: ProcessedResult = {
  fitsPath: "C:/out/502nmos_calibrated.fits",
  previewUrl: "asset://calibrated.png",
  dimensions: [1600, 1600],
  label: "Calibrated · 502nmos.fits",
  kind: "stacking",
  inputPath: SCIENCE,
};

function selected(header: Record<string, string>): ProcessedFile {
  return {
    id: "sel",
    name: "asympsf_topdown.fits",
    path: SELECTED,
    sourcePath: SELECTED,
    imageRef: null,
    size: 1,
    status: "done",
    result: { png_path: "", previewUrl: "asset://sel.png", dimensions: [600, 600], elapsed_ms: 1, header },
    error: null,
    startedAt: null,
    finishedAt: null,
  };
}

function loadLight(path: string, header: Record<string, string>): void {
  fileStore.addFiles([{ name: path.split("/").pop() as string, path, size: 0 }]);
  const row = fileStore.getFiles().find((f) => f.path === path);
  if (!row) throw new Error(`no row for ${path}`);
  const result: ProcessResult = { png_path: "", previewUrl: `asset://${path}.png`, dimensions: [1600, 1600], elapsed_ms: 1, header };
  fileStore.fileDone(row.id, result);
}

function viewer(processed: ProcessedResult | null): () => Found[] {
  const file = selected({ ROWORDER: "'TOP-DOWN'" });
  viewerContext.current = { file, processed };
  const props: CpuProps = {
    original: { url: "asset://sel.png", label: "Original", width: 600, height: 600 },
    processed: processed ? { url: "asset://calibrated.png", label: processed.label, width: 1600, height: 1600 } : null,
  };
  return () => walk(hooks.render(cpuViewer, props) as ReactNode);
}

const imageNamed = (tree: Found[], alt: string) => tree.find((f) => f.type === "img" && f.props.alt === alt);

beforeEach(() => {
  hooks.mount();
  vi.stubGlobal("requestAnimationFrame", () => 0);
  vi.stubGlobal("cancelAnimationFrame", () => {});
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  fileStore.reset();
  loadLight(SELECTED, { ROWORDER: "'TOP-DOWN'" });
  loadLight(SCIENCE, { INSTRUME: "WFPC2" });
});

afterEach(() => {
  hooks.mount();
  viewerContext.current = null;
  fileStore.reset();
  forgetViewerView();
  vi.unstubAllGlobals();
});

describe("CPU viewer row order of a result computed from another file", () => {
  it("mirrors a light calibrated from a bottom-up file while a top-down file is selected", () => {
    const shown = imageNamed(viewer(CALIBRATED)(), CALIBRATED.label);
    expect(shown?.props.style?.transform).toBe("scaleY(-1)");
  });

  it("keeps the selected top-down file unmirrored", () => {
    const shown = imageNamed(viewer(null)(), "Original");
    expect(shown?.props.style?.transform).toBeUndefined();
  });

  it("draws each side of the before and after comparison with its own row order", () => {
    const view = viewer(CALIBRATED);
    const toggle = view().find((f) => f.props["aria-label"] === "Before and after comparison");
    expect(toggle).toBeDefined();
    toggle?.props.onClick?.();
    const tree = view();
    expect(imageNamed(tree, CALIBRATED.label)?.props.style?.transform).toBe("scaleY(-1)");
    expect(imageNamed(tree, "Original")?.props.style?.transform).toBeUndefined();
  });
});
