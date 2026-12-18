import type { TimeSeriesResult } from "../shared/types/analysis";
import type { LightCurveQuantity, LightCurveTrendSeries, LightCurveWindow } from "../shared/types/lightCurve";
import type { BlsResult } from "../shared/types/periodogram";
import type {
  TransitFitRequest,
  TransitFitResult,
  TransitKind,
  TransitParameterInput,
  TransitParameterName,
} from "../shared/types/transit";
import { parseDecimalText } from "./decimalText";
import { MAG_ERR_EXACT, relativeFlux } from "./lightCurveAnalysis";
import type { LightCurveModel } from "./lightCurveViewModel";
import { medianOf } from "./measurementLog";
import { isFiniteNumber } from "./values";

export interface TransitTrendOption {
  name: string;
  label: string;
  unit: string;
  values: number[];
  problem: string | null;
}

export interface TransitFitInput {
  time: number[];
  flux: number[];
  err: number[] | null;
  pointIndex: number[];
  trendOptions?: TransitTrendOption[];
}

export type TransitDraftName = "t0" | "rp" | "a_rs" | "b" | "u1" | "u2" | "flux_ratio";

export interface TransitParameterDraft {
  text: string;
  free: boolean;
}

export interface TransitFitSetup {
  kind: TransitKind;
  period: string;
  t0: TransitParameterDraft;
  rp: TransitParameterDraft;
  a_rs: TransitParameterDraft;
  b: TransitParameterDraft;
  u1: TransitParameterDraft;
  u2: TransitParameterDraft;
  flux_ratio: TransitParameterDraft;
  baselineOrder: 0 | 1 | 2;
  scaleErrors: boolean;
  trends: readonly string[];
}

function frozenDraft(text: string, free: boolean): TransitParameterDraft {
  return Object.freeze({ text, free });
}

export const DEFAULT_TRANSIT_FIT_SETUP: TransitFitSetup = Object.freeze({
  kind: "transit",
  period: "",
  t0: frozenDraft("", true),
  rp: frozenDraft("", true),
  a_rs: frozenDraft("", true),
  b: frozenDraft("", true),
  u1: frozenDraft("0", false),
  u2: frozenDraft("0", false),
  flux_ratio: frozenDraft("0.001", true),
  baselineOrder: 1,
  scaleErrors: false,
  trends: Object.freeze([]),
});

const TRANSIT_DRAFT_NAMES: readonly TransitDraftName[] = Object.freeze(["t0", "rp", "a_rs", "b", "u1", "u2"]);
const ECLIPSE_DRAFT_NAMES: readonly TransitDraftName[] = Object.freeze(["t0", "rp", "a_rs", "b", "flux_ratio"]);

const DRAFT_LABELS: Record<TransitDraftName, string> = {
  t0: "mid-transit time",
  rp: "Rp/Rs",
  a_rs: "a/Rs",
  b: "impact parameter b",
  u1: "limb darkening u1",
  u2: "limb darkening u2",
  flux_ratio: "planet/star flux ratio",
};

const START_RADIUS_RATIO = 0.1;
const START_IMPACT = 0.3;
const START_FLUX_RATIO = 0.001;
const UNUSED_PARAMETER: TransitParameterInput = Object.freeze({ value: 0, free: false });

export function transitDraftNames(kind: TransitKind): readonly TransitDraftName[] {
  return kind === "eclipse" ? ECLIPSE_DRAFT_NAMES : TRANSIT_DRAFT_NAMES;
}

export function transitDraftLabel(name: TransitDraftName, kind: TransitKind): string {
  return name === "t0" && kind === "eclipse" ? "mid-eclipse time" : DRAFT_LABELS[name];
}

function usableError(value: number | null): value is number {
  return isFiniteNumber(value) && value > 0;
}

const SKY_UNIT = "sky unit";

export function frameTrendSeries(result: TimeSeriesResult, starIdx: number): LightCurveTrendSeries[] {
  const frames = result.frames;
  const star = (pick: (target: NonNullable<(typeof frames)[number]["targets"][number]>) => number | null | undefined) =>
    frames.map((frame) => {
      const target = frame.skipped === null ? frame.targets[starIdx] : null;
      const value = target ? pick(target) : null;
      return isFiniteNumber(value) ? value : null;
    });
  const airmass = frames.map((frame) => {
    const computed = frame.geometry?.airmass_computed;
    return isFiniteNumber(frame.airmass) ? frame.airmass : isFiniteNumber(computed) ? computed : null;
  });
  return [
    { name: "airmass", label: "airmass", unit: "airmass", values: airmass },
    { name: "x", label: "x position", unit: "px", values: star((target) => target.x) },
    { name: "y", label: "y position", unit: "px", values: star((target) => target.y) },
    { name: "fwhm", label: "FWHM", unit: "px", values: star((target) => target.fwhm) },
    { name: "sky", label: "sky", unit: SKY_UNIT, values: star((target) => target.bg_mean) },
  ];
}

