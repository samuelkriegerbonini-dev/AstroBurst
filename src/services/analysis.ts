import { typedInvoke, withPreview } from "../infrastructure/tauri";
import { toUint8Array, parseFftBuffer } from "../infrastructure/tauri/parsers";
import type { HistogramData, FftData, TimeSeriesResult, TimeSeriesTarget, PixelTableResult } from "../shared/types/analysis";
import type { StarDetectionResult } from "../shared/types/processing";
import { parseFftGrid } from "../utils/fftHeader";

export function computeHistogram(
  path: string,
  excludeDq = false,
  range: { lo: number; hi: number } | null = null,
): Promise<HistogramData> {
  return typedInvoke<HistogramData>("compute_histogram", { path, excludeDq, lo: range?.lo ?? null, hi: range?.hi ?? null });
}

export async function computeFftSpectrum(path: string): Promise<FftData> {
  const raw = await typedInvoke<ArrayBuffer>("compute_fft_spectrum", { path });
  const bytes = toUint8Array(raw);
  return { ...parseFftBuffer(bytes), ...parseFftGrid(bytes) };
}

export function detectStars(path: string, sigma = 5.0, maxStars = 200): Promise<StarDetectionResult> {
  return typedInvoke<StarDetectionResult>("detect_stars", { path, sigma, maxStars });
}

export function detectStarsComposite(sigma = 5.0, maxStars = 200, rgbPath: string | null = null): Promise<StarDetectionResult> {
  return typedInvoke<StarDetectionResult>("detect_stars_composite", { sigma, maxStars, path: rgbPath });
}

export interface SubframeMetrics {
  file_path: string;
  file_name: string;
  star_count: number;
  median_fwhm: number;
  median_eccentricity: number;
  median_snr: number;
  background_median: number;
  background_sigma: number;
  noise_ratio: number;
  noise_sigma: number;
  noise_fraction: number;
  weight: number;
  accepted: boolean;
}

export interface SubframeAnalysisResult {
  subframes: SubframeMetrics[];
  total: number;
  accepted: number;
  rejected: number;
  elapsed_ms: number;
}

export interface SubframeOptions {
  maxFwhm?: number;
  maxEccentricity?: number;
  minSnr?: number;
  minStars?: number;
  fwhmWeight?: number;
  eccentricityWeight?: number;
  snrWeight?: number;
  noiseWeight?: number;
}

export function analyzeSubframes(
  paths: string[],
  options: SubframeOptions = {},
): Promise<SubframeAnalysisResult> {
  return typedInvoke<SubframeAnalysisResult>("analyze_subframes_cmd", {
    paths,
    maxFwhm: options.maxFwhm,
    maxEccentricity: options.maxEccentricity,
    minSnr: options.minSnr,
    minStars: options.minStars,
    fwhmWeight: options.fwhmWeight,
    eccentricityWeight: options.eccentricityWeight,
    snrWeight: options.snrWeight,
    noiseWeight: options.noiseWeight,
  });
}

export interface StfRenderResult {
  png_path: string;
  previewUrl?: string;
  shadow: number;
  midtone: number;
  highlight: number;
}

export function applyStfRender(
  path: string,
  outputDir: string | undefined,
  shadow: number,
  midtone: number,
  highlight: number,
): Promise<StfRenderResult> {
  return withPreview<StfRenderResult>("apply_stf_render", outputDir, { path, shadow, midtone, highlight });
}

export interface StarPhotometry {
  x: number;
  y: number;
  peak: number;
  net_flux: number;
  flux_err: number;
  mag_inst: number | null;
  snr: number;
  fwhm: number | null;
  aperture_radius: number;
  aperture_pixels: number;
  aperture_area: number;
  bg_mean: number;
  bg_sigma: number;
  bg_pixels: number;
  saturated: boolean;
  saturation_source: string;
  n_masked: number;
  n_nonfinite: number;
  n_saturated: number;
  err_used: boolean;
  aperture_correction: number | null;
  ee_in_aperture: number | null;
  flux_total: number | null;
  plateau_radius: number | null;
  flux_jy: number | null;
  flux_err_jy: number | null;
  mag_ab: number | null;
  mag_ab_err: number | null;
  mag_ab_total: number | null;
  st_mag: number | null;
  sky_inner: number;
  sky_outer: number;
  growth_curve: GrowthPoint[];
  ee50_radius: number | null;
  ee80_radius: number | null;
  total_is_lower_limit?: boolean;
  total_limit_reason?: string | null;
  masked_fraction?: number;
  warnings: string[];
}

