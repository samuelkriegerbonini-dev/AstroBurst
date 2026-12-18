import type { LightCurveDoc, LightCurveSource, LightCurveTimeScale } from "../shared/types/lightCurve";
import type { TransitFitResult, TransitFittedParameter, TransitFittedTrend, TransitKind, TransitParameterName } from "../shared/types/transit";
import { exportEntries, provenanceLines, unitLines, withProvenance, type ProvenanceEntry } from "./csvProvenance";
import { formatSignificant } from "./formatSignificant";
import { formatErrorLikeRow, formatWithUncertainty } from "./formatUncertainty";
import { MEASUREMENT_KINDS, type MeasurementKind, type MeasurementLogDraft } from "./measurementLog";
import type { TransitFitInput } from "./transitFitSetup";
import { fileBaseName } from "./values";

export const TRANSIT_FIT_LABEL =
  "transit model fit (least squares): limb darkening as typed or fitted, not from a stellar model; no systematics model beyond the baseline polynomial; no MCMC";
export const ECLIPSE_FIT_LABEL = "eclipse model fit (least squares): uniform planet disc; no systematics model beyond the baseline polynomial; no MCMC";

const PPM = 1e6;
const HOURS_PER_DAY = 24;
const MINUTES_PER_DAY = 1440;
const FIXED_VALUE_DIGITS = 10;
const CSV_LINE_END = "\n";
const TRANSIT_FIT_KIND: string = "transit_fit";
const MID_ECLIPSE_LABEL = "Mid-eclipse time";
const PARAMETER_LABELS: Readonly<Record<TransitParameterName, string>> = {
  t0: "Mid-transit time",
  rp: "Rp/Rs",
  a_rs: "a/Rs",
  b: "Impact parameter b",
  u1: "Limb darkening u1",
  u2: "Limb darkening u2",
  flux_ratio: "Planet/star flux ratio",
};

const BASELINE_ALONE = "beyond the baseline polynomial;";
const AT_BOUND_SEPARATOR = ";";
const TREND_LABELS: Readonly<Record<string, string>> = { airmass: "airmass", x: "x position", y: "y position", fwhm: "FWHM", sky: "sky" };
const TREND_UNITS: Readonly<Record<string, string>> = { airmass: "airmass", x: "px", y: "px", fwhm: "px", sky: "sky unit" };
const TREND_COLUMN_UNITS: Readonly<Record<string, string>> = { x: "px", y: "px", fwhm: "px" };
const UNKNOWN_TREND_UNIT = "unit";

export function transitFitLabel(kind: TransitKind, trendNames: readonly string[] = []): string {
  const label = kind === "eclipse" ? ECLIPSE_FIT_LABEL : TRANSIT_FIT_LABEL;
  if (trendNames.length === 0) return label;
  return label.replace(BASELINE_ALONE, `beyond the baseline polynomial and the linear trend terms (${trendNames.join(", ")});`);
}

function trendsOf(result: TransitFitResult): readonly TransitFittedTrend[] {
  return result.trends ?? [];
}

function trendNames(result: TransitFitResult): string[] {
  return trendsOf(result).map((trend) => trend.name);
}

function errorFactor(result: TransitFitResult): number | null {
  const factor = result.beta_error_factor;
  return factor !== undefined && Number.isFinite(factor) ? factor : null;
}

function isEnlarged(result: TransitFitResult): boolean {
  const factor = errorFactor(result);
  return factor !== null && factor > 1;
}

export function enlargedErrorsLine(result: TransitFitResult): string | null {
  if (!isEnlarged(result)) return null;
  return `Errors multiplied by beta = ${formatSignificant(errorFactor(result) ?? 1, 3)} for correlated noise (time-averaging test). The formal error of each value is in the last column.`;
}

export function transitFitAtBound(result: TransitFitResult): string {
  return result.parameters
    .filter((parameter) => parameter.free && parameter.at_bound)
    .map((parameter) => parameter.name)
    .join(AT_BOUND_SEPARATOR);
}

export interface TransitResultRow {
  key: string;
  label: string;
  value: string;
  unit: string;
  fit: "free" | "fixed" | "on bound" | "derived";
  formal?: string;
}

interface QuotedError {
  err: number | null;
  formal?: string;
}

