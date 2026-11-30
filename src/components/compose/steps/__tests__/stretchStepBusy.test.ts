import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import type { WizardState } from "../../../../utils/wizard";

const { stf } = vi.hoisted(() => ({ stf: { shadow: 0, midtone: 0.5, highlight: 1 } }));

vi.mock("react", async (importOriginal) => (await import("../../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));

vi.mock("../../../../context/CompositeContext", () => ({
  useCompositeActions: () => ({ setCompositeStf: vi.fn(), setCompositeStfLinked: vi.fn() }),
  useCompositeStf: () => ({
    compositeStfR: stf, compositeStfG: stf, compositeStfB: stf, compositeStfLinked: true,
    compositeAutoStfR: stf, compositeAutoStfG: stf, compositeAutoStfB: stf,
    wizardStfR: stf, wizardStfG: stf, wizardStfB: stf, wizardStfLinked: true,
  }),
  useCompositePreview: () => ({ compositeVersion: 0 }),
}));

vi.mock("../../../../context/WizardRunGuardContext", () => ({
  useWizardRunGuard: () => ({ begin: () => () => true, beginComposite: () => () => true, discardLateComposite: () => {}, trackRun: <T>(run: Promise<T>) => run }),
}));

vi.mock("../../../../context/PreviewContext", () => ({
  useRenderActions: () => ({ currentFileKey: () => null, publishProcessed: vi.fn() }),
}));

vi.mock("../../../../infrastructure/tauri", () => ({
  getOutputDir: vi.fn(() => new Promise(() => {})),
  getPreviewUrl: (path: string) => Promise.resolve(`asset://${path}`),
}));

vi.mock("../../StfHistogram", () => ({ default: () => null }));

import { hooks } from "../../../../test/hookRuntime";
import { findElement, textOf } from "../../../../test/elementTree";
import { getOutputDir } from "../../../../infrastructure/tauri";
import { INITIAL_STATE } from "../../../../utils/wizard";
import StretchStep from "../StretchStep";

type StepProps = Parameters<typeof StretchStep>[0];
const step = StretchStep as unknown as (props: StepProps) => ReactNode;

function blendedState(): WizardState {
  return {
    ...INITIAL_STATE,
    bins: INITIAL_STATE.bins.map((b) => ({ ...b, files: b.id === "ha" ? ["/d/656nmos.fits"] : b.id === "oiii" ? ["/d/502nmos.fits"] : [] })),
    compositeReady: true,
    stretchMode: "arcsinh",
  };
}

function stepView(): () => ReactNode {
  const props = {
    state: blendedState(),
    onStretchChange: vi.fn(),
    onMaskParams: vi.fn(),
    onResult: vi.fn(),
    onChannelOutput: vi.fn(),
    onCompositeOp: vi.fn(),
  } as unknown as StepProps;
  return () => hooks.render(step, props) as ReactNode;
}

const stretchButton = (tree: ReactNode) => findElement(tree, (el) => el.props.runningLabel === "Stretching...");
const starsButton = (tree: ReactNode) => findElement(tree, (el) => el.props.runningLabel === "Removing stars...");
const openStarRemoval = (tree: ReactNode) =>
  (findElement(tree, (el) => el.type === "button" && textOf(el).includes("Star Removal (experimental)"))?.props.onClick as () => void)();

describe("compose Stretch step runs that rewrite the composite", () => {
  beforeEach(() => {
    hooks.mount();
    vi.mocked(getOutputDir).mockClear();
  });

  it("disables Remove Stars while a stretch runs", async () => {
    const view = stepView();
    openStarRemoval(view());
    expect(starsButton(view())?.props.disabled).toBeFalsy();
    void (stretchButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(vi.mocked(getOutputDir)).toHaveBeenCalledTimes(1));
    const tree = view();
    expect(stretchButton(tree)?.props.running).toBe(true);
    expect(starsButton(tree)?.props.disabled).toBe(true);
  });

  it("disables the stretch button while star removal runs", async () => {
    const view = stepView();
    openStarRemoval(view());
    expect(stretchButton(view())?.props.disabled).toBeFalsy();
    void (starsButton(view())?.props.onClick as () => Promise<void>)();
    await vi.waitFor(() => expect(vi.mocked(getOutputDir)).toHaveBeenCalledTimes(1));
    const tree = view();
    expect(starsButton(tree)?.props.running).toBe(true);
    expect(stretchButton(tree)?.props.disabled).toBe(true);
  });
});
