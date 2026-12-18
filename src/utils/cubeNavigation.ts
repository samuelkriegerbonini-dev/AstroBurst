import type { PhotometricPlane } from "../shared/types/cube";
import type { ProcessedResult } from "../shared/types/preview";
import type { SpectralAxisInfo } from "../shared/types/spectral";
import { measurementAxisValues } from "./lineMeasure";
import { formatAxisValue } from "./spectralAxis";
import { channelWidthAt, nearestChannel, pixelToAxisValue, type PlotMapping } from "./spectrumRange";

export const FRAME_STEP = 1;
export const FRAME_STEP_LARGE = 10;
export const FRAME_KEY_HINT = "ArrowLeft / ArrowRight step the displayed channel, Shift steps by 10, double-click jumps to a channel";
export const FRAME_LABEL_VACUUM = "vacuum";
const CUBE_VIEW_FRAME = 0;

export type PlaybackSpeed = "fast" | "normal" | "slow";

export const PLAYBACK_SPEEDS: readonly { id: PlaybackSpeed; label: string; ms: number }[] = [
  { id: "fast", label: "Fast", ms: 50 },
  { id: "normal", label: "Normal", ms: 150 },
  { id: "slow", label: "Slow", ms: 400 },
];

export function playbackIntervalMs(speed: PlaybackSpeed): number {
  return PLAYBACK_SPEEDS.find((s) => s.id === speed)?.ms ?? PLAYBACK_SPEEDS[1].ms;
}

export function isPlaybackSpeed(value: string): value is PlaybackSpeed {
  return PLAYBACK_SPEEDS.some((s) => s.id === value);
}

export function clampFrame(idx: number, total: number): number {
  if (!Number.isFinite(total) || total <= 0) return 0;
  if (!Number.isFinite(idx)) return 0;
  return Math.min(Math.floor(total) - 1, Math.max(0, Math.round(idx)));
}

export function stepFrame(current: number, direction: -1 | 1, total: number, large: boolean): number {
  const step = large ? FRAME_STEP_LARGE : FRAME_STEP;
  return clampFrame(clampFrame(current, total) + direction * step, total);
}

export function frameFromKey(key: string, shiftKey: boolean, current: number, total: number): number | null {
  if (total <= 1) return null;
  if (key === "ArrowLeft") return stepFrame(current, -1, total, shiftKey);
  if (key === "ArrowRight") return stepFrame(current, 1, total, shiftKey);
  return null;
}

export function channelFromPlotPixel(px: number, m: PlotMapping, total: number): number | null {
  if (!Number.isFinite(px) || total <= 0) return null;
  const channel = nearestChannel(pixelToAxisValue(px, m), m);
  if (channel === null) return null;
  return clampFrame(channel, total);
}

export function frameAxisValue(idx: number, values: number[] | null | undefined): number | null {
  if (!values || idx < 0 || idx >= values.length) return null;
  const v = values[idx];
  return Number.isFinite(v) ? v : null;
}

export function formatFrameLabel(idx: number, total: number, axisValue: number | null, unit: string, step?: number): string {
  const channel = `ch ${idx} (0–${Math.max(total - 1, 0)})`;
  if (axisValue === null || !Number.isFinite(axisValue) || !unit || unit === "ch") return channel;
  return `${channel} - ${formatAxisValue(axisValue, unit, step)} ${unit}`;
}

const PIVOT_LABEL_DECIMALS = 3;

export function filterFrameLabel(idx: number, total: number, planes: readonly PhotometricPlane[] | null | undefined): string | null {
  const plane = planes?.[idx];
  if (!plane) return null;
  const channel = `ch ${idx} (0–${Math.max(total - 1, 0)})`;
  const pivot = typeof plane.pivot_um === "number" && Number.isFinite(plane.pivot_um) ? ` ${plane.pivot_um.toFixed(PIVOT_LABEL_DECIMALS)} um` : "";
  return `${channel} - ${plane.filter}${pivot}`;
}

export function frameRecordLabel(idx: number, total: number, axis: SpectralAxisInfo | null): string {
  const values = measurementAxisValues(axis);
  const channel = formatFrameLabel(idx, total, null, "");
  const label = formatFrameLabel(idx, total, frameAxisValue(idx, values), axis?.unit ?? "", values ? channelWidthAt(values, idx) : undefined);
  return axis?.kind === "awav" && label !== channel ? `${label} ${FRAME_LABEL_VACUUM}` : label;
}

export function displayedChannel(
  record: Pick<ProcessedResult, "kind" | "inputPath" | "frameIndex"> | null,
  filePath: string | null | undefined,
): number | null {
  if (!filePath) return null;
  if (record === null) return CUBE_VIEW_FRAME;
  if (record.kind !== "cube" || record.inputPath !== filePath) return null;
  const idx = record.frameIndex;
  return typeof idx === "number" && Number.isInteger(idx) && idx >= 0 ? idx : null;
}

export function channelRequestNeeded(target: number, cursor: number, displayed: number | null, displayedPngOnly: boolean): boolean {
  return target !== cursor || displayed !== target || displayedPngOnly;
}

export function formatFrameDelta(hovered: number, displayed: number): string {
  const delta = hovered - displayed;
  if (delta === 0) return "displayed";
  return `${delta > 0 ? "+" : ""}${delta} from displayed`;
}

