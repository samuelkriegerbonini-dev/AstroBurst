import type { ChannelStatistics, DataRange, StatisticsUnit, ZeroOutcome, ZeroRule } from "../shared/types/statistics";
import { SIGMA_MAD_LABEL, SIGMA_MAD_TITLE } from "./analysisLabels";
import { csvCell } from "./catalogCsv";

export const UINT16_MAX = 65535;
export const MAD_TO_SIGMA = 1.4826;
export const EMPTY_SELECTION_REASON =
  "No usable pixel in the selection: every pixel is non-finite, excluded by DQ or left out as zero padding, so no statistic is given.";

const MOMENT_KEYS = ["mean", "median", "avg_dev", "mad", "bwmv_sqrt", "min", "max", "sum", "variance", "std_dev"] as const;

export type StatisticKind = "count" | "fraction" | "location" | "scale" | "variance" | "sum";
export type StatisticKey = Exclude<keyof ChannelStatistics, "zero_rule"> | "sigma_mad";

export interface StatisticRow {
  key: StatisticKey;
  label: string;
  kind: StatisticKind;
  title?: string;
}

export const STATISTIC_ROWS: readonly StatisticRow[] = [
  { key: "count", label: "count", kind: "count" },
  { key: "fraction", label: "count (%)", kind: "fraction" },
  { key: "mean", label: "mean", kind: "location" },
  { key: "median", label: "median", kind: "location" },
  { key: "avg_dev", label: "avgDev", kind: "scale" },
  { key: "mad", label: "MAD", kind: "scale" },
  { key: "sigma_mad", label: SIGMA_MAD_LABEL, kind: "scale", title: SIGMA_MAD_TITLE },
  { key: "bwmv_sqrt", label: "sqrt(BWMV)", kind: "scale" },
  { key: "std_dev", label: "stdDev", kind: "scale" },
  { key: "variance", label: "variance", kind: "variance" },
  { key: "min", label: "minimum", kind: "location" },
  { key: "max", label: "maximum", kind: "location" },
  { key: "sum", label: "sum", kind: "sum" },
  { key: "nan_count", label: "NaN", kind: "count" },
  { key: "padding", label: "padding (0)", kind: "count", title: "Exact zeros left out as padding by the zero rule" },
  { key: "excluded", label: "excluded", kind: "count" },
];

export function statisticValue(stats: ChannelStatistics, key: StatisticKey): number {
  return key === "sigma_mad" ? MAD_TO_SIGMA * stats.mad : stats[key];
}

export interface UnitTransform {
  scale: number;
  offset: number;
}

export const UNIT_LABELS: Record<StatisticsUnit, string> = {
  raw: "raw",
  normalized: "[0, 1]",
  "16bit": "16-bit",
};

function finiteRange(range: DataRange): { min: number; max: number } | null {
  const { min, max } = range;
  if (min == null || max == null || !Number.isFinite(min) || !Number.isFinite(max)) return null;
  return { min, max };
}

export function fitsSixteenBit(range: DataRange): boolean {
  const r = finiteRange(range);
  return r !== null && r.min >= 0 && r.max <= 1;
}

export function unitTransform(unit: StatisticsUnit, range: DataRange): UnitTransform | null {
  if (unit === "raw") return { scale: 1, offset: 0 };
  if (unit === "16bit") return fitsSixteenBit(range) ? { scale: UINT16_MAX, offset: 0 } : null;
  const r = finiteRange(range);
  if (!r || !(r.max > r.min)) return null;
  const span = r.max - r.min;
  return { scale: 1 / span, offset: -r.min / span };
}

interface Converters {
  location: (v: number) => number;
  scale: (v: number) => number;
}

function converters(unit: StatisticsUnit, range: DataRange): Converters | null {
  if (unit === "raw") return { location: (v) => v, scale: (v) => v };
  if (unit === "16bit") {
    if (!fitsSixteenBit(range)) return null;
    return { location: (v) => v * UINT16_MAX, scale: (v) => v * UINT16_MAX };
  }
  const r = finiteRange(range);
  if (!r || !(r.max > r.min)) return null;
  const span = r.max - r.min;
  return { location: (v) => (v - r.min) / span, scale: (v) => v / span };
}

export function convertScaleValue(value: number, unit: StatisticsUnit, range: DataRange): number {
  const c = converters(unit, range);
  return c ? c.scale(value) : value;
}

export function isEmptySelection(stats: ChannelStatistics): boolean {
  return stats.count === 0;
}

export const ZERO_RULES: readonly ZeroRule[] = ["auto", "data", "padding"];

export const ZERO_RULE_LABELS: Record<ZeroRule, string> = {
  auto: "auto",
  data: "data",
  padding: "padding",
};

export const ZERO_RULE_TITLE =
  "How exact zeros are treated. auto: data in an image whose finite pixels are all integers (counts), padding in any other image (the 0.0 border of a drizzled mosaic), decided once for the whole image. data: every zero is measured. padding: every zero is left out. NaN and infinite pixels are never data.";

function zeroRuleOrigin(outcome: ZeroOutcome): string {
  return outcome.requested === "auto" ? "auto" : "forced";
}

export function zeroRuleChoice(outcome: ZeroOutcome): string {
  return `${outcome.applied} (${zeroRuleOrigin(outcome)})`;
}