function trendOption(series: LightCurveTrendSeries, pointIndex: readonly number[]): TransitTrendOption {
  const { name, label, unit } = series;
  const picked = pointIndex.map((i) => series.values[i]);
  const values = picked.filter(isFiniteNumber);
  const missing = picked.length - values.length;
  const unusable = (problem: string): TransitTrendOption => ({ name, label, unit, values: [], problem });
  if (values.length === 0) return unusable(`${label} has no value at the kept points`);
  if (missing > 0) return unusable(`${label} has no value at ${missing} of the ${picked.length} kept points`);
  if (Math.min(...values) === Math.max(...values)) return unusable(`${label} is the same at every kept point`);
  return { name, label, unit, values, problem: null };
}

export function selectedTrendOptions(input: TransitFitInput, setup: TransitFitSetup): TransitTrendOption[] {
  return (input.trendOptions ?? []).filter((option) => setup.trends.includes(option.name));
}

export function offeredTrendOptions(input: TransitFitInput, setup: TransitFitSetup): TransitTrendOption[] {
  return (input.trendOptions ?? []).filter((option) => option.problem === null || setup.trends.includes(option.name));
}

export function setupWithTrend(setup: TransitFitSetup, name: string, on: boolean): TransitFitSetup {
  const others = setup.trends.filter((other) => other !== name);
  return { ...setup, trends: on ? [...others, name] : others };
}

export function transitFitInput(model: LightCurveModel): TransitFitInput {
  const { doc, state } = model;
  const curve =
    doc.quantity === "diff_mag"
      ? relativeFlux(doc.value, doc.err, doc.magErrFactor ?? MAG_ERR_EXACT)
      : { flux: doc.value, err: doc.err };
  const time: number[] = [];
  const flux: number[] = [];
  const errors: (number | null)[] = [];
  const pointIndex: number[] = [];
  for (let i = 0; i < state.length; i++) {
    const t = doc.time[i];
    const f = curve.flux[i];
    if (state[i] !== "kept" || !isFiniteNumber(t) || !isFiniteNumber(f)) continue;
    time.push(t);
    flux.push(f);
    errors.push(curve.err[i]);
    pointIndex.push(i);
  }
  const fitted = { time, flux, err: errors.length > 0 && errors.every(usableError) ? errors : null, pointIndex };
  if (doc.trendTerms === undefined || doc.trendTerms.length === 0) return fitted;
  return { ...fitted, trendOptions: doc.trendTerms.map((series) => trendOption(series, pointIndex)) };
}

export function transitFitSignature(input: TransitFitInput): string {
  const { time, flux, err } = input;
  const n = time.length;
  const sum = flux.reduce((total, value) => total + value, 0);
  return `${n}|${time[0] ?? ""}|${time[n - 1] ?? ""}|${sum.toPrecision(12)}|${err ? "e" : "n"}`;
}

export interface TransitRequestInput {
  request: TransitFitRequest | null;
  error: string | null;
}

function refused(error: string): TransitRequestInput {
  return { request: null, error };
}

export function transitFitRequest(input: TransitFitInput, setup: TransitFitSetup, offset: number): TransitRequestInput {
  const n = input.time.length;
  if (n === 0) return refused("no kept point to fit");
  if (setup.period.trim() === "") return refused("type the period in days: it is given, never fitted");
  const period = parseDecimalText(setup.period);
  if (period === null || period <= 0) return refused("period must be a number of days above 0");
  const names = transitDraftNames(setup.kind);
  const typed = new Map<TransitDraftName, TransitParameterInput>();
  for (const name of names) {
    const draft = setup[name];
    const label = transitDraftLabel(name, setup.kind);
    if (draft.text.trim() === "") return refused(`${label} needs a value`);
    const value = parseDecimalText(draft.text);
    if (value === null) return refused(`${label} is not a number`);
    typed.set(name, { value: name === "t0" ? value + offset : value, free: draft.free });
  }
  const trends = selectedTrendOptions(input, setup);
  const blocked = trends.find((option) => option.problem !== null);
  if (blocked !== undefined) return refused(`${blocked.problem}: untick the trend term or leave those points out`);
  const k = names.filter((name) => setup[name].free).length + setup.baselineOrder + 1 + trends.length;
  if (n <= k) return refused(`${n} points for ${k} free parameters: the fit needs more points than free parameters`);
  const parameter = (name: TransitDraftName): TransitParameterInput => typed.get(name) ?? UNUSED_PARAMETER;
  return {
    request: {
      kind: setup.kind,
      time: input.time,
      flux: input.flux,
      err: input.err,
      period,
      t0: parameter("t0"),
      rp: parameter("rp"),
      a_rs: parameter("a_rs"),
      b: parameter("b"),
      u1: parameter("u1"),
      u2: parameter("u2"),
      flux_ratio: typed.get("flux_ratio") ?? null,
      baseline_order: setup.baselineOrder,
      scale_errors: setup.scaleErrors,
      ...(trends.length > 0 ? { trends: trends.map(({ name, values }) => ({ name, values })) } : {}),
    },
    error: null,
  };
}

