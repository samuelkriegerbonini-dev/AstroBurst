import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { ProcessedFile } from "../../../shared/types";
import type { StackResult } from "../../../shared/types/stacking";

vi.mock("react", async (importOriginal) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));
vi.mock("../../../hooks/useProgress", () => ({
  useProgress: () => ({ active: false, percent: 0, stage: "", current: 0, total: 0, reset: () => {} }),
}));
vi.mock("../../../services/stacking", () => ({ noiseWeightsFor: vi.fn(), stackFrames: vi.fn() }));
vi.mock("../../../services/progress", () => ({ cancelProgress: vi.fn() }));
vi.mock("../../../infrastructure/tauri", () => ({ getOutputDir: vi.fn() }));
vi.mock("../../../hooks/useFileIngest", () => ({ showWhenLoaded: vi.fn(), ingestUnlessLoaded: vi.fn() }));

import { hooks } from "../../../test/hookRuntime";
import { elementsOf, findElement, textOf } from "../../../test/elementTree";
import { stackFrames } from "../../../services/stacking";
import { cancelProgress } from "../../../services/progress";
import { getOutputDir } from "../../../infrastructure/tauri";
import { releaseStackProgress } from "../../../utils/stackProgressLock";
import { DEFAULT_STACK_SETTINGS, type StackSettings } from "../../../utils/stackingRejection";
import StackingPanel from "../StackingPanel";

function processed(name: string): ProcessedFile {
  return {
    id: name,
    name,
    path: `C:/wfpc2/${name}`,
    sourcePath: `C:/wfpc2/${name}`,
    imageRef: null,
    size: 0,
    status: "done",
    result: null,
    error: null,
    startedAt: null,
    finishedAt: null,
  };
}

const FILES = ["502nmos.fits", "656nmos.fits", "673nmos.fits"].map(processed);
const DONE: StackResult = { png_path: "C:/out/stack.png", dimensions: [8, 8], elapsed_ms: 5, frame_count: 3, rejection: "sigma_clip", combine: "mean" };

type PanelProps = { files: ProcessedFile[]; stackConfig?: Partial<StackSettings> };
const panel = StackingPanel as unknown as (props: PanelProps) => ReactNode;

const byTestId = (tree: ReactNode, id: string) => findElement(tree, (el) => el.props["data-testid"] === id);
const runButton = (tree: ReactNode) => findElement(tree, (el) => el.props.runningLabel === "Stacking...");
const cancelButton = (tree: ReactNode) => findElement(tree, (el) => el.type === "button" && el.props["aria-label"] === "Cancel stacking");
const resultCard = (tree: ReactNode) =>
  elementsOf(tree).find((el) => el.type === "div" && String(el.props.className).includes("rounded-lg") && textOf(el).includes("Stacking Complete"));

describe("StackingPanel Cancel and last result", () => {
  beforeEach(() => {
    hooks.mount();
    vi.mocked(stackFrames).mockReset();
    vi.mocked(cancelProgress).mockReset().mockResolvedValue(true);
    vi.mocked(getOutputDir).mockReset().mockResolvedValue("C:/out");
  });

  afterEach(() => {
    for (const run of ["stack", "drizzle", "compose"] as const) releaseStackProgress(run);
    hooks.mount();
  });

  it("offers Cancel as a text button and says Cancelling... until the run settles", async () => {
    let settle: (result: StackResult) => void = () => {};
    vi.mocked(stackFrames).mockReturnValue(new Promise((resolve) => { settle = resolve; }));
    const view = () => hooks.render(panel, { files: FILES }) as ReactNode;
    (byTestId(view(), "stack-select-all")?.props.onClick as () => void)();
    const running = (runButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(vi.mocked(stackFrames)).toHaveBeenCalledTimes(1));
    expect(textOf(cancelButton(view())).trim()).toBe("Cancel");
    (cancelButton(view())?.props.onClick as () => void)();
    expect(vi.mocked(cancelProgress)).toHaveBeenCalledTimes(1);
    expect(textOf(cancelButton(view())).trim()).toBe("Cancelling...");
    expect(cancelButton(view())?.props.disabled).toBe(true);
    settle(DONE);
    await running;
    expect(cancelButton(view())).toBeUndefined();
  });

  it("labels the result card with the frames and methods of the last stack", async () => {
    vi.mocked(stackFrames).mockResolvedValue(DONE);
    const view = () => hooks.render(panel, { files: FILES }) as ReactNode;
    (byTestId(view(), "stack-select-all")?.props.onClick as () => void)();
    void (runButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(resultCard(view())).toBeDefined());
    expect(textOf(resultCard(view()))).toContain("Last stack (3 frames, Sigma clipping, mean)");
    expect(String(resultCard(view())?.props.className)).not.toContain("opacity-60");
  });

  it("says which ERR and WHT planes a stack of frames with companion planes wrote, and nothing without them", async () => {
    const planes = { error_extension: "ERR", weight_extension: "WHT", weight_kind: "frames" as const, dq_frames: 3, error_frames: 3, weight_frames: 0, excluded_pixels: 12 };
    vi.mocked(stackFrames).mockResolvedValue({ ...DONE, companion_planes: planes });
    const view = () => hooks.render(panel, { files: FILES }) as ReactNode;
    (byTestId(view(), "stack-select-all")?.props.onClick as () => void)();
    void (runButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(resultCard(view())).toBeDefined());
    expect(textOf(resultCard(view()))).toContain(
      "ERR and WHT extensions written (WHT: frames per pixel). 12 flagged pixels left out; DQ planes in 3 frames, error planes in 3, weight planes in 0.",
    );

    hooks.mount();
    vi.mocked(stackFrames).mockResolvedValue({ ...DONE, companion_planes: null });
    (byTestId(view(), "stack-select-all")?.props.onClick as () => void)();
    void (runButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(resultCard(view())).toBeDefined());
    expect(textOf(resultCard(view()))).not.toContain("extension");
  });

  it("dims the last result once the selection changes", async () => {
    vi.mocked(stackFrames).mockResolvedValue(DONE);
    const view = () => hooks.render(panel, { files: FILES }) as ReactNode;
    (byTestId(view(), "stack-select-all")?.props.onClick as () => void)();
    void (runButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(resultCard(view())).toBeDefined());
    (byTestId(view(), "stack-frame-row")?.props.onClick as () => void)();
    const tree = view();
    expect(String(resultCard(tree)?.props.className)).toContain("opacity-60");
    expect(textOf(resultCard(tree))).toContain("The selection or settings changed since this stack.");
  });

  it("dims the last result once a stack setting changes", async () => {
    vi.mocked(stackFrames).mockResolvedValue(DONE);
    let config: Partial<StackSettings> = { ...DEFAULT_STACK_SETTINGS };
    const view = () => hooks.render(panel, { files: FILES, stackConfig: config }) as ReactNode;
    (byTestId(view(), "stack-select-all")?.props.onClick as () => void)();
    void (runButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(resultCard(view())).toBeDefined());
    config = { ...config, combine: "median" };
    expect(String(resultCard(view())?.props.className)).toContain("opacity-60");
  });
});