export function zeroRuleText(outcome: ZeroOutcome): string {
  const leftOut = outcome.zeros_left_out > 0 ? `, ${outcome.zeros_left_out} left out` : "";
  return `${zeroRuleChoice(outcome)}${leftOut}`;
}

function ruledChannels(channels: readonly ChannelColumn[]): { label: string; outcome: ZeroOutcome }[] {
  return channels.flatMap((c) => (c.stats.zero_rule ? [{ label: c.label, outcome: c.stats.zero_rule }] : []));
}

export function zeroRuleSummary(channels: readonly ChannelColumn[]): string | null {
  const ruled = ruledChannels(channels);
  if (ruled.length === 0) {
    const zeros = channels.reduce((sum, c) => sum + c.stats.padding, 0);
    return zeros > 0 ? `zeros left out: ${zeros}` : null;
  }
  if (channels.length === 1) return `zeros: ${zeroRuleText(ruled[0].outcome)}`;
  return `zeros: ${ruled.map((c) => `${c.label} ${zeroRuleText(c.outcome)}`).join("; ")}`;
}

export function zeroRuleApplied(channels: readonly ChannelColumn[]): string | null {
  const ruled = ruledChannels(channels);
  if (ruled.length === 0) return null;
  if (channels.length === 1) return ruled[0].outcome.applied;
  return ruled.map((c) => `${c.label} ${c.outcome.applied}`).join(", ");
}

export function zeroRuleSamplesText(outcome: ZeroOutcome): string {
  return `Zero rule: ${zeroRuleChoice(outcome)}, ${outcome.zeros_left_out} exact-zero samples left out, ${outcome.nonfinite_left_out} non-finite samples left out`;
}

export function collapseZeroRuleLine(result: { zero_policy: string; zero_rule?: ZeroOutcome }): string {
  if (result.zero_rule) return zeroRuleSamplesText(result.zero_rule);
  return `Zero handling: ${result.zero_policy === "include_physical_zeros" ? "measured zeros included" : "exact zero padding excluded"}`;
}

export function emptySelectionReason(stats: ChannelStatistics): string {
  const rule = stats.zero_rule;
  if (!rule) return EMPTY_SELECTION_REASON;
  return `No usable pixel in the selection: ${stats.nan_count} non-finite, ${stats.excluded} excluded by DQ, ${stats.padding} exact zeros left out as padding (zero rule ${rule.applied}, ${zeroRuleOrigin(rule)}), so no statistic is given.`;
}

export function emptySelectionText(channels: readonly ChannelColumn[]): string | null {
  const empty = channels.filter((c) => isEmptySelection(c.stats));
  if (empty.length === 0) return null;
  if (channels.length === 1) return emptySelectionReason(empty[0].stats);
  return empty.map((c) => `${c.label}: ${emptySelectionReason(c.stats)}`).join(" ");
}

export function withoutEmptyMoments(stats: ChannelStatistics): ChannelStatistics {
  if (!isEmptySelection(stats)) return stats;
  const blank = { ...stats };
  for (const key of MOMENT_KEYS) blank[key] = Number.NaN;
  return blank;
}

export function convertStatistics(
  raw: ChannelStatistics,
  unit: StatisticsUnit,
  range: DataRange,
): ChannelStatistics {
  const stats = withoutEmptyMoments(raw);
  const c = converters(unit, range);
  if (!c) return stats;
  const sumOffset = c.location(0);
  const unitScale = c.scale(1);
  return {
    ...stats,
    mean: c.location(stats.mean),
    median: c.location(stats.median),
    min: c.location(stats.min),
    max: c.location(stats.max),
    avg_dev: c.scale(stats.avg_dev),
    mad: c.scale(stats.mad),
    bwmv_sqrt: c.scale(stats.bwmv_sqrt),
    std_dev: c.scale(stats.std_dev),
    variance: stats.variance * unitScale * unitScale,
    sum: c.scale(stats.sum) + stats.count * sumOffset,
  };
}

function trimZeros(s: string): string {
  if (!s.includes(".") || s.includes("e")) return s;
  return s.replace(/\.?0+$/, "");
}

export function formatStatistic(value: number, kind: StatisticKind, unit: StatisticsUnit): string {
  if (!Number.isFinite(value)) return "--";
  if (kind === "count") return String(Math.round(value));
  if (kind === "fraction") return `${(value * 100).toFixed(2)}%`;
  if (unit === "16bit") return value.toFixed(1);
  if (value === 0) return "0";
  const magnitude = Math.abs(value);
  if (magnitude < 1e-4 || magnitude >= 1e9) return value.toExponential(3);
  return trimZeros(value.toPrecision(6));
}

export interface ChannelColumn {
  label: string;
  stats: ChannelStatistics;
}

export function statisticsToCsv(
  channels: ChannelColumn[],
  unit: StatisticsUnit,
  range: DataRange = { min: null, max: null },
): string {
  const converted = channels.map((c) => convertStatistics(c.stats, unit, range));
  const header = ["statistic", ...channels.map((c) => c.label)].join(",");
  const rows = STATISTIC_ROWS.map((row) => [row.key, ...converted.map((s) => csvCell(statisticValue(s, row.key)))].join(","));
  return [header, ...rows].join("\n");
}
