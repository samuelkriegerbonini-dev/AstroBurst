import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  blsAutomaticInputs,
  blsCsvText,
  blsEntry,
  blsInputsFromDraft,
  blsPowerLabel,
  blsRangeText,
  blsSourceFile,
  medianSpacing,
  seriesSpan,
} from "../blsSearch";
import { measurementLogCsv } from "../measurementLog";
import type { BlsResult } from "../../shared/types/periodogram";
import type { LightCurveDoc } from "../../shared/types/lightCurve";

function fixture(relative: string): Record<string, unknown> {
  return JSON.parse(readFileSync(fileURLToPath(new URL(`../../../src-tauri/tests/fixtures/${relative}`, import.meta.url)), "utf8"));
}

const NONE = { minPeriod: null, maxPeriod: null, minDuration: null, maxDuration: null };

const RESULT: BlsResult = {
  period: [1.9, 2.0, 2.1],
  power: [10.5, 120.25, 9.75],
  best_period: 2.0,
  best_power: 120.25,
  best_transit_time: 2460310.37,
  best_duration: 0.12,
  best_depth: 0.0101,
  best_depth_err: 0.00042,
  best_depth_snr: 24.05,
  best_log_likelihood: 120.25,
  n_transits: 6,
  n_in_transit: 36,
  transit_times: [2460310.37, 2460312.37],
  per_transit_count: [6, 6],
  depth_odd: 0.0102,
  depth_odd_err: 0.0006,
  depth_even: 0.01,
  depth_even_err: 0.0006,
  odd_even_mismatch_sigma: 0.24,
  n_points: 600,
  n_dropped: 0,
  n_periods: 3,
  baseline_days: 11.98,
  cadence_days: 0.02,
  min_period: 1.9,
  max_period: 2.1,
  min_duration: 0.02,
  max_duration: 0.15,
  frequency_step: 0.025,
  frequency_factor: 1,
  durations: [0.02, 0.15],
  oversample: 10,
  objective: "likelihood",
  weighted: false,
  assumed_error: 0.0006,
  notes: ["note a", "note b"],
  warnings: ["warning a"],
  elapsed_ms: 4,
};

const DOC: LightCurveDoc = {
  id: "v",
  label: "target T",
  quantity: "flux",
  unit: "Jy",
  timeScale: "bjd_tdb",
  time: [2460310, 2460311],
  value: [1, 1],
  err: [0.001, 0.001],
  pointRef: [0, 1],
  flags: [[], []],
  source: { kind: "table", path: "C:/d/curve.csv", time_column: "t", value_column: "f" },
  notes: [],
};

describe("BLS automatic inputs", () => {
  it("medianSpacing ignores repeated times and order, as the backend does", () => {
    expect(medianSpacing([3, 1, 2, 2, 7])).toBe(1);
    expect(medianSpacing([0, 1, 3, 6, 10])).toBe(2.5);
    expect(medianSpacing([4, 4])).toBeNull();
    expect(medianSpacing([])).toBeNull();
    expect(seriesSpan([4, 4])).toBeNull();
    expect(seriesSpan([2, 0, 1, Number.NaN])).toEqual({ baselineDays: 2, cadenceDays: 1 });
  });

  it("the rule follows typed values exactly as the backend test pins it", () => {
    const tess = { baselineDays: 27, cadenceDays: 0.0013889 };
    expect(blsAutomaticInputs(tess, NONE)).toEqual({ minPeriod: 0.6, maxPeriod: 13.5, minDuration: 0.3 / 10, maxDuration: 0.3 });
    expect(blsAutomaticInputs(tess, { ...NONE, minPeriod: 0.3 })).toEqual({ minPeriod: 0.3, maxPeriod: 13.5, minDuration: 0.15 / 10, maxDuration: 0.15 });
    expect(blsAutomaticInputs(tess, { ...NONE, minDuration: 0.5 })).toEqual({ minPeriod: 1, maxPeriod: 13.5, minDuration: 0.5, maxDuration: 0.5 });
    expect(blsAutomaticInputs({ baselineDays: 100, cadenceDays: 0.5 }, NONE)).toEqual({ minPeriod: 0.6, maxPeriod: 50, minDuration: 0.3, maxDuration: 0.3 });
    expect(blsAutomaticInputs(tess, { ...NONE, maxPeriod: 5, maxDuration: 0.2 })).toEqual({ minPeriod: 0.4, maxPeriod: 5, minDuration: 0.2 / 10, maxDuration: 0.2 });
  });

  it("the automatic inputs of WD 1856+534 b equal those the oracle and the backend use", () => {
    const series = fixture("lightcurve/e1_white_light.json") as { bmjd_tdb: number[] };
    const golden = fixture("period_search/bls_astropy.json") as { cases: { name: string; durations: number[]; app_defaults?: Record<string, number> }[] };
    const real = golden.cases.find((c) => c.name === "wd1856_e1")!;
    const span = seriesSpan(series.bmjd_tdb)!;
    expect(span.baselineDays).toBe(real.app_defaults!.baseline);
    expect(span.cadenceDays).toBe(real.app_defaults!.cadence);
    const automatic = blsAutomaticInputs(span, NONE);
    expect(automatic.maxPeriod).toBe(real.app_defaults!.longest_period);
    expect(automatic.minPeriod).toBe(real.app_defaults!.shortest_period);
    expect(automatic.minDuration).toBe(real.durations[0]);
    expect(Math.abs(automatic.maxDuration / real.durations[real.durations.length - 1] - 1)).toBeLessThan(1e-12);
  });
});

