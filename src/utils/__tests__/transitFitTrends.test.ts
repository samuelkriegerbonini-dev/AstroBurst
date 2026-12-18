import { describe, expect, it } from "vitest";
import type { TimeSeriesFrame, TimeSeriesResult } from "../../shared/types/analysis";
import { DEFAULT_LIGHT_CURVE_VIEW, type LightCurveDoc, type LightCurveTrendSeries } from "../../shared/types/lightCurve";
import type { TransitFitResult } from "../../shared/types/transit";
import { formatWithUncertainty as F } from "../formatUncertainty";
import { lightCurveModel } from "../lightCurveViewModel";
import {
  ECLIPSE_FIT_LABEL,
  TRANSIT_FIT_LABEL,
  enlargedErrorsLine,
  transitFitAtBound,
  transitFitCsvColumns,
  transitFitCsvText,
  transitFitEntry,
  transitFitLabel,
  transitResultRows,
  type TransitCsvContext,
} from "../transitFitReport";
import {
  DEFAULT_TRANSIT_FIT_SETUP,
  frameTrendSeries,
  offeredTrendOptions,
  setupWithTrend,
  transitFitInput,
  transitFitRequest,
  type TransitFitInput,
  type TransitFitSetup,
} from "../transitFitSetup";

const OFFSET = 2460310;
const BETA = 1.5;

const PLAIN: TransitFitResult = {
  model: "Mandel and Agol 2002, quadratic limb darkening, circular orbit",
  period: 3,
  parameters: [
    { name: "t0", value: 2460310.4999394, err: 0.0000828, free: true, at_bound: false },
    { name: "rp", value: 0.09982, err: 0.00048, free: true, at_bound: false },
    { name: "a_rs", value: 9, err: null, free: false, at_bound: false },
    { name: "b", value: 0.3, err: null, free: false, at_bound: false },
    { name: "u1", value: 0.4, err: null, free: false, at_bound: false },
    { name: "u2", value: 0.25, err: null, free: false, at_bound: false },
  ],
  baseline: { order: 1, reference_time: 2460310.4995, coefficients: [999.98, 19.92], errors: [0.026, 0.29] },
  depth: 0.009964,
  depth_err: 0.000095,
  chi2: 195.3,
  dof: 234,
  reduced_chi2: 0.8346,
  weighted: true,
  error_scale: 1,
  rms: 0.27,
  rms_ppm: 270.7,
  n_points: 3,
  n_in_transit: 1,
  iterations: 12,
  converged: true,
  free_names: ["t0", "rp", "c0", "c1"],
  time: [2460310.4, 2460310.5, 2460310.6],
  model_flux: [998, 988, 1002],
  baseline_flux: [998, 1000, 1002],
  residual: [0.5, -1, 0.25],
  notes: ["note a"],
  warnings: ["warn b"],
  correlation: null,
  derived: {
    inclination_deg: 88.09,
    inclination_err: null,
    duration_t14_days: 0.1126,
    duration_t14_err: 0.0005,
    duration_t23_days: null,
    duration_t23_err: null,
    stellar_density_cgs: 1.53,
    stellar_density_err: null,
  },
  time_averaging: { cadence_days: 0.001, bin_points: [1, 2], n_bins: [240, 120], rms_ppm: [270.7, 190], expected_ppm: [271.3, 192.2], beta: 1 },
  curve_time: [2460310.4, 2460310.6],
  curve_flux: [998, 1002],
  curve_baseline: [998, 1002],
  kind: "transit",
  elapsed_ms: 3,
};

const ENLARGED: TransitFitResult = {
  ...PLAIN,
  parameters: PLAIN.parameters.map((parameter) => ({ ...parameter, err_beta: parameter.err === null ? null : parameter.err * BETA })),
  baseline: { ...PLAIN.baseline, errors_beta: [0.026 * BETA, 0.29 * BETA] },
  depth_err_beta: 0.000095 * BETA,
  derived: {
    ...PLAIN.derived,
    inclination_err_beta: null,
    duration_t14_err_beta: 0.0005 * BETA,
    duration_t23_err_beta: null,
    stellar_density_err_beta: null,
  },
  time_averaging: { ...PLAIN.time_averaging, beta: BETA },
  beta_error_factor: BETA,
  trends: [],
  bic: 228.18,
  bic_basis: "chi2 + k ln(n) with the errors as given, k = 6 fitted parameters and n = 240 points",
};

