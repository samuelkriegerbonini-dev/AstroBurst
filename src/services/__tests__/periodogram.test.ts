import { describe, it, expect, beforeEach, vi } from "vitest";

const { typedInvokeMock } = vi.hoisted(() => ({ typedInvokeMock: vi.fn() }));

vi.mock("../../infrastructure/tauri", () => ({
  typedInvoke: typedInvokeMock,
  withPreview: vi.fn(),
  getOutputDir: vi.fn(),
  getPreviewUrl: vi.fn(),
}));

import { lightCurveBls, lightCurvePeriodogram } from "../periodogram";
import type { BlsResult, PeriodogramResult } from "../../shared/types/periodogram";

const RESULT: PeriodogramResult = {
  frequency: [0.25, 0.5],
  power: [0.1, 0.9],
  best_frequency: 0.5,
  best_period: 2,
  best_power: 0.9,
  n_points: 4,
  n_dropped: 0,
  n_frequencies: 2,
  baseline_days: 3,
  frequency_step: 0.25,
  normalization: "standard",
  weighted: false,
  false_alarm_probability: 0.4,
  fap_method: "baluev",
  notes: ["equal weights"],
  warnings: [],
  elapsed_ms: 1,
};

describe("lightCurvePeriodogram", () => {
  beforeEach(() => typedInvokeMock.mockReset());

  it("pins light_curve_periodogram_cmd with nulls for absent options", async () => {
    typedInvokeMock.mockResolvedValue(RESULT);
    const res = await lightCurvePeriodogram([0, 1, 2, 3], [1, 2, 1, 2], null);
    expect(typedInvokeMock).toHaveBeenCalledWith("light_curve_periodogram_cmd", {
      time: [0, 1, 2, 3],
      value: [1, 2, 1, 2],
      err: null,
      minFrequency: null,
      maxFrequency: null,
      samplesPerPeak: null,
    });
    expect(res).toBe(RESULT);
  });

  it("forwards errors and the grid options", async () => {
    typedInvokeMock.mockResolvedValue(RESULT);
    await lightCurvePeriodogram([0, 1, 2, 3], [1, 2, 1, 2], [0.1, 0.1, 0.1, 0.1], {
      minFrequency: 0.2,
      maxFrequency: 0.5,
      samplesPerPeak: 10,
    });
    expect(typedInvokeMock).toHaveBeenCalledWith("light_curve_periodogram_cmd", {
      time: [0, 1, 2, 3],
      value: [1, 2, 1, 2],
      err: [0.1, 0.1, 0.1, 0.1],
      minFrequency: 0.2,
      maxFrequency: 0.5,
      samplesPerPeak: 10,
    });
  });
});

describe("lightCurveBls", () => {
  beforeEach(() => typedInvokeMock.mockReset());

  const BLS = { best_period: 2 } as BlsResult;

  it("pins light_curve_bls_cmd with nulls for absent options", async () => {
    typedInvokeMock.mockResolvedValue(BLS);
    const res = await lightCurveBls([0, 1, 2, 3], [1, 0.9, 1, 1], null);
    expect(typedInvokeMock).toHaveBeenCalledWith("light_curve_bls_cmd", {
      time: [0, 1, 2, 3],
      value: [1, 0.9, 1, 1],
      err: null,
      minPeriod: null,
      maxPeriod: null,
      minDuration: null,
      maxDuration: null,
      objective: null,
      frequencyFactor: null,
      oversample: null,
    });
    expect(res).toBe(BLS);
  });

  it("forwards errors, the ranges and the objective", async () => {
    typedInvokeMock.mockResolvedValue(BLS);
    await lightCurveBls([0, 1, 2, 3], [1, 0.9, 1, 1], [0.1, 0.1, 0.1, 0.1], {
      minPeriod: 0.5,
      maxPeriod: 1.5,
      minDuration: 0.04,
      maxDuration: 0.2,
      objective: "snr",
      frequencyFactor: 2,
      oversample: 5,
    });
    expect(typedInvokeMock).toHaveBeenCalledWith("light_curve_bls_cmd", {
      time: [0, 1, 2, 3],
      value: [1, 0.9, 1, 1],
      err: [0.1, 0.1, 0.1, 0.1],
      minPeriod: 0.5,
      maxPeriod: 1.5,
      minDuration: 0.04,
      maxDuration: 0.2,
      objective: "snr",
      frequencyFactor: 2,
      oversample: 5,
    });
  });
});