describe("BLS inputs from the fields", () => {
  it("blank fields are automatic and typed ones are days above 0 in order", () => {
    expect(blsInputsFromDraft({ minPeriod: "", maxPeriod: " ", minDuration: "", maxDuration: "" })).toEqual({ typed: NONE, error: null });
    expect(blsInputsFromDraft({ minPeriod: "0.5", maxPeriod: "10", minDuration: "0.04", maxDuration: " 0.2 " })).toEqual({
      typed: { minPeriod: 0.5, maxPeriod: 10, minDuration: 0.04, maxDuration: 0.2 },
      error: null,
    });
    const refused = (draft: Partial<Record<"minPeriod" | "maxPeriod" | "minDuration" | "maxDuration", string>>) =>
      blsInputsFromDraft({ minPeriod: "", maxPeriod: "", minDuration: "", maxDuration: "", ...draft });
    expect(refused({ minPeriod: "0" })).toEqual({ typed: NONE, error: "shortest period must be a number of days above 0" });
    expect(refused({ maxPeriod: "x" })).toEqual({ typed: NONE, error: "longest period must be a number of days above 0" });
    expect(refused({ minDuration: "-1" })).toEqual({ typed: NONE, error: "shortest duration must be a number of days above 0" });
    expect(refused({ maxDuration: "0" })).toEqual({ typed: NONE, error: "longest duration must be a number of days above 0" });
    expect(refused({ minPeriod: "5", maxPeriod: "5" }).error).toBe("the shortest period must be below the longest");
    expect(refused({ minDuration: "0.3", maxDuration: "0.2" }).error).toBe("the shortest duration must not exceed the longest");
    expect(refused({ minPeriod: "0.2", maxDuration: "0.2" }).error).toBe("the longest duration must be below the shortest period");
  });
});