function quoted(
  result: TransitFitResult,
  value: number | null,
  err: number | null,
  errBeta: number | null | undefined,
  factor = 1,
): QuotedError {
  if (!isEnlarged(result) || err === null || errBeta === null || errBeta === undefined) return { err: scaled(err, factor) };
  const enlarged = errBeta * factor;
  return { err: enlarged, formal: formatErrorLikeRow(value, enlarged, err * factor) };
}

function withFormal(row: TransitResultRow, formal: string | undefined): TransitResultRow {
  return formal === undefined ? row : { ...row, formal };
}

function fitState(parameter: TransitFittedParameter): "free" | "fixed" {
  return parameter.free ? "free" : "fixed";
}

function tableState(parameter: TransitFittedParameter): "free" | "fixed" | "on bound" {
  return parameter.free && parameter.at_bound ? "on bound" : fitState(parameter);
}

function scaled(value: number | null, factor: number): number | null {
  return value === null ? null : value * factor;
}

function parameterRow(result: TransitFitResult, parameter: TransitFittedParameter, offset: number, timeName: string): TransitResultRow {
  const isTime = parameter.name === "t0";
  const value = isTime ? parameter.value - offset : parameter.value;
  const error = quoted(result, value, parameter.err, parameter.err_beta);
  return withFormal(
    {
      key: parameter.name,
      label: isTime && result.kind === "eclipse" ? MID_ECLIPSE_LABEL : PARAMETER_LABELS[parameter.name],
      value: parameter.free ? formatWithUncertainty(value, error.err) : String(Number(value.toPrecision(FIXED_VALUE_DIGITS))),
      unit: isTime ? timeName : "",
      fit: tableState(parameter),
    },
    parameter.free ? error.formal : undefined,
  );
}

function derivedRow(key: string, label: string, value: number | null, error: QuotedError, unit: string): TransitResultRow {
  return withFormal({ key, label, value: formatWithUncertainty(value, error.err), unit, fit: "derived" }, value === null ? undefined : error.formal);
}

function trendRow(result: TransitFitResult, trend: TransitFittedTrend, fluxUnit: string | null): TransitResultRow {
  const error = quoted(result, trend.coefficient, trend.err, trend.err_beta);
  return withFormal(
    {
      key: `trend_${trend.name}`,
      label: `Trend ${TREND_LABELS[trend.name] ?? trend.name}`,
      value: formatWithUncertainty(trend.coefficient, error.err),
      unit: `${fluxUnit ?? "1"} / ${TREND_UNITS[trend.name] ?? UNKNOWN_TREND_UNIT}`,
      fit: "free",
    },
    error.formal,
  );
}

function baselineUnit(k: number, fluxUnit: string | null): string {
  if (k === 0) return fluxUnit ?? "";
  return `${fluxUnit ?? "1"} / d${k === 1 ? "" : k}`;
}

export function transitResultRows(result: TransitFitResult, offset: number, timeName: string, fluxUnit: string | null): TransitResultRow[] {
  const { derived, baseline } = result;
  const error = (value: number | null, err: number | null, errBeta: number | null | undefined, factor = 1) =>
    quoted(result, value, err, errBeta, factor);
  return [
    ...result.parameters.map((parameter) => parameterRow(result, parameter, offset, timeName)),
    result.kind === "eclipse"
      ? derivedRow("depth", "Eclipse depth", result.depth * PPM, error(result.depth * PPM, result.depth_err, result.depth_err_beta, PPM), "ppm")
      : derivedRow("depth", "(Rp/Rs)^2", result.depth, error(result.depth, result.depth_err, result.depth_err_beta), ""),
    derivedRow(
      "inclination",
      "Inclination",
      derived.inclination_deg,
      error(derived.inclination_deg, derived.inclination_err, derived.inclination_err_beta),
      "deg",
    ),
    derivedRow(
      "t14",
      "Duration, contacts 1 to 4",
      scaled(derived.duration_t14_days, HOURS_PER_DAY),
      error(scaled(derived.duration_t14_days, HOURS_PER_DAY), derived.duration_t14_err, derived.duration_t14_err_beta, HOURS_PER_DAY),
      "h",
    ),
    derivedRow(
      "t23",
      "Duration, contacts 2 to 3",
      scaled(derived.duration_t23_days, HOURS_PER_DAY),
      error(scaled(derived.duration_t23_days, HOURS_PER_DAY), derived.duration_t23_err, derived.duration_t23_err_beta, HOURS_PER_DAY),
      "h",
    ),
    derivedRow(
      "density",
      "Mean stellar density",
      derived.stellar_density_cgs,
      error(derived.stellar_density_cgs, derived.stellar_density_err, derived.stellar_density_err_beta),
      "g/cm3",
    ),
    ...baseline.coefficients.map((coefficient, k): TransitResultRow => {
      const coefficientError = error(coefficient, baseline.errors[k], baseline.errors_beta?.[k]);
      return withFormal(
        { key: `c${k}`, label: `Baseline c${k}`, value: formatWithUncertainty(coefficient, coefficientError.err), unit: baselineUnit(k, fluxUnit), fit: "free" },
        coefficientError.formal,
      );
    }),
    ...trendsOf(result).map((trend) => trendRow(result, trend, fluxUnit)),
  ];
}

