import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { BlendWeight, WizardState } from "../../../utils/wizard";

const current = vi.hoisted(() => ({
  state: null as WizardState | null,
  stackRun: null as { binId: string } | null,
  alignRun: null as { running: boolean } | null,
  runsInFlight: 0,
}));

vi.mock("react", async (importOriginal) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));

vi.mock("../../../context/PreviewContext", () => ({
  useFileContext: () => ({ file: null }),
  useHistContext: () => ({ histData: null, stfParams: { shadow: 0, midtone: 0.5, highlight: 1 } }),
  useDoneFilesContext: () => ({ doneFiles: [] }),
  useNarrowbandContext: () => ({ narrowbandPalette: null, narrowbandFilters: [] }),
  useRenderActions: () => ({ forgetOutputs: () => {} }),
}));

vi.mock("../../../context/CompositeContext", () => ({
  useCompositeActions: () => ({
    setCompositePreviewUrl: vi.fn(),
    setCompositeAutoStf: vi.fn(),
    setCompositeStf: vi.fn(),
    setCompositeStfLinked: vi.fn(),
  }),
  useCompositeStf: () => ({}),
}));

vi.mock("../../../context/ComposeWizardContext", () => ({
  useComposeWizardContext: () => ({
    state: current.state,
    dispatch: vi.fn(),
    activeStep: "blend",
    setActiveStep: vi.fn(),
    setOutputForgetter: vi.fn(),
    setCompositeDims: vi.fn(),
    stackRun: current.stackRun,
    alignRun: current.alignRun,
    runsInFlight: current.runsInFlight,
  }),
  useWizardCompositeDims: () => null,
}));

import { hooks } from "../../../test/hookRuntime";
import { findElement, textOf } from "../../../test/elementTree";
import ComposeWizard from "../ComposeWizard";
import { INITIAL_STATE } from "../../../utils/wizard";
import { BLEND_WEIGHTS_CHANGED, blendWeightsSignature } from "../../../utils/blendWeights";

const FRAMES: Record<string, string[]> = { ha: ["/d/656nmos.fits"], oiii: ["/d/502nmos.fits"] };
const BLENDED: BlendWeight[] = [
  { channelId: "ha", r: 1, g: 0.2, b: 0 },
  { channelId: "oiii", r: 0, g: 0.8, b: 1 },
];

function wizardState(extra: Partial<WizardState> = {}): WizardState {
  return {
    ...INITIAL_STATE,
    bins: INITIAL_STATE.bins.map((b) => ({ ...b, files: FRAMES[b.id] ?? [] })),
    blendWeights: BLENDED,
    levelMatch: false,
    compositeReady: true,
    compositeHistory: { ...INITIAL_STATE.compositeHistory, signature: blendWeightsSignature(BLENDED, false) },
    completedSteps: { channels: true, blend: true },
    ...extra,
  };
}

const view = () => hooks.render(ComposeWizard as unknown as (props: Record<string, never>) => ReactNode, {}) as ReactNode;
const chip = (tree: ReactNode) => findElement(tree, (el) => el.type === "span" && textOf(el).trim().startsWith("composite ready"));
const chipText = (tree: ReactNode) => textOf(chip(tree)).trim();
const resetButton = (tree: ReactNode) => findElement(tree, (el) => el.type === "button" && el.props.onClick !== undefined && String(el.props.title ?? "").length > 0 && String(el.props["aria-label"] ?? "").includes("eset"));

beforeEach(() => {
  hooks.mount();
  current.stackRun = null;
  current.alignRun = null;
  current.runsInFlight = 0;
});

describe("Compose wizard composite chip", () => {
  it("says composite ready while the weights are the ones the composite was blended with", () => {
    current.state = wizardState();
    expect(chipText(view())).toBe("composite ready");
  });

  it("marks the chip when the weights changed after the last Blend", () => {
    current.state = wizardState({ blendWeights: [{ ...BLENDED[0], g: 0.5 }, BLENDED[1]] });
    const tree = view();
    expect(chipText(tree)).toBe("composite ready, weights changed");
    expect(chip(tree)?.props.title).toBe(BLEND_WEIGHTS_CHANGED);
  });

  it("marks the chip when Match levels changed after the last Blend", () => {
    current.state = wizardState({ levelMatch: true });
    expect(chipText(view())).toBe("composite ready, weights changed");
  });
});

describe("Compose wizard Reset while a step runs", () => {
  it("asks for a plain confirmation when nothing runs", () => {
    current.state = wizardState();
    (resetButton(view())?.props.onClick as () => void)();
    expect(textOf(resetButton(view()))).toBe("Reset all steps?");
  });

  it("warns that a stack is running before it resets", () => {
    current.state = wizardState();
    current.stackRun = { binId: "ha" };
    (resetButton(view())?.props.onClick as () => void)();
    const tree = view();
    expect(textOf(resetButton(tree))).toBe("A step is running: reset anyway?");
    expect(resetButton(tree)?.props["aria-label"]).toBe("Confirm resetting all wizard steps while a step is running");
  });

  it("warns that an alignment is running before it resets", () => {
    current.state = wizardState();
    current.alignRun = { running: true };
    (resetButton(view())?.props.onClick as () => void)();
    expect(textOf(resetButton(view()))).toBe("A step is running: reset anyway?");
  });

  it("warns that a step is running before it resets while any run the wizard tracks is in flight", () => {
    current.state = wizardState();
    current.runsInFlight = 1;
    (resetButton(view())?.props.onClick as () => void)();
    const tree = view();
    expect(textOf(resetButton(tree))).toBe("A step is running: reset anyway?");
    expect(resetButton(tree)?.props["aria-label"]).toBe("Confirm resetting all wizard steps while a step is running");
  });

  it("asks before it resets an untouched wizard while a tracked run is in flight", () => {
    current.state = { ...INITIAL_STATE };
    current.runsInFlight = 2;
    (resetButton(view())?.props.onClick as () => void)();
    expect(textOf(resetButton(view()))).toBe("A step is running: reset anyway?");
  });
});
