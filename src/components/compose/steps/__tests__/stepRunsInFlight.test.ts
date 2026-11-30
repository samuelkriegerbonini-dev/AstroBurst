import { beforeEach, describe, expect, it, vi } from "vitest";
import { createElement, type FunctionComponent, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { WizardState } from "../../../../utils/wizard";
import type { WizardRunGuard } from "../../../../utils/wizardRunGuard";

const { captured, gate, stf } = vi.hoisted(() => ({
  captured: { clicks: {} as Record<string, () => Promise<unknown>>, guard: null as unknown, ctx: null as unknown },
  gate: { reject: (_reason: Error) => {}, promise: null as Promise<string> | null },
  stf: { shadow: 0, midtone: 0.5, highlight: 1 },
}));

vi.mock("react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react")>();
  const runtime = await import("../../../../test/hookRuntime");
  const faked = runtime.reactWithFakeHooks(actual) as typeof actual;
  function useReducer(reducer: (state: unknown, action: unknown) => unknown, init: unknown): [unknown, (action: unknown) => void] {
    if (!runtime.hooks.run.active) return (actual.useReducer as unknown as typeof useReducer)(reducer, init);
    const [state, setState] = faked.useState(init);
    return [state, (action) => setState((current: unknown) => reducer(current, action))];
  }
  return { ...faked, useReducer };
});

vi.mock("../../../../context/CompositeContext", () => ({
  useCompositeActions: () => ({
    clearComposite: vi.fn(async () => {}),
    setCompositePreviewUrl: vi.fn(),
    setCompositeStf: vi.fn(),
    setCompositeStfLinked: vi.fn(),
  }),
  useCompositeStf: () => ({
    compositeStfR: stf, compositeStfG: stf, compositeStfB: stf, compositeStfLinked: true,
    compositeAutoStfR: stf, compositeAutoStfG: stf, compositeAutoStfB: stf,
    wizardStfR: stf, wizardStfG: stf, wizardStfB: stf, wizardStfLinked: true,
  }),
  useCompositePreview: () => ({ compositeVersion: 0 }),
}));

vi.mock("../../../../context/WizardRunGuardContext", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../../../context/WizardRunGuardContext")>()),
  useWizardRunGuard: () => captured.guard,
}));

vi.mock("../../../../context/ComposeWizardContext", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../../../context/ComposeWizardContext")>()),
  useComposeWizardContext: () => captured.ctx,
}));

vi.mock("../../../../context/PreviewContext", () => ({
  useRenderActions: () => ({ currentFileKey: () => null, publishProcessed: vi.fn() }),
}));

vi.mock("../../../../services/progress", () => ({ cancelProgress: vi.fn(() => Promise.resolve(true)) }));

vi.mock("../../../../infrastructure/tauri", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../../../infrastructure/tauri")>()),
  getOutputDir: () => gate.promise,
  getExportDir: () => gate.promise,
  getPreviewUrl: (path: string) => Promise.resolve(`asset://${path}`),
}));

vi.mock("../../../../hooks/usePointingOverlap", () => ({ usePointingOverlap: () => ({ disjointPairs: [] }) }));
vi.mock("../../StfHistogram", () => ({ default: () => null }));
vi.mock("../../CropEditor", () => ({ default: () => null }));
vi.mock("../../CurveEditor", () => ({ default: () => null }));

vi.mock("../../../ui", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../../ui")>()),
  RunButton: (props: { label: string; onClick: () => Promise<unknown> }) => {
    captured.clicks[props.label] = props.onClick;
    return null;
  },
}));

import { hooks } from "../../../../test/hookRuntime";
import { elementsOf } from "../../../../test/elementTree";
import { ComposeWizardProvider, useComposeWizardContext } from "../../../../context/ComposeWizardContext";
import { INITIAL_STATE } from "../../../../utils/wizard";
import BlendStep from "../BlendStep";
import StretchStep from "../StretchStep";
import BackgroundStep from "../BackgroundStep";
import ColorBalanceStep from "../ColorBalanceStep";
import CropStep from "../CropStep";
import AdjustStep from "../AdjustStep";
import ExportStep from "../ExportStep";

