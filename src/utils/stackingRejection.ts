import type { CombineMethod, NormalizationMethod, PipelineRequest, RejectionMethod } from "../shared/types/stacking";

export interface SelectOption<T extends string> {
  value: T;
  label: string;
}

export interface StackSettings {
  sigmaLow: number;
  sigmaHigh: number;
  maxIterations: number;
  align: boolean;
  alignMethod?: string;
  rejection: RejectionMethod;
  combine: CombineMethod;
  normalization: NormalizationMethod;
  winsorCutoff: number;
  percentileLow: number;
  percentileHigh: number;
  minmaxLow: number;
  minmaxHigh: number;
  rejectionMaps: boolean;
}

export const DEFAULT_STACK_SETTINGS: StackSettings = {
  sigmaLow: 4.0,
  sigmaHigh: 3.0,
  maxIterations: 5,
  align: true,
  alignMethod: "phase_correlation",
  rejection: "sigma_clip",
  combine: "mean",
  normalization: "additive_scaling",
  winsorCutoff: 5.0,
  percentileLow: 0.2,
  percentileHigh: 0.1,
  minmaxLow: 1,
  minmaxHigh: 1,
  rejectionMaps: false,
};

export const REJECTION_OPTIONS: SelectOption<RejectionMethod>[] = [
  { value: "none", label: "No rejection" },
  { value: "sigma_clip", label: "Sigma clipping" },
  { value: "winsorized_sigma_clip", label: "Winsorized sigma clipping" },
  { value: "linear_fit_clip", label: "Linear fit clipping" },
  { value: "percentile_clip", label: "Percentile clipping" },
  { value: "min_max", label: "Min/max" },
];

export const COMBINE_OPTIONS: SelectOption<CombineMethod>[] = [
  { value: "mean", label: "Mean (average)" },
  { value: "median", label: "Median" },
  { value: "min", label: "Minimum" },
  { value: "max", label: "Maximum" },
];

export const NORMALIZATION_OPTIONS: SelectOption<NormalizationMethod>[] = [
  { value: "none", label: "None" },
  { value: "additive", label: "Additive" },
  { value: "multiplicative", label: "Multiplicative" },
  { value: "additive_scaling", label: "Additive with scaling" },
  { value: "multiplicative_scaling", label: "Multiplicative with scaling" },
];

export const PERCENTILE_MIN_FRAMES = 3;
export const SIGMA_RECOMMENDED_FRAMES = 5;
export const LINEAR_FIT_MIN_FRAMES = 5;
export const LINEAR_FIT_RECOMMENDED_FRAMES = 8;

export type HintSeverity = "ok" | "warn";

export interface FrameCountHint {
  severity: HintSeverity;
  text: string;
}

export function rejectionUsesSigma(method: RejectionMethod): boolean {
  return method === "sigma_clip" || method === "winsorized_sigma_clip" || method === "linear_fit_clip";
}

export type RejectionSettings = Pick<
  StackSettings,
  "rejection" | "sigmaLow" | "sigmaHigh" | "maxIterations" | "winsorCutoff" | "percentileLow" | "percentileHigh" | "minmaxLow" | "minmaxHigh"
>;

export type RejectionParameter = Exclude<keyof RejectionSettings, "rejection">;

export interface RejectionLimit {
  min: number;
  max: number;
  step: number;
  integer: boolean;
}

export const REJECTION_LIMITS: Record<RejectionParameter, RejectionLimit> = {
  sigmaLow: { min: 1, max: 6, step: 0.1, integer: false },
  sigmaHigh: { min: 1, max: 6, step: 0.1, integer: false },
  maxIterations: { min: 1, max: 20, step: 1, integer: true },
  winsorCutoff: { min: 1, max: 10, step: 0.1, integer: false },
  percentileLow: { min: 0, max: 1, step: 0.01, integer: false },
  percentileHigh: { min: 0, max: 1, step: 0.01, integer: false },
  minmaxLow: { min: 0, max: 10, step: 1, integer: true },
  minmaxHigh: { min: 0, max: 10, step: 1, integer: true },
};

export interface FixedRejection {
  note: string;
  values: Partial<Record<RejectionParameter, number>>;
}

export function boundRejectionValue(parameter: RejectionParameter, value: number): number {
  const { min, max, integer } = REJECTION_LIMITS[parameter];
  const bounded = Math.min(max, Math.max(min, value));
  return integer ? Math.round(bounded) : bounded;
}

export function boundRejectionSettings(settings: RejectionSettings): RejectionSettings {
  return {
    rejection: settings.rejection,
    sigmaLow: boundRejectionValue("sigmaLow", settings.sigmaLow),
    sigmaHigh: boundRejectionValue("sigmaHigh", settings.sigmaHigh),
    maxIterations: boundRejectionValue("maxIterations", settings.maxIterations),
    winsorCutoff: boundRejectionValue("winsorCutoff", settings.winsorCutoff),
    percentileLow: boundRejectionValue("percentileLow", settings.percentileLow),
    percentileHigh: boundRejectionValue("percentileHigh", settings.percentileHigh),
    minmaxLow: boundRejectionValue("minmaxLow", settings.minmaxLow),
    minmaxHigh: boundRejectionValue("minmaxHigh", settings.minmaxHigh),
  };
}

export type PipelineRejectionFields = Required<
  Pick<PipelineRequest, "rejection" | "sigma_low" | "sigma_high" | "max_iterations" | "winsor_cutoff" | "percentile_low" | "percentile_high" | "minmax_low" | "minmax_high">
>;

