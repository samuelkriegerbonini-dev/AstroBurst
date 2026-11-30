import { typedInvoke } from "../infrastructure/tauri";
import type { RegionShape } from "../shared/types/regions";
import type {
  StatisticsResult,
  CompositeStatisticsResult,
  NoiseBatchResult,
  ZeroRule,
} from "../shared/types/statistics";

export interface StatisticsOptions {
  excludeDq?: boolean;
  region?: RegionShape | null;
  noise?: boolean;
  zeroRule?: ZeroRule;
}

export function computeStatistics(path: string, opts: StatisticsOptions = {}): Promise<StatisticsResult> {
  return typedInvoke<StatisticsResult>("compute_statistics_cmd", {
    path,
    excludeDq: opts.excludeDq ?? false,
    region: opts.region ?? null,
    noise: opts.noise ?? false,
    ...(opts.zeroRule ? { zeroRule: opts.zeroRule } : {}),
  });
}

export function computeStatisticsComposite(
  noise = false,
  rgbPath: string | null = null,
  zeroRule?: ZeroRule,
): Promise<CompositeStatisticsResult> {
  return typedInvoke<CompositeStatisticsResult>("compute_statistics_composite_cmd", {
    noise,
    path: rgbPath,
    ...(zeroRule ? { zeroRule } : {}),
  });
}

export function evaluateNoiseBatch(paths: string[]): Promise<NoiseBatchResult> {
  return typedInvoke<NoiseBatchResult>("evaluate_noise_batch_cmd", { paths });
}