const WITH_TRENDS: TransitFitResult = {
  ...ENLARGED,
  free_names: ["t0", "rp", "c0", "c1", "trend_airmass", "trend_x", "trend_seeing"],
  trends: [
    { name: "airmass", coefficient: -7.53, err: 0.29, err_beta: 0.29 * BETA, mean: 1.1964 },
    { name: "x", coefficient: 1.237, err: 0.094, err_beta: 0.094 * BETA, mean: 512.46 },
    { name: "seeing", coefficient: 0.5, err: null, err_beta: null, mean: 2 },
  ],
};

const INPUT: TransitFitInput = { time: [2460310.4, 2460310.5, 2460310.6], flux: [998.5, 987, 1002.25], err: [0.3, 0.3, 0.3], pointIndex: [0, 1, 2] };

const CONTEXT: TransitCsvContext = {
  fileName: "f0.fits",
  series: "target T",
  timeName: "BJD_TDB",
  timeScale: "bjd_tdb",
  fluxUnit: "Jy",
  exportedUtc: "2026-12-18T12:00:00.000Z",
};

const ADDED_KEYS = [
  "beta_error_factor",
  "t0_err_beta",
  "rp_err_beta",
  "a_rs_err_beta",
  "b_err_beta",
  "u1_err_beta",
  "u2_err_beta",
  "depth_err_beta",
  "inclination_err_beta",
  "duration_t14_err_beta",
  "duration_t23_err_beta",
  "stellar_density_err_beta",
  "baseline_c0_err_beta",
  "baseline_c1_err_beta",
  "bic",
  "bic_basis",
  "trends",
];