export interface PhotometryUpperLimit {
  limit_sigma: number;
  f_corr: number | null;
  f_corr_requested: number | null;
  is_limit: boolean;
  upper_limit_native: number | null;
  upper_limit_jy: number | null;
  upper_limit_ab: number | null;
  rule: string;
}

export interface GrowthPoint {
  r: number;
  flux: number;
}

export type FluxConvention =
  | { kind: "jwst_mjy_sr"; pixar_sr: number; pixar_a2: number | null; derived_pixar: boolean }
  | { kind: "jwst_dn_per_sec"; photmjsr: number; pixar_sr: number }
  | {
      kind: "hst_counts";
      photflam: number;
      photplam: number;
      photzpt: number;
      per_second: boolean;
      exptime: number | null;
    }
  | { kind: "roman_dn_per_sec"; mjy_per_dn_s: number; pixar_sr: number }
  | {
      kind: "generic_zero_point";
      zp: number;
      keyword: string;
      per_second: boolean;
      exptime: number | null;
      system?: MagSystem;
      exptime_applied?: boolean;
    }
  | { kind: "flux_density_per_pixel"; jy_per_unit: number; unit: string }
  | { kind: "survey_zero_point"; zp_ab: number; source: string; exptime_applied: number | null };

export type MagSystem = "ab" | "vega" | "st" | "unknown";

export interface UserZeroPoint {
  zp: number;
  system: "ab" | "vega";
  per_second: boolean;
}

export interface PhotCal {
  convention: FluxConvention;
  bunit: string | null;
  notes: string[];
  warnings: string[];
  label: string;
  origin?: string;
  mag_system?: MagSystem;
  jy_per_native_unit?: number | null;
  area_applied?: boolean;
}

export interface PhotometryMeasurement {
  photometry: StarPhotometry;
  limit?: PhotometryUpperLimit | null;
  sky?: { ra: number; dec: number } | null;
  gaia?: { gmag?: number | null; bp_rp: number; separation_arcsec: number } | null;
  photcal: PhotCal | null;
  bunit?: string | null;
  summed_unit?: string | null;
  warnings: string[];
  masked: boolean;
  gain_used?: number | null;
  elapsed_ms: number;
}

export type PoissonRoute = "header_gain" | "err_plane" | "unavailable";

export type UnitClass = "counts" | "count_rate" | "electrons" | "electron_rate" | "calibrated" | "other";

export interface GainModel {
  gain_e_per_adu: number | null;
  source: string | null;
  gain_card: number | null;
  unit_class: UnitClass;
  ncombine: number | null;
  combine_method: string | null;
  drizzle_scale: number | null;
  combine_scaled: boolean;
  effective_gain: number | null;
  fallback_gain: number | null;
  poisson_route: PoissonRoute;
  note: string | null;
}

export function photometryGainModel(path: string): Promise<GainModel> {
  return typedInvoke<GainModel>("photometry_gain_model_cmd", { path });
}

export interface PhotometryOptions {
  apertureRadius?: number;
  annulusInner?: number;
  annulusOuter?: number;
  gaiaMatch?: boolean;
  excludeDq?: boolean;
  gain?: number;
  zeroPoint?: UserZeroPoint | null;
  fCorr?: number | null;
  limitSigma?: number | null;
}

export function finiteSky(sky: { ra: number | null; dec: number | null } | null | undefined): { ra: number; dec: number } | null {
  if (!sky) return null;
  const { ra, dec } = sky;
  return typeof ra === "number" && typeof dec === "number" && Number.isFinite(ra) && Number.isFinite(dec) ? { ra, dec } : null;
}

