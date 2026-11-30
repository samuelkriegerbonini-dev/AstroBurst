import { describe, expect, it, vi } from "vitest";
import {
  BATCH_ROWS_NOTE,
  EMPTY_LOG,
  EXCLUDE_ROW_NOTE,
  MAX_LOG_ENTRIES,
  MEASUREMENT_KINDS,
  MeasurementLogCore,
  batchPhotometryEntry,
  crossMatchEntry,
  dqHandlingOf,
  entrySummary,
  fileNameOf,
  filterEntries,
  formatLogValue,
  imageLabelOf,
  lineCutEntry,
  lineEntry,
  lineFitEntry,
  lineUnitNote,
  measurementLogCsv,
  measurementLogCsvFileName,
  medianOf,
  photometryEntry,
  pixelEntry,
  profileDqHandling,
  profileLogReady,
  pvEntry,
  radialProfileEntry,
  regionLogReady,
  regionStatsEntries,
  sbProfileEntry,
  skySeparationEntry,
  spectrumCompareEntry,
  spectrumExportEntry,
  spectrumUnitOf,
  statisticsEntry,
  statisticsLogReady,
  timeSeriesEntry,
  type MeasurementKind,
  type MeasurementLogDraft,
  type MeasurementLogEntry,
  type MeasurementProvenance,
  type RegionStatsMeasured,
  type StatisticsLogInput,
} from "../measurementLog";
import type { BatchPhotometryResult, PhotCal, PhotometryMeasurement, StarPhotometry } from "../../services/analysis";
import type { PixelTableResult, TimeSeriesFrame, TimeSeriesResult } from "../../shared/types/analysis";
import type { SkySeparationResult } from "../../shared/types/astrometry";
import type { CrossMatchResult } from "../../shared/types/catalog";
import type { FrameGeometry } from "../../shared/types/geometry";
import type { ChannelStatisticsBody } from "../../shared/types/statistics";
import type { LineMeasurement, LineVelocity, SpectralAxisInfo } from "../../shared/types/spectral";
import type { Spectrum1d } from "../../shared/types/spectrum1d";
import type {
  LineCut,
  RadialProfile,
  Region,
  RegionCalibrated,
  RegionShape,
  RegionStats,
  RegionStatsEntry,
  SbProfile,
} from "../../shared/types/regions";
import type { PvDiagramResult, PvRun } from "../../shared/types/pv";
import type { RegionSpectrum } from "../../shared/types/cube";
import type { LineFitRun } from "../lineFit";
import type { SpectrumExportInput } from "../spectrumExport";
import type { ComparisonCsvInput, ComparisonEntry } from "../spectrumCompare";
import type { TableEntryData } from "../x1dCompare";
import { APP_VERSION } from "../constants";

const CLOCK = "2026-09-25T12:00:00.000Z";
const PROV: MeasurementProvenance = { file: "x.fits", image: "original" };
const CIRCLE: RegionShape = { shape: "circle", x: 10, y: 20, r: 4 };
const ANNULUS: RegionShape = { shape: "annulus", x: 10, y: 20, r_inner: 8, r_outer: 12 };
const LINE: Extract<RegionShape, { shape: "line" }> = { shape: "line", x1: 1, y1: 2, x2: 4, y2: 6 };

function makeStore(): { store: MeasurementLogCore; listener: ReturnType<typeof vi.fn> } {
  let n = 0;
  const store = new MeasurementLogCore(
    () => new Date(CLOCK),
    () => `id${++n}`,
  );
  const listener = vi.fn();
  store.subscribe(listener);
  return { store, listener };
}

function draft(extra: Partial<MeasurementLogDraft> = {}): MeasurementLogDraft {
  return {
    kind: "photometry",
    file: "x.fits",
    image: "original",
    dq: "off",
    unit: null,
    source: "s",
    params: {},
    values: {},
    notes: [],
    ...extra,
  };
}

function star(extra: Partial<StarPhotometry> = {}): StarPhotometry {
  return {
    x: 10,
    y: 20,
    peak: 500,
    net_flux: 1234.5,
    flux_err: 12.3,
    mag_inst: -7.73,
    snr: 100.4,
    fwhm: 3.2,
    aperture_radius: 4.8,
    aperture_pixels: 72,
    aperture_area: 72.4,
    bg_mean: 10,
    bg_sigma: 1.5,
    bg_pixels: 300,
    saturated: false,
    saturation_source: "none",
    n_masked: 2,
    n_nonfinite: 0,
    n_saturated: 0,
    err_used: true,
    aperture_correction: null,
    ee_in_aperture: null,
    flux_total: null,
    plateau_radius: null,
    flux_jy: 2.5e-6,
    flux_err_jy: 1e-8,
    mag_ab: 22.9,
    mag_ab_err: 0.01,
    mag_ab_total: null,
    st_mag: null,
    sky_inner: 9.6,
    sky_outer: 14.4,
    growth_curve: [],
    ee50_radius: null,
    ee80_radius: null,
    warnings: [],
    ...extra,
  };
}

const PHOTCAL: PhotCal = {
  convention: { kind: "jwst_mjy_sr", pixar_sr: 1e-13, pixar_a2: null, derived_pixar: false },
  bunit: "MJy/sr",
  notes: [],
  warnings: [],
  label: "JWST MJy/sr",
};

const RATE_PHOTCAL: PhotCal = {
  convention: { kind: "jwst_dn_per_sec", photmjsr: 0.5, pixar_sr: 1e-13 },
  bunit: "DN/s",
  notes: [],
  warnings: [],
  label: "JWST DN/s",
};

const AB_USER: PhotCal = {
  area_applied: false,
  bunit: "adu",
  convention: { exptime: null, exptime_applied: false, keyword: "user", kind: "generic_zero_point", per_second: false, system: "ab", zp: 25.0 },
  jy_per_native_unit: 3.63078054770101e-7,
  mag_system: "ab",
  notes: ["user zero point: mag = 25.0 - 2.5 log10(sum)"],
  origin: "user zero point 25.0 AB",
  warnings: ["calibrated with a user zero point"],
  label: "user zero point (AB)",
};

const VEGA_USER: PhotCal = {
  area_applied: false,
  bunit: "adu",
  convention: { exptime: null, exptime_applied: false, keyword: "user", kind: "generic_zero_point", per_second: false, system: "vega", zp: 21.432 },
  jy_per_native_unit: null,
  mag_system: "vega",
  notes: ["user zero point: mag = 21.432 - 2.5 log10(sum)"],
  origin: "user zero point 21.432 Vega",
  warnings: [
    "calibrated with a user zero point",
    "the user zero point is in the Vega system: magnitudes are in the Vega system and no AB magnitude or flux in Jy is given",
  ],
  label: "user zero point (Vega)",
};

const MJY_PHOTOMETRY_UNIT_NOTE =
  "net_flux, flux_err, flux_total in MJy/sr x pix; peak, bg_mean, bg_sigma in MJy/sr (pixel values); flux_jy, flux_err_jy in Jy; mag_inst, mag_ab, mag_ab_err, mag_ab_total, mag, mag_err, gaia_gmag, gaia_bp_rp in mag (mag and mag_err in the system of the parameter mag_system); x, y, fwhm, ee50_radius, ee80_radius in px; ra, dec in deg; aperture_correction = flux_total / net_flux and ee_in_aperture = net_flux / flux_total, both dimensionless";
const MJY_REGION_SUM_NOTE = "sum, sum_err, net_sum, net_err in MJy/sr x pix";
const FALLBACK_APERTURE_WARNING = "FWHM not measured: the automatic aperture radius of 6.0 px is a fallback, not 1.5 x FWHM";
const NO_DATA_WARNING = "3 aperture pixels without data (non-finite): the flux is a lower limit";

function photometry(extra: Partial<PhotometryMeasurement> = {}): PhotometryMeasurement {
  return { photometry: star(), sky: { ra: 150.1, dec: 2.2 }, gaia: null, photcal: PHOTCAL, warnings: ["w1"], masked: true, elapsed_ms: 3, ...extra };
}

function region(id: string, overrides: Partial<Region> = {}): Region {
  return {
    id,
    shape: CIRCLE,
    props: { color: null, width: null, text: null, dash: null, include: true },
    backgroundId: null,
    ...overrides,
  };
}

function stats(overrides: Partial<RegionStats> = {}): RegionStats {
  return {
    count: 49,
    n_nan: 0,
    n_excluded: 2,
    n_padding: 0,
    area: 50.27,
    bounds: { x0: 6, y0: 16, x1: 14, y1: 24 },
    clipped: false,
    sum: 196,
    mean: 4,
    median: 4,
    mad: 0,
    sigma: 0,
    std: 0.5,
    min: 3,
    max: 5,
    clipped_mean: 4,
    clipped_median: 4,
    clipped_sigma: 0,
    n_rejected: 0,
    background: null,
    net_sum: null,
    net_snr: null,
    sum_err: null,
    weighted_mean: null,
    calibrated: null,
    ...overrides,
  };
}

function calibrated(overrides: Partial<RegionCalibrated> = {}): RegionCalibrated {
  return {
    flux_source: "sum",
    flux_native: 196,
    flux_err_native: null,
    flux_jy: 3.92e-6,
    flux_err_jy: null,
    mag_ab: 22.417,
    mag_ab_err: null,
    st_mag: null,
    area_arcsec2: 0.126,
    geometric_area_arcsec2: 0.126,
    sb_mag_arcsec2: 20.17,
    ra: 150.5,
    dec: 2.25,
    pa_sky_deg: 12.5,
    ...overrides,
  };
}

function lineMeasurement(extra: Partial<LineMeasurement> = {}): LineMeasurement {
  return {
    z0: 10,
    z1: 30,
    n_channels: 21,
    axis_unit: "um",
    flux_unit: "Jy/beam x um",
    continuum_level: 0.5,
    continuum_slope: 0.01,
    continuum_sigma: 0.02,
    continuum_reference: 1.0,
    continuum_linear: true,
    continuum_channels: 8,
    continuum_windows: [[2, 8], [32, 38]],
    flux: 1.5,
    flux_err: 0.1,
    equivalent_width: -0.002,
    centroid: 1.0012,
    sigma: 0.0005,
    fwhm: 0.0012,
    peak: 3.2,
    peak_channel: 20,
    snr: 25,
    velocity: { centroid_kms: 12.5, sigma_kms: 150, fwhm_kms: 353.2, rest_um: 0.6565, convention: "optical", shift_applied_kms: -7.25, axis_frame: "barycentric" },
    fit: { amplitude: 3.1, centre: 1.0011, sigma: 0.00049, amplitude_err: 0.1, centre_err: 0.00001, sigma_err: 0.00002, chi2: 12.3, dof: 15, iterations: 6, converged: true },
    err_used: false,
    flux_err_terms: null,
    n_dq_excluded: 0,
    n_nonfinite: 0,
    n_bad_err: 0,
    err_source: "none",
    notes: ["line note"],
    elapsed_ms: 2,
    source: { kind: "pixel", x: 3, y: 4 },
    ...extra,
  };
}

function frame(index: number, targets: (StarPhotometry | null)[], extra: Partial<TimeSeriesFrame> = {}): TimeSeriesFrame {
  return {
    index,
    path: `/run/f${index}.fits`,
    file_name: `f${index}.fits`,
    jd_mid: 2460000.5 + index,
    time_source: "DATE-OBS + EXPTIME/2 (UTC)",
    exptime: 60,
    filter: "V",
    airmass: 1.2,
    geometry: null,
    offset: null,
    photcal_label: null,
    targets,
    errors: targets.map(() => null),
    skipped: null,
    ...extra,
  };
}

function geometry(extra: Partial<FrameGeometry> = {}): FrameGeometry {
  return {
    jd_utc: 2460310.5,
    jd_tt: 2460310.5008,
    jd_tdb: 2460310.5008,
    bjd_tdb: 2460310.5041234,
    hjd_utc: 2460310.5033211,
    bjd_source: "computed",
    lst_deg: 100,
    hour_angle_deg: 10,
    altitude_deg: 65.4321,
    azimuth_deg: 200,
    airmass_computed: 1.09876,
    airmass_formula: "Kasten & Young 1989",
    parallactic_angle_deg: -23.456,
    sun_altitude_deg: -30,
    moon_altitude_deg: 5,
    moon_illumination: 0.5,
    moon_separation_deg: 80,
    time_scale_notes: [],
    ...extra,
  };
}

function timeSeries(frames: TimeSeriesFrame[]): TimeSeriesResult {
  return {
    reference_path: "/run/f0.fits",
    targets: [
      { x: 10, y: 10, label: "T", role: "target" },
      { x: 40, y: 40, label: "C1", role: "comp" },
      { x: 70, y: 70, label: "C2", role: "comp" },
    ],
    frames,
    n_frames: frames.length,
    n_skipped: frames.filter((f) => f.skipped !== null).length,
    warnings: ["ts warning"],
    area_mixed: false,
    geometry_target: null,
    geometry_notes: [],
    elapsed_ms: 5,
  };
}

function analyticSeries(): TimeSeriesResult {
  const comps = () => [star({ net_flux: 50, flux_err: 1 }), star({ net_flux: 50, flux_err: 1 })];
  return timeSeries([
    frame(0, [star({ net_flux: 100, flux_err: 1 }), ...comps()]),
    frame(1, [star({ net_flux: 100, flux_err: 1 }), ...comps()]),
    frame(2, [star({ net_flux: 110, flux_err: 1 }), ...comps()]),
  ]);
}

function pixelResult(extra: Partial<PixelTableResult> = {}): PixelTableResult {
  return {
    x: 12,
    y: 34,
    size: 3,
    x0: 11,
    y0: 33,
    values: [
      [1, 2, 3],
      [4, 5.5, 6],
      [7, 8, 9],
    ],
    err: [
      [0.1, 0.1, 0.1],
      [0.1, 0.25, 0.1],
      [0.1, 0.1, 0.1],
    ],
    dq: [
      [0, 0, 0],
      [0, 4, 0],
      [0, 0, 0],
    ],
    dq_names: [
      [null, null, null],
      [null, "SATURATED", null],
      [null, null, null],
    ],
    dq_table: "JWST",
    unit: "MJy/sr",
    stats: { min: 1, max: 9, mean: 5.06, median: 5.5, n_finite: 9, n_nan: 0 },
    err_stats: null,
    wavelength: null,
    wavelength_stats: null,
    wavelength_unit: null,
    elapsed_ms: 1,
    ...extra,
  };
}

function channelBody(mean: number): ChannelStatisticsBody {
  return {
    statistics: {
      count: 100,
      total: 100,
      fraction: 1,
      mean,
      median: mean,
      avg_dev: 0.1,
      mad: 0.1,
      bwmv_sqrt: 0.12,
      min: 0,
      max: 10,
      sum: mean * 100,
      variance: 0.04,
      std_dev: 0.2,
      nan_count: 0,
      padding: 0,
      excluded: 3,
    },
    noise: { sigma: 0.05, fraction: 0.9, iterations: 3, method: "k-sigma MRS" },
    noise_note: null,
    data_min: 0,
    data_max: 10,
  };
}

function statisticsInput(extra: Partial<StatisticsLogInput> = {}): StatisticsLogInput {
  return {
    channels: [{ label: "K", body: channelBody(2.5) }],
    unit: "ADU",
    masked: true,
    dqExcluded: 17,
    elapsedMs: 4,
    regionKind: null,
    composite: false,
    noise: true,
    excludeDq: true,
    region: null,
    ...extra,
  };
}

function crossMatch(): CrossMatchResult {
  return {
    matches: [],
    sources: [],
    astrometry: { median_d_ra_arcsec: 0.05, median_d_dec_arcsec: -0.02, rms_arcsec: 0.12, n: 40 },
    zero_point: { zp: 25.31, zp_err: 0.02, colour_coeff: null, rms: 0.05, n_used: 38, n_rejected: 2, n_without_colour: 0, band: "G", colour_term_used: false },
    photcal_present: false,
    epoch_year: 2024.3,
    n_detected: 60,
    n_catalog: 120,
    band: "G",
    match_radius_arcsec: 2,
    elapsed_ms: 9,
    warnings: ["xm warning"],
    aperture: { kind: "auto", fwhm_factor: 1.5, median_radius_px: 7.06, min_radius_px: 4.62, max_radius_px: 9.06 },
  };
}

function waveAxis(values: number[]): SpectralAxisInfo {
  return {
    kind: "wave",
    ctype: "WAVE",
    unit: "um",
    header_unit: "um",
    header_scale: 1,
    values,
    crval: values[0],
    cdelt: values.length > 1 ? values[1] - values[0] : 0,
    crpix: 1,
    rest_wavelength_um: null,
    rest_frequency_hz: null,
    specsys: "TOPOCENT",
    velosys: null,
    notes: [],
  };
}

function exportInput(): SpectrumExportInput {
  return {
    fileName: "x.fits#hdu=1",
    axis: waveAxis([1.0, 1.001]),
    mode: "wavelength_vac",
    restUm: null,
    convention: "optical",
    correction: "none",
    correctionResult: null,
    source: { kind: "pixel", x: 3, y: 4 },
    regionId: null,
    regionText: null,
    backgroundId: null,
    view: "sum",
    bunit: "Jy/beam",
    values: [1, 2],
    region: null,
    pixelFluxJy: null,
    pixelFluxJyError: null,
    sky: { ra: 10, dec: -5 },
    exportedAtUtc: CLOCK,
  };
}

function comparisonEntry(id: string, label: string): ComparisonEntry {
  return { id, kind: "region", label, color: "#fff", source: { kind: "region", shape: CIRCLE, background: null }, regionText: null, backgroundId: null, region: null, pixel: null, table: null, error: null };
}

function x1dTable(): TableEntryData {
  return {
    path: "C:/d/jw01266005001_02103_00001_nrs1_x1d.fits",
    hdu: 1,
    nRows: 3814,
    fluxUnit: "Jy",
    sbUnit: "MJy/sr",
    resampled: { flux: [1, 2], fluxErr: [0.1, 0.2], surfBright: null, rowsUsed: 3802, droppedDq: 12, overlap: [1.0, 1.001] },
  };
}