function headerKeys(text: string): (string | undefined)[] {
  return text
    .split("\n")
    .filter((line) => line.startsWith("# ") && !line.startsWith("# unit "))
    .map((line) => /^# ([^:]+):/.exec(line)?.[1]);
}

function doc(trendTerms?: LightCurveTrendSeries[]): LightCurveDoc {
  return {
    id: "target",
    label: "target T",
    quantity: "flux",
    unit: "Jy",
    timeScale: "bjd_tdb",
    time: Array.from({ length: 12 }, (_, i) => 2460310 + 0.01 * i),
    value: Array.from({ length: 12 }, (_, i) => 1000 - (i >= 5 && i <= 6 ? 10 : 0)),
    err: Array.from({ length: 12 }, () => 0.3),
    pointRef: Array.from({ length: 12 }, (_, i) => i),
    flags: Array.from({ length: 12 }, () => []),
    source: { kind: "frames", reference: "f0.fits", target: "T", comps: ["C1"] },
    notes: [],
    ...(trendTerms === undefined ? {} : { trendTerms }),
  };
}

const AIRMASS: LightCurveTrendSeries = { name: "airmass", label: "airmass", unit: "airmass", values: Array.from({ length: 12 }, (_, i) => 1.1 + 0.01 * i) };
const SKY_WITH_A_GAP: LightCurveTrendSeries = {
  name: "sky",
  label: "sky",
  unit: "sky unit",
  values: Array.from({ length: 12 }, (_, i) => (i === 3 ? null : 150 + i)),
};
const FLAT_FWHM: LightCurveTrendSeries = { name: "fwhm", label: "FWHM", unit: "px", values: Array.from({ length: 12 }, () => 3.2) };
const NO_X: LightCurveTrendSeries = { name: "x", label: "x position", unit: "px", values: Array.from({ length: 12 }, () => null) };

const SETUP: TransitFitSetup = {
  ...DEFAULT_TRANSIT_FIT_SETUP,
  period: "3",
  t0: { text: "0.055", free: true },
  rp: { text: "0.1", free: true },
  a_rs: { text: "9", free: false },
  b: { text: "0.3", free: false },
};

function frame(index: number, over: Partial<TimeSeriesFrame> = {}): TimeSeriesFrame {
  const star = (x: number, fwhm: number | null) => ({ x, y: 300 + index, fwhm, bg_mean: 150 + index }) as unknown as TimeSeriesFrame["targets"][number];
  return {
    index,
    path: `C:/d/f${index}.fits`,
    file_name: `f${index}.fits`,
    jd_mid: 2460310 + 0.01 * index,
    time_source: "DATE-OBS",
    exptime: 60,
    filter: "R",
    airmass: 1.1 + 0.01 * index,
    geometry: null,
    offset: null,
    photcal_label: null,
    targets: [star(512 + 0.1 * index, 3.2), star(100, null)],
    errors: [null, null],
    skipped: null,
    ...over,
  };
}

describe("trend terms and enlarged errors of the transit fit", () => {
  it("the per frame values of a star become the trend series of its curve", () => {
    const computed = { airmass_computed: 1.31 } as unknown as TimeSeriesFrame["geometry"];
    const result = {
      frames: [
        frame(0),
        frame(1, { airmass: null, geometry: computed }),
        frame(2, { airmass: null }),
        frame(3, { skipped: "no image", targets: [null, null] }),
      ],
    } as unknown as TimeSeriesResult;
    const series = frameTrendSeries(result, 0);
    expect(series.map((term) => [term.name, term.label, term.unit])).toEqual([
      ["airmass", "airmass", "airmass"],
      ["x", "x position", "px"],
      ["y", "y position", "px"],
      ["fwhm", "FWHM", "px"],
      ["sky", "sky", "sky unit"],
    ]);
    expect(series[0].values).toEqual([1.1, 1.31, null, 1.1 + 0.01 * 3]);
    expect(series[1].values).toEqual([512, 512 + 0.1, 512 + 0.1 * 2, null]);
    expect(series[2].values).toEqual([300, 301, 302, null]);
    expect(series[3].values).toEqual([3.2, 3.2, 3.2, null]);
    expect(series[4].values).toEqual([150, 151, 152, null]);
    expect(frameTrendSeries(result, 1)[3].values).toEqual([null, null, null, null]);
    expect(frameTrendSeries(result, 5)[1].values).toEqual([null, null, null, null]);
  });

  it("a curve without per frame values offers no trend term", () => {
    const input = transitFitInput(lightCurveModel(doc(), DEFAULT_LIGHT_CURVE_VIEW));
    expect(input.trendOptions).toBeUndefined();
    expect(Object.keys(input)).toEqual(["time", "flux", "err", "pointIndex"]);
    expect(offeredTrendOptions(input, SETUP)).toEqual([]);
    expect(DEFAULT_TRANSIT_FIT_SETUP.trends).toEqual([]);
    const built = transitFitRequest(input, { ...SETUP, trends: ["airmass"] }, OFFSET);
    expect(built.error).toBeNull();
    expect(built.request).not.toBeNull();
    expect("trends" in built.request!).toBe(false);
  });

  it("only the terms with a value at every kept point are offered, and a ticked one stays visible with its reason", () => {
    const terms = [AIRMASS, SKY_WITH_A_GAP, FLAT_FWHM, NO_X];
    const input = transitFitInput(lightCurveModel(doc(terms), DEFAULT_LIGHT_CURVE_VIEW));
    expect(input.trendOptions?.map((option) => [option.name, option.problem])).toEqual([
      ["airmass", null],
      ["sky", "sky has no value at 1 of the 12 kept points"],
      ["fwhm", "FWHM is the same at every kept point"],
      ["x", "x position has no value at the kept points"],
    ]);
    expect(input.trendOptions?.[0].values).toEqual(AIRMASS.values);
    expect(input.trendOptions?.[1].values).toEqual([]);
    expect(offeredTrendOptions(input, SETUP).map((option) => option.name)).toEqual(["airmass"]);
    expect(offeredTrendOptions(input, { ...SETUP, trends: ["sky"] }).map((option) => option.name)).toEqual(["airmass", "sky"]);

    const withoutTheGap = transitFitInput(lightCurveModel(doc(terms), { ...DEFAULT_LIGHT_CURVE_VIEW, excluded: [3] }));
    expect(withoutTheGap.pointIndex).toHaveLength(11);
    expect(withoutTheGap.trendOptions?.[1].problem).toBeNull();
    expect(withoutTheGap.trendOptions?.[1].values).toEqual([150, 151, 152, 154, 155, 156, 157, 158, 159, 160, 161]);
    expect(withoutTheGap.trendOptions?.[0].values).toHaveLength(11);
  });

  it("ticked terms go in the request, in the order of the list, and count as free parameters", () => {
    const input = transitFitInput(lightCurveModel(doc([AIRMASS, SKY_WITH_A_GAP]), { ...DEFAULT_LIGHT_CURVE_VIEW, excluded: [3] }));
    expect(setupWithTrend(SETUP, "sky", true).trends).toEqual(["sky"]);
    const both = setupWithTrend(setupWithTrend(SETUP, "sky", true), "airmass", true);
    expect(both.trends).toEqual(["sky", "airmass"]);
    expect(setupWithTrend(both, "sky", true).trends).toEqual(["airmass", "sky"]);
    expect(setupWithTrend(both, "sky", false).trends).toEqual(["airmass"]);
    expect(SETUP.trends).toEqual([]);

    const built = transitFitRequest(input, both, OFFSET);
    expect(built.error).toBeNull();
    expect(built.request?.trends).toEqual([
      { name: "airmass", values: input.trendOptions?.[0].values },
      { name: "sky", values: input.trendOptions?.[1].values },
    ]);
    expect(built.request?.trends?.[0].values).toHaveLength(built.request!.time.length);

    const none = transitFitRequest(input, SETUP, OFFSET);
    expect(none.request).not.toBeNull();
    expect("trends" in none.request!).toBe(false);

    const withTheGap = transitFitInput(lightCurveModel(doc([AIRMASS, SKY_WITH_A_GAP]), DEFAULT_LIGHT_CURVE_VIEW));
    expect(transitFitRequest(withTheGap, both, OFFSET)).toEqual({
      request: null,
      error: "sky has no value at 1 of the 12 kept points: untick the trend term or leave those points out",
    });

    const fewPoints = transitFitInput(
      lightCurveModel(doc([AIRMASS, SKY_WITH_A_GAP]), { ...DEFAULT_LIGHT_CURVE_VIEW, excluded: [0, 1, 2, 3, 8, 9] }),
    );
    expect(fewPoints.time).toHaveLength(6);
    expect(transitFitRequest(fewPoints, SETUP, OFFSET).error).toBeNull();
    expect(transitFitRequest(fewPoints, both, OFFSET).error).toBe("6 points for 6 free parameters: the fit needs more points than free parameters");
  });

  it("the label of the fit names the trend terms", () => {
    expect(transitFitLabel("transit")).toBe(TRANSIT_FIT_LABEL);
    expect(transitFitLabel("transit", [])).toBe(TRANSIT_FIT_LABEL);
    expect(transitFitLabel("eclipse", [])).toBe(ECLIPSE_FIT_LABEL);
    expect(transitFitLabel("transit", ["airmass", "fwhm"])).toBe(
      "transit model fit (least squares): limb darkening as typed or fitted, not from a stellar model; no systematics model beyond the baseline polynomial and the linear trend terms (airmass, fwhm); no MCMC",
    );
    expect(transitFitLabel("eclipse", ["sky"])).toBe(
      "eclipse model fit (least squares): uniform planet disc; no systematics model beyond the baseline polynomial and the linear trend terms (sky); no MCMC",
    );
  });

  it("with beta above 1 the table quotes the enlarged error and keeps the formal one beside it", () => {
    const rows = transitResultRows(ENLARGED, OFFSET, "BJD_TDB - 2460310", "Jy");
    const byKey = new Map(rows.map((row) => [row.key, row]));
    expect(byKey.get("t0")).toEqual({
      key: "t0",
      label: "Mid-transit time",
      value: F(2460310.4999394 - OFFSET, 0.0000828 * BETA),
      unit: "BJD_TDB - 2460310",
      fit: "free",
      formal: "0.000083",
    });
    expect(byKey.get("rp")?.value).toBe(F(0.09982, 0.00048 * BETA));
    expect(byKey.get("rp")?.formal).toBe("0.00048");
    expect(byKey.get("a_rs")).toEqual({ key: "a_rs", label: "a/Rs", value: "9", unit: "", fit: "fixed" });
    expect(byKey.get("depth")?.value).toBe(F(0.009964, 0.000095 * BETA));
    expect(byKey.get("depth")?.formal).toBe("0.000095");
    expect(byKey.get("t14")?.value).toBe(F(0.1126 * 24, 0.0005 * BETA * 24));
    expect(byKey.get("t14")?.formal).toBe("0.012");
    expect("formal" in byKey.get("inclination")!).toBe(false);
    expect(byKey.get("c0")?.value).toBe(F(999.98, 0.026 * BETA));
    expect(byKey.get("c0")?.formal).toBe("0.026");
    expect(byKey.get("c1")?.formal).toBe("0.29");

    expect(enlargedErrorsLine(ENLARGED)).toBe(
      "Errors multiplied by beta = 1.5 for correlated noise (time-averaging test). The formal error of each value is in the last column.",
    );
    expect(enlargedErrorsLine(PLAIN)).toBeNull();
    expect(enlargedErrorsLine({ ...ENLARGED, beta_error_factor: 1 })).toBeNull();

    const eclipse: TransitFitResult = { ...ENLARGED, kind: "eclipse", depth: 0.001996, depth_err: 0.0000067, depth_err_beta: 0.0000067 * BETA };
    const eclipseDepth = transitResultRows(eclipse, OFFSET, "BJD_TDB - 2460310", "Jy").find((row) => row.key === "depth");
    expect(eclipseDepth?.value).toBe(F(0.001996 * 1e6, 0.0000067 * BETA * 1e6));
    expect(eclipseDepth?.formal).toBe("6.7");
  });

  it("writes the formal error with the exponent and the decimals of its row, keeping two significant digits", () => {
    const factor = 1.35;
    const wide: TransitFitResult = {
      ...ENLARGED,
      beta_error_factor: factor,
      parameters: ENLARGED.parameters.map((parameter) =>
        parameter.name === "t0" ? { ...parameter, value: OFFSET + 0.5076926, err: 0.000006, err_beta: 0.000006 * factor } : parameter,
      ),
      baseline: { ...ENLARGED.baseline, coefficients: [999.98, 9e-7], errors: [0.026, 3.5e-6], errors_beta: [0.026 * factor, 3.5e-6 * factor] },
      derived: { ...ENLARGED.derived, stellar_density_cgs: 1.04e6, stellar_density_err: 558730, stellar_density_err_beta: 558730 * factor },
    };
    const byKey = new Map(transitResultRows(wide, OFFSET, "BJD_TDB - 2460310", "Jy").map((row) => [row.key, row]));
    expect([byKey.get("density")?.value, byKey.get("density")?.formal]).toEqual(["(1.04 ± 0.75)e6", "0.56e6"]);
    expect([byKey.get("c1")?.value, byKey.get("c1")?.formal]).toEqual(["(0.9 ± 4.7)e-6", "3.5e-6"]);
    expect([byKey.get("t0")?.value, byKey.get("t0")?.formal]).toEqual(["0.5076926 ± 0.0000081", "0.0000060"]);
  });

  it("without the enlarged errors the rows are the ones of before", () => {
    const rows = transitResultRows(PLAIN, OFFSET, "BJD_TDB - 2460310", "Jy");
    expect(rows.every((row) => !("formal" in row))).toBe(true);
    expect(rows[0].value).toBe(F(2460310.4999394 - OFFSET, 0.0000828));
    const white = transitResultRows({ ...ENLARGED, beta_error_factor: 1 }, OFFSET, "BJD_TDB - 2460310", "Jy");
    expect(white).toEqual(rows);
  });

  it("each trend term has a row with its coefficient per unit of the term", () => {
    const rows = transitResultRows(WITH_TRENDS, OFFSET, "BJD_TDB - 2460310", "Jy");
    expect(rows.map((row) => row.key).slice(-5)).toEqual(["c0", "c1", "trend_airmass", "trend_x", "trend_seeing"]);
    expect(rows.slice(-3)).toEqual([
      { key: "trend_airmass", label: "Trend airmass", value: F(-7.53, 0.29 * BETA), unit: "Jy / airmass", fit: "free", formal: "0.29" },
      { key: "trend_x", label: "Trend x position", value: F(1.237, 0.094 * BETA), unit: "Jy / px", fit: "free", formal: "0.094" },
      { key: "trend_seeing", label: "Trend seeing", value: F(0.5, null), unit: "Jy / unit", fit: "free" },
    ]);
    const unitless = transitResultRows({ ...WITH_TRENDS, beta_error_factor: 1 }, OFFSET, "BJD_TDB - 2460310", null);
    expect(unitless.slice(-3).map((row) => [row.value, row.unit])).toEqual([
      [F(-7.53, 0.29), "1 / airmass"],
      [F(1.237, 0.094), "1 / px"],
      [F(0.5, null), "1 / unit"],
    ]);
    const sky = transitResultRows({ ...WITH_TRENDS, trends: [{ name: "sky", coefficient: 0.001, err: 0.002, err_beta: 0.003, mean: 150 }] }, OFFSET, "t", "Jy");
    expect(sky[sky.length - 1]).toEqual({ key: "trend_sky", label: "Trend sky", value: F(0.001, 0.003), unit: "Jy / sky unit", fit: "free", formal: "0.0020" });
  });

  it("the names of the parameters that ended on a limit are joined like fit_at_bound of the line fit", () => {
    expect(transitFitAtBound(PLAIN)).toBe("");
    const onBound = (names: readonly string[]): TransitFitResult => ({
      ...PLAIN,
      parameters: PLAIN.parameters.map((parameter) => (names.includes(parameter.name) ? { ...parameter, free: true, err: null, at_bound: true } : parameter)),
    });
    expect(transitFitAtBound(onBound(["b"]))).toBe("b");
    expect(transitFitAtBound(onBound(["u1", "b"]))).toBe("b;u1");
    const typedOnTheEdge: TransitFitResult = {
      ...PLAIN,
      parameters: PLAIN.parameters.map((parameter) => (parameter.name === "b" ? { ...parameter, free: false, at_bound: true } : parameter)),
    };
    expect(transitFitAtBound(typedOnTheEdge)).toBe("");
  });

  it("the CSV carries the enlarged errors, the BIC, the trend terms and fit_at_bound after the fields of before", () => {
    const text = transitFitCsvText(WITH_TRENDS, INPUT, CONTEXT);
    const keys = headerKeys(text);
    const time = keys.indexOf("time");
    expect(keys.slice(time + 1)).toEqual([
      ...ADDED_KEYS,
      "trend_airmass",
      "trend_airmass_err",
      "trend_airmass_err_beta",
      "trend_airmass_mean",
      "trend_x",
      "trend_x_err",
      "trend_x_err_beta",
      "trend_x_mean",
      "trend_seeing",
      "trend_seeing_err",
      "trend_seeing_err_beta",
      "trend_seeing_mean",
      "fit_at_bound",
      "note",
      "warning",
    ]);
    const lines = text.split("\n");
    [
      "# t0_err: 0.0000828",
      "# beta_error_factor: 1.5",
      `# t0_err_beta: ${0.0000828 * BETA}`,
      "# a_rs_err_beta:",
      `# depth_err_beta: ${0.000095 * BETA}`,
      "# inclination_err_beta:",
      `# duration_t14_err_beta: ${0.0005 * BETA}`,
      `# baseline_c1_err_beta: ${0.29 * BETA}`,
      "# bic: 228.18",
      "# bic_basis: chi2 + k ln(n) with the errors as given, k = 6 fitted parameters and n = 240 points",
      "# trends: airmass x seeing",
      "# trend_airmass: -7.53",
      "# trend_airmass_err: 0.29",
      `# trend_airmass_err_beta: ${0.29 * BETA}`,
      "# trend_airmass_mean: 1.1964",
      "# trend_seeing_err:",
      "# fit_at_bound:",
      `# fit: ${transitFitLabel("transit", ["airmass", "x", "seeing"])}`,
    ].forEach((line) => expect(lines).toContain(line));

    const old = transitFitCsvText(PLAIN, INPUT, CONTEXT);
    const oldKeys = headerKeys(old);
    expect(oldKeys.slice(oldKeys.indexOf("time") + 1)).toEqual([...ADDED_KEYS, "fit_at_bound", "note", "warning"]);
    const oldLines = old.split("\n");
    ["# beta_error_factor:", "# t0_err_beta:", "# bic:", "# bic_basis:", "# trends:", "# fit_at_bound:"].forEach((line) => expect(oldLines).toContain(line));
    expect(oldLines).toContain(`# fit: ${TRANSIT_FIT_LABEL}`);

    const central: TransitFitResult = {
      ...PLAIN,
      parameters: PLAIN.parameters.map((parameter) => (parameter.name === "b" ? { ...parameter, value: 0, free: true, err: null, at_bound: true } : parameter)),
    };
    expect(transitFitCsvText(central, INPUT, CONTEXT).split("\n")).toContain("# fit_at_bound: b");
  });

  it("the table of the CSV ends with one column per trend term when the values are given", () => {
    expect(transitFitCsvColumns("bjd_tdb")).toEqual(["bjd_tdb", "flux", "flux_err", "baseline", "model", "residual", "norm_flux", "norm_model", "residual_ppm"]);
    expect(transitFitCsvColumns("bjd_tdb", ["airmass", "x"]).slice(-3)).toEqual(["residual_ppm", "trend_airmass", "trend_x"]);

    const given: TransitFitInput = {
      ...INPUT,
      trendOptions: [
        { name: "x", label: "x position", unit: "px", values: [512.1, 512.2, 512.3], problem: null },
        { name: "airmass", label: "airmass", unit: "airmass", values: [1.1, 1.2, 1.3], problem: null },
      ],
    };
    const lines = transitFitCsvText(WITH_TRENDS, given, CONTEXT).split("\n");
    const header = lines.findIndex((line) => line.startsWith("bjd_tdb,"));
    expect(lines[header]).toBe("bjd_tdb,flux,flux_err,baseline,model,residual,norm_flux,norm_model,residual_ppm,trend_airmass,trend_x");
    expect(lines.slice(header + 1, header + 4).map((line) => line.split(",").slice(-2))).toEqual([
      ["1.1", "512.1"],
      ["1.2", "512.2"],
      ["1.3", "512.3"],
    ]);
    expect(lines[header + 1].split(",").slice(0, 3)).toEqual(["2460310.4", "998.5", "0.3"]);
    expect(lines).toContain("# unit trend_x: px");
    expect(lines.some((line) => line.startsWith("# unit trend_airmass"))).toBe(false);

    const withoutValues = transitFitCsvText(WITH_TRENDS, INPUT, CONTEXT).split("\n");
    expect(withoutValues.find((line) => line.startsWith("bjd_tdb,"))).toBe("bjd_tdb,flux,flux_err,baseline,model,residual,norm_flux,norm_model,residual_ppm");
  });

  it("the log entry carries the enlarged errors, the BIC, the trend terms and fit_at_bound after the values of before", () => {
    const entry = transitFitEntry(doc(), WITH_TRENDS, "BJD_TDB");
    const valueKeys = Object.keys(entry.values);
    expect(valueKeys.slice(valueKeys.indexOf("n_in_transit") + 1)).toEqual([
      "beta_error_factor",
      "depth_err_beta",
      "t0_err_beta",
      "rp_err_beta",
      "a_rs_err_beta",
      "b_err_beta",
      "u1_err_beta",
      "u2_err_beta",
      "inclination_err_beta",
      "duration_t14_err_beta",
      "duration_t23_err_beta",
      "stellar_density_err_beta",
      "bic",
      "trend_airmass",
      "trend_airmass_err",
      "trend_airmass_err_beta",
      "trend_x",
      "trend_x_err",
      "trend_x_err_beta",
      "trend_seeing",
      "trend_seeing_err",
      "trend_seeing_err_beta",
      "fit_at_bound",
    ]);
    expect(entry.values.depth_err).toBe(0.000095);
    expect(entry.values.depth_err_beta).toBe(0.000095 * BETA);
    expect(entry.values.beta_error_factor).toBe(BETA);
    expect(entry.values.t0_err_beta).toBe(0.0000828 * BETA);
    expect(entry.values.a_rs_err_beta).toBeNull();
    expect(entry.values.duration_t14_err_beta).toBe(0.0005 * BETA);
    expect(entry.values.bic).toBe(228.18);
    expect(entry.values.trend_airmass).toBe(-7.53);
    expect(entry.values.trend_airmass_err_beta).toBe(0.29 * BETA);
    expect(entry.values.trend_seeing_err).toBeNull();
    expect(entry.values.fit_at_bound).toBe("");
    const paramKeys = Object.keys(entry.params);
    expect(paramKeys[paramKeys.length - 1]).toBe("trends");
    expect(entry.params.trends).toBe("airmass x seeing");
    expect(entry.notes[0]).toBe(transitFitLabel("transit", ["airmass", "x", "seeing"]));

    const old = transitFitEntry(doc(), PLAIN, "BJD_TDB");
    expect(old.values.beta_error_factor).toBeNull();
    expect(old.values.depth_err_beta).toBeNull();
    expect(old.values.bic).toBeNull();
    expect(old.values.fit_at_bound).toBe("");
    expect(old.params.trends).toBe("");

    const central: TransitFitResult = {
      ...PLAIN,
      parameters: PLAIN.parameters.map((parameter) => (parameter.name === "b" ? { ...parameter, value: 0, free: true, err: null, at_bound: true } : parameter)),
    };
    expect(transitFitEntry(doc(), central, "BJD_TDB").values.fit_at_bound).toBe("b");
  });
});