function sameParameter(a: TransitParameterInput | null, b: TransitParameterInput | null): boolean {
  if (a === null || b === null) return a === b;
  return a.value === b.value && a.free === b.free;
}

const COMPARED_PARAMETERS = ["t0", "rp", "a_rs", "b", "u1", "u2", "flux_ratio"] as const;

export function transitFitInputsChanged(fitted: TransitFitRequest, current: TransitRequestInput): boolean {
  const now = current.request;
  if (now === null) return true;
  const trendNames = (request: TransitFitRequest) => (request.trends ?? []).map((trend) => trend.name).join("|");
  return (
    fitted.kind !== now.kind ||
    fitted.period !== now.period ||
    fitted.baseline_order !== now.baseline_order ||
    fitted.scale_errors !== now.scale_errors ||
    trendNames(fitted) !== trendNames(now) ||
    COMPARED_PARAMETERS.some((name) => !sameParameter(fitted[name] ?? null, now[name] ?? null))
  );
}

export interface TransitStart {
  t0: number;
  rp: number;
  a_rs: number;
  b: number;
  flux_ratio: number;
}

export function transitStartFromQuickLook(
  window: LightCurveWindow | null,
  depth: number | null,
  periodDays: number | null,
): TransitStart | null {
  if (window === null || !isFiniteNumber(periodDays)) return null;
  const duration = window.end - window.start;
  if (!(duration > 0) || duration >= periodDays / 2) return null;
  const rp = isFiniteNumber(depth) && depth > 0 && depth < 1 ? Math.sqrt(depth) : START_RADIUS_RATIO;
  const b = START_IMPACT;
  const sine = Math.sin((Math.PI * duration) / periodDays);
  return {
    t0: (window.start + window.end) / 2,
    rp,
    a_rs: Math.sqrt(b * b + ((1 + rp) ** 2 - b * b) / (sine * sine)),
    b,
    flux_ratio: isFiniteNumber(depth) && depth > 0 && depth < 0.5 ? depth / (1 - depth) : START_FLUX_RATIO,
  };
}

function withText(draft: TransitParameterDraft, text: string): TransitParameterDraft {
  return { ...draft, text };
}

function significantText(value: number, digits: number): string {
  return String(Number(value.toPrecision(digits)));
}

export function setupWithStart(setup: TransitFitSetup, start: TransitStart, offset: number): TransitFitSetup {
  return {
    ...setup,
    t0: withText(setup.t0, String(Number((start.t0 - offset).toFixed(8)))),
    rp: withText(setup.rp, significantText(start.rp, 6)),
    a_rs: withText(setup.a_rs, significantText(start.a_rs, 6)),
    b: withText(setup.b, significantText(start.b, 6)),
    flux_ratio: setup.kind === "eclipse" ? withText(setup.flux_ratio, significantText(start.flux_ratio, 4)) : setup.flux_ratio,
  };
}

export function setupWithPeriod(setup: TransitFitSetup, periodDays: number | null): TransitFitSetup {
  if (setup.period.trim() !== "" || !isFiniteNumber(periodDays) || periodDays <= 0) return setup;
  return { ...setup, period: String(periodDays) };
}

export interface PeriodSearchBox {
  transitTime: number;
  duration: number;
  depth: number;
}

export interface PeriodSearchStart {
  period: number;
  box: PeriodSearchBox | null;
}

export interface SearchedCurve {
  quantity: LightCurveQuantity;
  normalised: boolean;
  value: readonly number[];
}