function comparisonInput(): ComparisonCsvInput {
  return {
    fileName: "x.fits",
    view: "mean",
    mode: "offset",
    windows: null,
    axis: { values: [1.0, 1.001], label: "Wavelength", unit: "um", header: "wavelength_um" },
    axisKnown: true,
    vacuum: { values: [1.0, 1.001], restUm: null, restOrigin: null, reason: null },
    channelCount: 2,
    entries: [comparisonEntry("a", "A"), comparisonEntry("b", "B")],
    result: {
      series: [],
      plotted: [
        { id: "a", label: "A", unit: "Jy/beam", factor: 1, offset: 0 },
        { id: "b", label: "B", unit: "Jy/beam", factor: 1, offset: 2.5 },
      ],
      omitted: [],
      yLabel: "flux",
      step: 2.5,
    },
    specsys: "TOPOCENT",
    axisMode: "wavelength_vac",
    correction: "none",
    correctionResult: null,
    exportedAtUtc: CLOCK,
  };
}

function pvRun(resultExtra: Partial<PvDiagramResult> = {}): PvRun {
  return {
    params: {
      filePath: "C:\\d\\x.fits#hdu=1",
      regionId: "l1",
      line: { x0: 2, y0: 16, x1: 29, y1: 16 },
      stepPx: 1,
      widthPx: 3,
      z0: 0,
      z1: 39,
      mode: "velocity",
      restUm: null,
      convention: "optical",
      correction: "barycentric",
      velocityShiftKms: -7.25,
    },
    result: {
      fits_path: "C:/out/pv.fits",
      png_path: "C:/out/pv.png",
      dimensions: [3, 40],
      offsets: [-0.36, 0, 0.36],
      offset_unit: "arcsec",
      offset_step: 0.36,
      spectral_values: [],
      spectral_unit: "km/s",
      spectral_mode: "velocity",
      spectral_shift_kms: -7.25,
      spectral_rest_um: 1.02,
      spectral_convention: "optical",
      ridge: [null, 3, 1],
      ridge_channel: [null, 20, 18],
      peak_channel: [null, 20, 18],
      peak_value: [null, 1.5, 1.2],
      peak_spectral: [null, -50, -60],
      xs: [],
      ys: [],
      line: { x0: 2, y0: 16, x1: 29, y1: 16 },
      step_px: 1,
      width_px: 3,
      z0: 0,
      z1: 39,
      n_across: 3,
      summary: {
        n_offsets: 3,
        n_channels: 40,
        n_across: 3,
        n_off_image: 0,
        offset_step: 0.36,
        offset_unit: "arcsec",
        slit_length_px: 27,
        slit_length: 9.72,
        slit_pa_deg: 90,
        pixel_scale_arcsec: 0.36,
        ridge_gradient: null,
        ridge_gradient_unit: "km/s/arcsec",
        ridge_span: null,
        n_ridge_valid: 2,
        peak_value: 1.5,
        peak_offset: 0,
        peak_spectral: -50,
        bunit: "Jy/beam",
      },
      notes: ["n1"],
      elapsed_ms: 12,
      ...resultExtra,
    },
  };
}

describe("MeasurementLogCore", () => {
  it("append stamps id and an ISO 8601 UTC timestamp and notifies once", () => {
    const { store, listener } = makeStore();
    const entry = store.append(draft({ params: { a: 1 } }));
    expect(entry.id).toBe("id1");
    expect(entry.timestamp_utc).toBe("2026-09-25T12:00:00.000Z");
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.getSnapshot()).toEqual([entry]);
  });

  it("appendAll notifies once for many drafts and not at all for none", () => {
    const { store, listener } = makeStore();
    const entries = store.appendAll([draft(), draft(), draft()]);
    expect(entries.map((e) => e.id)).toEqual(["id1", "id2", "id3"]);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.appendAll([])).toEqual([]);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.getSnapshot()).toHaveLength(3);
  });

  it("getSnapshot returns the same array until the next mutation and EMPTY_LOG when empty", () => {
    const { store } = makeStore();
    expect(store.getSnapshot()).toBe(EMPTY_LOG);
    expect(EMPTY_LOG).toEqual([]);
    store.append(draft());
    const first = store.getSnapshot();
    expect(store.getSnapshot()).toBe(first);
    store.append(draft());
    expect(store.getSnapshot()).not.toBe(first);
    expect(first).toHaveLength(1);
  });

  it("clear drops every entry and does not notify when already empty", () => {
    const { store, listener } = makeStore();
    store.clear();
    expect(listener).toHaveBeenCalledTimes(0);
    store.appendAll([draft(), draft()]);
    store.clear();
    expect(listener).toHaveBeenCalledTimes(2);
    expect(store.getSnapshot()).toBe(EMPTY_LOG);
    store.clear();
    expect(listener).toHaveBeenCalledTimes(2);
  });

  it("the log keeps the newest MAX_LOG_ENTRIES entries", () => {
    const { store } = makeStore();
    for (let i = 0; i < MAX_LOG_ENTRIES + 1; i += 1) store.append(draft());
    const snapshot = store.getSnapshot();
    expect(snapshot).toHaveLength(MAX_LOG_ENTRIES);
    expect(snapshot[0].id).toBe("id2");
    expect(snapshot[snapshot.length - 1].id).toBe(`id${MAX_LOG_ENTRIES + 1}`);
  });

  it("entries are frozen and detached from the draft records", () => {
    const { store } = makeStore();
    const params: Record<string, number> = { a: 1 };
    const notes = ["n"];
    const entry = store.append(draft({ params, notes }));
    params.a = 2;
    notes.push("m");
    expect(entry.params.a).toBe(1);
    expect(entry.notes).toEqual(["n"]);
    expect(Object.isFrozen(entry)).toBe(true);
    expect(Object.isFrozen(entry.params)).toBe(true);
  });
});

describe("helpers", () => {
  it("dqHandlingOf maps the requested flag and the masked report to the five words", () => {
    expect(dqHandlingOf(true, true)).toBe("excluded");
    expect(dqHandlingOf(true, false)).toBe("requested");
    expect(dqHandlingOf(true, null)).toBe("requested");
    expect(dqHandlingOf(false, true)).toBe("off");
    expect(dqHandlingOf(false, false)).toBe("off");
    expect(dqHandlingOf(false, null)).toBe("off");
  });

  it("imageLabelOf falls back to original when nothing is processed", () => {
    expect(imageLabelOf(null)).toBe("original");
    expect(imageLabelOf({ text: "Stretch", title: "t", tone: "processed" })).toBe("Stretch");
  });

  it("fileNameOf strips the plane fragment and handles both separators", () => {
    expect(fileNameOf("C:\\a\\b.fits#hdu=2")).toBe("b.fits");
    expect(fileNameOf("/x/y/c.fits#array=SCI")).toBe("c.fits");
    expect(fileNameOf("d.fits")).toBe("d.fits");
    expect(fileNameOf("C:/obs/Night #3/m31.fits")).toBe("m31.fits");
    expect(fileNameOf("C:/obs/M31#2.fits#hdu=1")).toBe("M31#2.fits");
    expect(fileNameOf("/x/M31#2.fits#array=SCI")).toBe("M31#2.fits");
    expect(fileNameOf("/x/e.fits#notaplane")).toBe("e.fits#notaplane");
    expect(fileNameOf(null)).toBeNull();
  });

  it("measurementLogCsv pins the fixed header and unions p_ and v_ columns in first-seen order", () => {
    const { store } = makeStore();
    store.append(draft({ params: { a: 1 }, values: { x: 2 }, notes: ["n1", "n2"] }));
    store.append(draft({ kind: "pixel", dq: "reported", unit: "ADU", params: { b: "q" }, values: { y: 3 } }));
    const csv = measurementLogCsv(store.getSnapshot());
    const lines = csv.split("\r\n");
    expect(lines[0]).toBe("timestamp_utc,kind,file,image,dq,unit,source,notes,p_a,p_b,v_x,v_y");
    expect(lines[1]).toBe(`${CLOCK},photometry,x.fits,original,off,,s,n1 | n2,1,,2,`);
    expect(lines[2]).toBe(`${CLOCK},pixel,x.fits,original,reported,ADU,s,,,q,,3`);
    expect(lines[3]).toBe("");
    expect(csv.endsWith("\r\n")).toBe(true);
    expect(csv.includes("\n")).toBe(true);
    expect(csv.replace(/\r\n/g, "").includes("\n")).toBe(false);
  });

  it("measurementLogCsv quotes the JSON source and a note with a comma", () => {
    const { store } = makeStore();
    store.append(draft({ source: '{"kind":"pixel","x":1,"y":2}', notes: ["a, b"] }));
    const row = measurementLogCsv(store.getSnapshot()).split("\r\n")[1];
    expect(row).toBe(`${CLOCK},photometry,x.fits,original,off,,"{""kind"":""pixel"",""x"":1,""y"":2}","a, b"`);
  });

  it("measurementLogCsvFileName strips the hdu fragment and extension and has a session default", () => {
    expect(measurementLogCsvFileName("C:\\a\\x.fits#hdu=1")).toBe("x_measurements.csv");
    expect(measurementLogCsvFileName("/y/z.fits.gz")).toBe("z_measurements.csv");
    expect(measurementLogCsvFileName(null)).toBe("astroburst_measurements.csv");
  });

  it("filterEntries by kind and by file, with one file identity for a plane-selected cube", () => {
    const { store } = makeStore();
    store.append(photometryEntry(PROV, photometry(), { gaiaMatch: true, excludeDq: true }));
    store.append(lineEntry("C:\\d\\x.fits#hdu=1", lineMeasurement(), "gaussian"));
    store.append(pixelEntry({ file: "y.fits", image: "original" }, pixelResult()));
    const entries = store.getSnapshot();
    expect(entries.map((e) => e.file)).toEqual(["x.fits", "x.fits", "y.fits"]);
    expect(filterEntries(entries, "all", "x.fits").map((e) => e.kind)).toEqual(["photometry", "line"]);
    expect(filterEntries(entries, "all", null)).toHaveLength(3);
    expect(filterEntries(entries, "line", null).map((e) => e.kind)).toEqual(["line"]);
    expect(filterEntries(entries, "line", "y.fits")).toHaveLength(0);
  });

  it("regionLogReady requires the same regions array reference and identical clip and DQ settings", () => {
    const regions = [region("r1")];
    const measured: RegionStatsMeasured = { regions, excludeDq: true, sigma: 3, maxiters: 5, masked: true, dqExcluded: 4, regionExcluded: 0, elapsedMs: 2 };
    expect(regionLogReady(measured, { regions, excludeDq: true, sigma: 3, maxiters: 5 })).toBe(true);
    expect(regionLogReady(measured, { regions: [...regions], excludeDq: true, sigma: 3, maxiters: 5 })).toBe(false);
    expect(regionLogReady(measured, { regions, excludeDq: true, sigma: 2.5, maxiters: 5 })).toBe(false);
    expect(regionLogReady(measured, { regions, excludeDq: false, sigma: 3, maxiters: 5 })).toBe(false);
    expect(regionLogReady(measured, { regions, excludeDq: true, sigma: 3, maxiters: null })).toBe(false);
    expect(regionLogReady(null, { regions, excludeDq: true, sigma: 3, maxiters: 5 })).toBe(false);
  });

  it("profileLogReady and statisticsLogReady compare the request the result was measured with", () => {
    expect(profileLogReady({ requestKey: "k", excludeDq: true }, "k", true)).toBe(true);
    expect(profileLogReady({ requestKey: "k", excludeDq: true }, "other", true)).toBe(false);
    expect(profileLogReady({ requestKey: "k", excludeDq: true }, "k", false)).toBe(false);
    expect(profileLogReady(null, "k", true)).toBe(false);
    expect(profileLogReady({ requestKey: "k", excludeDq: true }, null, true)).toBe(false);

    const single = statisticsInput({ region: CIRCLE, excludeDq: true, noise: false });
    expect(statisticsLogReady(single, { composite: false, noise: false, excludeDq: true, region: CIRCLE })).toBe(true);
    expect(statisticsLogReady(single, { composite: false, noise: false, excludeDq: true, region: { ...CIRCLE } })).toBe(false);
    expect(statisticsLogReady(single, { composite: false, noise: false, excludeDq: false, region: CIRCLE })).toBe(false);
    expect(statisticsLogReady(single, { composite: false, noise: true, excludeDq: true, region: CIRCLE })).toBe(false);
    expect(statisticsLogReady(null, { composite: false, noise: false, excludeDq: true, region: CIRCLE })).toBe(false);

    const composite = statisticsInput({ composite: true, region: null, excludeDq: true, noise: false });
    expect(statisticsLogReady(composite, { composite: true, noise: false, excludeDq: false, region: null })).toBe(true);
    expect(statisticsLogReady(composite, { composite: false, noise: false, excludeDq: true, region: null })).toBe(false);
    expect(statisticsLogReady(composite, { composite: true, noise: true, excludeDq: true, region: null })).toBe(false);
  });

  it("statisticsLogReady and regionLogReady treat a changed zero rule as a stale result", () => {
    const single = statisticsInput({ region: CIRCLE, excludeDq: true, noise: false, zeroRule: "padding" });
    expect(statisticsLogReady(single, { composite: false, noise: false, excludeDq: true, region: CIRCLE, zeroRule: "padding" })).toBe(true);
    expect(statisticsLogReady(single, { composite: false, noise: false, excludeDq: true, region: CIRCLE, zeroRule: "auto" })).toBe(false);
    const regions = [region("r1")];
    const measured: RegionStatsMeasured = {
      regions, excludeDq: true, sigma: 3, maxiters: 5, masked: true, dqExcluded: 4, regionExcluded: 0, elapsedMs: 2, zeroRule: "data",
    };
    expect(regionLogReady(measured, { regions, excludeDq: true, sigma: 3, maxiters: 5, zeroRule: "data" })).toBe(true);
    expect(regionLogReady(measured, { regions, excludeDq: true, sigma: 3, maxiters: 5, zeroRule: "auto" })).toBe(false);
  });
});

describe("zero rule in the log", () => {
  it("statisticsEntry records the requested rule, the rule applied and the zeros left out of each channel", () => {
    const body = channelBody(2.5);
    const padded = {
      ...body,
      statistics: { ...body.statistics, padding: 812, zero_rule: { requested: "auto" as const, applied: "padding" as const, zeros_left_out: 812, nonfinite_left_out: 0 } },
    };
    const entry = statisticsEntry(PROV, statisticsInput({ channels: [{ label: "K", body: padded }], zeroRule: "auto" }));
    expect(entry.params.zero_rule).toBe("auto");
    expect(entry.values.zero_rule).toBe("padding");
    expect(entry.values.padding).toBe(812);
  });

  it("regionStatsEntries records the rule, the rule applied and the pixels without a usable error", () => {
    const r1 = region("r1");
    const measured: RegionStatsMeasured = {
      regions: [r1], excludeDq: false, sigma: null, maxiters: null, masked: false, dqExcluded: null, regionExcluded: 0, elapsedMs: 3, zeroRule: "padding",
    };
    const table = new Map<string, RegionStatsEntry>([
      ["r1", { id: "r1", stats: stats({ n_no_err: 3, n_padding: 5, zero_rule: { requested: "padding", applied: "padding", zeros_left_out: 5, nonfinite_left_out: 0 } }), error: null }],
    ]);
    const [row] = regionStatsEntries(PROV, measured, table, null);
    expect(row.params.zero_rule).toBe("padding");
    expect(row.values.zero_rule).toBe("padding");
    expect(row.values.n_no_err).toBe(3);
    expect(row.values.n_padding).toBe(5);
  });
});

