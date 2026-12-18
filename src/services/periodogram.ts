import { typedInvoke } from "../infrastructure/tauri";
import type { BlsOptions, BlsResult, PeriodogramOptions, PeriodogramResult } from "../shared/types/periodogram";

export type PeriodogramUpperLimit = "given" | "cadence_nyquist" | "five_mean_nyquist";

export interface PeriodogramSearch extends PeriodogramResult {
  first_frequency: number;
  last_frequency: number;
  upper_limit: PeriodogramUpperLimit;
  cadence_days: number | null;
}

export function lightCurvePeriodogram(
  time: number[],
  value: number[],
  err: number[] | null,
  options: PeriodogramOptions = {},
): Promise<PeriodogramSearch> {
  return typedInvoke<PeriodogramSearch>("light_curve_periodogram_cmd", {
    time,
    value,
    err,
    minFrequency: options.minFrequency ?? null,
    maxFrequency: options.maxFrequency ?? null,
    samplesPerPeak: options.samplesPerPeak ?? null,
  });
}

export function lightCurveBls(time: number[], value: number[], err: number[] | null, options: BlsOptions = {}): Promise<BlsResult> {
  return typedInvoke<BlsResult>("light_curve_bls_cmd", {
    time,
    value,
    err,
    minPeriod: options.minPeriod ?? null,
    maxPeriod: options.maxPeriod ?? null,
    minDuration: options.minDuration ?? null,
    maxDuration: options.maxDuration ?? null,
    objective: options.objective ?? null,
    frequencyFactor: options.frequencyFactor ?? null,
    oversample: options.oversample ?? null,
  });
}
