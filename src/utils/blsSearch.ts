import type { LightCurveDoc, LightCurveSource } from "../shared/types/lightCurve";
import type { BlsObjective, BlsResult } from "../shared/types/periodogram";
import { CSV_LINE_END } from "./catalogCsv";
import { exportEntries, provenanceLines, unitLines, withProvenance, type ProvenanceEntry } from "./csvProvenance";
import { parseDecimalText } from "./decimalText";
import { formatSignificant } from "./formatSignificant";
import { docTimeLabel } from "./lightCurveDoc";
import type { MeasurementLogDraft } from "./measurementLog";
import { fileBaseName } from "./values";

export const BLS_LONGEST_DURATION_DAYS = 0.3;
export const BLS_LONGEST_DURATION_SHARE = 0.1;
export const BLS_DURATION_RANGE_RATIO = 10;
export const BLS_MINIMUM_TRANSITS = 3;
export const BLS_PERIODS_PER_LONGEST_DURATION = 2;

const RANGE_DIGITS = 4;
const SHORTEST_PERIOD_ERROR = "shortest period must be a number of days above 0";
const LONGEST_PERIOD_ERROR = "longest period must be a number of days above 0";
const SHORTEST_DURATION_ERROR = "shortest duration must be a number of days above 0";
const LONGEST_DURATION_ERROR = "longest duration must be a number of days above 0";
const PERIOD_ORDER_ERROR = "the shortest period must be below the longest";
const DURATION_ORDER_ERROR = "the shortest duration must not exceed the longest";
const DURATION_PERIOD_ERROR = "the longest duration must be below the shortest period";
const BLS_METHOD = "box_least_squares";
const BLS_METHOD_TEXT = "box least squares";
const POWER_LABELS: Readonly<Record<BlsObjective, string>> = { likelihood: "log likelihood", snr: "depth signal to noise" };

export interface BlsTyped {
  minPeriod: number | null;
  maxPeriod: number | null;
  minDuration: number | null;
  maxDuration: number | null;
}

export interface BlsInputs {
  minPeriod: number;
  maxPeriod: number;
  minDuration: number;
  maxDuration: number;
}

export interface BlsSpan {
  baselineDays: number;
  cadenceDays: number;
}

export interface BlsDraft {
  minPeriod: string;
  maxPeriod: string;
  minDuration: string;
  maxDuration: string;
}

export interface BlsDraftInput {
  typed: BlsTyped;
  error: string | null;
}

export interface BlsCsvContext {
  fileName: string | null;
  series: string;
  timeName: string;
  valueName: string;
  exportedUtc?: string;
}

export interface BlsLogInput {
  doc: LightCurveDoc;
  valueName: string;
  result: BlsResult;
  typed: BlsTyped;
  fold: { periodDays: number; t0: number } | null;
}

const UNTYPED: BlsTyped = { minPeriod: null, maxPeriod: null, minDuration: null, maxDuration: null };

function medianOf(sorted: readonly number[]): number {
  const middle = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
}

function sortedFinite(time: readonly number[]): number[] {
  return time.filter((t) => Number.isFinite(t)).sort((a, b) => a - b);
}

export function medianSpacing(time: readonly number[]): number | null {
  const sorted = sortedFinite(time);
  const spacing: number[] = [];
  for (let i = 1; i < sorted.length; i++) {
    const step = sorted[i] - sorted[i - 1];
    if (step > 0) spacing.push(step);
  }
  return spacing.length === 0 ? null : medianOf(spacing.sort((a, b) => a - b));
}

export function seriesSpan(time: readonly number[]): BlsSpan | null {
  const cadenceDays = medianSpacing(time);
  if (cadenceDays === null) return null;
  const sorted = sortedFinite(time);
  return { baselineDays: sorted[sorted.length - 1] - sorted[0], cadenceDays };
}