describe("builders", () => {
  it("photometryEntry records requested and effective apertures, the DQ report, the sky position and never invents a gain or a FWHM", () => {
    const res = photometry();
    const entry = photometryEntry(PROV, res, { gaiaMatch: true, excludeDq: true });
    expect(entry.kind).toBe("photometry");
    expect(entry.file).toBe("x.fits");
    expect(entry.image).toBe("original");
    expect(entry.params.aperture_radius_px).toBe("auto");
    expect(entry.params.annulus_inner_px).toBe("auto");
    expect(entry.params.annulus_outer_px).toBe("auto");
    expect(entry.params.aperture_effective_px).toBe(res.photometry.aperture_radius);
    expect(entry.params.sky_inner_effective_px).toBe(9.6);
    expect(entry.params.sky_outer_effective_px).toBe(14.4);
    expect(entry.params.gain).toBe("none");
    expect(entry.params.gaia_match).toBe(true);
    expect(entry.params.photcal).toBe("JWST MJy/sr");
    expect(entry.dq).toBe("excluded");
    expect(entry.unit).toBe("MJy/sr x pix");
    expect(entry.source).toBe('{"kind":"pixel","x":10,"y":20}');
    expect(entry.values.ra).toBe(150.1);
    expect(entry.values.dec).toBe(2.2);
    expect(entry.values.net_flux).toBe(1234.5);
    expect(entry.values.fwhm).toBe(3.2);
    expect(entry.values.n_masked).toBe(2);
    expect(entry.values.saturated).toBe(false);
    expect(entry.values.gaia_gmag).toBeNull();
    expect(entry.notes).toEqual(["w1", MJY_PHOTOMETRY_UNIT_NOTE]);

    const sent = photometryEntry(PROV, photometry({ masked: false, sky: null }), { apertureRadius: 5, annulusInner: 8, annulusOuter: 12, gain: 2.5, gaiaMatch: false, excludeDq: true });
    expect(sent.params.aperture_radius_px).toBe(5);
    expect(sent.params.annulus_inner_px).toBe(8);
    expect(sent.params.annulus_outer_px).toBe(12);
    expect(sent.params.gain).toBe(2.5);
    expect(sent.dq).toBe("requested");
    expect(sent.values.ra).toBeNull();
    expect(photometryEntry(PROV, photometry({ masked: false }), { gaiaMatch: true, excludeDq: false }).dq).toBe("off");

    const failed = photometryEntry(PROV, photometry({ photometry: star({ fwhm: null, snr: null as unknown as number }), photcal: null }), { gaiaMatch: true, excludeDq: false });
    expect(failed.values.fwhm).toBeNull();
    expect(failed.values.snr).toBeNull();
    expect(failed.unit).toBeNull();
    expect(failed.params.photcal).toBeNull();

    const batch = batchPhotometryEntry(PROV, { rows: [], photcal: null, warnings: [], masked: false, n_measured: 0, n_failed: 0, elapsed_ms: 1 }, { excludeDq: false, from: "stars" });
    expect(batch.params.gain).toBe("none");
    const series = timeSeriesEntry(analyticSeries(), { apertureRadius: 5, excludeDq: false, trackDrift: true });
    expect(series.params.gain).toBe("none");
  });

  it("batchPhotometryEntry summarises a run with medians over finite measured values and counts failures", () => {
    const rows: BatchPhotometryResult["rows"] = [
      { index: 0, photometry: star({ net_flux: 1, snr: 10, fwhm: 2, saturated: true }), sky: null, error: null },
      { index: 1, photometry: star({ net_flux: 3, snr: null as unknown as number, fwhm: null }), sky: null, error: null },
      { index: 2, photometry: star({ net_flux: 5, snr: 30, fwhm: 4 }), sky: null, error: null },
      { index: 3, photometry: null, sky: null, error: "off image" },
    ];
    const res: BatchPhotometryResult = { rows, photcal: PHOTCAL, warnings: ["bw"], masked: true, n_measured: 3, n_failed: 1, elapsed_ms: 7 };
    const entry = batchPhotometryEntry(PROV, res, { apertureRadius: 4, excludeDq: true, from: "regions" });
    expect(entry.kind).toBe("photometry_batch");
    expect(entry.dq).toBe("excluded");
    expect(entry.unit).toBe("MJy/sr x pix");
    expect(entry.source).toBe('{"kind":"points","n":4,"from":"regions"}');
    expect(entry.params.aperture_radius_px).toBe(4);
    expect(entry.params.photcal).toBe("JWST MJy/sr");
    expect(entry.values.n_points).toBe(4);
    expect(entry.values.n_measured).toBe(3);
    expect(entry.values.n_failed).toBe(1);
    expect(entry.values.n_saturated).toBe(1);
    expect(entry.values.median_net_flux).toBe(3);
    expect(entry.values.median_snr).toBe(20);
    expect(entry.values.median_fwhm).toBe(3);
    expect(entry.notes).toEqual(["bw", BATCH_ROWS_NOTE]);

    const unmeasuredOnly = batchPhotometryEntry(PROV, { ...res, rows: [{ index: 0, photometry: star({ fwhm: null }), sky: null, error: null }], n_measured: 1, n_failed: 0 }, { excludeDq: false, from: "pasted" });
    expect(unmeasuredOnly.values.median_fwhm).toBeNull();
    expect(medianOf([])).toBeNull();
    expect(medianOf([null, NaN])).toBeNull();
    expect(medianOf([4, 1, 3, 2])).toBe(2.5);
  });

  it("regionStatsEntries makes one row per measured region with the calibrated block and an error note for a missing entry", () => {
    const bg = region("bg", { shape: ANNULUS });
    const r1 = region("r1", { backgroundId: "bg", props: { color: null, width: null, text: "core", dash: null, include: true } });
    const r3 = region("r3", { shape: { shape: "box", x: 1, y: 2, width: 3, height: 4, angle: 0 } });
    const r4 = region("r4");
    const measured: RegionStatsMeasured = { regions: [r1, bg, r3, r4], excludeDq: true, sigma: null, maxiters: null, masked: false, dqExcluded: null, regionExcluded: 0, elapsedMs: 3 };
    const table = new Map<string, RegionStatsEntry>([
      ["r1", { id: "r1", stats: stats({ calibrated: calibrated(), sky: { ra: 150.5, dec: 2.25, pa_sky_deg: 12.5, area_arcsec2: 0.126, geometric_area_arcsec2: 0.126 } }), error: null }],
      ["bg", { id: "bg", stats: stats({ count: 200, sum: 800 }), error: null }],
      ["r4", { id: "r4", stats: null, error: "off image" }],
    ]);
    const rows = regionStatsEntries(PROV, measured, table, PHOTCAL);
    expect(rows).toHaveLength(4);
    expect(rows.every((r) => r.kind === "region_stats" && r.dq === "requested" && r.unit === "MJy/sr")).toBe(true);
    expect(rows[0].source).toBe(JSON.stringify({ kind: "region", label: "core", shape: CIRCLE, background: ANNULUS }));
    expect(rows[0].params).toEqual({ sigma: 3, maxiters: 5, dq_excluded_px: null, region_excluded_px: 0, photcal: "JWST MJy/sr", zero_rule: "auto" });
    expect(rows[0].values.count).toBe(49);
    expect(rows[0].values.n_excluded).toBe(2);
    expect(rows[0].values.area_px).toBe(50.27);
    expect(rows[0].values.flux_jy).toBe(3.92e-6);
    expect(rows[0].values.mag_ab).toBe(22.417);
    expect(rows[0].values.flux_source).toBe("sum");
    expect(rows[0].values.ra).toBe(150.5);
    expect(rows[0].values.pa_sky_deg).toBe(12.5);
    expect(rows[0].values.sb_mag_arcsec2).toBe(20.17);
    expect(rows[0].notes).toEqual([MJY_REGION_SUM_NOTE]);
    expect(rows[1].source).toBe(JSON.stringify({ kind: "region", label: null, shape: ANNULUS, background: null }));
    expect(rows[1].values.count).toBe(200);
    expect(rows[1].values.flux_jy).toBeNull();
    expect(rows[2].values).toEqual({});
    expect(rows[2].notes).toEqual(["no statistics"]);
    expect(rows[3].values).toEqual({});
    expect(rows[3].notes).toEqual(["off image"]);
    const clipped = regionStatsEntries(PROV, { ...measured, sigma: 2.5, maxiters: 10, masked: true, dqExcluded: 9 }, table, null);
    expect(clipped[0].params.dq_excluded_px).toBe(9);
    expect(clipped[0].params.sigma).toBe(2.5);
    expect(clipped[0].params.maxiters).toBe(10);
    expect(clipped[0].dq).toBe("excluded");
    expect(clipped[0].unit).toBeNull();
    const excluded = regionStatsEntries(PROV, { ...measured, masked: true, regionExcluded: 81 }, table, null);
    expect(excluded.every((r) => r.params.region_excluded_px === 81)).toBe(true);
    expect(excluded[0].dq).toBe("requested");
    const both = regionStatsEntries(PROV, { ...measured, masked: true, dqExcluded: 4, regionExcluded: 81 }, table, null);
    expect(both[0].dq).toBe("excluded");
    expect(both[0].params.dq_excluded_px).toBe(4);
    expect(both[0].params.region_excluded_px).toBe(81);
  });

  it("lineEntry copies the echoed z range, rest wavelength and velocities, has no DQ and states the unit of every value", () => {
    const entry = lineEntry("C:\\d\\x.fits#hdu=1", lineMeasurement(), "gaussian");
    expect(entry.kind).toBe("line");
    expect(entry.file).toBe("x.fits");
    expect(entry.image).toBe("loaded cube");
    expect(entry.dq).toBe("not_applied");
    expect(entry.unit).toBe("Jy/beam x um");
    expect(entry.source).toBe('{"kind":"pixel","x":3,"y":4}');
    expect(entry.params.z0).toBe(10);
    expect(entry.params.z1).toBe(30);
    expect(entry.params.continuum_windows).toBe("[[2,8],[32,38]]");
    expect(entry.params.model).toBe("gaussian");
    expect(entry.params.rest_um).toBe(0.6565);
    expect(entry.params.convention).toBe("optical");
    expect(entry.params.shift_applied_kms).toBe(-7.25);
    expect(entry.params.axis_frame).toBe("barycentric");
    expect(entry.params.spectrum_unit).toBe("Jy/beam");
    expect(entry.values.flux).toBe(1.5);
    expect(entry.values.fwhm_kms).toBe(353.2);
    expect(entry.values.fit_centre).toBe(1.0011);
    expect(entry.values.fit_converged).toBe(true);
    expect(entry.values.peak_channel).toBe(20);
    const last = entry.notes[entry.notes.length - 1];
    expect(entry.notes[0]).toBe("line note");
    expect(last).toBe(lineUnitNote("Jy/beam x um", "um"));
    expect(last).toContain("peak, continuum_level, continuum_sigma, fit_amplitude in the spectrum unit (Jy/beam)");
    expect(last).toContain("centroid, sigma, fwhm, equivalent_width, fit_centre, fit_sigma, fit_centre_err, fit_sigma_err in um");
    expect(spectrumUnitOf("MJy/sr x pix x um", "um")).toBe("MJy/sr x pix");
    expect(spectrumUnitOf("Jy", "um")).toBeNull();

    const bare = lineEntry("/a/y.fits", lineMeasurement({ velocity: null, fit: null, source: { kind: "region", shape: CIRCLE, background: null } }), "none");
    expect(bare.params.rest_um).toBeNull();
    expect(bare.params.axis_frame).toBeNull();
    expect(bare.values.fit_amplitude).toBeNull();
    expect(bare.values.fit_converged).toBeNull();
    expect(bare.source).toBe(JSON.stringify({ kind: "region", shape: CIRCLE, background: null }));
  });

  it("lineEntry names a spectrum file as the measured image and records the ERR, the DQ request and the exclusions", () => {
    const weighted = lineMeasurement({
      source: { kind: "file", hdu: 1 },
      flux_unit: "Jy x um",
      err_used: true,
      err_source: "FLUX_ERROR column (HDU 1)",
      flux_err_terms: { pixel: 0.08, level: 0.05, slope: 0.01 },
      n_dq_excluded: 3,
      n_nonfinite: 2,
      n_bad_err: 58,
    });
    const entry = lineEntry("C:\\d\\jw_x1d.fits", weighted, "gaussian", true);
    expect(entry.image).toBe("spectrum file");
    expect(entry.dq).toBe("excluded");
    expect(entry.source).toBe('{"kind":"file","hdu":1}');
    expect(entry.params.err_used).toBe(true);
    expect(entry.params.err_source).toBe("FLUX_ERROR column (HDU 1)");
    expect(entry.values.flux_err_pixel).toBe(0.08);
    expect(entry.values.flux_err_level).toBe(0.05);
    expect(entry.values.flux_err_slope).toBe(0.01);
    expect(entry.values.n_dq_excluded).toBe(3);
    expect(entry.values.n_nonfinite).toBe(2);
    expect(entry.values.n_bad_err).toBe(58);
    expect(entry.notes[entry.notes.length - 1]).toContain("flux_err_pixel, flux_err_level, flux_err_slope in Jy x um");

    expect(lineEntry("C:\\d\\jw_x1d.fits", { ...weighted, n_dq_excluded: 0 }, "gaussian", true).dq).toBe("requested");
    expect(lineEntry("C:\\d\\jw_x1d.fits", weighted, "gaussian", false).dq).toBe("off");
    const unweighted = lineEntry("C:\\d\\ha.fits", lineMeasurement({ source: { kind: "file", hdu: 0 } }), "none", true);
    expect(unweighted.params.err_used).toBe(false);
    expect(unweighted.params.err_source).toBe("none");
    expect(unweighted.values.flux_err_pixel).toBeNull();
  });

  it("lineEntry names a series pick as a spectrum file", () => {
    const picked = lineMeasurement({
      source: {
        kind: "series",
        paths: ["C:\\d\\jw_x1dints.fits"],
        detector: "NRS2",
        sporder: -1,
        pick: { kind: "mean", first: 3, last: 9 },
      },
      flux_unit: "Jy x um",
      err_used: true,
      err_source: "FLUX_ERROR of the series pick",
    });
    const entry = lineEntry("C:\\d\\jw_x1dints.fits", picked, "none", true);
    expect(entry.image).toBe("spectrum file");
    expect(entry.file).toBe("jw_x1dints.fits");
    expect(entry.source).toBe(JSON.stringify(picked.source));
    expect(entry.source).toContain('"pick":{"kind":"mean","first":3,"last":9}');
    expect(entry.params.err_source).toBe("FLUX_ERROR of the series pick");
  });

  it("lineEntry records a cube measurement that asked for DQ, and keeps one without a request as not applied", () => {
    const cube = lineMeasurement({ n_dq_excluded: 4 });
    expect(lineEntry("C:\\d\\x.fits", cube, "none", true).dq).toBe("excluded");
    expect(lineEntry("C:\\d\\x.fits", cube, "none", true).image).toBe("loaded cube");
    expect(lineEntry("C:\\d\\x.fits", cube, "none").dq).toBe("not_applied");
  });

  it("timeSeriesEntry computes the target rms from the differential light curve and names the time scale", () => {
    const res = analyticSeries();
    const entry = timeSeriesEntry(res, { apertureRadius: 5, annulusInner: 8, annulusOuter: 12, gain: 1.5, excludeDq: true, trackDrift: false });
    expect(entry.kind).toBe("time_series");
    expect(entry.file).toBe("f0.fits");
    expect(entry.image).toBe("3 frames");
    expect(entry.dq).toBe("requested");
    expect(entry.unit).toBe("mag");
    expect(JSON.parse(entry.source)).toEqual({ kind: "frames", n: 3, reference: "f0.fits", targets: res.targets });
    expect(entry.params.n_frames).toBe(3);
    expect(entry.params.n_skipped).toBe(0);
    expect(entry.params.aperture_radius_px).toBe(5);
    expect(entry.params.annulus_inner_px).toBe(8);
    expect(entry.params.annulus_outer_px).toBe(12);
    expect(entry.params.gain).toBe(1.5);
    expect(entry.params.track_drift).toBe(false);
    expect(entry.params.target_label).toBe("T");
    expect(entry.params.n_comp).toBe(2);
    expect(entry.params.n_check).toBe(0);
    expect(entry.params.first_frame).toBe("f0.fits");
    expect(entry.params.last_frame).toBe("f2.fits");
    expect(entry.values.n_used).toBe(3);
    expect(entry.values.target_rms_mag).toBeCloseTo((2.5 * Math.log10(1.1) * Math.SQRT2) / 3, 9);
    expect(entry.values.check_rms_mag).toBe(0);
    expect(entry.values.check_label).toBe("C1");
    expect(entry.values.jd_mid_first).toBe(2460000.5);
    expect(entry.values.jd_mid_last).toBe(2460002.5);
    expect(entry.values.time_span_days).toBe(2);
    expect(entry.values.time_source).toBe("DATE-OBS + EXPTIME/2 (UTC)");
    expect(entry.values.bjd_tdb_first).toBeNull();
    expect(entry.values.bjd_tdb_last).toBeNull();
    expect(entry.notes).toEqual(["ts warning"]);

    const incomplete = timeSeries(res.frames.map((f, i) => (i === 1 ? { ...f, jd_mid: null } : f)));
    const partial = timeSeriesEntry(incomplete, { apertureRadius: 5, excludeDq: false, trackDrift: true });
    expect(partial.dq).toBe("off");
    expect(partial.values.jd_mid_first).toBeNull();
    expect(partial.values.jd_mid_last).toBeNull();
    expect(partial.values.time_span_days).toBeNull();
    expect(partial.values.time_source).toBeNull();
    expect(partial.params.first_frame).toBe("f0.fits");
    expect(partial.params.last_frame).toBe("f2.fits");
  });

  it("sbProfileEntry, radialProfileEntry and lineCutEntry echo the payload and the measured request, never live state", () => {
    const reg = region("r1", { backgroundId: "missing", props: { color: null, width: null, text: "r1", dash: null, include: true } });
    const data: RadialProfile = {
      x: 10.5,
      y: 20.5,
      max_radius: 30,
      background: { median: 1.5, sigma: 0.2, count: 400 },
      bins: [
        { r: 0, count: 4, mean: 10, median: 10, std: 1, cumulative_sum: 40 },
        { r: 1, count: 12, mean: 5, median: 5, std: 1, cumulative_sum: 100 },
      ],
      masked: true,
      dq_excluded: 12,
      region_excluded: 0,
      elapsed_ms: 2,
    };
    const radial = radialProfileEntry(PROV, data, true, { x: 10, y: 20, maxRadius: 30, background: [40, 60], exclude: [] }, reg);
    expect(radial.kind).toBe("radial_profile");
    expect(radial.dq).toBe("excluded");
    expect(radial.unit).toBeNull();
    expect(radial.params.x).toBe(10.5);
    expect(radial.params.max_radius_px).toBe(30);
    expect(radial.params.background_inner_px).toBe(40);
    expect(radial.params.background_outer_px).toBe(60);
    expect(radial.params.region_excluded_px).toBe(0);
    expect(radial.values.n_bins).toBe(2);
    expect(radial.values.background_median).toBe(1.5);
    expect(radial.values.background_count).toBe(400);
    expect(radial.values.cumulative_sum_last).toBe(100);
    expect(JSON.parse(radial.source)).toEqual({ kind: "region", label: "r1", shape: CIRCLE, background: null });
    const noBg = radialProfileEntry(PROV, { ...data, background: null, bins: [] }, false, { x: 10, y: 20, maxRadius: 30, background: null, exclude: [] }, reg);
    expect(noBg.params.background_inner_px).toBeNull();
    expect(noBg.params.background_outer_px).toBeNull();
    expect(noBg.values.background_median).toBeNull();
    expect(noBg.values.cumulative_sum_last).toBeNull();
    expect(noBg.dq).toBe("off");

    const sb: SbProfile = {
      x: 50,
      y: 50,
      sma_max: 3,
      ellipticity: 0.4,
      angle_deg: 30,
      bin_width: 2,
      background: { median: 0.7, sigma: 0.1, count: 50 },
      bins: [{ sma_inner: 0, sma_outer: 1, sma: 0.5, count: 4, cumulative_count: 4, mean: 100, median: 90, std: 4, cumulative_sum: 50, sma_arcsec: 0.025, mu_ab: 20.05, mu_err: 0.01, mag_ab_cumulative: 15 }],
      r50_px: 0.5,
      r80_px: 1.5,
      r90_px: 2,
      petrosian_radius_px: 2.4,
      pixel_scale_arcsec: 0.05,
      pixel_area_arcsec2: 0.0025,
      sky_pa_deg: 120,
      photcal: PHOTCAL,
      calibration_warnings: ["cw"],
      total_mag_ab: 14.5,
      notes: ["sb note"],
      masked: false,
      dq_excluded: null,
      region_excluded: 0,
      elapsed_ms: 3,
    };
    const sbEntry = sbProfileEntry(PROV, sb, false, { shape: CIRCLE, background: ANNULUS, binWidth: 2, exclude: [] }, reg);
    expect(sbEntry.kind).toBe("sb_profile");
    expect(sbEntry.dq).toBe("off");
    expect(sbEntry.unit).toBe("MJy/sr");
    expect(JSON.parse(sbEntry.source)).toEqual({ kind: "region", label: "r1", shape: CIRCLE, background: ANNULUS });
    expect(sbEntry.params).toEqual({ x: 50, y: 50, sma_max_px: 3, ellipticity: 0.4, angle_deg: 30, bin_width_px: 2, photcal: "JWST MJy/sr", region_excluded_px: 0, exclude_regions: 0 });
    expect(sbEntry.values.r50_px).toBe(0.5);
    expect(sbEntry.values.petrosian_radius_px).toBe(2.4);
    expect(sbEntry.values.total_mag_ab).toBe(14.5);
    expect(sbEntry.values.mu_0_mag_arcsec2).toBe(20.05);
    expect(sbEntry.values.sky_pa_deg).toBe(120);
    expect(sbEntry.values.n_bins).toBe(1);
    expect(sbEntry.values.background_median).toBe(0.7);
    expect(sbEntry.notes).toEqual(["sb note", "cw"]);
    const sbNoBg = sbProfileEntry(PROV, { ...sb, background: null, photcal: null }, true, { shape: CIRCLE, background: null, binWidth: 2, exclude: [] }, reg);
    expect(JSON.parse(sbNoBg.source).background).toBeNull();
    expect(sbNoBg.values.background_sigma).toBeNull();
    expect(sbNoBg.unit).toBeNull();
    expect(sbNoBg.dq).toBe("requested");

    const cut: LineCut = { x1: 1, y1: 2, x2: 4, y2: 6, length: 5, n_samples: 6, distance: [0, 1, 2, 3, 4, 5], xs: [], ys: [], values: [null, 2, NaN, 9, 4, null], masked: false, dq_excluded: null, region_excluded: 0, elapsed_ms: 1 };
    const cutEntry = lineCutEntry(PROV, cut, true, region("l", { shape: LINE }), []);
    expect(cutEntry.kind).toBe("line_cut");
    expect(cutEntry.dq).toBe("requested");
    expect(cutEntry.params).toEqual({ x1: 1, y1: 2, x2: 4, y2: 6, region_excluded_px: 0, exclude_regions: 0 });
    expect(cutEntry.values).toEqual({ length_px: 5, n_samples: 6, value_min: 2, value_max: 9 });
    expect(cutEntry.unit).toBeNull();
    const emptyCut = lineCutEntry(PROV, { ...cut, values: [null, null] }, false, region("l", { shape: LINE }), []);
    expect(emptyCut.values.value_min).toBeNull();
    expect(emptyCut.values.value_max).toBeNull();
  });

  it("profile rows take dq from dq_excluded, not masked, so exclude regions alone never read as DQ excluded, and they log the excluded pixel count", () => {
    const reg = region("outer");
    const regionsOnly = { masked: true, dq_excluded: null, region_excluded: 81 };
    const withDq = { masked: true, dq_excluded: 4, region_excluded: 81 };
    const radialData: RadialProfile = { x: 10, y: 20, max_radius: 15, background: null, bins: [], elapsed_ms: 1, ...regionsOnly };
    const radialReq = { x: 10, y: 20, maxRadius: 15, background: null, exclude: [CIRCLE] };
    const radial = radialProfileEntry(PROV, radialData, true, radialReq, reg);
    expect(radial.dq).toBe("requested");
    expect(radial.params.region_excluded_px).toBe(81);
    expect(radialProfileEntry(PROV, { ...radialData, ...withDq }, true, radialReq, reg).dq).toBe("excluded");

    const sbData: SbProfile = {
      x: 10,
      y: 20,
      sma_max: 15,
      ellipticity: 0,
      angle_deg: 0,
      bin_width: 1,
      background: null,
      bins: [],
      r50_px: null,
      r80_px: null,
      r90_px: null,
      petrosian_radius_px: null,
      pixel_scale_arcsec: null,
      pixel_area_arcsec2: null,
      sky_pa_deg: null,
      photcal: null,
      calibration_warnings: [],
      total_mag_ab: null,
      notes: [],
      elapsed_ms: 1,
      ...regionsOnly,
    };
    const sbReq = { shape: CIRCLE, background: null, binWidth: 1, exclude: [CIRCLE] };
    const sb = sbProfileEntry(PROV, sbData, true, sbReq, reg);
    expect(sb.dq).toBe("requested");
    expect(sb.params.region_excluded_px).toBe(81);
    expect(sbProfileEntry(PROV, { ...sbData, ...withDq }, true, sbReq, reg).dq).toBe("excluded");

    const cutData: LineCut = { x1: 0, y1: 20, x2: 30, y2: 20, length: 30, n_samples: 31, distance: [], xs: [], ys: [], values: [1, null, 3], elapsed_ms: 1, ...regionsOnly };
    const cut = lineCutEntry(PROV, cutData, true, region("l", { shape: LINE }), [CIRCLE]);
    expect(cut.dq).toBe("requested");
    expect(cut.params.region_excluded_px).toBe(81);
    expect(lineCutEntry(PROV, { ...cutData, ...withDq }, true, region("l", { shape: LINE }), [CIRCLE]).dq).toBe("excluded");
  });

  it("profile rows record how many exclude regions were applied, so rows with and without exclusions differ even when no pixel was removed", () => {
    const reg = region("outer");
    const none = { masked: false, dq_excluded: null, region_excluded: 0 };
    const radialData: RadialProfile = { x: 10, y: 20, max_radius: 15, background: null, bins: [], elapsed_ms: 1, ...none };
    const radialReq = { x: 10, y: 20, maxRadius: 15, background: null };
    const radialPlain = radialProfileEntry(PROV, radialData, false, { ...radialReq, exclude: [] }, reg);
    const radialMasked = radialProfileEntry(PROV, radialData, false, { ...radialReq, exclude: [CIRCLE] }, reg);
    expect(radialPlain.params.exclude_regions).toBe(0);
    expect(radialMasked.params.exclude_regions).toBe(1);
    expect(radialMasked.params.region_excluded_px).toBe(0);
    expect(radialMasked.params).not.toEqual(radialPlain.params);
    const radialTwo = radialProfileEntry(PROV, { ...radialData, masked: true, region_excluded: 81 }, false, { ...radialReq, exclude: [CIRCLE, ANNULUS] }, reg);
    expect(radialTwo.params.exclude_regions).toBe(2);
    expect(radialTwo.params.region_excluded_px).toBe(81);

    const sbData: SbProfile = {
      x: 10,
      y: 20,
      sma_max: 15,
      ellipticity: 0,
      angle_deg: 0,
      bin_width: 1,
      background: null,
      bins: [],
      r50_px: null,
      r80_px: null,
      r90_px: null,
      petrosian_radius_px: null,
      pixel_scale_arcsec: null,
      pixel_area_arcsec2: null,
      sky_pa_deg: null,
      photcal: null,
      calibration_warnings: [],
      total_mag_ab: null,
      notes: [],
      elapsed_ms: 1,
      ...none,
    };
    const sbReq = { shape: CIRCLE, background: null, binWidth: 1 };
    const sbPlain = sbProfileEntry(PROV, sbData, false, { ...sbReq, exclude: [] }, reg);
    const sbMasked = sbProfileEntry(PROV, sbData, false, { ...sbReq, exclude: [ANNULUS] }, reg);
    expect(sbPlain.params.exclude_regions).toBe(0);
    expect(sbMasked.params.exclude_regions).toBe(1);
    expect(sbMasked.params).not.toEqual(sbPlain.params);

    const cutData: LineCut = { x1: 0, y1: 20, x2: 30, y2: 20, length: 30, n_samples: 31, distance: [], xs: [], ys: [], values: [1, 2], elapsed_ms: 1, ...none };
    const line = region("l", { shape: LINE });
    const cutPlain = lineCutEntry(PROV, cutData, false, line, []);
    const cutMasked = lineCutEntry(PROV, cutData, false, line, [CIRCLE, CIRCLE, ANNULUS]);
    expect(cutPlain.params.exclude_regions).toBe(0);
    expect(cutMasked.params.exclude_regions).toBe(3);
    expect(cutMasked.params).not.toEqual(cutPlain.params);

    const csv = measurementLogCsv([radialPlain, radialMasked].map((d, i) => ({ ...d, id: `e${i}`, timestamp_utc: "2026-10-02T00:00:00.000Z" })));
    const [header, plainLine, maskedLine] = csv.split(/\r?\n/);
    expect(header.split(",")).toContain("p_exclude_regions");
    expect(plainLine).not.toBe(maskedLine);
  });

  it("profileDqHandling reads the DQ mask from dq_excluded for the profile header badge", () => {
    expect(profileDqHandling(true, { dq_excluded: null })).toBe("requested");
    expect(profileDqHandling(true, { dq_excluded: 0 })).toBe("excluded");
    expect(profileDqHandling(true, { dq_excluded: 4 })).toBe("excluded");
    expect(profileDqHandling(false, { dq_excluded: 4 })).toBe("off");
  });

  it("regionStatsEntries marks the exclude region's own row, which is measured without the exclude mask", () => {
    const outer = region("outer", { shape: { shape: "circle", x: 10, y: 20, r: 12 } });
    const hole = region("hole", { props: { color: null, width: null, text: "star", dash: null, include: false } });
    const measured: RegionStatsMeasured = { regions: [outer, hole], excludeDq: false, sigma: null, maxiters: null, masked: true, dqExcluded: null, regionExcluded: 49, elapsedMs: 2 };
    const table = new Map<string, RegionStatsEntry>([
      ["outer", { id: "outer", stats: stats({ count: 400, n_excluded: 49 }), error: null }],
      ["hole", { id: "hole", stats: stats({ n_excluded: 0 }), error: null }],
    ]);
    const [outerRow, holeRow] = regionStatsEntries(PROV, measured, table, null);
    expect(outerRow.params.region_excluded_px).toBe(49);
    expect(outerRow.notes).toEqual([]);
    expect(holeRow.params.region_excluded_px).toBe(0);
    expect(holeRow.params.sigma).toBe(3);
    expect(holeRow.notes).toEqual([EXCLUDE_ROW_NOTE]);
    const failed = regionStatsEntries(PROV, measured, new Map(), null);
    expect(failed[1].notes).toEqual(["no statistics", EXCLUDE_ROW_NOTE]);
  });

  it("skySeparationEntry logs arcsec with the position angle east of north", () => {
    const sky: SkySeparationResult = { a_sky: [150.1, 2.2], b_sky: [150.2, 2.3], separation_deg: 0.01, separation_arcmin: 0.6, separation_arcsec: 36, position_angle_deg: 45, pixel_length: 5, pixel_scale_arcsec: 7.2 };
    const entry = skySeparationEntry(PROV, LINE, sky);
    expect(entry.kind).toBe("sky_separation");
    expect(entry.dq).toBe("not_applied");
    expect(entry.unit).toBe("arcsec");
    expect(JSON.parse(entry.source)).toEqual({ kind: "region", label: null, shape: LINE, background: null });
    expect(entry.params).toEqual({ x1: 1, y1: 2, x2: 4, y2: 6 });
    expect(entry.values).toEqual({ a_ra: 150.1, a_dec: 2.2, b_ra: 150.2, b_dec: 2.3, separation_arcsec: 36, separation_arcmin: 0.6, separation_deg: 0.01, position_angle_deg: 45, pixel_length: 5, pixel_scale_arcsec: 7.2 });
  });

  it("pixelEntry logs the centre cell with its DQ names and dq reported", () => {
    const entry = pixelEntry(PROV, pixelResult());
    expect(entry.kind).toBe("pixel");
    expect(entry.dq).toBe("reported");
    expect(entry.unit).toBe("MJy/sr");
    expect(entry.source).toBe('{"kind":"pixel","x":12,"y":34}');
    expect(entry.params).toEqual({ size: 3, dq_table: "JWST" });
    expect(entry.values).toEqual({
      x: 12,
      y: 34,
      value: 5.5,
      err: 0.25,
      dq_value: 4,
      dq_names: "SATURATED",
      wavelength: null,
      wavelength_unit: null,
      window_min: 1,
      window_max: 9,
      window_mean: 5.06,
      window_median: 5.5,
      n_finite: 9,
      n_nan: 0,
    });
    const bare = pixelEntry(PROV, pixelResult({ err: null, dq: null, dq_names: null, dq_table: null, unit: null }));
    expect(bare.values.err).toBeNull();
    expect(bare.values.dq_value).toBeNull();
    expect(bare.values.dq_names).toBeNull();
    expect(bare.params.dq_table).toBeNull();
    expect(bare.unit).toBeNull();
  });

  it("pixelEntry logs the wavelength of the centre pixel with its unit from the WAVELENGTH plane", () => {
    const wavelength = [
      [1.65, 1.651, 1.652],
      [1.653, 1.6543, 1.655],
      [1.656, 1.657, 1.658],
    ];
    const stats = { min: 1.65, max: 1.658, mean: 1.654, median: 1.6543, n_finite: 9, n_nan: 0 };
    const entry = pixelEntry(PROV, pixelResult({ wavelength, wavelength_stats: stats, wavelength_unit: "um" }));
    expect(entry.values.wavelength).toBe(1.6543);
    expect(entry.values.wavelength_unit).toBe("um");
    const offTrace = pixelEntry(PROV, pixelResult({ wavelength: [[1, 1, 1], [1, null, 1], [1, 1, 1]], wavelength_stats: stats, wavelength_unit: "um" }));
    expect(offTrace.values.wavelength).toBeNull();
    expect(offTrace.values.wavelength_unit).toBe("um");
  });

  it("statisticsEntry prefixes channel keys only for composite results and marks composite as not_applied", () => {
    const composite = statisticsEntry({ file: "x.fits", image: "composite" }, statisticsInput({
      channels: [
        { label: "R", body: channelBody(1) },
        { label: "G", body: channelBody(2) },
        { label: "B", body: channelBody(3) },
      ],
      unit: null,
      masked: false,
      dqExcluded: null,
      composite: true,
      region: null,
      excludeDq: true,
    }));
    expect(composite.kind).toBe("statistics");
    expect(composite.image).toBe("composite");
    expect(composite.dq).toBe("not_applied");
    expect(composite.source).toBe('{"kind":"image"}');
    expect(composite.unit).toBeNull();
    expect(composite.params).toEqual({ noise: true, region_kind: null, dq_excluded_px: null, zero_rule: "auto" });
    expect(composite.values.r_mean).toBe(1);
    expect(composite.values.g_mean).toBe(2);
    expect(composite.values.b_mean).toBe(3);
    expect(composite.values.r_noise_sigma).toBe(0.05);
    expect(composite.values.mean).toBeUndefined();

    const single = statisticsEntry(PROV, statisticsInput({ region: CIRCLE, regionKind: "circle" }));
    expect(single.dq).toBe("excluded");
    expect(single.unit).toBe("ADU");
    expect(single.source).toBe(JSON.stringify({ kind: "region", label: null, shape: CIRCLE, background: null }));
    expect(single.params).toEqual({ noise: true, region_kind: "circle", dq_excluded_px: 17, zero_rule: "auto" });
    expect(single.values.mean).toBe(2.5);
    expect(single.values.std_dev).toBe(0.2);
    expect(single.values.excluded).toBe(3);
    expect(single.values.noise_fraction).toBe(0.9);
    const noNoise = statisticsEntry(PROV, statisticsInput({ masked: false, channels: [{ label: "K", body: { ...channelBody(2), noise: null } }] }));
    expect(noNoise.dq).toBe("requested");
    expect(noNoise.values.noise_sigma).toBeNull();
  });

  it("crossMatchEntry logs the zero point in mag and the astrometric rms in arcsec", () => {
    const entry = crossMatchEntry("C:\\d\\x.fits", crossMatch(), { sigma: 5, maxStars: 500, colourTerm: true });
    expect(entry.kind).toBe("catalog_crossmatch");
    expect(entry.file).toBe("x.fits");
    expect(entry.image).toBe("loaded file");
    expect(entry.dq).toBe("not_applied");
    expect(entry.unit).toBe("mag (Vega)");
    expect(entry.source).toBe('{"kind":"file"}');
    const expectedParams = {
      band: "G",
      match_radius_arcsec: 2,
      colour_term: true,
      detection_sigma: 5,
      max_stars: 500,
      epoch_year: 2024.3,
      aperture_radius_px: "auto",
      aperture_effective_px: 7.06,
      aperture_fwhm_factor: 1.5,
      aperture_min_px: 4.62,
      aperture_max_px: 9.06,
      catalogue: "Gaia DR3",
      catalogue_table: null,
      catalogue_source: null,
      magnitude_system: "Vega",
      cone_radius_arcmin: null,
      g_limit_mag: null,
      max_rows: null,
    };
    expect(entry.params).toEqual(expectedParams);
    expect(Object.keys(entry.params)).toEqual(Object.keys(expectedParams));
    expect(Object.keys(entry.values).slice(-3)).toEqual(["n_measured", "row_cap_reached", "cone_smaller_than_field"]);
    expect(entry.values.n_measured).toBe(0);
    expect(entry.values.row_cap_reached).toBeNull();
    expect(entry.values.cone_smaller_than_field).toBeNull();
    expect(entry.values.zp).toBe(25.31);
    expect(entry.values.zp_err).toBe(0.02);
    expect(entry.values.zp_rms).toBe(0.05);
    expect(entry.values.colour_coeff).toBeNull();
    expect(entry.values.astrometry_rms_arcsec).toBe(0.12);
    expect(entry.values.astrometry_n).toBe(40);
    expect(entry.values.n_matches).toBe(0);
    expect(entry.values.n_detected).toBe(60);
    expect(entry.values.photcal_present).toBe(false);
    expect(entry.notes).toEqual(["xm warning"]);
    const empty = crossMatchEntry("/a/y.fits", { ...crossMatch(), astrometry: null, zero_point: null }, { sigma: 5, maxStars: 500, colourTerm: false });
    expect(empty.values.zp).toBeNull();
    expect(empty.values.astrometry_rms_arcsec).toBeNull();
  });

  it("spectrumExportEntry, spectrumCompareEntry and pvEntry build rows from the wave-1 records", () => {
    const exported = spectrumExportEntry("C:\\d\\x.fits#hdu=1", exportInput(), null);
    expect(exported.kind).toBe("spectrum_export");
    expect(exported.file).toBe("x.fits");
    expect(exported.image).toBe("loaded cube");
    expect(exported.dq).toBe("not_applied");
    expect(exported.source).toBe('{"kind":"pixel","x":3,"y":4}');
    expect(exported.params.saved_path).toBeNull();
    expect(exported.params.n_channels).toBe(2);
    expect(exported.params.flux_unit).toBe("Jy/beam");
    expect(exported.params.view).toBe("sum");
    expect(exported.unit).toBe("Jy/beam");
    expect(exported.values.flux_max).toBe(2);
    expect(exported.values.ra_deg).toBe(10);
    expect(exported.values.flux_jy_max).toBeNull();
    expect(spectrumExportEntry("C:\\d\\x.fits#hdu=1", exportInput(), "C:/out/x.csv").params.saved_path).toBe("C:/out/x.csv");

    const compared = spectrumCompareEntry("C:\\d\\x.fits#hdu=1", comparisonInput(), "C:/out/cmp.csv");
    expect(compared.kind).toBe("spectrum_compare");
    expect(compared.file).toBe("x.fits");
    expect(compared.dq).toBe("not_applied");
    expect(compared.source).toBe('{"kind":"file"}');
    expect(compared.params).toEqual({
      normalisation: "offset",
      offset_step: 2.5,
      view: "mean",
      saved_path: "C:/out/cmp.csv",
      x1d_path: null,
      x1d_hdu: null,
      x1d_dq_rows_dropped: null,
    });
    expect(compared.values).toEqual({ n_series: 2 });
    expect(compared.unit).toBeNull();
    const peak = spectrumCompareEntry("/a/y.fits", { ...comparisonInput(), mode: "peak" }, "/out/c.csv");
    expect(peak.params.offset_step).toBeNull();
    const withX1d = spectrumCompareEntry("/a/y.fits", { ...comparisonInput(), table: x1dTable() }, "/out/c.csv");
    expect(withX1d.params.x1d_path).toBe("C:/d/jw01266005001_02103_00001_nrs1_x1d.fits");
    expect(withX1d.params.x1d_hdu).toBe(1);
    expect(withX1d.params.x1d_dq_rows_dropped).toBe(12);
    expect(spectrumCompareEntry("/a/y.fits", { ...comparisonInput(), table: null }, null).params.x1d_hdu).toBeNull();

    const pv = pvEntry(pvRun());
    expect(pv.kind).toBe("pv");
    expect(pv.file).toBe("x.fits");
    expect(pv.image).toBe("loaded cube");
    expect(pv.dq).toBe("not_applied");
    expect(pv.unit).toBe("km/s");
    expect(pv.source).toBe('{"kind":"region","label":null,"shape":{"shape":"line","x1":2,"y1":16,"x2":29,"y2":16},"background":null}');
    expect(pv.params.step_px).toBe(1);
    expect(pv.params.width_px).toBe(3);
    expect(pv.params.z0).toBe(0);
    expect(pv.params.z1).toBe(39);
    expect(pv.params.mode).toBe("velocity");
    expect(pv.params.convention).toBe("optical");
    expect(pv.params.velocity_shift_kms).toBe(-7.25);
    expect(pv.params.correction).toBe("barycentric");
    expect(pv.params.rest_um).toBe(1.02);
    expect(pv.params.offset_unit).toBe("arcsec");
    expect(pv.params.spectral_unit).toBe("km/s");
    expect(pv.params.fits_path).toBe("C:/out/pv.fits");
    expect(pv.values).toEqual({ n_offsets: 3, n_channels: 40, ridge_min: 1, ridge_max: 3 });
    expect(pv.notes).toEqual(["n1"]);
    const flat = pvEntry(pvRun({ ridge: [null, null] }));
    expect(flat.values.ridge_min).toBeNull();
    expect(flat.values.ridge_max).toBeNull();
  });

  it("lineFitEntry logs a line_fit row with the run config, the resolved windows, the counts and the DQ handling", () => {
    const run = (useDq: boolean, dqHdu: number | null, overrides: Partial<LineFitRun["result"]> = {}): LineFitRun => ({
      key: "k",
      filePath: "C:\\d\\g395h_s3d.fits#hdu=1",
      lineLabel: "Brα",
      config: {
        z0: 1769,
        z1: 1786,
        rest_um: 4.052262,
        convention: "optical",
        continuum: null,
        snr_threshold: 3,
        emission_only: true,
        use_err: true,
        use_dq: useDq,
        resolving_power: null,
        components: "auto",
      },
      result: {
        planes: {
          flux: { png_path: "C:/o/f.png", fits_path: "C:/o/g395h_s3d_hdu1_linefit_flux_1769-1786.fits" },
          velocity: { png_path: "C:/o/v.png", fits_path: "C:/o/g395h_s3d_hdu1_linefit_velocity_1769-1786.fits" },
        },
        plane_order: ["flux", "velocity"],
        units: { flux: "MJy/sr km/s", velocity: "km/s", sigma: "km/s" },
        sigma_label: "observed (instrumental width not removed)",
        weighting: "err",
        err_hdu: 2,
        dq_hdu: dqHdu,
        z0: 1769,
        z1: 1786,
        n_channels: 18,
        rest_um: 4.052262,
        convention: "optical",
        components: "auto",
        continuum_windows: [
          [1750, 1762],
          [1789, 1800],
        ],
        resolving_power: null,
        snr_threshold: 3,
        n_fit: 690,
        n_masked: 40,
        n_const_continuum: 65,
        n_two_components: 351,
        median_chi2_red: 225.5,
        notes: ["weights note", "caveat"],
        dimensions: [53, 55],
        elapsed_ms: 2400,
        ...overrides,
      },
    });
    expect(MEASUREMENT_KINDS).toContain("line_fit");
    const entry = lineFitEntry(run(true, 3));
    expect(entry.kind).toBe("line_fit");
    expect(entry.file).toBe("g395h_s3d.fits");
    expect(entry.image).toBe("loaded cube");
    expect(entry.unit).toBe("MJy/sr km/s");
    expect(entry.source).toBe('{"kind":"cube","z0":1769,"z1":1786}');
    expect(entry.dq).toBe(dqHandlingOf(true, true));
    expect(entry.dq).toBe("excluded");
    expect(lineFitEntry(run(true, null)).dq).toBe(dqHandlingOf(true, false));
    expect(lineFitEntry(run(true, null)).dq).toBe("requested");
    expect(lineFitEntry(run(false, null)).dq).toBe(dqHandlingOf(false, false));
    expect(lineFitEntry(run(false, null)).dq).toBe("off");
    expect(entry.params).toEqual({
      z0: 1769,
      z1: 1786,
      n_channels: 18,
      rest_um: 4.052262,
      convention: "optical",
      continuum_windows: "[[1750,1762],[1789,1800]]",
      weighting: "err",
      err_hdu: 2,
      dq_hdu: 3,
      use_err: true,
      use_dq: true,
      emission_only: true,
      snr_threshold: 3,
      resolving_power: null,
      components: "auto",
      line: "Brα",
      sigma_label: "observed (instrumental width not removed)",
      fits_velocity: "C:/o/g395h_s3d_hdu1_linefit_velocity_1769-1786.fits",
      fits_flux: "C:/o/g395h_s3d_hdu1_linefit_flux_1769-1786.fits",
      redshift: 0,
      fits_source_velocity: null,
      fits_source_flux: null,
    });
    expect(entry.values).toEqual({
      n_fit: 690,
      n_masked: 40,
      n_const_continuum: 65,
      n_two_components: 351,
      median_chi2_red: 225.5,
      elapsed_ms: 2400,
    });
    expect(entry.notes).toEqual(["weights note", "caveat"]);
    const sparse = lineFitEntry(run(true, 3, { median_chi2_red: null, rest_um: null, err_hdu: null, weighting: "continuum" }));
    expect(sparse.values.median_chi2_red).toBeNull();
    expect(sparse.params.rest_um).toBeNull();
    expect(sparse.params.err_hdu).toBeNull();
    expect(sparse.params.weighting).toBe("continuum");
  });

  it("lineFitEntry records the redshift of the fit and its source-frame maps", () => {
    const run: LineFitRun = {
      key: "k",
      filePath: "C:\\d\\g395h_s3d.fits#hdu=1",
      lineLabel: "Brα",
      config: {
        z0: 1769,
        z1: 1786,
        rest_um: 4.052262,
        convention: "optical",
        continuum: null,
        snr_threshold: 3,
        emission_only: true,
        use_err: true,
        use_dq: true,
        resolving_power: null,
        components: "auto",
        redshift: 0.5,
      },
      result: {
        planes: {
          flux: { png_path: "C:/o/f.png", fits_path: "C:/o/g395h_s3d_hdu1_linefit_flux_1769-1786.fits" },
          velocity: { png_path: "C:/o/v.png", fits_path: "C:/o/g395h_s3d_hdu1_linefit_velocity_1769-1786.fits" },
          source_flux: { png_path: "C:/o/sf.png", fits_path: "C:/o/g395h_s3d_hdu1_linefit_source_flux_1769-1786.fits" },
          source_velocity: { png_path: "C:/o/sv.png", fits_path: "C:/o/g395h_s3d_hdu1_linefit_source_velocity_1769-1786.fits" },
        },
        plane_order: ["flux", "velocity", "source_flux", "source_velocity"],
        units: { flux: "MJy/sr km/s", velocity: "km/s", sigma: "km/s" },
        sigma_label: "observed (instrumental width not removed)",
        weighting: "err",
        err_hdu: 2,
        dq_hdu: 3,
        z0: 1769,
        z1: 1786,
        n_channels: 18,
        rest_um: 4.052262,
        convention: "optical",
        components: "auto",
        continuum_windows: [
          [1750, 1762],
          [1789, 1800],
        ],
        resolving_power: null,
        snr_threshold: 3,
        n_fit: 690,
        n_masked: 40,
        n_const_continuum: 65,
        n_two_components: 351,
        median_chi2_red: 225.5,
        notes: ["weights note", "caveat"],
        dimensions: [53, 55],
        elapsed_ms: 2400,
      },
    };
    const entry = lineFitEntry(run);
    expect(entry.params.redshift).toBe(0.5);
    expect(entry.params.fits_source_velocity).toBe("C:/o/g395h_s3d_hdu1_linefit_source_velocity_1769-1786.fits");
    expect(entry.params.fits_source_flux).toBe("C:/o/g395h_s3d_hdu1_linefit_source_flux_1769-1786.fits");
    expect(Object.keys(entry.params).slice(-3)).toEqual(["redshift", "fits_source_velocity", "fits_source_flux"]);
    expect(entry.values).toEqual({
      n_fit: 690,
      n_masked: 40,
      n_const_continuum: 65,
      n_two_components: 351,
      median_chi2_red: 225.5,
      elapsed_ms: 2400,
    });
    expect(entry.unit).toBe("MJy/sr km/s");
    expect(entry.notes).toEqual(["weights note", "caveat"]);
  });

  it("formatLogValue and entrySummary render numbers, strings, booleans and null", () => {
    expect(formatLogValue(0.04878213)).toBe("0.0487821");
    expect(formatLogValue(2.5)).toBe("2.5");
    expect(formatLogValue(7)).toBe("7");
    expect(formatLogValue(1234567.89)).toBe("1234570");
    expect(formatLogValue("auto")).toBe("auto");
    expect(formatLogValue(true)).toBe("true");
    expect(formatLogValue(false)).toBe("false");
    expect(formatLogValue(null)).toBe("--");
    const entry: MeasurementLogEntry = {
      id: "i",
      timestamp_utc: CLOCK,
      kind: "photometry",
      file: null,
      image: "original",
      dq: "off",
      unit: null,
      source: "s",
      params: {},
      values: { a: 1, b: "x", c: null, d: 2.5 },
      notes: [],
    };
    expect(entrySummary(entry)).toBe("a=1, b=x, c=--");
    expect(entrySummary(entry, 4)).toBe("a=1, b=x, c=--, d=2.5");
    expect(entrySummary({ ...entry, values: {} })).toBe("");
  });
});