export interface TransitPlotSeries {
  time: number[];
  flux: number[];
  fluxErr: number[] | null;
  model: number[];
  residualPpm: number[];
  curveTime: number[];
  curveFlux: number[];
}

export function transitPlotSeries(result: TransitFitResult, input: TransitFitInput, offset: number): TransitPlotSeries | null {
  const points = result.model_flux.length;
  if (points === 0 || points !== input.time.length) return null;
  const overBaseline = (values: readonly number[]): number[] => values.map((value, i) => value / result.baseline_flux[i]);
  return {
    time: input.time.map((t) => t - offset),
    flux: overBaseline(input.flux),
    fluxErr: input.err === null ? null : overBaseline(input.err),
    model: overBaseline(result.model_flux),
    residualPpm: result.residual.map((residual, i) => (PPM * residual) / result.baseline_flux[i]),
    curveTime: result.curve_time.map((t) => t - offset),
    curveFlux: result.curve_flux.map((flux, i) => flux / result.curve_baseline[i]),
  };
}

export interface TimeAveragingRow {
  points: number;
  minutes: number | null;
  bins: number;
  rmsPpm: number;
  expectedPpm: number;
  ratio: number | null;
}

export function timeAveragingRows(result: TransitFitResult): TimeAveragingRow[] {
  const averaging = result.time_averaging;
  return averaging.bin_points.map((points, i) => {
    const rmsPpm = averaging.rms_ppm[i];
    const expectedPpm = averaging.expected_ppm[i];
    return {
      points,
      minutes: averaging.cadence_days > 0 ? points * averaging.cadence_days * MINUTES_PER_DAY : null,
      bins: averaging.n_bins[i],
      rmsPpm,
      expectedPpm,
      ratio: expectedPpm > 0 ? rmsPpm / expectedPpm : null,
    };
  });
}

export interface TransitCsvContext {
  fileName: string | null;
  series: string;
  timeName: string;
  timeScale: LightCurveTimeScale;
  fluxUnit: string | null;
  exportedUtc?: string;
}

const TIME_SCALE_COLUMNS: Readonly<Record<LightCurveTimeScale, string>> = {
  bmjd_tdb: "bmjd_tdb",
  bjd_tdb: "bjd_tdb",
  mjd_utc: "mjd_utc",
  jd_utc: "jd_utc",
  hjd_utc: "hjd_utc",
  jd_header: "jd_mid",
  index: "index",
};

const TRANSIT_FIT_VALUE_COLUMNS = ["flux", "flux_err", "baseline", "model", "residual", "norm_flux", "norm_model", "residual_ppm"] as const;

function trendColumn(name: string): string {
  return `trend_${name}`;
}

export function transitFitCsvColumns(timeScale: LightCurveTimeScale, trends: readonly string[] = []): string[] {
  return [TIME_SCALE_COLUMNS[timeScale], ...TRANSIT_FIT_VALUE_COLUMNS, ...trends.map(trendColumn)];
}

function givenTrendValues(result: TransitFitResult, input: TransitFitInput): { name: string; values: readonly number[] }[] {
  const points = input.time.length;
  return trendNames(result).flatMap((name) => {
    const given = (input.trendOptions ?? []).find((option) => option.name === name);
    return given !== undefined && given.problem === null && given.values.length === points ? [{ name, values: given.values }] : [];
  });
}