export function blsAutomaticInputs(span: BlsSpan, typed: BlsTyped): BlsInputs {
  const maxPeriod = typed.maxPeriod ?? span.baselineDays / (BLS_MINIMUM_TRANSITS - 1);
  const belowShortestPeriod = typed.minPeriod === null ? Infinity : typed.minPeriod / BLS_PERIODS_PER_LONGEST_DURATION;
  const automaticLongest = Math.min(BLS_LONGEST_DURATION_DAYS, BLS_LONGEST_DURATION_SHARE * maxPeriod, belowShortestPeriod);
  const maxDuration = typed.maxDuration ?? (typed.minDuration === null ? automaticLongest : Math.max(automaticLongest, typed.minDuration));
  const minDuration = typed.minDuration ?? Math.min(maxDuration, Math.max(maxDuration / BLS_DURATION_RANGE_RATIO, span.cadenceDays));
  const minPeriod = typed.minPeriod ?? BLS_PERIODS_PER_LONGEST_DURATION * maxDuration;
  return { minPeriod, maxPeriod, minDuration, maxDuration };
}

function typedDays(text: string): number | null | undefined {
  if (text.trim() === "") return null;
  const value = parseDecimalText(text);
  return value !== null && value > 0 ? value : undefined;
}

function refused(error: string): BlsDraftInput {
  return { typed: UNTYPED, error };
}

export function blsInputsFromDraft(draft: BlsDraft): BlsDraftInput {
  const minPeriod = typedDays(draft.minPeriod);
  const maxPeriod = typedDays(draft.maxPeriod);
  const minDuration = typedDays(draft.minDuration);
  const maxDuration = typedDays(draft.maxDuration);
  if (minPeriod === undefined) return refused(SHORTEST_PERIOD_ERROR);
  if (maxPeriod === undefined) return refused(LONGEST_PERIOD_ERROR);
  if (minDuration === undefined) return refused(SHORTEST_DURATION_ERROR);
  if (maxDuration === undefined) return refused(LONGEST_DURATION_ERROR);
  if (minPeriod !== null && maxPeriod !== null && minPeriod >= maxPeriod) return refused(PERIOD_ORDER_ERROR);
  if (minDuration !== null && maxDuration !== null && minDuration > maxDuration) return refused(DURATION_ORDER_ERROR);
  if (minPeriod !== null && maxDuration !== null && maxDuration >= minPeriod) return refused(DURATION_PERIOD_ERROR);
  return { typed: { minPeriod, maxPeriod, minDuration, maxDuration }, error: null };
}

export function blsPowerLabel(objective: BlsObjective): string {
  return POWER_LABELS[objective];
}

function rangeDigits(value: number): string {
  return formatSignificant(value, RANGE_DIGITS);
}

export function blsRangeText(result: Pick<BlsResult, "min_period" | "max_period" | "n_periods" | "durations" | "min_duration" | "max_duration">): string {
  const periods = `Periods searched: ${rangeDigits(result.min_period)} to ${rangeDigits(result.max_period)} d in ${result.n_periods} steps`;
  const durations =
    result.durations.length === 1
      ? `1 duration of ${rangeDigits(result.min_duration)} d`
      : `${result.durations.length} durations from ${rangeDigits(result.min_duration)} to ${rangeDigits(result.max_duration)} d`;
  return `${periods}; ${durations}.`;
}

export function blsSourceFile(source: LightCurveSource): string | null {
  if (source.kind === "frames") return source.reference;
  if (source.kind === "table") return fileBaseName(source.path);
  return source.paths.length > 0 ? source.paths.map(fileBaseName).join("; ") : null;
}

function yesOrNo(answer: boolean): string {
  return answer ? "yes" : "no";
}