describe("log entries of the results corrected in wave 0", () => {
  const NO_GAIA = { gaiaMatch: false, excludeDq: false };
  const FROM_STARS = { excludeDq: false, from: "stars" as const };

  function batchOf(rows: BatchPhotometryResult["rows"], extra: Partial<BatchPhotometryResult> = {}): BatchPhotometryResult {
    const measured = rows.filter((row) => row.photometry !== null).length;
    return { rows, photcal: PHOTCAL, warnings: [], masked: false, n_measured: measured, n_failed: rows.length - measured, elapsed_ms: 1, ...extra };
  }

  it("photometryEntry and batchPhotometryEntry log the net flux of an MJy/sr image in the unit of a sum over pixels, and keep BUNIT for a count rate (front-photometry/B2)", () => {
    expect(photometryEntry(PROV, photometry(), NO_GAIA).unit).toBe("MJy/sr x pix");
    expect(batchPhotometryEntry(PROV, batchOf([{ index: 0, photometry: star(), sky: null, error: null }]), FROM_STARS).unit).toBe("MJy/sr x pix");
    expect(photometryEntry(PROV, photometry({ photcal: RATE_PHOTCAL }), NO_GAIA).unit).toBe("DN/s");
    expect(batchPhotometryEntry(PROV, batchOf([], { photcal: RATE_PHOTCAL }), FROM_STARS).unit).toBe("DN/s");
    expect(photometryEntry(PROV, photometry({ photcal: null }), NO_GAIA).unit).toBeNull();
  });

  it("photometryEntry states the unit of the sums, the pixel values, the calibrated fluxes, the magnitudes, the radii and the two aperture ratios (front-photometry/B2)", () => {
    expect(photometryEntry(PROV, photometry(), NO_GAIA).notes).toEqual(["w1", MJY_PHOTOMETRY_UNIT_NOTE]);
    expect(photometryEntry(PROV, photometry({ photcal: RATE_PHOTCAL, warnings: [] }), NO_GAIA).notes).toEqual([
      "net_flux, flux_err, flux_total in DN/s; peak, bg_mean, bg_sigma in DN/s (pixel values); flux_jy, flux_err_jy in Jy; mag_inst, mag_ab, mag_ab_err, mag_ab_total, mag, mag_err, gaia_gmag, gaia_bp_rp in mag (mag and mag_err in the system of the parameter mag_system); x, y, fwhm, ee50_radius, ee80_radius in px; ra, dec in deg; aperture_correction = flux_total / net_flux and ee_in_aperture = net_flux / flux_total, both dimensionless",
    ]);
    const uncalibrated = photometryEntry(PROV, photometry({ photcal: null, warnings: [] }), NO_GAIA).notes;
    expect(uncalibrated).toHaveLength(1);
    expect(uncalibrated[0].startsWith("net_flux, flux_err, flux_total in the image unit, summed over the aperture pixels; peak, bg_mean, bg_sigma in the image unit (pixel values); flux_jy, flux_err_jy in Jy;")).toBe(true);
  });

  it("photometryEntry and batchPhotometryEntry note each per-star warning once, after the image warnings (W0-R3 front:5)", () => {
    const single = photometryEntry(PROV, photometry({ photometry: star({ fwhm: null, warnings: [FALLBACK_APERTURE_WARNING, NO_DATA_WARNING] }) }), NO_GAIA);
    expect(single.notes.filter((note) => note !== MJY_PHOTOMETRY_UNIT_NOTE)).toEqual(["w1", FALLBACK_APERTURE_WARNING, NO_DATA_WARNING]);
    const both = photometryEntry(PROV, photometry({ warnings: [NO_DATA_WARNING], photometry: star({ warnings: [NO_DATA_WARNING] }) }), NO_GAIA);
    expect(both.notes.filter((note) => note !== MJY_PHOTOMETRY_UNIT_NOTE)).toEqual([NO_DATA_WARNING]);

    const rows: BatchPhotometryResult["rows"] = [
      { index: 0, photometry: star({ n_nonfinite: 3, warnings: [NO_DATA_WARNING] }), sky: null, error: null },
      { index: 1, photometry: star({ fwhm: null, warnings: [FALLBACK_APERTURE_WARNING] }), sky: null, error: null },
      { index: 2, photometry: star({ n_nonfinite: 3, warnings: [NO_DATA_WARNING] }), sky: null, error: null },
      { index: 3, photometry: null, sky: null, error: "off image" },
    ];
    expect(batchPhotometryEntry(PROV, batchOf(rows, { warnings: ["bw"] }), FROM_STARS).notes).toEqual(["bw", NO_DATA_WARNING, FALLBACK_APERTURE_WARNING, BATCH_ROWS_NOTE]);
  });

  it("photometryEntry logs the aperture pixels without data and the enclosed fraction, and keeps the multiplicative aperture correction under its key (W0-R3 front:6, front:7)", () => {
    const res = photometry({ photometry: star({ n_nonfinite: 3, aperture_correction: 1.0421, ee_in_aperture: 0.9596, flux_total: 1286.6 }) });
    const entry = photometryEntry(PROV, res, NO_GAIA);
    expect(entry.values.n_nonfinite).toBe(3);
    expect(entry.values.ee_in_aperture).toBe(0.9596);
    expect(entry.values.aperture_correction).toBe(1.0421);
    expect(entry.values.flux_total).toBe(1286.6);
    const clean = photometryEntry(PROV, photometry(), NO_GAIA);
    expect(clean.values.n_nonfinite).toBe(0);
    expect(clean.values.ee_in_aperture).toBeNull();
  });

  it("batchPhotometryEntry counts the measured stars whose aperture held pixels without data (W0-R3 front:6)", () => {
    const rows: BatchPhotometryResult["rows"] = [
      { index: 0, photometry: star({ n_nonfinite: 3 }), sky: null, error: null },
      { index: 1, photometry: star(), sky: null, error: null },
      { index: 2, photometry: star({ n_nonfinite: 1 }), sky: null, error: null },
      { index: 3, photometry: null, sky: null, error: "off image" },
    ];
    expect(batchPhotometryEntry(PROV, batchOf(rows), FROM_STARS).values.n_with_nonfinite).toBe(2);
    expect(batchPhotometryEntry(PROV, batchOf([]), FROM_STARS).values.n_with_nonfinite).toBe(0);
  });

  it("lineEntry logs the redshift with the source-frame velocities beside the observer-frame ones, the continuum chi2_red and the nominal channel count (W0-R2 front:4, 5, 7)", () => {
    const velocity: LineVelocity = {
      centroid_kms: 149896.2,
      sigma_kms: 150,
      fwhm_kms: 353.2,
      rest_um: 0.65646,
      convention: "optical",
      shift_applied_kms: 0,
      axis_frame: null,
      redshift: 0.5,
      source_centroid_kms: 0,
      source_sigma_kms: 100,
      source_fwhm_kms: 235.5,
    };
    const shifted = lineMeasurement({
      n_channels: 19,
      n_channels_nominal: 21,
      err_used: true,
      err_source: "FLUX_ERROR column (HDU 1)",
      continuum_chi2_red: 3066,
      velocity,
    });
    const entry = lineEntry("C:\\d\\x.fits", shifted, "gaussian");
    expect(entry.params.redshift).toBe(0.5);
    expect(entry.params.n_channels).toBe(19);
    expect(entry.params.n_channels_nominal).toBe(21);
    expect(entry.values.centroid_kms).toBe(149896.2);
    expect(entry.values.sigma_kms).toBe(150);
    expect(entry.values.source_centroid_kms).toBe(0);
    expect(entry.values.source_sigma_kms).toBe(100);
    expect(entry.values.source_fwhm_kms).toBe(235.5);
    expect(entry.values.continuum_chi2_red).toBe(3066);
    expect(entry.notes[entry.notes.length - 1]).toContain("; centroid_kms, sigma_kms, fwhm_kms, source_centroid_kms, source_sigma_kms, source_fwhm_kms in km/s");

    const unshifted = lineEntry("C:\\d\\x.fits", lineMeasurement({ velocity: { ...velocity, redshift: 0, source_centroid_kms: 12.5 } }), "gaussian");
    expect(unshifted.params.redshift).toBe(0);
    expect(unshifted.values.source_centroid_kms).toBe(12.5);
    const bare = lineEntry("C:\\d\\x.fits", lineMeasurement({ velocity: null }), "none");
    expect(bare.params.redshift).toBeNull();
    expect(bare.params.n_channels_nominal).toBeNull();
    expect(bare.values.source_centroid_kms).toBeNull();
    expect(bare.values.source_sigma_kms).toBeNull();
    expect(bare.values.source_fwhm_kms).toBeNull();
    expect(bare.values.continuum_chi2_red).toBeNull();
  });

  it("lineEntry fills the error terms of the continuum-scatter path and keeps peak and peak_channel as the keys of an absorption trough (W0-R2 front:6, front:8)", () => {
    const scatter = lineEntry("C:\\d\\x.fits", lineMeasurement({ err_used: false, flux_err_terms: { pixel: 0.08, level: 0.05, slope: 0.01 } }), "none");
    expect(scatter.values.flux_err_pixel).toBe(0.08);
    expect(scatter.values.flux_err_level).toBe(0.05);
    expect(scatter.values.flux_err_slope).toBe(0.01);

    const absorption = lineEntry(
      "C:\\d\\x.fits",
      lineMeasurement({ flux: -0.0037598062946999707, equivalent_width: 0.0037598107200497097, peak: -0.49999882298550846, peak_channel: 20 }),
      "none",
    );
    expect(absorption.values.peak).toBe(-0.49999882298550846);
    expect(absorption.values.peak_channel).toBe(20);
    expect(Object.keys(absorption.values).filter((key) => key.includes("trough"))).toEqual([]);
  });

  it("lineEntry records the line identity, the errors, the redshifts and the physical flux", () => {
    const base = lineMeasurement();
    const identified = lineMeasurement({
      equivalent_width_err: 5.3e-4,
      centroid_err: 2.8e-4,
      errors_reliable: true,
      width_errors_reliable: false,
      peak_axis: 1.02,
      wavelength_frame: "vacuum",
      line_id: "h_alpha",
      line_label: "Hα",
      redshift: 0.5,
      flux_si: 7.84e-17,
      flux_si_err: 3.8e-18,
      flux_cgs: 7.84e-14,
      flux_cgs_err: 3.8e-15,
      flux_physical_basis: "F_nu in Jy integrated per channel with c / lambda^2",
      velocity: { ...base.velocity!, z_line: 0.5000891, z_line_err: 4.57e-5, source_sigma_err_kms: 144.4 },
      fit: { ...base.fit!, amplitude_err: 0.01, iterations: 6 },
    });
    const entry = lineEntry("C:\\d\\x.fits", identified, "gaussian");
    expect(entry.params.line_id).toBe("h_alpha");
    expect(entry.params.line_label).toBe("Hα");
    expect(entry.params.redshift_requested).toBe(0.5);
    expect(entry.params.wavelength_frame).toBe("vacuum");
    expect(entry.params.errors_reliable).toBe(true);
    expect(entry.params.width_errors_reliable).toBe(false);
    expect(entry.params.flux_physical_basis).toBe("F_nu in Jy integrated per channel with c / lambda^2");
    expect(entry.values.equivalent_width_err).toBe(5.3e-4);
    expect(entry.values.centroid_err).toBe(2.8e-4);
    expect(entry.values.peak_axis).toBe(1.02);
    expect(entry.values.z_line).toBe(0.5000891);
    expect(entry.values.z_line_err).toBe(4.57e-5);
    expect(entry.values.source_sigma_err_kms).toBe(144.4);
    expect(entry.values.flux_si).toBe(7.84e-17);
    expect(entry.values.flux_cgs_err).toBe(3.8e-15);
    expect(entry.values.fit_amplitude_err).toBe(0.01);
    expect(entry.values.fit_iterations).toBe(6);
    expect(Object.keys(entry.values).slice(0, 3)).toEqual(["flux", "flux_err", "flux_err_pixel"]);

    const newParams = ["line_id", "line_label", "redshift_requested", "wavelength_frame", "errors_reliable", "width_errors_reliable", "flux_physical_basis"];
    const newValues = [
      "equivalent_width_err",
      "centroid_err",
      "sigma_err",
      "fwhm_err",
      "centroid_err_kms",
      "sigma_err_kms",
      "fwhm_err_kms",
      "source_centroid_err_kms",
      "source_sigma_err_kms",
      "source_fwhm_err_kms",
      "z_line",
      "z_line_err",
      "peak_axis",
      "flux_si",
      "flux_si_err",
      "flux_cgs",
      "flux_cgs_err",
      "fit_amplitude_err",
      "fit_iterations",
    ];
    const run = (keys: string[], names: string[]) => keys.slice(keys.indexOf(names[0]), keys.indexOf(names[0]) + names.length);
    expect(run(Object.keys(entry.params), newParams)).toEqual(newParams);
    expect(run(Object.keys(entry.values), newValues)).toEqual(newValues);
    const bare = lineEntry("C:\\d\\x.fits", lineMeasurement({ velocity: null, fit: null }), "none");
    expect(newParams.map((key) => bare.params[key])).toEqual(newParams.map(() => null));
    expect(newValues.map((key) => bare.values[key])).toEqual(newValues.map(() => null));
    expect(Object.keys(bare.values).slice(0, 3)).toEqual(["flux", "flux_err", "flux_err_pixel"]);
  });

  it("the unit note names the new values", () => {
    const note = lineUnitNote("Jy x um", "um");
    expect(note).toContain("peak, continuum_level, continuum_sigma, fit_amplitude in the spectrum unit (Jy)");
    expect(note).toContain("centroid, sigma, fwhm, equivalent_width, fit_centre, fit_sigma, fit_centre_err, fit_sigma_err in um");
    expect(note).toContain("flux_si, flux_si_err in W m^-2");
    expect(note).toContain("fit_amplitude_err in the spectrum unit (Jy)");
    expect(note.endsWith("z_line, z_line_err dimensionless")).toBe(true);
  });

  it("lineEntry records the resolving power, the widths corrected for it, the unresolved flag, the bound fit parameters and the origin of the wavelength unit", () => {
    const base = lineMeasurement();
    const corrected = lineMeasurement({
      wavelength_unit_source: "assumed",
      velocity: {
        ...base.velocity!,
        resolving_power: 2700,
        sigma_inst_kms: 47.151901878024134,
        sigma_corr_kms: 88.185589238181,
        sigma_corr_err_kms: 5.669860623707429,
        fwhm_corr_kms: 207.66119322093417,
        source_sigma_corr_kms: 88.185589238181,
        source_sigma_corr_err_kms: 5.669860623707429,
        source_fwhm_corr_kms: 207.66119322093417,
        unresolved: false,
      },
      fit: { ...base.fit!, sigma_err: null, at_bound: ["sigma"] },
    });
    const entry = lineEntry("C:\\d\\x.fits", corrected, "gaussian", true);
    expect(entry.params.resolving_power).toBe(2700);
    expect(entry.params.wavelength_unit_source).toBe("assumed");
    expect(entry.values.sigma_inst_kms).toBe(47.151901878024134);
    expect(entry.values.sigma_corr_kms).toBe(88.185589238181);
    expect(entry.values.sigma_corr_err_kms).toBe(5.669860623707429);
    expect(entry.values.fwhm_corr_kms).toBe(207.66119322093417);
    expect(entry.values.source_sigma_corr_kms).toBe(88.185589238181);
    expect(entry.values.source_sigma_corr_err_kms).toBe(5.669860623707429);
    expect(entry.values.source_fwhm_corr_kms).toBe(207.66119322093417);
    expect(entry.values.unresolved).toBe(false);
    expect(entry.values.fit_at_bound).toBe("sigma");
    expect(entry.values.fit_sigma_err).toBeNull();
    const unresolved = lineEntry("C:\\d\\x.fits", lineMeasurement({ velocity: { ...base.velocity!, resolving_power: 100, sigma_inst_kms: 1273.1013507066516, unresolved: true } }), "none");
    expect(unresolved.values.unresolved).toBe(true);
    expect(unresolved.values.sigma_corr_kms).toBeNull();
    const bare = lineEntry("C:\\d\\x.fits", lineMeasurement({ velocity: null, fit: null }), "none");
    const added = ["sigma_inst_kms", "sigma_corr_kms", "sigma_corr_err_kms", "fwhm_corr_kms", "source_sigma_corr_kms", "source_sigma_corr_err_kms", "source_fwhm_corr_kms", "unresolved", "fit_at_bound"];
    expect(added.map((key) => bare.values[key])).toEqual(added.map(() => null));
    expect(bare.params.resolving_power).toBeNull();
    expect(bare.params.wavelength_unit_source).toBeNull();
    expect(lineEntry("C:\\d\\x.fits", lineMeasurement({ fit: { ...base.fit!, at_bound: [] } }), "gaussian").values.fit_at_bound).toBe("");
    expect(lineUnitNote("Jy x um", "um")).toContain("sigma_inst_kms, sigma_corr_kms, fwhm_corr_kms, source_sigma_corr_kms, source_fwhm_corr_kms in km/s");
  });

  it("timeSeriesEntry counts the frames with a saturated comparison star, names each one with its frame count and records where BJD_TDB came from (W0-F2 B1, W0-R5)", () => {
    const measured = (net: number, saturated = false) => star({ net_flux: net, flux_err: 1, saturated });
    const tdbMid = (bjd: number) => geometry({ bjd_tdb: bjd, bjd_source: "TDB-MID" });
    const res = timeSeries([
      frame(0, [measured(100), measured(50, true), measured(50, true)], { geometry: tdbMid(2460000.51) }),
      frame(1, [measured(100, true), measured(50), measured(50)], { geometry: tdbMid(2460001.51) }),
      frame(2, [measured(110), measured(50), measured(50, true)], { geometry: tdbMid(2460002.51) }),
      frame(3, [null, measured(50, true), null], { skipped: "failed to load", geometry: geometry() }),
    ]);
    const entry = timeSeriesEntry(res, { apertureRadius: 5, excludeDq: false, trackDrift: false });
    expect(entry.values.n_frames_comp_saturated).toBe(2);
    expect(entry.notes).toEqual(["ts warning", "comparison star C1 saturated on 1 frame", "comparison star C2 saturated on 2 frames"]);
    expect(entry.params.bjd_source).toBe("TDB-MID");

    const mixed = timeSeries(res.frames.map((f) => (f.index === 1 ? { ...f, geometry: geometry() } : f)));
    expect(timeSeriesEntry(mixed, { apertureRadius: 5, excludeDq: false, trackDrift: false }).params.bjd_source).toBe("TDB-MID, computed");

    const plain = timeSeriesEntry(analyticSeries(), { apertureRadius: 5, excludeDq: false, trackDrift: false });
    expect(plain.values.n_frames_comp_saturated).toBe(0);
    expect(plain.params.bjd_source).toBeNull();
    expect(plain.notes).toEqual(["ts warning"]);
  });

  it("timeSeriesEntry without an ensemble argument is the entry of wave 0b plus four empty parameters", () => {
    const res = analyticSeries();
    const entry = timeSeriesEntry(res, { apertureRadius: 5, excludeDq: false, trackDrift: false });
    expect(entry.params.comps_left_out).toBeNull();
    expect(entry.params.target_ra_deg).toBeNull();
    expect(entry.params.target_dec_deg).toBeNull();
    expect(entry.params.target_source).toBeNull();
    expect(Object.keys(entry.params).slice(-5)).toEqual(["bjd_source", "comps_left_out", "target_ra_deg", "target_dec_deg", "target_source"]);
    expect(JSON.parse(entry.source).targets).toEqual(res.targets);
    expect(entry.notes).toEqual(["ts warning"]);
  });

  it("timeSeriesEntry follows the comparison stars in use and names the one left out", () => {
    const measured = (net: number, saturated = false) => star({ net_flux: net, flux_err: 1, saturated });
    const tdbMid = (bjd: number) => geometry({ bjd_tdb: bjd, bjd_source: "TDB-MID" });
    const res = timeSeries([
      frame(0, [measured(100), measured(50, true), measured(50, true)], { geometry: tdbMid(2460000.51) }),
      frame(1, [measured(100, true), measured(50), measured(50)], { geometry: tdbMid(2460001.51) }),
      frame(2, [measured(110), measured(50), measured(50, true)], { geometry: tdbMid(2460002.51) }),
      frame(3, [null, measured(50, true), null], { skipped: "failed to load", geometry: geometry() }),
    ]);
    const entry = timeSeriesEntry(res, { apertureRadius: 5, excludeDq: false, trackDrift: false, compIdx: [1] });
    expect(entry.params.n_comp).toBe(1);
    expect(entry.params.comps_left_out).toBe("C2");
    expect(entry.values.n_frames_comp_saturated).toBe(1);
    expect(entry.values.check_rms_mag).toBeNull();
    expect(entry.values.check_label).toBeNull();
    const [t, c1, c2] = res.targets;
    expect(JSON.parse(entry.source).targets).toEqual([{ ...t }, { ...c1 }, { ...c2, left_out: true }]);
    expect(entry.notes).toEqual([
      "ts warning",
      "comparison star C1 saturated on 1 frame",
      "comparison star C2 saturated on 2 frames, left out of the ensemble",
      "ensemble: 1 of 2 comparison stars (left out: C2)",
    ]);
  });

  it("the rms of the smaller ensemble is computed on it", () => {
    const measured = (net: number) => star({ net_flux: net, flux_err: 1 });
    const res = timeSeries([
      frame(0, [measured(100), measured(50), measured(50)]),
      frame(1, [measured(100), measured(60), measured(50)]),
      frame(2, [measured(110), measured(50), measured(50)]),
    ]);
    const opts = { apertureRadius: 5, excludeDq: false, trackDrift: false };
    const d = 2.5 * Math.log10(1.1);
    const smaller = timeSeriesEntry(res, { ...opts, compIdx: [2] });
    expect(smaller.values.target_rms_mag).toBeCloseTo((d * Math.SQRT2) / 3, 9);
    expect(smaller.values.n_used).toBe(3);
    expect(smaller.params.comps_left_out).toBe("C1");
    const full = timeSeriesEntry(res, opts);
    expect(full.values.target_rms_mag).toBeCloseTo(d * Math.sqrt(2 / 3), 9);
    expect(full.params.comps_left_out).toBeNull();
    const filtered = timeSeriesEntry(res, { ...opts, compIdx: [1, 2, 7, 0] });
    expect(filtered.params.n_comp).toBe(2);
    expect(filtered.params.comps_left_out).toBeNull();
    expect(filtered.values.target_rms_mag).toBeCloseTo(d * Math.sqrt(2 / 3), 9);
  });

  it("timeSeriesEntry records the light-time target", () => {
    const res = { ...analyticSeries(), geometry_target: { ra_deg: 290.123456, dec_deg: 53.5, source: "target override" } };
    const entry = timeSeriesEntry(res, { apertureRadius: 5, excludeDq: false, trackDrift: false });
    expect(entry.params.target_ra_deg).toBe(290.123456);
    expect(entry.params.target_dec_deg).toBe(53.5);
    expect(entry.params.target_source).toBe("target override");
  });

  it("crossMatchEntry logs the aperture behind the zero point: auto with the median radius of the fitted stars, or the fixed radius (W0-R4 front:6)", () => {
    const opts = { sigma: 5, maxStars: 500, colourTerm: false };
    const auto = crossMatchEntry("C:\\d\\x.fits", crossMatch(), opts);
    expect(auto.params.aperture_radius_px).toBe("auto");
    expect(auto.params.aperture_effective_px).toBe(7.06);
    expect(auto.params.aperture_fwhm_factor).toBe(1.5);
    expect(auto.params.aperture_min_px).toBe(4.62);
    expect(auto.params.aperture_max_px).toBe(9.06);
    const fixed = crossMatchEntry("C:\\d\\x.fits", { ...crossMatch(), aperture: { kind: "fixed", radius_px: 5 } }, opts);
    expect(fixed.params.aperture_radius_px).toBe(5);
    expect(fixed.params.aperture_effective_px).toBe(5);
    expect(fixed.params.aperture_fwhm_factor).toBeNull();
    expect(fixed.params.aperture_min_px).toBe(5);
    expect(fixed.params.aperture_max_px).toBe(5);
    const noFit = crossMatchEntry("C:\\d\\x.fits", { ...crossMatch(), aperture: { kind: "auto", fwhm_factor: 1.5, median_radius_px: null, min_radius_px: null, max_radius_px: null } }, opts);
    expect(noFit.params.aperture_radius_px).toBe("auto");
    expect(noFit.params.aperture_effective_px).toBeNull();
    expect(noFit.params.aperture_fwhm_factor).toBe(1.5);
    expect(noFit.params.aperture_min_px).toBeNull();
    expect(noFit.params.aperture_max_px).toBeNull();
    const unknown = crossMatchEntry("C:\\d\\x.fits", { ...crossMatch(), aperture: undefined }, opts);
    expect(unknown.params.aperture_radius_px).toBeNull();
    expect(unknown.params.aperture_effective_px).toBeNull();
    expect(unknown.params.aperture_fwhm_factor).toBeNull();
    expect(unknown.params.aperture_min_px).toBeNull();
    expect(unknown.params.aperture_max_px).toBeNull();
  });

  it("crossMatchEntry logs a zero point fitted on one star without an error (W0-R4 front:6, D1)", () => {
    const fit = crossMatch().zero_point!;
    const one = crossMatchEntry("C:\\d\\x.fits", { ...crossMatch(), zero_point: { ...fit, zp_err: null, n_used: 1, n_rejected: 0 } }, { sigma: 5, maxStars: 500, colourTerm: false });
    expect(one.values.zp).toBe(25.31);
    expect(one.values.zp_err).toBeNull();
    expect(one.values.n_used).toBe(1);
  });

  it("crossMatchEntry names the Gaia list, the catalogue table and the system of the zero point (catalog-sed/U4)", () => {
    const query = { radius_arcmin: 1, field_radius_arcmin: 1.5085, mag_limit: 13.8, max_rows: 200, row_cap_reached: true, cone_smaller_than_field: true };
    const result: CrossMatchResult = {
      ...crossMatch(),
      catalog_query: query,
      catalog_table: "I/355/gaiadr3",
      mag_system: "vega",
      detection_sigma: 4,
      max_stars: 300,
      catalog_source: "disk",
    };
    const opts = { sigma: 5, maxStars: 500, colourTerm: true };
    const entry = crossMatchEntry("C:\\d\\x.fits", result, opts);
    expect(entry.unit).toBe("mag (Vega)");
    expect(entry.params.catalogue).toBe("Gaia DR3");
    expect(entry.params.catalogue_table).toBe("I/355/gaiadr3");
    expect(entry.params.catalogue_source).toBe("disk");
    expect(entry.params.magnitude_system).toBe("Vega");
    expect(entry.params.cone_radius_arcmin).toBe(1);
    expect(entry.params.g_limit_mag).toBe(13.8);
    expect(entry.params.max_rows).toBe(200);
    expect(entry.params.detection_sigma).toBe(4);
    expect(entry.params.max_stars).toBe(300);
    expect(entry.values.row_cap_reached).toBe(true);
    expect(entry.values.cone_smaller_than_field).toBe(true);
    const noLimit = crossMatchEntry("C:\\d\\x.fits", { ...result, catalog_query: { ...query, mag_limit: null } }, opts);
    expect(noLimit.params.g_limit_mag).toBeNull();
    const header = measurementLogCsv([{ ...entry, id: "e0", timestamp_utc: "2026-11-12T00:00:00.000Z" }]).split("\r\n")[0];
    expect(header).toContain("p_aperture_effective_px,p_aperture_fwhm_factor,p_aperture_min_px,p_aperture_max_px,p_catalogue,p_catalogue_table,p_catalogue_source,p_magnitude_system,p_cone_radius_arcmin,p_g_limit_mag,p_max_rows");
    expect(header).toContain("v_photcal_present,v_n_measured,v_row_cap_reached,v_cone_smaller_than_field");
  });

  it("regionStatsEntries logs the error of the net sum with its variance terms and states the unit of the sums of an MJy/sr image (W0-R8, A:trust-1)", () => {
    const ring = region("ring", { shape: ANNULUS });
    const core = region("core", { backgroundId: "ring" });
    const measured: RegionStatsMeasured = { regions: [core, ring], excludeDq: false, sigma: null, maxiters: null, masked: false, dqExcluded: null, regionExcluded: 0, elapsedMs: 1 };
    const background = { median: 6, sigma: 1.4826, count: 204 };
    const scatter = stats({ count: 29, sum: 759, background, net_sum: 585, net_err: 8.53268811209195, net_err_terms: "background_scatter+background_level", net_snr: 68.55987143969055 });
    const table = new Map<string, RegionStatsEntry>([
      ["core", { id: "core", stats: scatter, error: null }],
      ["ring", { id: "ring", stats: stats({ count: 204, sum: 1224 }), error: null }],
    ]);
    const [coreRow, ringRow] = regionStatsEntries(PROV, measured, table, PHOTCAL);
    expect(coreRow.unit).toBe("MJy/sr");
    expect(coreRow.values.net_sum).toBe(585);
    expect(coreRow.values.net_err).toBe(8.53268811209195);
    expect(coreRow.values.net_err_terms).toBe("background_scatter+background_level");
    expect(coreRow.values.net_snr).toBe(68.55987143969055);
    expect(coreRow.notes).toEqual([MJY_REGION_SUM_NOTE]);
    expect(ringRow.values.net_err).toBeNull();
    expect(ringRow.values.net_err_terms).toBeNull();
    expect(ringRow.notes).toEqual([MJY_REGION_SUM_NOTE]);

    const errPlane = stats({ count: 29, sum: 759, background, sum_err: 5.385164807134504, net_sum: 585, net_err: 6.169423504529033, net_err_terms: "err_plane+background_level", net_snr: 94.82247402379589 });
    const [weighted] = regionStatsEntries(PROV, measured, new Map([["core", { id: "core", stats: errPlane, error: null }]]), PHOTCAL);
    expect(weighted.values.sum_err).toBe(5.385164807134504);
    expect(weighted.values.net_err).toBe(6.169423504529033);
    expect(weighted.values.net_err_terms).toBe("err_plane+background_level");

    const rate = regionStatsEntries(PROV, measured, table, RATE_PHOTCAL);
    expect(rate[0].unit).toBe("DN/s");
    expect(rate[0].notes).toEqual([]);
    expect(regionStatsEntries(PROV, measured, table, null)[0].notes).toEqual([]);
    expect(regionStatsEntries(PROV, measured, new Map(), PHOTCAL)[0].notes).toEqual(["no statistics"]);
    const hole = region("hole", { props: { color: null, width: null, text: null, dash: null, include: false } });
    const holeRows = regionStatsEntries(PROV, { ...measured, regions: [hole] }, new Map([["hole", { id: "hole", stats: stats(), error: null }]]), PHOTCAL);
    expect(holeRows[0].notes).toEqual([EXCLUDE_ROW_NOTE, MJY_REGION_SUM_NOTE]);
  });

  describe("regionStatsEntries background, padding, unit and notes (trust-7, trust-4)", () => {
    const ring = region("ring", { shape: ANNULUS });
    const core = region("core", { backgroundId: "ring" });
    const measured: RegionStatsMeasured = { regions: [core, ring], excludeDq: false, sigma: null, maxiters: null, masked: false, dqExcluded: null, regionExcluded: 0, elapsedMs: 1 };
    const background = { median: 6, sigma: 1.4826, count: 204 };
    const scatter = stats({ count: 29, sum: 759, n_padding: 72, background, net_sum: 585, net_err: 8.53268811209195, net_err_terms: "background_scatter+background_level", net_snr: 68.55987143969055 });
    const table = new Map<string, RegionStatsEntry>([
      ["core", { id: "core", stats: scatter, error: null }],
      ["ring", { id: "ring", stats: stats({ count: 204, sum: 1224 }), error: null }],
    ]);
    const NOTE = "DQ exclusion requested but not applied: this image has no DQ plane";

    it("regionStatsEntries logs the background, the zeros left out and nothing new in params", () => {
      const [coreRow, ringRow] = regionStatsEntries(PROV, measured, table, PHOTCAL);
      expect(coreRow.values.bg_median).toBe(6);
      expect(coreRow.values.bg_sigma).toBe(1.4826);
      expect(coreRow.values.bg_n).toBe(204);
      expect(coreRow.values.n_padding).toBe(72);
      expect(ringRow.values.bg_median).toBeNull();
      expect(ringRow.values.bg_sigma).toBeNull();
      expect(ringRow.values.bg_n).toBeNull();
      expect(ringRow.values.n_padding).toBe(0);
      expect(coreRow.params).toEqual({ sigma: 3, maxiters: 5, dq_excluded_px: null, region_excluded_px: 0, photcal: "JWST MJy/sr", zero_rule: "auto" });
    });

    it("regionStatsEntries names the unit of an uncalibrated image and ends each row with the notes of the command", () => {
      const uncalibrated: RegionStatsMeasured = { ...measured, excludeDq: true, notes: [NOTE], bunit: "adu", summedUnit: "adu" };
      const rows = regionStatsEntries(PROV, uncalibrated, table, null);
      expect(rows.map((r) => r.unit)).toEqual(["adu", "adu"]);
      expect(rows.map((r) => r.notes)).toEqual([[NOTE], [NOTE]]);
      const missing = regionStatsEntries(PROV, uncalibrated, new Map(), null);
      expect(missing.map((r) => r.unit)).toEqual(["adu", "adu"]);
      expect(missing.map((r) => r.notes)).toEqual([["no statistics", NOTE], ["no statistics", NOTE]]);

      const calibratedRows = regionStatsEntries(PROV, { ...uncalibrated, summedUnit: "MJy/sr x pix" }, table, PHOTCAL);
      expect(calibratedRows.map((r) => r.unit)).toEqual(["MJy/sr", "MJy/sr"]);
      expect(calibratedRows.map((r) => r.notes)).toEqual([[MJY_REGION_SUM_NOTE, NOTE], [MJY_REGION_SUM_NOTE, NOTE]]);

      const surfaceBrightness = regionStatsEntries(PROV, { ...uncalibrated, bunit: "MJy/sr", summedUnit: "MJy/sr x pix" }, table, null);
      expect(surfaceBrightness.map((r) => r.unit)).toEqual(["MJy/sr", "MJy/sr"]);
      expect(surfaceBrightness.map((r) => r.notes)).toEqual([[MJY_REGION_SUM_NOTE, NOTE], [MJY_REGION_SUM_NOTE, NOTE]]);
    });
  });

  const ARCSEC_NOTE = "radii typed in arcsec and converted to pixels with 0.262 arcsec/px, the square root of the pixel area";
  const LIMIT_NOTE =
    "upper_limit_jy in Jy, upper_limit_ab in mag (AB), upper_limit_native in the unit of net_flux; a value is a limit when the flux is below limit_sigma x flux_err x f_corr";
  const USER_NOTE = "calibration: zero point user: mag = 25.0 - 2.5 log10(sum)";

  function measuredRows(n: number): BatchPhotometryResult["rows"] {
    return Array.from({ length: n }, (_, index) => ({ index, photometry: star(), sky: null, error: null }));
  }

  it("the photometry entries name the unit of an image without calibration from the result", () => {
    const adu = photometryEntry(PROV, photometry({ photcal: null, bunit: "adu", summed_unit: "adu", warnings: [] }), NO_GAIA);
    expect(adu.unit).toBe("adu");
    expect(adu.params.bunit).toBe("adu");
    expect(adu.notes).toHaveLength(1);
    expect(adu.notes[0].startsWith("net_flux, flux_err, flux_total in adu; peak, bg_mean, bg_sigma in adu (pixel values);")).toBe(true);
    const surface = photometryEntry(PROV, photometry({ photcal: null, bunit: "MJy/sr", summed_unit: "MJy/sr x pix", warnings: [] }), NO_GAIA);
    expect(surface.unit).toBe("MJy/sr x pix");
    expect(surface.notes[0].startsWith("net_flux, flux_err, flux_total in MJy/sr x pix; peak, bg_mean, bg_sigma in MJy/sr (pixel values);")).toBe(true);
    expect(batchPhotometryEntry(PROV, batchOf([], { photcal: null, bunit: "adu", summed_unit: "adu" }), FROM_STARS).unit).toBe("adu");
  });

  it("photometryEntry records a request in pixels as today and adds the request keys", () => {
    const entry = photometryEntry(PROV, photometry(), NO_GAIA);
    expect(entry.params.radius_unit).toBe("px");
    for (const key of [
      "aperture_radius_arcsec",
      "annulus_inner_arcsec",
      "annulus_outer_arcsec",
      "pixel_scale_arcsec",
      "aperture_effective_arcsec",
      "zero_point",
      "zero_point_system",
      "zero_point_per_second",
    ]) {
      expect(entry.params[key], key).toBeNull();
    }
    expect(entry.params.calibration).toBe("JWST MJy/sr");
    expect(entry.params.calibration_source).toBe("header");
    expect(entry.params.mag_system).toBe("ab");
    expect(entry.params.bunit).toBe("MJy/sr");
    expect("limit_sigma" in entry.params).toBe(false);
    expect(entry.values.mag).toBe(22.9);
    expect(entry.values.mag_err).toBe(0.01);
    expect("upper_limit_jy" in entry.values).toBe(false);
    expect(Object.keys(entry.params).slice(0, 9)).toEqual([
      "aperture_radius_px",
      "annulus_inner_px",
      "annulus_outer_px",
      "gain",
      "gaia_match",
      "aperture_effective_px",
      "sky_inner_effective_px",
      "sky_outer_effective_px",
      "photcal",
    ]);
  });

  it("photometryEntry records a request typed in arcsec with the pixel scale that converted it", () => {
    const entry = photometryEntry(PROV, photometry(), {
      ...NO_GAIA,
      apertureRadius: 3.8167938931297707,
      radiusUnit: "arcsec",
      typedRadii: { aperture: 1 },
      pixelScaleArcsec: 0.262,
    });
    expect(entry.params.aperture_radius_px).toBe(3.8167938931297707);
    expect(entry.params.radius_unit).toBe("arcsec");
    expect(entry.params.aperture_radius_arcsec).toBe(1);
    expect(entry.params.annulus_inner_arcsec).toBe("auto");
    expect(entry.params.annulus_outer_arcsec).toBe("auto");
    expect(entry.params.pixel_scale_arcsec).toBe(0.262);
    expect(entry.params.aperture_effective_arcsec as number).toBeCloseTo(1.2576, 12);
    expect(entry.notes.at(-1)).toBe(ARCSEC_NOTE);
  });

  it("photometryEntry records a typed Vega zero point and logs the magnitude in its system", () => {
    const vegaStar = star({ mag_inst: -9.87, net_flux: 8872, flux_err: 50, mag_ab: null, mag_ab_err: null, flux_jy: null, flux_err_jy: null });
    const vega = photometryEntry(PROV, photometry({ photcal: VEGA_USER, photometry: vegaStar }), {
      ...NO_GAIA,
      zeroPoint: { zp: 21.432, system: "vega", per_second: false },
    });
    expect(vega.params.zero_point).toBe(21.432);
    expect(vega.params.zero_point_system).toBe("vega");
    expect(vega.params.zero_point_per_second).toBe(false);
    expect(vega.params.calibration).toBe(VEGA_USER.origin);
    expect(vega.params.calibration_source).toBe("user");
    expect(vega.params.mag_system).toBe("vega");
    expect(vega.values.mag as number).toBeCloseTo(11.562, 10);
    expect(vega.values.mag_err as number).toBeCloseTo((1.0857362047581294 * 50) / 8872, 12);
    expect(vega.values.mag_ab).toBeNull();
    expect(vega.values.flux_jy).toBeNull();

    const ab = photometryEntry(PROV, photometry({ photcal: AB_USER, photometry: star({ mag_ab: 17.5, mag_ab_err: 0.011 }) }), NO_GAIA);
    expect(ab.params.calibration_source).toBe("user");
    expect(ab.params.mag_system).toBe("ab");
    expect(ab.values.mag).toBe(17.5);

    const none = photometryEntry(PROV, photometry({ photcal: null }), NO_GAIA);
    expect(none.params.calibration).toBeNull();
    expect(none.params.calibration_source).toBeNull();
    expect(none.params.mag_system).toBeNull();
    expect(none.values.mag).toBeNull();
    expect(none.values.mag_err).toBeNull();
  });

  it("photometryEntry stores the notes of the calibration after the warnings", () => {
    const photcal: PhotCal = { ...PHOTCAL, notes: ["zero point user: mag = 25.0 - 2.5 log10(sum)"] };
    expect(photometryEntry(PROV, photometry({ photcal }), NO_GAIA).notes).toEqual(["w1", USER_NOTE, MJY_PHOTOMETRY_UNIT_NOTE]);
    expect(batchPhotometryEntry(PROV, batchOf([], { photcal, warnings: ["bw"] }), FROM_STARS).notes).toEqual(["bw", USER_NOTE, BATCH_ROWS_NOTE]);
  });

  it("photometryEntry logs an upper limit only when one was evaluated", () => {
    const entry = photometryEntry(PROV, photometry(), {
      ...NO_GAIA,
      limitSigma: 3,
      fCorr: 1.65,
      limit: { limitJy: 3.3e-7, limitAb: 25.103715, limitNative: null },
    });
    expect(entry.params.limit_sigma).toBe(3);
    expect(entry.params.f_corr).toBe(1.65);
    expect(entry.values.upper_limit_jy).toBe(3.3e-7);
    expect(entry.values.upper_limit_ab).toBe(25.103715);
    expect(entry.values.upper_limit_native).toBeNull();
    expect(entry.notes.at(-1)).toBe(LIMIT_NOTE);

    const noLimit = photometryEntry(PROV, photometry(), { ...NO_GAIA, limitSigma: 3, limit: null });
    expect(noLimit.values.upper_limit_jy).toBeNull();
    expect(noLimit.values.upper_limit_ab).toBeNull();
    expect(noLimit.values.upper_limit_native).toBeNull();
    expect(noLimit.params.f_corr).toBeNull();
  });

  it("batchPhotometryEntry logs sky positions as their own source with the positions left out", () => {
    const leftOut = batchPhotometryEntry(PROV, batchOf(measuredRows(3)), { excludeDq: false, from: "sky", placement: { requested: 5, onImage: 3 } });
    expect(leftOut.source).toBe('{"kind":"points","n":3,"from":"sky"}');
    expect(leftOut.values.n_sky_requested).toBe(5);
    expect(leftOut.values.n_sky_outside).toBe(2);
    expect(leftOut.notes.slice(-2)).toEqual(["2 of 5 sky positions are outside the image and were left out", BATCH_ROWS_NOTE]);

    const allIn = batchPhotometryEntry(PROV, batchOf(measuredRows(3)), { excludeDq: false, from: "sky", placement: { requested: 3, onImage: 3 } });
    expect(allIn.values.n_sky_outside).toBe(0);
    expect(allIn.notes).toEqual([BATCH_ROWS_NOTE]);

    const stars = batchPhotometryEntry(PROV, batchOf(measuredRows(3)), FROM_STARS);
    expect("n_sky_requested" in stars.values).toBe(false);
  });

  it("batchPhotometryEntry logs the saved table with its path and row count", () => {
    const saved = batchPhotometryEntry(PROV, batchOf(measuredRows(4)), { ...FROM_STARS, saved: { path: "C:/out/502nmos_photometry.csv", rows: 4 } });
    expect(saved.params.csv_path).toBe("C:/out/502nmos_photometry.csv");
    expect(saved.params.csv_rows).toBe(4);
    expect(saved.notes.at(-1)).toBe("per-source rows saved to 502nmos_photometry.csv (4 rows)");
    expect(saved.notes).not.toContain(BATCH_ROWS_NOTE);
    const one = batchPhotometryEntry(PROV, batchOf(measuredRows(1)), { ...FROM_STARS, saved: { path: "C:/out/502nmos_photometry.csv", rows: 1 } });
    expect(one.notes.at(-1)?.endsWith("(1 row)")).toBe(true);
    expect("csv_path" in batchPhotometryEntry(PROV, batchOf(measuredRows(1)), FROM_STARS).params).toBe(false);
  });

  it("batchPhotometryEntry carries the request keys of the single entry", () => {
    const entry = batchPhotometryEntry(PROV, batchOf(measuredRows(2), { photcal: AB_USER }), {
      ...FROM_STARS,
      apertureRadius: 7.633587786259541,
      radiusUnit: "arcsec",
      typedRadii: { aperture: 2 },
      pixelScaleArcsec: 0.262,
      zeroPoint: { zp: 25, system: "ab", per_second: true },
      nLimits: 2,
      limitSigma: 3,
    });
    expect(entry.params.aperture_radius_px).toBe(7.633587786259541);
    expect(entry.params.radius_unit).toBe("arcsec");
    expect(entry.params.aperture_radius_arcsec).toBe(2);
    expect(entry.params.pixel_scale_arcsec).toBe(0.262);
    expect(entry.params.zero_point).toBe(25);
    expect(entry.params.zero_point_per_second).toBe(true);
    expect(entry.params.calibration_source).toBe("user");
    expect(entry.params.limit_sigma).toBe(3);
    expect(entry.values.n_limits).toBe(2);
    expect("aperture_effective_arcsec" in entry.params).toBe(false);
  });
});