function yesOrNo(answer: boolean): string {
  return answer ? "yes" : "no";
}

function fitEntries(result: TransitFitResult, context: TransitCsvContext): ProvenanceEntry[] {
  const { derived, baseline } = result;
  return [
    ["series", context.series],
    ["fit", transitFitLabel(result.kind, trendNames(result))],
    ["model", result.model],
    ["period_d", result.period],
    ...result.parameters.flatMap((parameter): ProvenanceEntry[] => [
      [parameter.name, parameter.value],
      [`${parameter.name}_err`, parameter.err],
      [`${parameter.name}_fit`, fitState(parameter)],
    ]),
    ["depth", result.depth],
    ["depth_err", result.depth_err],
    ["inclination_deg", derived.inclination_deg],
    ["inclination_err", derived.inclination_err],
    ["duration_t14_d", derived.duration_t14_days],
    ["duration_t14_err", derived.duration_t14_err],
    ["duration_t23_d", derived.duration_t23_days],
    ["duration_t23_err", derived.duration_t23_err],
    ["stellar_density_g_cm3", derived.stellar_density_cgs],
    ["stellar_density_err", derived.stellar_density_err],
    ["baseline_order", baseline.order],
    ["baseline_reference_time", baseline.reference_time],
    ...baseline.coefficients.flatMap((coefficient, k): ProvenanceEntry[] => [
      [`baseline_c${k}`, coefficient],
      [`baseline_c${k}_err`, baseline.errors[k]],
    ]),
    ["chi2", result.chi2],
    ["dof", result.dof],
    ["reduced_chi2", result.reduced_chi2],
    ["weighted", yesOrNo(result.weighted)],
    ["error_scale", result.error_scale],
    ["rms", result.rms],
    ["rms_ppm", result.rms_ppm],
    ["beta", result.time_averaging.beta],
    ["n_points", result.n_points],
    ["n_in_transit", result.n_in_transit],
    ["converged", yesOrNo(result.converged)],
    ["time", context.timeName],
    ["beta_error_factor", errorFactor(result)],
    ...result.parameters.map((parameter): ProvenanceEntry => [`${parameter.name}_err_beta`, parameter.err_beta ?? null]),
    ["depth_err_beta", result.depth_err_beta ?? null],
    ["inclination_err_beta", derived.inclination_err_beta ?? null],
    ["duration_t14_err_beta", derived.duration_t14_err_beta ?? null],
    ["duration_t23_err_beta", derived.duration_t23_err_beta ?? null],
    ["stellar_density_err_beta", derived.stellar_density_err_beta ?? null],
    ...baseline.coefficients.map((_, k): ProvenanceEntry => [`baseline_c${k}_err_beta`, baseline.errors_beta?.[k] ?? null]),
    ["bic", result.bic ?? null],
    ["bic_basis", result.bic_basis ?? null],
    ["trends", trendNames(result).join(" ")],
    ...trendsOf(result).flatMap((trend): ProvenanceEntry[] => [
      [trendColumn(trend.name), trend.coefficient],
      [`${trendColumn(trend.name)}_err`, trend.err],
      [`${trendColumn(trend.name)}_err_beta`, trend.err_beta],
      [`${trendColumn(trend.name)}_mean`, trend.mean],
    ]),
    ["fit_at_bound", transitFitAtBound(result)],
    ...result.notes.map((note): ProvenanceEntry => ["note", note]),
    ...result.warnings.map((warning): ProvenanceEntry => ["warning", warning]),
  ];
}

function csvTable(result: TransitFitResult, input: TransitFitInput, timeScale: LightCurveTimeScale): string {
  const series = transitPlotSeries(result, input, 0);
  const { err } = input;
  const trends = givenTrendValues(result, input);
  const rows =
    series === null
      ? []
      : input.time.map((t, i) =>
          [
            t,
            input.flux[i],
            err === null ? "" : err[i],
            result.baseline_flux[i],
            result.model_flux[i],
            result.residual[i],
            series.flux[i],
            series.model[i],
            series.residualPpm[i],
            ...trends.map((trend) => trend.values[i]),
          ]
            .map(String)
            .join(","),
        );
  const columns = transitFitCsvColumns(
    timeScale,
    trends.map((trend) => trend.name),
  );
  return [columns.join(","), ...rows].map((line) => line + CSV_LINE_END).join("");
}

