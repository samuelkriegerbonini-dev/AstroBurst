import { typedInvoke } from "../infrastructure/tauri";
import type { ContinuumWindows } from "../shared/types/cube";
import type {
  LineMeasurement,
  LineModel,
  MeasuredLineSource,
  RadialVelocityCorrectionError,
  RadialVelocityCorrectionResponse,
  SpectralAxisInfo,
  VelocityConvention,
  X1dSpectrum,
} from "../shared/types/spectral";
import type { WavelengthFrameChoice } from "../shared/types/spectrum1d";

export function getSpectralAxis(path: string): Promise<SpectralAxisInfo> {
  return typedInvoke<SpectralAxisInfo>("spectral_axis_cmd", { path });
}

export function readX1dSpectrum(path: string, hdu: number | null = null): Promise<X1dSpectrum> {
  return typedInvoke<X1dSpectrum>("read_x1d_spectrum_cmd", { path, hdu });
}

export function getRadialVelocityCorrection(
  path: string,
  ra?: number | null,
  dec?: number | null,
): Promise<RadialVelocityCorrectionResponse> {
  return typedInvoke<RadialVelocityCorrectionResponse>("radial_velocity_correction_cmd", {
    path,
    ra: ra ?? null,
    dec: dec ?? null,
  });
}

export function isCorrectionError(
  response: RadialVelocityCorrectionResponse | null | undefined,
): response is RadialVelocityCorrectionError {
  return !!response && typeof (response as RadialVelocityCorrectionError).error === "string";
}

export interface MeasureLineOptions {
  z0: number;
  z1: number;
  continuum?: ContinuumWindows | null;
  restUm?: number | null;
  convention?: VelocityConvention;
  model?: LineModel;
  velocityShiftKms?: number | null;
  useErr?: boolean | null;
  useDq?: boolean | null;
  wavelengthFrame?: WavelengthFrameChoice | null;
  redshift?: number | null;
  lineId?: string | null;
  lineLabel?: string | null;
  resolvingPower?: number | null;
}

export function measureSpectralLine(
  path: string,
  source: MeasuredLineSource,
  opts: MeasureLineOptions,
): Promise<LineMeasurement> {
  return typedInvoke<LineMeasurement>("measure_spectral_line_cmd", {
    path,
    source,
    z0: opts.z0,
    z1: opts.z1,
    continuum: opts.continuum ?? null,
    restUm: opts.restUm ?? null,
    convention: opts.convention ?? "optical",
    model: opts.model ?? "none",
    velocityShiftKms: opts.velocityShiftKms ?? null,
    useErr: opts.useErr ?? null,
    useDq: opts.useDq ?? null,
    wavelengthFrame: opts.wavelengthFrame ?? null,
    redshift: opts.redshift ?? null,
    lineId: opts.lineId ?? null,
    lineLabel: opts.lineLabel ?? null,
    resolvingPower: opts.resolvingPower ?? null,
  });
}
