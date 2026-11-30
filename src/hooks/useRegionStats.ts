import { useEffect, useRef, useState } from "react";
import type { Region, RegionShape, RegionStatsEntry, RegionStatsResult } from "../shared/types/regions";
import type { ZeroOutcome, ZeroRule } from "../shared/types/statistics";
import type { PhotCal } from "../services/analysis";
import { regionStats, type RegionStatsRequest } from "../services/regions";
import type { RegionStatsMeasured } from "../utils/measurementLog";
import { excludeShapes, isExcludeRegion } from "../utils/regionExclude";
import { regionStatsRunKey } from "../utils/analysisTarget";
import { decimalFieldState } from "../utils/decimalText";

export const STATS_DEBOUNCE_MS = 250;
export const MAX_REGIONS_PER_STATS_CALL = 512;
export const MAX_CLIP_ITERS = 100;
export const DEFAULT_CLIP_SIGMA = 3;
export const DEFAULT_CLIP_ITERS = 5;

const EMPTY_STATS: Map<string, RegionStatsEntry> = new Map();

export function chunkStatsRequests(requests: RegionStatsRequest[]): RegionStatsRequest[][] {
  if (requests.length <= MAX_REGIONS_PER_STATS_CALL) return requests.length === 0 ? [] : [requests];
  const chunks: RegionStatsRequest[][] = [];
  for (let start = 0; start < requests.length; start += MAX_REGIONS_PER_STATS_CALL) {
    chunks.push(requests.slice(start, start + MAX_REGIONS_PER_STATS_CALL));
  }
  return chunks;
}

export interface RegionStatsClip {
  sigma: number | null;
  maxiters: number | null;
}

export function parseClipIters(text: string): number | null {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  const v = Number(trimmed);
  return Number.isInteger(v) && v >= 1 && v <= MAX_CLIP_ITERS ? v : null;
}

export function parseClipSigma(text: string): number | null {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  const v = Number(trimmed);
  const asF32 = Math.fround(v);
  return Number.isFinite(asF32) && asF32 > 0 ? v : null;
}

const SIGMA_RANGE_ERROR = "Use a number above 0 and below 3.4e38";
const ITERS_RANGE_ERROR = `Use a whole number from 1 to ${MAX_CLIP_ITERS}`;

export function clipFieldError(kind: "sigma" | "iters", text: string): string | null {
  if (text.trim() === "") return null;
  if (kind === "sigma") {
    if (parseClipSigma(text) !== null) return null;
    return decimalFieldState(text, { optional: true }).error ?? SIGMA_RANGE_ERROR;
  }
  if (parseClipIters(text) !== null) return null;
  return decimalFieldState(text, { optional: true, integer: true, min: 1, max: MAX_CLIP_ITERS }).error ?? ITERS_RANGE_ERROR;
}

export interface RegionStatsUnits {
  bunit: string | null;
  summedUnit: string | null;
}

const NO_UNITS: RegionStatsUnits = { bunit: null, summedUnit: null };
const NO_NOTES: string[] = [];

export function notesOfChunks(responses: readonly RegionStatsResult[]): string[] {
  return [...new Set(responses.flatMap((r) => r.notes ?? []))];
}

function firstNamed(values: readonly (string | null | undefined)[]): string | null {
  return values.find((v): v is string => typeof v === "string" && v !== "") ?? null;
}

export function unitsOfChunks(responses: readonly RegionStatsResult[]): RegionStatsUnits {
  return {
    bunit: firstNamed(responses.map((r) => r.bunit)),
    summedUnit: firstNamed(responses.map((r) => r.summed_unit)),
  };
}

export interface RegionCalibrationState {
  photcal: PhotCal | null;
  calibrationWarnings: string[];
  pixelAreaArcsec2: number | null;
}

export interface RegionStatsState extends RegionCalibrationState {
  stats: Map<string, RegionStatsEntry>;
  loading: boolean;
  error: string | null;
  measured: RegionStatsMeasured | null;
  notes: string[];
  units: RegionStatsUnits;
}

const NO_CALIBRATION: RegionCalibrationState = { photcal: null, calibrationWarnings: [], pixelAreaArcsec2: null };

export function calibrationOf(res: RegionStatsResult): RegionCalibrationState {
  return {
    photcal: res.photcal ?? null,
    calibrationWarnings: res.calibration_warnings ?? [],
    pixelAreaArcsec2: res.pixel_area_arcsec2 ?? null,
  };
}

export interface ChunksMeasured {
  masked: boolean;
  dqExcluded: number | null;
  regionExcluded: number;
  elapsedMs: number;
}

export function measuredOfChunks(responses: readonly RegionStatsResult[]): ChunksMeasured {
  return {
    masked: responses.some((r) => r.masked),
    dqExcluded: responses.find((r) => typeof r.dq_excluded === "number")?.dq_excluded ?? null,
    regionExcluded: responses.find((r) => r.region_excluded > 0)?.region_excluded ?? 0,
    elapsedMs: responses.reduce((sum, r) => sum + r.elapsed_ms, 0),
  };
}