type WizardContextValue = ReturnType<typeof useComposeWizardContext>;

function mountProvider(): WizardContextValue {
  const tree = hooks.render(ComposeWizardProvider, { children: null }) as ReactElement<{ value: WizardContextValue }>;
  captured.guard = elementsOf<{ value: unknown }>(tree)
    .map((el) => el.props.value)
    .find((v): v is WizardRunGuard => typeof (v as Partial<WizardRunGuard> | null)?.begin === "function") ?? null;
  captured.ctx = tree.props.value;
  return tree.props.value;
}

function readyState(): WizardState {
  const files: Record<string, string[]> = { ha: ["/h.fits"], oiii: ["/o.fits"] };
  return {
    ...INITIAL_STATE,
    bins: INITIAL_STATE.bins.map((b) => ({ ...b, files: files[b.id] ?? [] })),
    alignedPaths: { ha: "__wizard_ch_ha_aligned", oiii: "__wizard_ch_oiii_aligned" },
    compositeReady: true,
  };
}

function renderStep<P extends object>(component: FunctionComponent<P>, props: P): void {
  renderToStaticMarkup(createElement(component, props));
}

const STEPS: [string, () => void][] = [
  ["Crop", () => renderStep(CropStep, { state: readyState(), onCropped: vi.fn() })],
  ["Background", () => renderStep(BackgroundStep, { state: readyState(), onBackground: vi.fn() })],
  ["Color balance", () => renderStep(ColorBalanceStep, { state: readyState(), doneFiles: [], onWbChange: vi.fn(), onSpccFactors: vi.fn(), onScnrChange: vi.fn(), onResult: vi.fn(), onCompositeOp: vi.fn() })],
  ["Adjust", () => renderStep(AdjustStep, { state: readyState(), onResult: vi.fn() })],
  ["Blend", () => renderStep(BlendStep, { state: readyState(), files: [], onLevelMatchChange: vi.fn(), onLevelScales: vi.fn(), onWeightsChange: vi.fn(), onCompositeReady: vi.fn(), onCompositeOp: vi.fn() })],
  ["Stretch", () => renderStep(StretchStep, { state: readyState(), onStretchChange: vi.fn(), onMaskParams: vi.fn(), onResult: vi.fn(), onChannelOutput: vi.fn(), onCompositeOp: vi.fn() })],
  ["Export", () => renderStep(ExportStep, { state: readyState() })],
];

beforeEach(() => {
  hooks.mount();
  captured.clicks = {};
  captured.guard = null;
  captured.ctx = null;
  gate.promise = new Promise<string>((_resolve, reject) => { gate.reject = reject; });
  gate.promise.catch(() => {});
});

describe("the wizard sees every step run in flight", () => {
  it("counts a tracked run until it settles, whether it succeeds or fails", async () => {
    const ctx = mountProvider();
    expect(ctx.runsInFlight).toBe(0);
    let finish: (value: number) => void = () => {};
    const ok = ctx.trackRun(new Promise<number>((resolve) => { finish = resolve; }));
    const failed = ctx.trackRun(Promise.reject(new Error("disk full")));
    expect(mountProvider().runsInFlight).toBe(2);
    await expect(failed).rejects.toThrow("disk full");
    expect(mountProvider().runsInFlight).toBe(1);
    finish(7);
    await expect(ok).resolves.toBe(7);
    expect(mountProvider().runsInFlight).toBe(0);
  });

  it.each(STEPS)("counts the runs of the %s step while they are in flight", async (_name, render) => {
    mountProvider();
    render();
    const labels = Object.keys(captured.clicks);
    expect(labels.length).toBeGreaterThan(0);
    const runs = labels.map((label) => captured.clicks[label]());
    expect({ labels, inFlight: mountProvider().runsInFlight }).toEqual({ labels, inFlight: labels.length });
    gate.reject(new Error("no output folder"));
    await Promise.allSettled(runs);
    await vi.waitFor(() => expect(mountProvider().runsInFlight).toBe(0));
  });
});