export function transitFitCsvText(result: TransitFitResult, input: TransitFitInput, context: TransitCsvContext): string {
  const { fluxUnit, timeScale } = context;
  const lines = [
    ...provenanceLines(exportEntries(context.fileName, context.exportedUtc)),
    ...provenanceLines(fitEntries(result, context)),
    ...unitLines({
      [TIME_SCALE_COLUMNS[timeScale]]: "d",
      flux: fluxUnit,
      flux_err: fluxUnit,
      baseline: fluxUnit,
      model: fluxUnit,
      residual: fluxUnit,
      residual_ppm: "ppm",
      ...Object.fromEntries(givenTrendValues(result, input).map((trend) => [trendColumn(trend.name), TREND_COLUMN_UNITS[trend.name]])),
    }),
  ];
  return withProvenance(lines, csvTable(result, input, timeScale), CSV_LINE_END);
}

export function transitFitLogKind(): MeasurementKind {
  return MEASUREMENT_KINDS.find((kind) => kind === TRANSIT_FIT_KIND) ?? "time_series";
}

function sourceFile(source: LightCurveSource): string {
  if (source.kind === "frames") return source.reference;
  return fileBaseName(source.kind === "table" ? source.path : (source.paths[0] ?? ""));
}

export function transitFitEntry(doc: LightCurveDoc, result: TransitFitResult, timeName: string): MeasurementLogDraft {
  const { derived } = result;
  return {
    kind: transitFitLogKind(),
    file: sourceFile(doc.source),
    image: `${result.n_points} points`,
    dq: "not_applied",
    unit: "fraction",
    source: JSON.stringify({ kind: "light_curve", doc: doc.label, from: doc.source }),
    params: {
      series: doc.label,
      fit: result.kind,
      model: result.model,
      time_scale: timeName,
      period_days: result.period,
      free: result.free_names.join(" "),
      baseline_order: result.baseline.order,
      weighted: result.weighted,
      error_scale: result.error_scale,
      converged: result.converged,
      trends: trendNames(result).join(" "),
    },
    values: {
      depth: result.depth,
      depth_err: result.depth_err,
      ...Object.fromEntries(
        result.parameters.flatMap((parameter): [string, number | null][] => [
          [parameter.name, parameter.value],
          [`${parameter.name}_err`, parameter.err],
        ]),
      ),
      inclination_deg: derived.inclination_deg,
      inclination_err: derived.inclination_err,
      duration_t14_days: derived.duration_t14_days,
      duration_t14_err: derived.duration_t14_err,
      duration_t23_days: derived.duration_t23_days,
      duration_t23_err: derived.duration_t23_err,
      stellar_density_cgs: derived.stellar_density_cgs,
      stellar_density_err: derived.stellar_density_err,
      chi2: result.chi2,
      dof: result.dof,
      reduced_chi2: result.reduced_chi2,
      rms_ppm: result.rms_ppm,
      beta: result.time_averaging.beta,
      n_points: result.n_points,
      n_in_transit: result.n_in_transit,
      beta_error_factor: errorFactor(result),
      depth_err_beta: result.depth_err_beta ?? null,
      ...Object.fromEntries(result.parameters.map((parameter): [string, number | null] => [`${parameter.name}_err_beta`, parameter.err_beta ?? null])),
      inclination_err_beta: derived.inclination_err_beta ?? null,
      duration_t14_err_beta: derived.duration_t14_err_beta ?? null,
      duration_t23_err_beta: derived.duration_t23_err_beta ?? null,
      stellar_density_err_beta: derived.stellar_density_err_beta ?? null,
      bic: result.bic ?? null,
      ...Object.fromEntries(
        trendsOf(result).flatMap((trend): [string, number | null][] => [
          [trendColumn(trend.name), trend.coefficient],
          [`${trendColumn(trend.name)}_err`, trend.err],
          [`${trendColumn(trend.name)}_err_beta`, trend.err_beta],
        ]),
      ),
      fit_at_bound: transitFitAtBound(result),
    },
    notes: [
      transitFitLabel(result.kind, trendNames(result)),
      ...result.notes,
      ...result.warnings.map((warning) => `warning: ${warning}`),
      `times in days, ${timeName}; durations in days; inclination in degrees; density in g/cm3`,
    ],
  };
}