export function zeroOutcomeOfChunks(responses: readonly RegionStatsResult[]): ZeroOutcome | null {
  return responses.flatMap((r) => r.regions).find((entry) => entry.stats?.zero_rule)?.stats?.zero_rule ?? null;
}

export function measuredOf(
  regions: Region[],
  excludeDq: boolean,
  clip: RegionStatsClip,
  responses: readonly RegionStatsResult[],
  zeroRule: ZeroRule = "auto",
): RegionStatsMeasured {
  const units = unitsOfChunks(responses);
  return {
    regions,
    excludeDq,
    sigma: clip.sigma,
    maxiters: clip.maxiters,
    ...measuredOfChunks(responses),
    notes: notesOfChunks(responses),
    bunit: units.bunit,
    summedUnit: units.summedUnit,
    zeroRule,
    zeroOutcome: zeroOutcomeOfChunks(responses),
  };
}

export function buildStatsRequests(regions: Region[]): RegionStatsRequest[] {
  const byId = new Map(regions.map((r) => [r.id, r]));
  return regions.map((r) => ({
    id: r.id,
    shape: r.shape,
    background: r.backgroundId ? (byId.get(r.backgroundId)?.shape ?? null) : null,
  }));
}

export interface StatsCall {
  requests: RegionStatsRequest[];
  exclude: RegionShape[];
}

export function statsCalls(regions: Region[]): StatsCall[] {
  const exclude = excludeShapes(regions);
  const excludeIds = new Set(regions.filter(isExcludeRegion).map((r) => r.id));
  const requests = buildStatsRequests(regions);
  const masked = requests.filter((r) => !excludeIds.has(r.id));
  const own = requests.filter((r) => excludeIds.has(r.id));
  return [
    ...chunkStatsRequests(masked).map((chunk) => ({ requests: chunk, exclude })),
    ...chunkStatsRequests(own).map((chunk) => ({ requests: chunk, exclude: [] })),
  ];
}

export function useRegionStats(
  filePath: string | null,
  regions: Region[],
  excludeDq: boolean,
  clip?: RegionStatsClip,
  measureKey?: string | null,
  zeroRule: ZeroRule = "auto",
): RegionStatsState {
  const [stats, setStats] = useState<Map<string, RegionStatsEntry>>(EMPTY_STATS);
  const [calibration, setCalibration] = useState<RegionCalibrationState>(NO_CALIBRATION);
  const [measured, setMeasured] = useState<RegionStatsMeasured | null>(null);
  const [notes, setNotes] = useState<string[]>(NO_NOTES);
  const [units, setUnits] = useState<RegionStatsUnits>(NO_UNITS);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const seqRef = useRef(0);
  const sigma = clip?.sigma ?? null;
  const maxiters = clip?.maxiters ?? null;
  const runKey = regionStatsRunKey(filePath, measureKey ?? null);

  useEffect(() => {
    setStats(EMPTY_STATS);
    setCalibration(NO_CALIBRATION);
    setMeasured(null);
    setNotes(NO_NOTES);
    setUnits(NO_UNITS);
  }, [filePath, runKey]);

  useEffect(() => {
    if (!filePath || regions.length === 0) {
      seqRef.current += 1;
      setStats(EMPTY_STATS);
      setCalibration(NO_CALIBRATION);
      setMeasured(null);
      setNotes(NO_NOTES);
      setUnits(NO_UNITS);
      setLoading(false);
      setError(null);
      return;
    }
    const seq = ++seqRef.current;
    const timer = setTimeout(async () => {
      setLoading(true);
      try {
        const merged = new Map<string, RegionStatsEntry>();
        let last: RegionCalibrationState = NO_CALIBRATION;
        const responses: RegionStatsResult[] = [];
        for (const call of statsCalls(regions)) {
          const res = await regionStats(filePath, call.requests, {
            excludeDq,
            sigma: sigma ?? undefined,
            maxiters: maxiters ?? undefined,
            exclude: call.exclude,
            zeroRule,
          });
          if (seqRef.current !== seq) return;
          responses.push(res);
          for (const entry of res.regions) merged.set(entry.id, entry);
          last = calibrationOf(res);
        }
        setStats(merged);
        setCalibration(last);
        setMeasured(measuredOf(regions, excludeDq, { sigma, maxiters }, responses, zeroRule));
        setNotes(notesOfChunks(responses));
        setUnits(unitsOfChunks(responses));
        setError(null);
      } catch (e) {
        if (seqRef.current !== seq) return;
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        if (seqRef.current === seq) setLoading(false);
      }
    }, STATS_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [filePath, runKey, regions, excludeDq, sigma, maxiters, zeroRule]);

  return { stats, loading, error, measured, notes, units, ...calibration };
}