export function pipelineRejectionFields(settings: RejectionSettings): PipelineRejectionFields {
  const bounded = boundRejectionSettings(settings);
  return {
    rejection: bounded.rejection,
    sigma_low: bounded.sigmaLow,
    sigma_high: bounded.sigmaHigh,
    max_iterations: bounded.maxIterations,
    winsor_cutoff: bounded.winsorCutoff,
    percentile_low: bounded.percentileLow,
    percentile_high: bounded.percentileHigh,
    minmax_low: bounded.minmaxLow,
    minmax_high: bounded.minmaxHigh,
  };
}

export const SIGMA_SMALL_SAMPLE_MIN_FRAMES = 3;
export const SIGMA_SMALL_SAMPLE_MAX_FRAMES = 5;

function sigmaClipHint(frameCount: number): FrameCountHint {
  if (frameCount < SIGMA_SMALL_SAMPLE_MIN_FRAMES) {
    return { severity: "warn", text: `Sigma clipping cannot reject anything with ${frameCount} frame${frameCount === 1 ? "" : "s"}.` };
  }
  if (frameCount <= SIGMA_SMALL_SAMPLE_MAX_FRAMES) {
    return {
      severity: "warn",
      text: `With ${frameCount} frames sigma clipping uses a small-sample test that keeps the nominal false rejection rate: only strong outliers are rejected (3 frames: most cosmic rays stay; 4 frames: from about 30 sigma; 5 frames: from about 10 to 30 sigma). Add frames, or use percentile clipping when the frames have a sky pedestal.`,
    };
  }
  return { severity: "ok", text: `Robust sigma estimated per pixel from ${frameCount} frames.` };
}

export function rejectionFrameHint(
  method: RejectionMethod,
  frameCount: number,
  minmaxLow = 1,
  minmaxHigh = 1,
): FrameCountHint {
  switch (method) {
    case "none":
      return { severity: "ok", text: "No pixel rejection: every frame contributes to each output pixel." };
    case "sigma_clip":
      return sigmaClipHint(frameCount);
    case "winsorized_sigma_clip":
      return frameCount < SIGMA_RECOMMENDED_FRAMES
        ? { severity: "warn", text: `Sigma clipping works best with at least ${SIGMA_RECOMMENDED_FRAMES} frames (have ${frameCount}).` }
        : { severity: "ok", text: `Robust sigma estimated per pixel from ${frameCount} frames.` };
    case "linear_fit_clip":
      if (frameCount < LINEAR_FIT_MIN_FRAMES) {
        return { severity: "warn", text: `Linear fit needs at least ${LINEAR_FIT_MIN_FRAMES} frames (have ${frameCount}); sigma clipping is used instead. ${sigmaClipHint(frameCount).text}` };
      }
      return frameCount < LINEAR_FIT_RECOMMENDED_FRAMES
        ? { severity: "warn", text: `Linear fit works best with at least ${LINEAR_FIT_RECOMMENDED_FRAMES} frames (have ${frameCount}).` }
        : { severity: "ok", text: `Fits a line through the sorted stack of ${frameCount} frames and rejects residual outliers.` };
    case "percentile_clip":
      return frameCount < PERCENTILE_MIN_FRAMES
        ? { severity: "warn", text: `Percentile clipping needs at least ${PERCENTILE_MIN_FRAMES} frames (have ${frameCount}); nothing is rejected below that.` }
        : { severity: "ok", text: "Single pass around the per-pixel median; good for small stacks." };
    case "min_max": {
      const needed = minmaxLow + minmaxHigh + 1;
      return frameCount < needed
        ? { severity: "warn", text: `Min/max needs more than ${minmaxLow + minmaxHigh} frames to drop ${minmaxLow} low and ${minmaxHigh} high (have ${frameCount}).` }
        : { severity: "ok", text: `Drops the ${minmaxLow} lowest and ${minmaxHigh} highest values at every pixel.` };
    }
  }
}

const STACK_STAGE_LABELS: Record<string, string> = {
  low_memory: "Low memory: this run may page to disk",
  load_frame: "Loading frames",
  align: "Aligning frames",
  combine: "Combining frames",
  calibrate: "Calibrating",
  drizzle: "Drizzling frames",
  render: "Rendering",
  save: "Saving",
  complete: "Finishing",
};

export function stackProgressText(stage: string, current: number, total: number): string {
  if (!stage) return "Stacking frames...";
  const label = STACK_STAGE_LABELS[stage] ?? stage;
  if (total > 0 && current > 0) return `${label} (${current}/${total})`;
  return label;
}

export function selectableStackPaths(
  filePaths: string[],
  injectedPaths: string[],
  rejectedPaths: string[],
): string[] {
  const rejected = new Set(rejectedPaths);
  const seen = new Set<string>();
  const selectable: string[] = [];
  for (const path of [...filePaths, ...injectedPaths]) {
    if (rejected.has(path) || seen.has(path)) continue;
    seen.add(path);
    selectable.push(path);
  }
  return selectable;
}

export function appendMissingPaths(current: string[], incoming: string[]): string[] {
  const present = new Set(current);
  const merged = [...current];
  for (const path of incoming) {
    if (present.has(path)) continue;
    present.add(path);
    merged.push(path);
  }
  return merged;
}

export function subframeWeightsFor(
  paths: string[],
  weightsByPath: Record<string, number> | undefined,
): number[] | undefined {
  if (!weightsByPath) return undefined;
  if (!paths.some((p) => weightsByPath[p] !== undefined)) return undefined;
  return paths.map((p) => weightsByPath[p] ?? 1.0);
}
