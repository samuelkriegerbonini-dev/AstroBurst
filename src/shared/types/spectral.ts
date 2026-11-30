import type { ContinuumWindows } from "./cube";
import type { RegionShape } from "./regions";
import type { WavelengthUnitSource } from "./spectrum1d";
import type { TsoPick } from "./tso";

export type SpectralAxisKind = "wave" | "awav" | "freq" | "vrad" | "vopt" | "velo" | "zopt" | "unknown";

export type VelocityConvention = "optical" | "radio" | "relativistic";

export type SpectralAxisMode = "wavelength_vac" | "wavelength_air" | "frequency" | "velocity";

export type CorrectionFrame = "none" | "heliocentric" | "barycentric";

export interface SpectralAxisInfo {
  kind: SpectralAxisKind;
  ctype: string;
  unit: string;
  header_unit: string;
  header_scale: number;
  values: number[];
  crval: number;
  cdelt: number;
  crpix: number;
  rest_wavelength_um: number | null;
  rest_frequency_hz: number | null;
  specsys: string | null;
  velosys: number | null;
  notes: string[];
  tabulated?: boolean;
}

export interface RadialVelocityCorrectionResult {
  barycentric_kms: number;
  heliocentric_kms: number;
  jd_mid: number;
  method: string;
  accuracy_kms: number;
  notes: string[];
  ra_deg: number;
  dec_deg: number;
  coordinate_source: string;
}

export interface RadialVelocityCorrectionError {
  error: string;
}

export type RadialVelocityCorrectionResponse = RadialVelocityCorrectionResult | RadialVelocityCorrectionError;

export type LineModel = "none" | "gaussian";

export const LINE_MODELS: readonly LineModel[] = ["none", "gaussian"];

export const LINE_MODEL_LABELS: Record<LineModel, string> = { none: "direct integration", gaussian: "direct + Gaussian fit" };

export type SpectrumSource =
  | { kind: "pixel"; x: number; y: number }
  | { kind: "region"; shape: RegionShape; background: RegionShape | null };

export interface FileSpectrumSource {
  kind: "file";
  hdu: number | null;
}

export type LineMeasurementSource = SpectrumSource | FileSpectrumSource;

export interface SeriesSpectrumSource {
  kind: "series";
  paths: string[];
  detector: string;
  sporder: number | null;
  pick: TsoPick;
}

export type MeasuredLineSource = LineMeasurementSource | SeriesSpectrumSource;

export interface TableSource {
  kind: "table";
  path: string;
  hdu: number;
}

export interface X1dTableRef {
  hdu: number;
  extver: number | null;
  n_rows: number;
}

export interface X1dSpectrum {
  path: string;
  hdu: number;
  extver: number | null;
  n_rows: number;
  wavelength_um: number[];
  wavelength_unit: string;
  flux: number[];
  flux_error: number[] | null;
  flux_unit: string;
  surf_bright: number[] | null;
  surf_bright_unit: string | null;
  background: number[] | null;
  npixels: number[] | null;
  dq: number[] | null;
  dq_table: "jwst" | "roman" | "hst" | "unknown";
  dq_flagged_rows: number;
  srctype: string | null;
  grating: string | null;
  filter: string | null;
  detector: string | null;
  instrument: string | null;
  target: string | null;
  other_tables: X1dTableRef[];
  notes: string[];
}

export interface LineVelocity {
  centroid_kms: number | null;
  sigma_kms: number | null;
  fwhm_kms: number | null;
  rest_um: number;
  convention: VelocityConvention;
  shift_applied_kms: number;
  axis_frame: string | null;
  redshift?: number;
  source_centroid_kms?: number | null;
  source_sigma_kms?: number | null;
  source_fwhm_kms?: number | null;
  centroid_err_kms?: number | null;
  sigma_err_kms?: number | null;
  fwhm_err_kms?: number | null;
  source_centroid_err_kms?: number | null;
  source_sigma_err_kms?: number | null;
  source_fwhm_err_kms?: number | null;
  z_line?: number | null;
  z_line_err?: number | null;
  resolving_power?: number | null;
  sigma_inst_kms?: number | null;
  sigma_corr_kms?: number | null;
  sigma_corr_err_kms?: number | null;
  fwhm_corr_kms?: number | null;
  source_sigma_corr_kms?: number | null;
  source_sigma_corr_err_kms?: number | null;
  source_fwhm_corr_kms?: number | null;
  unresolved?: boolean;
}

export interface GaussianFitResult {
  amplitude: number | null;
  centre: number | null;
  sigma: number | null;
  amplitude_err: number | null;
  centre_err: number | null;
  sigma_err: number | null;
  chi2: number | null;
  dof: number;
  iterations: number;
  converged: boolean;
  at_bound?: string[];
}

export interface FluxErrorTerms {
  pixel: number;
  level: number;
  slope: number;
}

export interface LineMeasurement {
  z0: number;
  z1: number;
  n_channels: number;
  n_channels_nominal?: number;
  axis_unit: string;
  flux_unit: string;
  continuum_level: number | null;
  continuum_slope: number | null;
  continuum_sigma: number | null;
  continuum_chi2_red?: number | null;
  continuum_reference: number | null;
  continuum_linear: boolean;
  continuum_channels: number;
  continuum_windows: ContinuumWindows;
  flux: number | null;
  flux_err: number | null;
  flux_si?: number | null;
  flux_si_err?: number | null;
  flux_cgs?: number | null;
  flux_cgs_err?: number | null;
  flux_physical_basis?: string;
  equivalent_width: number | null;
  centroid: number | null;
  sigma: number | null;
  fwhm: number | null;
  peak: number | null;
  peak_channel: number;
  peak_axis?: number | null;
  snr: number | null;
  equivalent_width_err?: number | null;
  centroid_err?: number | null;
  sigma_err?: number | null;
  fwhm_err?: number | null;
  errors_reliable?: boolean;
  width_errors_reliable?: boolean;
  velocity: LineVelocity | null;
  fit: GaussianFitResult | null;
  err_used: boolean;
  flux_err_terms: FluxErrorTerms | null;
  n_dq_excluded: number;
  n_nonfinite: number;
  n_bad_err: number;
  err_source: string;
  line_id?: string | null;
  line_label?: string | null;
  redshift?: number | null;
  wavelength_frame?: "air" | "vacuum" | null;
  wavelength_unit_source?: WavelengthUnitSource | null;
  notes: string[];
  elapsed_ms: number;
  source: MeasuredLineSource;
}