function fileSpectrumOf(dq: number[] | null, path = "C:/data/jw_test_x1d.fits"): Spectrum1d {
  const axis = waveAxis([2.0, 2.001, 2.002]);
  return {
    source: { kind: "x1d", path, hdu: 1, extver: 1 },
    axis,
    wavelength_frame: "vacuum",
    precision: "f64",
    flux: [1, 3, 2],
    err: [0.1, 0.1, 0.1],
    dq,
    dq_table: "jwst",
    flux_unit: "Jy",
    n_rows: 3,
    cards: {},
    notes: [],
  };
}

function fileExportInput(fileSpectrum: Spectrum1d, hdu: number | null = 1): SpectrumExportInput {
  return {
    ...exportInput(),
    fileName: "jw_test_x1d.fits",
    axis: fileSpectrum.axis,
    source: { kind: "file", hdu },
    bunit: fileSpectrum.flux_unit,
    values: fileSpectrum.flux,
    sky: null,
    fileSpectrum,
  };
}

const WINDOWS_DOC_PATH = "C:\\data\\jw_test_x1d.fits";

describe("spectrumExportEntry for a spectrum file", () => {
  it("logs the export as a spectrum file with the document path, its HDU and the DQ it reports", () => {
    const entry = spectrumExportEntry(WINDOWS_DOC_PATH, fileExportInput(fileSpectrumOf([0, 1, 0])), "C:/out/jw_test_x1d_spectrum.csv");
    expect(entry).toMatchObject({
      kind: "spectrum_export",
      file: "jw_test_x1d.fits",
      image: "spectrum file",
      dq: "reported",
      unit: "Jy",
      source: '{"kind":"file","hdu":1}',
    });
    expect(entry.params).toMatchObject({
      document_path: WINDOWS_DOC_PATH,
      saved_path: "C:/out/jw_test_x1d_spectrum.csv",
      source: "spectrum file, HDU 1",
      err_column: true,
      dq_column: true,
      dq_table: "jwst",
    });
    expect(entry.values.flux_max).toBe(3);
  });

  it("keeps an opened CSV path as the document path and marks a file without DQ as not applied", () => {
    const csvPath = "C:/out/jw_test_x1d_spectrum.csv";
    const entry = spectrumExportEntry(csvPath, fileExportInput(fileSpectrumOf(null, csvPath), null), null);
    expect(entry.file).toBe("jw_test_x1d_spectrum.csv");
    expect(entry.dq).toBe("not_applied");
    expect(entry.source).toBe('{"kind":"file","hdu":null}');
    expect(entry.params.document_path).toBe(csvPath);
    expect(entry.params.dq_column).toBe(false);
  });

  it("logs a comparison made on a spectrum file as a spectrum file, not a loaded cube", () => {
    const documentEntry: ComparisonEntry = { ...comparisonEntry("document", "doc.fits"), kind: "document", source: { kind: "file", hdu: 1 }, document: { flux: [1, 2], fluxUnit: "Jy", droppedDq: 0 } };
    const compared = spectrumCompareEntry(WINDOWS_DOC_PATH, { ...comparisonInput(), entries: [documentEntry, comparisonEntry("x1d", "other.fits")] }, null);
    expect(compared.image).toBe("spectrum file");
    expect(spectrumCompareEntry(WINDOWS_DOC_PATH, comparisonInput(), null).image).toBe("loaded cube");
  });

  it("adds no document path to a cube export", () => {
    expect(spectrumExportEntry("C:\\d\\x.fits#hdu=1", exportInput(), null).params).not.toHaveProperty("document_path");
  });

  it("logs a binned export with the DQ handling that was applied", () => {
    const input = {
      ...fileExportInput(fileSpectrumOf([0, 1, 0])),
      display: { wavelengthUnit: "um" as const, fluxUnit: "native" as const, binFactor: 2, dqExcluded: [false, true, false] },
    };
    const excluded = spectrumExportEntry(WINDOWS_DOC_PATH, input, null);
    expect(excluded.dq).toBe("excluded");
    expect(excluded.params).toMatchObject({ bin_factor: 2, bin_dq_requested: true, bin_dq_excluded: 1 });
    const requested = { ...input, display: { ...input.display, dqExcluded: [false, false, false] } };
    expect(spectrumExportEntry(WINDOWS_DOC_PATH, requested, null).dq).toBe("requested");
    const off = { ...input, display: { ...input.display, dqExcluded: null } };
    expect(spectrumExportEntry(WINDOWS_DOC_PATH, off, null).dq).toBe("off");
    const unbinned = { ...input, display: { ...input.display, binFactor: 1 } };
    expect(spectrumExportEntry(WINDOWS_DOC_PATH, unbinned, null).dq).toBe("reported");
  });
});

