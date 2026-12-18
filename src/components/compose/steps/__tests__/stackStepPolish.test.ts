import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { WizardState } from "../../../../utils/wizard";
import type { StackResult } from "../../../../shared/types/stacking";

const wizard = vi.hoisted(() => ({
  state: null as WizardState | null,
  stackRun: null as { binId: string; startedAt: number; batch: null; token: number; files: string[] } | null,
}));

vi.mock("react", async (importOriginal) => (await import("../../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));
vi.mock("../../../../context/ComposeWizardContext", () => ({
  useComposeWizardContext: () => ({
    stackRun: wizard.stackRun,
    setStackRun: vi.fn(),
    finishStackRun: vi.fn(),
    getStackGeneration: () => 0,
    getState: () => wizard.state,
    stackDiscarded: {},
    recordStackOutcome: vi.fn(),
  }),
}));
vi.mock("../../../../services/stacking", () => ({ stackFrames: vi.fn(), drizzleFrames: vi.fn() }));
vi.mock("../../../../services/analysis", () => ({ analyzeSubframes: vi.fn() }));
vi.mock("../../../../services/progress", () => ({ cancelProgress: vi.fn() }));
vi.mock("../../../../infrastructure/tauri", () => ({ getOutputDir: vi.fn() }));
vi.mock("../../../../hooks/useProgress", () => ({
  useProgress: () => ({ active: false, percent: 0, stage: "", current: 0, total: 0, reset: () => {} }),
}));
vi.mock("../../../../hooks/useFileStore", () => ({ resolveEffectivePath: (path: string) => path }));

import { hooks } from "../../../../test/hookRuntime";
import { elementsOf, findElement, textOf } from "../../../../test/elementTree";
import { stackFrames } from "../../../../services/stacking";
import { cancelProgress } from "../../../../services/progress";
import { getOutputDir } from "../../../../infrastructure/tauri";
import { releaseStackProgress } from "../../../../utils/stackProgressLock";
import { INITIAL_STATE } from "../../../../utils/wizard";
import { companionPlanesLine } from "../../../../utils/stackingOutputs";
import StackStep from "../StackStep";

type StepProps = { state: WizardState; dispatch: () => void; onStacked: () => void };
const step = StackStep as unknown as (props: StepProps) => ReactNode;

const R = [1, 2, 3, 4, 5, 6, 7].map((n) => `/sx02/r_000${n}.fits`);
const G = [1, 2, 3].map((n) => `/sx02/g_000${n}.fits`);

const STACKED: StackResult = {
  png_path: "/out/stacked_r.png",
  fits_path: "/out/stacked_r.fits",
  dimensions: [8, 8],
  elapsed_ms: 50,
  frame_count: 7,
  rejected_pixels: 1234567,
};

function wizardState(extra: Partial<WizardState> = {}): WizardState {
  return {
    ...INITIAL_STATE,
    bins: INITIAL_STATE.bins.map((b) => ({ ...b, files: b.id === "r" ? R : b.id === "g" ? G : [] })),
    ...extra,
  };
}

function stepView(state: WizardState = wizardState()): () => ReactNode {
  wizard.state = state;
  return () => hooks.render(step, { state, dispatch: vi.fn(), onStacked: vi.fn() }) as ReactNode;
}

const stackableIds = () => wizardState().bins.filter((b) => b.files.length > 1).map((b) => b.id);
const buttonsNamed = (tree: ReactNode, name: string) => elementsOf(tree).filter((el) => el.type === "button" && textOf(el.props.children).trim() === name);
const spanWithText = (tree: ReactNode, text: string) => findElement(tree, (el) => el.type === "span" && textOf(el).trim() === text);
const cancelButton = (tree: ReactNode) => findElement(tree, (el) => el.type === "button" && el.props["aria-label"] === "Cancel stacking");
const rejectionControls = (tree: ReactNode) => findElement(tree, (el) => el.props.settings !== undefined && typeof el.props.onChange === "function");
const stackResult = (tree: ReactNode) => elementsOf(tree).filter((el) => el.type === "div" && textOf(el).includes("rejected px")).pop();

describe("compose Stack step channel line", () => {
  beforeEach(() => {
    hooks.mount();
    wizard.stackRun = null;
  });

  afterEach(() => hooks.mount());

  it("shows the neutral frame count while the stack matches the selection", () => {
    const view = stepView(wizardState({ stackedPaths: { r: "/out/r.fits" }, stackedFrom: { r: R } }));
    expect(spanWithText(view(), "7/7 frames")).toBeDefined();
  });

  it("says in amber how many frames the stack was built from when fewer are selected now", () => {
    const view = stepView(wizardState({
      stackedPaths: { r: "/out/r.fits" },
      stackedFrom: { r: R },
      excludedFiles: { r: [R[0], R[1]] },
    }));
    const line = spanWithText(view(), "Stack built from 7 frames, 5 selected: Re-stack");
    expect(line).toBeDefined();
    expect(String(line?.props.className)).toContain("text-amber");
  });

  it("says the stack came from another selection when the count is the same", () => {
    const view = stepView(wizardState({
      stackedPaths: { r: "/out/r.fits" },
      stackedFrom: { r: R.slice(0, 6) },
      excludedFiles: { r: [R[0]] },
    }));
    expect(spanWithText(view(), "Stack built from another frame selection: Re-stack")).toBeDefined();
  });
});

describe("compose Stack step while a channel stacks", () => {
  beforeEach(() => {
    hooks.mount();
    wizard.stackRun = null;
    vi.mocked(cancelProgress).mockReset().mockResolvedValue(true);
  });

  afterEach(() => {
    wizard.stackRun = null;
    hooks.mount();
  });

  it("disables Analyze for the channel that is stacking and leaves the others enabled", () => {
    const ids = stackableIds();
    wizard.stackRun = { binId: ids[0], startedAt: Date.now(), batch: null, token: 1, files: R };
    const view = stepView();
    expect(buttonsNamed(view(), "Analyze").map((b) => b.props.disabled)).toEqual(ids.map((id) => id === ids[0]));
  });

  it("offers Cancel as a text button and says Cancelling... until the run settles", () => {
    wizard.stackRun = { binId: "r", startedAt: Date.now(), batch: null, token: 1, files: R };
    const view = stepView();
    expect(textOf(cancelButton(view())).trim()).toBe("Cancel");
    (cancelButton(view())?.props.onClick as () => void)();
    expect(vi.mocked(cancelProgress)).toHaveBeenCalledTimes(1);
    expect(textOf(cancelButton(view())).trim()).toBe("Cancelling...");
    expect(cancelButton(view())?.props.disabled).toBe(true);
    wizard.stackRun = { binId: "g", startedAt: Date.now(), batch: null, token: 2, files: G };
    expect(textOf(cancelButton(view())).trim()).toBe("Cancel");
  });
});

describe("compose Stack step last result", () => {
  beforeEach(() => {
    hooks.mount();
    wizard.stackRun = null;
    vi.mocked(stackFrames).mockReset();
    vi.mocked(getOutputDir).mockReset().mockResolvedValue("C:/out");
  });

  afterEach(() => {
    for (const run of ["stack", "drizzle", "compose"] as const) releaseStackProgress(run);
    hooks.mount();
  });

  it("labels the result with the method it was made with and dims it once the settings change", async () => {
    vi.mocked(stackFrames).mockResolvedValue(STACKED);
    const view = stepView();
    (buttonsNamed(view(), "Stack")[0]?.props.onClick as () => void)();
    await vi.waitFor(() => expect(textOf(stackResult(view()))).toContain("Last stack (Sigma clipping, mean): 7 frames, 1,234,567 rejected px, 50ms"));
    expect(String(stackResult(view())?.props.className)).not.toContain("opacity-60");
    (rejectionControls(view())?.props.onChange as (c: Record<string, unknown>) => void)({ rejection: "min_max" });
    const tree = view();
    expect(String(stackResult(tree)?.props.className)).toContain("opacity-60");
    expect(textOf(stackResult(tree))).toContain("Settings changed since this stack.");
  });

  it("names the ERR and WHT planes written with the stack, in the words of the Stack and Drizzle cards", async () => {
    const planes: NonNullable<StackResult["companion_planes"]> = {
      error_extension: "ERR",
      weight_extension: "WHT",
      weight_kind: "ivar",
      dq_frames: 7,
      error_frames: 7,
      weight_frames: 0,
      excluded_pixels: 12,
    };
    vi.mocked(stackFrames).mockResolvedValue({ ...STACKED, companion_planes: planes });
    const view = stepView();
    (buttonsNamed(view(), "Stack")[0]?.props.onClick as () => void)();
    await vi.waitFor(() => expect(stackResult(view())).toBeDefined());
    const line = findElement(view(), (el) => el.props["data-companion-planes"] !== undefined);
    expect(textOf(line)).toBe(companionPlanesLine(planes));
  });

  it("adds no plane line to a stack that reports none", async () => {
    vi.mocked(stackFrames).mockResolvedValue(STACKED);
    const view = stepView();
    (buttonsNamed(view(), "Stack")[0]?.props.onClick as () => void)();
    await vi.waitFor(() => expect(stackResult(view())).toBeDefined());
    expect(findElement(view(), (el) => el.props["data-companion-planes"] !== undefined)).toBeUndefined();
  });
});