describe("BLS result text, CSV and log entry", () => {
  it("the power label follows the objective", () => {
    expect(blsPowerLabel("likelihood")).toBe("log likelihood");
    expect(blsPowerLabel("snr")).toBe("depth signal to noise");
  });

  it("the range text states the searched periods and durations", () => {
    expect(blsRangeText(RESULT)).toBe("Periods searched: 1.9 to 2.1 d in 3 steps; 2 durations from 0.02 to 0.15 d.");
  });

  it("the source file is the table, the frames reference or the series files", () => {
    expect(blsSourceFile(DOC.source)).toBe("curve.csv");
    expect(blsSourceFile({ kind: "frames", reference: "f0.fits", target: "T", comps: [] })).toBe("f0.fits");
  });

  it("the CSV carries the provenance, the best box and the power per period", () => {
    const text = blsCsvText(RESULT, { fileName: "curve.csv", series: "target T", timeName: "BJD_TDB", valueName: "flux (Jy)", exportedUtc: "2026-12-18T10:00:00.000Z" });
    const lines = text.split("\r\n");
    expect(lines[0]).toMatch(/^# software: AstroBurst /);
    expect(lines.slice(1, 3)).toEqual(["# exported_utc: 2026-12-18T10:00:00.000Z", "# file: curve.csv"]);
    for (const line of [
      "# series: target T",
      "# method: box least squares",
      "# objective: likelihood",
      "# power: log likelihood",
      "# weighted: no",
      "# assumed_error: 0.0006",
      "# n_points: 600",
      "# n_periods: 3",
      "# min_period_d: 1.9",
      "# max_period_d: 2.1",
      "# frequency_step_per_day: 0.025",
      "# frequency_factor: 1",
      "# durations_d: 0.02 0.15",
      "# oversample: 10",
      "# best_period_d: 2",
      "# best_mid_transit_time: 2460310.37",
      "# best_duration_d: 0.12",
      "# best_depth: 0.0101",
      "# best_depth_err: 0.00042",
      "# best_depth_snr: 24.05",
      "# best_log_likelihood: 120.25",
      "# n_transits: 6",
      "# n_in_transit: 36",
      "# depth_odd: 0.0102",
      "# depth_even: 0.01",
      "# odd_even_mismatch_sigma: 0.24",
      "# time: BJD_TDB",
      "# value: flux (Jy)",
      "# note: note a",
      "# warning: warning a",
      "# unit period_d: d",
    ]) {
      expect(lines).toContain(line);
    }
    const header = lines.indexOf("period_d,power");
    expect(header).toBeGreaterThan(0);
    expect(lines.slice(header + 1)).toEqual(["1.9,10.5", "2,120.25", "2.1,9.75", ""]);
    expect(lines.slice(0, header).every((line) => line.startsWith("# "))).toBe(true);
  });

  it("the log entry records the method, the typed inputs and the best box", () => {
    const fold = { periodDays: 2, t0: 2460310.37 };
    const entry = blsEntry({ doc: DOC, valueName: "flux (Jy)", result: RESULT, typed: { ...NONE, maxPeriod: 2.1 }, fold });
    expect(entry.kind).toBe("periodogram");
    expect(entry.file).toBe("curve.csv");
    expect(entry.image).toBe("600 points");
    expect(entry.dq).toBe("not_applied");
    expect(entry.unit).toBe("d");
    expect(JSON.parse(entry.source)).toEqual({ kind: "light_curve", doc: "target T", from: DOC.source });
    expect(entry.params).toEqual({
      series: "target T",
      quantity: "flux (Jy)",
      time_scale: "BJD_TDB",
      method: "box_least_squares",
      objective: "likelihood",
      weighted: false,
      min_period_days: null,
      max_period_days: 2.1,
      min_duration_days: null,
      max_duration_days: null,
      frequency_factor: 1,
      oversample: 10,
      fold_period_days: 2,
      fold_epoch: 2460310.37,
    });
    expect(entry.values).toEqual({
      best_period_days: 2,
      best_power: 120.25,
      mid_transit_time: 2460310.37,
      duration_days: 0.12,
      depth: 0.0101,
      depth_err: 0.00042,
      depth_snr: 24.05,
      log_likelihood: 120.25,
      n_transits: 6,
      n_in_transit: 36,
      depth_odd: 0.0102,
      depth_odd_err: 0.0006,
      depth_even: 0.01,
      depth_even_err: 0.0006,
      odd_even_mismatch_sigma: 0.24,
      assumed_error: 0.0006,
      n_points: 600,
      n_dropped: 0,
      n_periods: 3,
      searched_min_period_days: 1.9,
      searched_max_period_days: 2.1,
      frequency_step_per_day: 0.025,
      baseline_days: 11.98,
    });
    expect(entry.notes).toEqual(["note a", "note b", "warning: warning a", "periods, durations and times in days"]);
    const csv = measurementLogCsv([{ ...entry, id: "1", timestamp_utc: "2026-12-18T10:00:00Z" }]);
    expect(csv).toContain("p_method");
    expect(csv).toContain("box_least_squares");
  });
});