const NOISE_WARNING =
  "the empirical noise is 2.00 +- 0.10 x the propagated error over 40 line-free channels, outside [0.8, 1.25] by more than 2 standard errors: the ERR plane does not describe the scatter of this spectrum";

function erroredRegionSpectrum(extra: Partial<RegionSpectrum> = {}): RegionSpectrum {
  return {
    sum: [1, 2],
    mean: [0.1, 0.2],
    npix: 10,
    n_bg: 0,
    bg_per_pixel: null,
    wavelengths: null,
    unit: "um",
    bg_subtracted: false,
    flux_jy: null,
    err: [0.3, 0.4],
    err_scaled: [0.6, 0.8],
    mean_err: [0.03, 0.04],
    used_weight: [10, 10],
    err_source: "ERR HDU 2",
    bg_err_per_pixel: null,
    flux_jy_err: null,
    n_dq_excluded: [0, 0],
    noise_factor: {
      factor: 2,
      factor_se: 0.1,
      n_channels: 40,
      windows: [
        [0, 19],
        [60, 79],
      ],
      warning: null,
    },
    notes: [],
    elapsed_ms: 1,
    ...extra,
  };
}

function regionExportInput(region: RegionSpectrum): SpectrumExportInput {
  return { ...exportInput(), source: { kind: "region", shape: CIRCLE, background: null }, region, values: region.sum };
}