export function boxFractionalDepth(depth: number, curve: SearchedCurve): number | null {
  if (!isFiniteNumber(depth) || depth <= 0) return null;
  if (!curve.normalised && curve.quantity === "diff_mag") return null;
  const level = curve.normalised ? 1 : medianOf(curve.value);
  if (level === null || level <= 0) return null;
  const fraction = depth / level;
  return fraction < 1 ? fraction : null;
}

const SEARCHED_PERIOD_SIGNIFICANT = 7;
const SEARCHED_PERIOD_MAX_SIGNIFICANT = 15;
const SEARCHED_PERIOD_STEP_DIGITS = 2;

export function searchedPeriod(periodDays: number, frequencyStep: number): number {
  if (!isFiniteNumber(periodDays) || periodDays <= 0) return periodDays;
  const magnitude = Math.floor(Math.log10(periodDays));
  const step = periodDays * periodDays * frequencyStep;
  const significant = SEARCHED_PERIOD_SIGNIFICANT - 1 - magnitude;
  const resolved = isFiniteNumber(step) && step > 0 ? SEARCHED_PERIOD_STEP_DIGITS - Math.floor(Math.log10(step)) : significant;
  const decimals = Math.min(Math.max(significant, resolved, 0), Math.max(SEARCHED_PERIOD_MAX_SIGNIFICANT - 1 - magnitude, 0), 100);
  return Number(periodDays.toFixed(decimals));
}

export function blsStart(
  result: Pick<BlsResult, "best_period" | "best_transit_time" | "best_duration" | "best_depth" | "frequency_step">,
  curve: SearchedCurve,
): PeriodSearchStart {
  const depth = boxFractionalDepth(result.best_depth, curve);
  const usable = depth !== null && isFiniteNumber(result.best_transit_time) && isFiniteNumber(result.best_duration) && result.best_duration > 0;
  return {
    period: searchedPeriod(result.best_period, result.frequency_step),
    box: usable ? { transitTime: result.best_transit_time, duration: result.best_duration, depth } : null,
  };
}

function typedImpact(draft: TransitParameterDraft, rp: number): number | null {
  const value = parseDecimalText(draft.text);
  if (value === null || value < 0 || value >= 1 + rp) return null;
  return value > 0 || !draft.free ? value : null;
}

export function setupFromPeriodSearch(setup: TransitFitSetup, start: PeriodSearchStart, offset: number): TransitFitSetup {
  const withPeriod: TransitFitSetup = { ...setup, period: String(start.period) };
  const box = start.box;
  if (box === null) return withPeriod;
  const t0 = withText(setup.t0, String(Number((box.transitTime - offset).toFixed(8))));
  if (setup.kind === "eclipse") {
    const flux_ratio = box.depth < 0.5 ? withText(setup.flux_ratio, significantText(box.depth / (1 - box.depth), 4)) : setup.flux_ratio;
    return { ...withPeriod, t0, flux_ratio };
  }
  const rp = Math.sqrt(box.depth);
  const filled: TransitFitSetup = { ...withPeriod, t0, rp: withText(setup.rp, significantText(rp, 6)) };
  if (box.duration >= start.period / 2) return filled;
  const b = typedImpact(setup.b, rp) ?? START_IMPACT;
  const sine = Math.sin((Math.PI * box.duration) / start.period);
  const aRs = Math.sqrt(b * b + ((1 + rp) ** 2 - b * b) / (sine * sine));
  return { ...filled, a_rs: withText(setup.a_rs, significantText(aRs, 6)), b: withText(setup.b, significantText(b, 6)) };
}

export interface TransitGeometry {
  period: number;
  t0: number;
  rp: number;
  a_rs: number;
  b: number;
  u1: number;
  u2: number;
}

export function fittedValue(result: TransitFitResult, name: TransitParameterName): number | null {
  return result.parameters.find((parameter) => parameter.name === name)?.value ?? null;
}

export function fittedError(result: TransitFitResult, name: TransitParameterName): number | null {
  return result.parameters.find((parameter) => parameter.name === name)?.err ?? null;
}

export function transitGeometryOf(result: TransitFitResult | null): TransitGeometry | null {
  if (result === null || result.kind !== "transit") return null;
  const t0 = fittedValue(result, "t0");
  const rp = fittedValue(result, "rp");
  const a_rs = fittedValue(result, "a_rs");
  const b = fittedValue(result, "b");
  const u1 = fittedValue(result, "u1");
  const u2 = fittedValue(result, "u2");
  if (t0 === null || rp === null || a_rs === null || b === null || u1 === null || u2 === null) return null;
  return { period: result.period, t0, rp, a_rs, b, u1, u2 };
}