export async function measurePhotometry(
  path: string,
  x: number,
  y: number,
  options: PhotometryOptions = {},
): Promise<PhotometryMeasurement> {
  const res = await typedInvoke<PhotometryMeasurement>("measure_photometry_cmd", {
    path,
    x,
    y,
    apertureRadius: options.apertureRadius ?? null,
    annulusInner: options.annulusInner ?? null,
    annulusOuter: options.annulusOuter ?? null,
    gaiaMatch: options.gaiaMatch ?? false,
    excludeDq: options.excludeDq ?? false,
    gain: options.gain ?? null,
    zeroPoint: options.zeroPoint ?? null,
    fCorr: options.fCorr ?? null,
    limitSigma: options.limitSigma ?? null,
  });
  return { ...res, sky: finiteSky(res.sky) };
}

export interface BatchPhotometryRow {
  index: number;
  photometry: StarPhotometry | null;
  limit?: PhotometryUpperLimit | null;
  sky: { ra: number; dec: number } | null;
  error: string | null;
}

export interface BatchPhotometryResult {
  rows: BatchPhotometryRow[];
  photcal: PhotCal | null;
  bunit?: string | null;
  summed_unit?: string | null;
  warnings: string[];
  masked: boolean;
  gain_used?: number | null;
  n_measured: number;
  n_failed: number;
  elapsed_ms: number;
}

export interface BatchPhotometryOptions extends Omit<PhotometryOptions, "gaiaMatch"> {
  withGrowthCurve?: boolean;
}

export async function measurePhotometryBatch(
  path: string,
  points: [number, number][],
  options: BatchPhotometryOptions = {},
): Promise<BatchPhotometryResult> {
  const res = await typedInvoke<BatchPhotometryResult>("measure_photometry_batch_cmd", {
    path,
    points,
    apertureRadius: options.apertureRadius ?? null,
    annulusInner: options.annulusInner ?? null,
    annulusOuter: options.annulusOuter ?? null,
    gain: options.gain ?? null,
    excludeDq: options.excludeDq ?? false,
    withGrowthCurve: options.withGrowthCurve ?? false,
    zeroPoint: options.zeroPoint ?? null,
    fCorr: options.fCorr ?? null,
    limitSigma: options.limitSigma ?? null,
  });
  return { ...res, rows: res.rows.map((row) => ({ ...row, sky: finiteSky(row.sky) })) };
}

export interface TimeSeriesOptions {
  apertureRadius: number;
  annulusInner?: number | null;
  annulusOuter?: number | null;
  gain?: number | null;
  excludeDq?: boolean;
  trackDrift?: boolean;
  targetRa?: number | null;
  targetDec?: number | null;
  siteLat?: number | null;
  siteLon?: number | null;
  siteHeight?: number | null;
  zeroPoint?: UserZeroPoint | null;
}

export function timeSeriesPhotometry(
  paths: string[],
  targets: TimeSeriesTarget[],
  opts: TimeSeriesOptions,
): Promise<TimeSeriesResult> {
  return typedInvoke<TimeSeriesResult>("time_series_photometry_cmd", {
    paths,
    targets,
    apertureRadius: opts.apertureRadius,
    annulusInner: opts.annulusInner ?? null,
    annulusOuter: opts.annulusOuter ?? null,
    gain: opts.gain ?? null,
    excludeDq: opts.excludeDq ?? false,
    trackDrift: opts.trackDrift ?? true,
    targetRa: opts.targetRa ?? null,
    targetDec: opts.targetDec ?? null,
    siteLat: opts.siteLat ?? null,
    siteLon: opts.siteLon ?? null,
    siteHeight: opts.siteHeight ?? null,
    zeroPoint: opts.zeroPoint ?? null,
  });
}

export function pixelTable(path: string, x: number, y: number, size = 7): Promise<PixelTableResult> {
  return typedInvoke<PixelTableResult>("pixel_table_cmd", { path, x, y, size });
}