describe("spectrumExportEntry for a region spectrum with propagated errors", () => {
  it("logs the error source and the noise factor as a number", () => {
    const entry = spectrumExportEntry("C:\\d\\cube_s3d.fits", regionExportInput(erroredRegionSpectrum()), null);
    expect(entry.params.err_source).toBe("ERR HDU 2");
    expect(entry.params.noise_factor).toBe(2);
    expect(entry.notes).toEqual([]);
  });

  it("logs no factor and the none source for a cube without ERR", () => {
    const entry = spectrumExportEntry(
      "C:\\d\\cube_s3d.fits",
      regionExportInput(erroredRegionSpectrum({ err: null, err_scaled: null, mean_err: null, err_source: "none", noise_factor: null, n_dq_excluded: null })),
      null,
    );
    expect(entry.params.err_source).toBe("none");
    expect(entry.params.noise_factor).toBeNull();
    expect(entry.dq).toBe("not_applied");
  });

  it("keeps the backend's noise-factor warning verbatim in the notes", () => {
    const region = erroredRegionSpectrum();
    region.noise_factor = { ...region.noise_factor!, warning: NOISE_WARNING };
    expect(spectrumExportEntry("C:\\d\\cube_s3d.fits", regionExportInput(region), null).notes).toEqual([NOISE_WARNING]);
  });

  it("derives the DQ field from the DQ cube the region spectrum used instead of not applied", () => {
    expect(spectrumExportEntry("C:\\d\\cube_s3d.fits", regionExportInput(erroredRegionSpectrum({ n_dq_excluded: [0, 3] })), null).dq).toBe("excluded");
    expect(spectrumExportEntry("C:\\d\\cube_s3d.fits", regionExportInput(erroredRegionSpectrum({ n_dq_excluded: [0, 0] })), null).dq).toBe("requested");
  });
});