function searchEntries(result: BlsResult, context: BlsCsvContext): ProvenanceEntry[] {
  return [
    ["series", context.series],
    ["method", BLS_METHOD_TEXT],
    ["objective", result.objective],
    ["power", blsPowerLabel(result.objective)],
    ["weighted", yesOrNo(result.weighted)],
    ["assumed_error", result.assumed_error],
    ["n_points", result.n_points],
    ["n_dropped", result.n_dropped],
    ["n_periods", result.n_periods],
    ["min_period_d", result.min_period],
    ["max_period_d", result.max_period],
    ["frequency_step_per_day", result.frequency_step],
    ["frequency_factor", result.frequency_factor],
    ["durations_d", result.durations.join(" ")],
    ["oversample", result.oversample],
    ["best_period_d", result.best_period],
    ["best_mid_transit_time", result.best_transit_time],
    ["best_duration_d", result.best_duration],
    ["best_depth", result.best_depth],
    ["best_depth_err", result.best_depth_err],
    ["best_depth_snr", result.best_depth_snr],
    ["best_log_likelihood", result.best_log_likelihood],
    ["n_transits", result.n_transits],
    ["n_in_transit", result.n_in_transit],
    ["depth_odd", result.depth_odd],
    ["depth_odd_err", result.depth_odd_err],
    ["depth_even", result.depth_even],
    ["depth_even_err", result.depth_even_err],
    ["odd_even_mismatch_sigma", result.odd_even_mismatch_sigma],
    ["time", context.timeName],
    ["value", context.valueName],
    ...result.notes.map((note): ProvenanceEntry => ["note", note]),
    ...result.warnings.map((warning): ProvenanceEntry => ["warning", warning]),
  ];
}

export function blsCsvText(result: BlsResult, context: BlsCsvContext): string {
  const lines = [
    ...provenanceLines(exportEntries(context.fileName, context.exportedUtc)),
    ...provenanceLines(searchEntries(result, context)),
    ...unitLines({ period_d: "d" }),
  ];
  const rows = result.period.map((period, k) => `${period},${result.power[k]}`);
  const body = ["period_d,power", ...rows].map((line) => line + CSV_LINE_END).join("");
  return withProvenance(lines, body, CSV_LINE_END);
}

export function blsEntry(input: BlsLogInput): MeasurementLogDraft {
  const { doc, result, typed, fold } = input;
  return {
    kind: "periodogram",
    file: blsSourceFile(doc.source),
    image: `${result.n_points} points`,
    dq: "not_applied",
    unit: "d",
    source: JSON.stringify({ kind: "light_curve", doc: doc.label, from: doc.source }),
    params: {
      series: doc.label,
      quantity: input.valueName,
      time_scale: docTimeLabel(doc, 0),
      method: BLS_METHOD,
      objective: result.objective,
      weighted: result.weighted,
      min_period_days: typed.minPeriod,
      max_period_days: typed.maxPeriod,
      min_duration_days: typed.minDuration,
      max_duration_days: typed.maxDuration,
      frequency_factor: result.frequency_factor,
      oversample: result.oversample,
      fold_period_days: fold === null ? null : fold.periodDays,
      fold_epoch: fold === null ? null : fold.t0,
    },
    values: {
      best_period_days: result.best_period,
      best_power: result.best_power,
      mid_transit_time: result.best_transit_time,
      duration_days: result.best_duration,
      depth: result.best_depth,
      depth_err: result.best_depth_err,
      depth_snr: result.best_depth_snr,
      log_likelihood: result.best_log_likelihood,
      n_transits: result.n_transits,
      n_in_transit: result.n_in_transit,
      depth_odd: result.depth_odd,
      depth_odd_err: result.depth_odd_err,
      depth_even: result.depth_even,
      depth_even_err: result.depth_even_err,
      odd_even_mismatch_sigma: result.odd_even_mismatch_sigma,
      assumed_error: result.assumed_error,
      n_points: result.n_points,
      n_dropped: result.n_dropped,
      n_periods: result.n_periods,
      searched_min_period_days: result.min_period,
      searched_max_period_days: result.max_period,
      frequency_step_per_day: result.frequency_step,
      baseline_days: result.baseline_days,
    },
    notes: [...result.notes, ...result.warnings.map((warning) => `warning: ${warning}`), "periods, durations and times in days"],
  };
}