export function nextPlaybackFrame(current: number, total: number, loop: boolean): number | null {
  if (!Number.isFinite(total) || total <= 1) return null;
  const next = clampFrame(current, total) + 1;
  if (next < total) return next;
  return loop ? 0 : null;
}

export function frameStepTarget(current: number, total: number, direction: -1 | 1, loop: boolean): number | null {
  if (direction === 1) return nextPlaybackFrame(current, total, loop);
  if (!Number.isFinite(total) || total <= 1) return null;
  const previous = clampFrame(current, total) - 1;
  if (previous >= 0) return previous;
  return loop ? Math.floor(total) - 1 : null;
}

export function playbackStartFrame(current: number, total: number): number | null {
  return nextPlaybackFrame(current, total, true);
}

export interface FrameLoadRequest {
  idx: number;
  withFits: boolean;
}

export function mergeFrameRequest(pending: FrameLoadRequest | null, next: FrameLoadRequest): FrameLoadRequest {
  if (pending && pending.idx === next.idx) return { idx: next.idx, withFits: pending.withFits || next.withFits };
  return next;
}

export function drainFrameRequest(pending: FrameLoadRequest | null, currentFrame: number): FrameLoadRequest | null {
  return pending !== null && pending.idx === currentFrame ? pending : null;
}

export function frameLoadPlan(committed: boolean, fitsCached: boolean): { withFits: boolean; deferFits: boolean } {
  return { withFits: committed && fitsCached, deferFits: committed && !fitsCached };
}

export interface FramePublishGate {
  commit(): void;
  reserve(): number;
  isLatest(ticket: number): boolean;
  supersede(): void;
  isCurrent(): boolean;
}

export function createFramePublishGate(): FramePublishGate {
  let epoch = 0;
  let committed = 0;
  return {
    commit: () => {
      committed = ++epoch;
    },
    reserve: () => ++epoch,
    isLatest: (ticket) => ticket === epoch,
    supersede: () => {
      epoch++;
    },
    isCurrent: () => committed === epoch,
  };
}

export interface CubeFrameFailure {
  readonly idx: number;
  readonly message: string;
}

export interface CubeFrameRequester {
  readonly filePath: string;
  readonly totalFrames: number;
  readonly playing: boolean;
  readonly failure: CubeFrameFailure | null;
  readonly labelFor: (idx: number) => string;
  readonly stepOrigin: (displayed: number) => number;
  readonly request: (idx: number) => void;
}

let frameRequesters: readonly CubeFrameRequester[] = [];
const frameRequesterListeners = new Set<() => void>();

function notifyFrameRequesters(): void {
  frameRequesterListeners.forEach((listener) => listener());
}

export const cubeFrameRequesters = {
  subscribe(listener: () => void): () => void {
    frameRequesterListeners.add(listener);
    return () => {
      frameRequesterListeners.delete(listener);
    };
  },
  get(): readonly CubeFrameRequester[] {
    return frameRequesters;
  },
  register(requester: CubeFrameRequester): () => void {
    frameRequesters = [...frameRequesters, requester];
    notifyFrameRequesters();
    return () => {
      frameRequesters = frameRequesters.filter((entry) => entry !== requester);
      notifyFrameRequesters();
    };
  },
};

export interface ViewerFrameStep {
  frame: number;
  total: number;
  playing: boolean;
  label: string;
  failure: string | null;
  origin: () => number;
  request: (idx: number) => void;
}

function shownCubeFrame(
  record: Pick<ProcessedResult, "kind" | "inputPath" | "frameIndex"> | null,
  filePath: string | null,
): { path: string; frame: number } | null {
  if (record === null) return filePath ? { path: filePath, frame: CUBE_VIEW_FRAME } : null;
  return record.kind === "cube" && typeof record.frameIndex === "number" ? { path: record.inputPath, frame: record.frameIndex } : null;
}

export function viewerFrameStep(
  record: Pick<ProcessedResult, "kind" | "inputPath" | "frameIndex"> | null,
  requesters: readonly CubeFrameRequester[],
  filePath: string | null = null,
): ViewerFrameStep | null {
  const shown = shownCubeFrame(record, filePath);
  if (shown === null) return null;
  const requester = requesters.findLast((entry) => entry.filePath === shown.path);
  if (requester === undefined || requester.totalFrames <= 1) return null;
  const total = requester.totalFrames;
  const displayed = clampFrame(shown.frame, total);
  const stalled = requester.failure !== null && requester.failure.idx !== displayed ? requester.failure : null;
  const frame = stalled === null ? displayed : clampFrame(stalled.idx, total);
  return {
    frame,
    total,
    playing: requester.playing,
    label: requester.labelFor(frame),
    failure: stalled?.message ?? null,
    origin: () => clampFrame(requester.stepOrigin(displayed), total),
    request: requester.request,
  };
}

function pathHash(path: string): string {
  let hash = 5381;
  for (let i = 0; i < path.length; i++) hash = ((hash << 5) + hash + path.charCodeAt(i)) | 0;
  return (hash >>> 0).toString(36);
}

export function cubeFrameOutputPaths(filePath: string, idx: number): { png: string; fits: string } {
  const stem = `./output/cube_frame_${pathHash(filePath)}_${idx}`;
  return { png: `${stem}.png`, fits: `${stem}.fits` };
}