describe("measurement kinds of the science round", () => {
  const ROUND_KINDS: MeasurementKind[] = [
    "tso_light_curve",
    "tso_depth_spectrum",
    "tso_transit_spectrum",
    "periodogram",
    "forced_photometry",
    "image_depth",
    "resolution_check",
    "catalog_compare",
    "sed",
    "layer_assignment",
    "transit_fit",
  ];

  it("MEASUREMENT_KINDS keeps the sixteen kinds of 0.8.0 in their order and appends the eleven of the science round", () => {
    expect([...MEASUREMENT_KINDS]).toEqual([
      "photometry",
      "photometry_batch",
      "region_stats",
      "radial_profile",
      "sb_profile",
      "line_cut",
      "sky_separation",
      "line",
      "time_series",
      "pixel",
      "statistics",
      "catalog_crossmatch",
      "spectrum_export",
      "spectrum_compare",
      "pv",
      "line_fit",
      "tso_light_curve",
      "tso_depth_spectrum",
      "tso_transit_spectrum",
      "periodogram",
      "forced_photometry",
      "image_depth",
      "resolution_check",
      "catalog_compare",
      "sed",
      "layer_assignment",
      "transit_fit",
    ]);
  });

  it("a row of each new kind is kept, found by its kind and written to the CSV", () => {
    const { store } = makeStore();
    for (const kind of ROUND_KINDS) store.append(draft({ kind }));
    for (const kind of ROUND_KINDS) {
      const found = filterEntries(store.getSnapshot(), kind, null);
      expect(found).toHaveLength(1);
      expect(found[0].kind).toBe(kind);
    }
    expect(filterEntries(store.getSnapshot(), "all", "x.fits")).toHaveLength(11);
    const lines = measurementLogCsv(store.getSnapshot()).split("\r\n");
    expect(lines).toHaveLength(13);
    for (let i = 0; i < ROUND_KINDS.length; i++) expect(lines[i + 1].split(",")[1]).toBe(ROUND_KINDS[i]);
  });
});

describe("log export provenance and the unit of sums", () => {
  const UTC = "2026-11-12T12:00:00.000Z";

  function provenanceStore(): MeasurementLogCore {
    const { store } = makeStore();
    store.append(draft({ params: { a: 1 }, values: { x: 2 }, notes: ["n1", "n2"] }));
    store.append(draft({ kind: "pixel", file: "y.fits", dq: "reported", unit: "ADU", params: { b: "q" }, values: { y: 3 } }));
    store.append(draft({ kind: "pixel", file: null }));
    store.append(draft({ kind: "statistics" }));
    return store;
  }

  const EXPECTED_WITH_PROVENANCE = [
    `# software: AstroBurst ${APP_VERSION}`,
    "# exported_utc: 2026-11-12T12:00:00.000Z",
    "# file: x.fits; y.fits",
    "# rows: 4",
    "# kinds: photometry; pixel; statistics",
    "# timestamps: UTC, ISO 8601, the time each row was logged",
    "# units: the unit column gives the unit of the main values of a row; the notes of the row name the values that have another unit",
    "# columns: p_ columns are parameters and v_ columns are values; an empty cell means the row has no such key; the notes of a row are joined by a vertical bar",
    "timestamp_utc,kind,file,image,dq,unit,source,notes,p_a,p_b,v_x,v_y",
    `${CLOCK},photometry,x.fits,original,off,,s,n1 | n2,1,,2,`,
    `${CLOCK},pixel,y.fits,original,reported,ADU,s,,,q,,3`,
    `${CLOCK},pixel,,original,off,,s,,,,,`,
    `${CLOCK},statistics,x.fits,original,off,,s,,,,,`,
    "",
  ];

  it("measurementLogCsv starts with the provenance of the export when it is given the export time", () => {
    expect(measurementLogCsv(provenanceStore().getSnapshot(), { exportedUtc: UTC }).split("\r\n")).toEqual(EXPECTED_WITH_PROVENANCE);
  });

  it("measurementLogCsv without the export time is the table alone", () => {
    expect(measurementLogCsv(provenanceStore().getSnapshot())).toBe(EXPECTED_WITH_PROVENANCE.slice(8).join("\r\n"));
  });

  it("the provenance of a log without a file or without rows leaves the value empty", () => {
    const { store } = makeStore();
    store.append(draft({ file: null }));
    const lines = measurementLogCsv(store.getSnapshot(), { exportedUtc: "T" }).split("\r\n");
    expect(lines.slice(0, 5)).toEqual([`# software: AstroBurst ${APP_VERSION}`, "# exported_utc: T", "# file:", "# rows: 1", "# kinds: photometry"]);
    const empty = measurementLogCsv([], { exportedUtc: "T" }).split("\r\n");
    expect(empty).toHaveLength(10);
    expect(empty[2]).toBe("# file:");
    expect(empty[3]).toBe("# rows: 0");
    expect(empty[4]).toBe("# kinds:");
    expect(empty[8]).toBe("timestamp_utc,kind,file,image,dq,unit,source,notes");
    expect(empty[9]).toBe("");
  });

  it("statisticsEntry names the unit of the sum of a surface-brightness image (W0-F6, front-photometry/B2)", () => {
    const mjy = statisticsEntry(PROV, statisticsInput({ unit: "MJy/sr" }));
    expect(mjy.unit).toBe("MJy/sr");
    expect(mjy.notes).toEqual(["sum in MJy/sr x pix"]);
    const withNoise = statisticsEntry(PROV, statisticsInput({ unit: "MJy/sr", channels: [{ label: "K", body: { ...channelBody(2), noise_note: "nn" } }] }));
    expect(withNoise.notes).toEqual(["nn", "sum in MJy/sr x pix"]);
    expect(statisticsEntry(PROV, statisticsInput()).notes).toEqual([]);
    expect(statisticsEntry(PROV, statisticsInput({ unit: "DN/s" })).notes).toEqual([]);
    expect(statisticsEntry(PROV, statisticsInput({ unit: null })).notes).toEqual([]);
    const rgb = statisticsEntry(
      PROV,
      statisticsInput({
        unit: "Jy/beam",
        channels: [
          { label: "R", body: channelBody(1) },
          { label: "G", body: channelBody(2) },
          { label: "B", body: channelBody(3) },
        ],
      }),
    );
    expect(rgb.notes).toEqual(["r_sum, g_sum, b_sum in Jy/beam x pix"]);
    expect(mjy.values).toEqual(statisticsEntry(PROV, statisticsInput()).values);
  });

  it("radialProfileEntry logs the pixel unit it is given and names the unit of the cumulative sum", () => {
    const data: RadialProfile = {
      x: 10.5,
      y: 20.5,
      max_radius: 30,
      background: { median: 1.5, sigma: 0.2, count: 400 },
      bins: [
        { r: 0, count: 4, mean: 10, median: 10, std: 1, cumulative_sum: 40 },
        { r: 1, count: 12, mean: 5, median: 5, std: 1, cumulative_sum: 100 },
      ],
      masked: true,
      dq_excluded: 12,
      region_excluded: 0,
      elapsed_ms: 2,
    };
    const req = { x: 10, y: 20, maxRadius: 30, background: [40, 60] as [number, number], exclude: [] };
    const reg = region("r1");
    const mjy = radialProfileEntry(PROV, data, true, req, reg, "MJy/sr");
    expect(mjy.unit).toBe("MJy/sr");
    expect(mjy.notes).toEqual(["cumulative_sum_last in MJy/sr x pix"]);
    const rate = radialProfileEntry(PROV, data, true, req, reg, " DN/s ");
    expect(rate.unit).toBe("DN/s");
    expect(rate.notes).toEqual([]);
    const bare = radialProfileEntry(PROV, data, true, req, reg);
    for (const e of [bare, radialProfileEntry(PROV, data, true, req, reg, null), radialProfileEntry(PROV, data, true, req, reg, "  ")]) {
      expect(e.unit).toBeNull();
      expect(e.notes).toEqual([]);
    }
    expect(mjy.params).toEqual(bare.params);
    expect(mjy.values).toEqual(bare.values);
  });

  it("lineCutEntry logs the pixel unit it is given", () => {
    const cut: LineCut = {
      x1: 1,
      y1: 2,
      x2: 4,
      y2: 6,
      length: 5,
      n_samples: 6,
      distance: [0, 1, 2, 3, 4, 5],
      xs: [],
      ys: [],
      values: [null, 2, NaN, 9, 4, null],
      masked: false,
      dq_excluded: null,
      region_excluded: 0,
      elapsed_ms: 1,
    };
    const mjy = lineCutEntry(PROV, cut, true, region("l", { shape: LINE }), [], "MJy/sr");
    expect(mjy.unit).toBe("MJy/sr");
    expect(mjy.notes).toEqual([]);
    expect(mjy.values).toEqual({ length_px: 5, n_samples: 6, value_min: 2, value_max: 9 });
    expect(lineCutEntry(PROV, cut, true, region("l", { shape: LINE }), [])).toMatchObject({ unit: null });
  });
});
