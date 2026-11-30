import { typedInvoke, withPreview, getOutputDir, getPreviewUrl } from "../infrastructure/tauri";
import type {
  CollapseRangeMode,
  CollapseRangeResult,
  CollapseZeroPolicy,
  ContinuumWindows,
  CubeDims,
  CubeSpectrum,
  LineFitConfig,
  LineFitResult,
  LineFitSpaxel,
  MomentConfig,
  MomentMapsResult,
  NullableSeries,
  RegionSpectrum,
  RegionSpectrumWire,
  ScienceDqPolicy,
} from "../shared/types/cube";
import type { RegionShape } from "../shared/types/regions";
import { sourceFile } from "../utils/imageRef";

interface RawCubeSpectrum {
  spectrum?: number[];
  values?: number[];
  wavelengths?: number[] | null;
  is_spectral?: boolean;
  flux_jy?: number[] | null;
  err?: NullableSeries | null;
}

export async function releaseCubes(paths: readonly string[]): Promise<void> {
  const sources = [...new Set(paths.map((p) => sourceFile(p)))];
  const settled = await Promise.allSettled(sources.map((path) => typedInvoke<void>("release_cube_cmd", { path })));
  settled.forEach((s, i) => {
    if (s.status === "rejected") console.warn(`[AstroBurst] Could not release the cube mapping of ${sources[i]}:`, s.reason);
  });
}

export function getCubeInfo(path: string): Promise<CubeDims> {
  return typedInvoke<CubeDims>("get_cube_info", { path });
}

export async function getCubeFrame(
  path: string,
  frameIndex: number,
  outputPath: string,
  outputFits?: string,
): Promise<{ output_path: string; fits_path?: string }> {
  const dir = await getOutputDir();
  const resolve = (p: string) => p.startsWith("./output") ? p.replace("./output", dir) : p;
  return typedInvoke<{ output_path: string; fits_path?: string }>("get_cube_frame", {
    path,
    frameIndex,
    outputPath: resolve(outputPath),
    outputFits: outputFits ? resolve(outputFits) : undefined,
  });
}

export function toCubeSpectrum(raw: RawCubeSpectrum, x: number, y: number): CubeSpectrum {
  return {
    values: raw.values ?? raw.spectrum ?? [],
    wavelengths: raw.wavelengths ?? [],
    x,
    y,
    is_spectral: raw.is_spectral,
    flux_jy: raw.flux_jy ?? null,
    err: raw.err ? nanForNull(raw.err) : null,
  };
}

export async function getCubeSpectrum(path: string, x: number, y: number): Promise<CubeSpectrum> {
  const raw = await typedInvoke<RawCubeSpectrum>("get_cube_spectrum", { path, x, y });
  return toCubeSpectrum(raw, x, y);
}

function nanForNull(series: NullableSeries): number[] {
  return series.map((value) => value ?? Number.NaN);
}

function optionalSeries(series: NullableSeries | null | undefined): number[] | null {
  return series ? nanForNull(series) : null;
}

export function fromRegionSpectrumWire(wire: RegionSpectrumWire): RegionSpectrum {
  const { sum_raw: sumRaw, flux_jy_raw: fluxJyRaw, ...rest } = wire;
  return {
    ...rest,
    sum: nanForNull(wire.sum),
    mean: nanForNull(wire.mean),
    bg_per_pixel: optionalSeries(wire.bg_per_pixel),
    flux_jy: optionalSeries(wire.flux_jy),
    err: optionalSeries(wire.err),
    err_scaled: optionalSeries(wire.err_scaled),
    mean_err: optionalSeries(wire.mean_err),
    bg_err_per_pixel: optionalSeries(wire.bg_err_per_pixel),
    flux_jy_err: optionalSeries(wire.flux_jy_err),
    ...(sumRaw ? { sum_raw: nanForNull(sumRaw) } : {}),
    ...(fluxJyRaw !== undefined ? { flux_jy_raw: optionalSeries(fluxJyRaw) } : {}),
  };
}

export async function getCubeSpectrumRegion(
  path: string,
  shape: RegionShape,
  background: RegionShape | null,
  continuum: ContinuumWindows | null = null,
): Promise<RegionSpectrum> {
  const wire = await typedInvoke<RegionSpectrumWire>("get_cube_spectrum_region_cmd", { path, shape, background, continuum });
  return fromRegionSpectrumWire(wire);
}

export function collapseCubeRange(
  path: string,
  outputDir: string | undefined,
  z0: number,
  z1: number,
  mode: CollapseRangeMode,
  zeroPolicy?: CollapseZeroPolicy,
  dqPolicy?: ScienceDqPolicy,
): Promise<CollapseRangeResult> {
  return withPreview<CollapseRangeResult>("collapse_cube_range_cmd", outputDir, { path, z0, z1, mode, ...(zeroPolicy ? { zeroPolicy } : {}), ...(dqPolicy ? { dqPolicy } : {}) });
}

export async function computeMomentMaps(
  path: string,
  outputDir: string | undefined,
  config: MomentConfig,
): Promise<MomentMapsResult> {
  const dir = outputDir && outputDir !== "./output" ? outputDir : await getOutputDir();
  const result = await typedInvoke<MomentMapsResult>("moment_maps_cmd", { path, outputDir: dir, config });
  const [m0, m1, m2, coverage] = await Promise.all([
    getPreviewUrl(result.m0.png_path),
    getPreviewUrl(result.m1.png_path),
    getPreviewUrl(result.m2.png_path),
    result.coverage ? getPreviewUrl(result.coverage.png_path) : Promise.resolve(undefined),
  ]);
  return {
    ...result,
    m0: { ...result.m0, previewUrl: m0 },
    m1: { ...result.m1, previewUrl: m1 },
    m2: { ...result.m2, previewUrl: m2 },
    ...(result.coverage ? { coverage: { ...result.coverage, previewUrl: coverage } } : {}),
  };
}

export async function fitCubeLines(
  path: string,
  outputDir: string | undefined,
  config: LineFitConfig,
): Promise<LineFitResult> {
  const dir = outputDir && outputDir !== "./output" ? outputDir : await getOutputDir();
  const result = await typedInvoke<LineFitResult>("cube_line_fit_cmd", { path, outputDir: dir, config });
  const entries = Object.entries(result.planes);
  const urls = await Promise.all(entries.map(([, files]) => getPreviewUrl(files.png_path)));
  const planes = Object.fromEntries(entries.map(([plane, files], i) => [plane, { ...files, previewUrl: urls[i] }]));
  return { ...result, planes };
}

export function inspectLineFitSpaxel(path: string, config: LineFitConfig, x: number, y: number): Promise<LineFitSpaxel> {
  return typedInvoke<LineFitSpaxel>("cube_line_fit_spaxel_cmd", { path, config, x, y });
}
