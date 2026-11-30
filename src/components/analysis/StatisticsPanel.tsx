import { useState, useEffect, useRef, useCallback, useMemo, memo } from "react";
import { useTimedFlag } from "../../hooks/useTimedNotice";
import { Grid3X3, Copy, Check, Plus, Loader2 } from "lucide-react";
import { computeStatistics, computeStatisticsComposite } from "../../services/statistics";
import type {
  ChannelStatistics,
  ChannelStatisticsBody,
  DataRange,
  StatisticsUnit,
  ZeroRule,
} from "../../shared/types/statistics";
import type { RegionShape } from "../../shared/types";
import { useDqContext, useFileContext } from "../../context/PreviewContext";
import { useMeasurementProvenance } from "../../hooks/useMeasurementLog";
import { measurementLog, statisticsEntry, statisticsLogReady } from "../../utils/measurementLog";
import { useRegionKey } from "../../hooks/useRegionKey";
import { useRegionDoc } from "../../hooks/useRegionStore";
import { statisticsRunKey } from "../../utils/analysisTarget";
import { Toggle, RunButton, ErrorAlert } from "../ui";
import MeasurementBadge from "./MeasurementBadge";
import {
  STATISTIC_ROWS,
  UNIT_LABELS,
  ZERO_RULES,
  ZERO_RULE_LABELS,
  ZERO_RULE_TITLE,
  convertScaleValue,
  convertStatistics,
  emptySelectionText,
  fitsSixteenBit,
  formatStatistic,
  statisticValue,
  statisticsToCsv,
  withoutEmptyMoments,
  zeroRuleApplied,
  zeroRuleSummary,
} from "../../utils/statisticsUnits";
import { DQ_NOT_APPLIED_PREFIX, STATISTICS_DESCRIPTION, dqExclusionGap } from "../../utils/statisticsNotes";
import { statisticsClipboardCsv } from "../../utils/statisticsExport";

interface StatisticsPanelProps {
  filePath: string | null;
  composite: boolean;
  rgbPath: string | null;
  measureKey: string | null;
}

interface ChannelResult {
  label: string;
  body: ChannelStatisticsBody;
}

interface PanelResult {
  channels: ChannelResult[];
  unit: string | null;
  masked: boolean;
  dqExcluded: number | null;
  elapsedMs: number;
  regionKind: RegionShape["shape"] | null;
  composite: boolean;
  noise: boolean;
  excludeDq: boolean;
  region: RegionShape | null;
  zeroRule: ZeroRule;
}

const UNITS: readonly StatisticsUnit[] = ["raw", "normalized", "16bit"];
const COPIED_FEEDBACK_MS = 1500;

function channelRange(body: ChannelStatisticsBody): DataRange {
  return { min: body.data_min, max: body.data_max };
}

function StatisticsPanel({ filePath, composite: isShowingComposite, rgbPath, measureKey }: StatisticsPanelProps) {
  const { excludeDq, flagTable } = useDqContext();
  const { file } = useFileContext();
  const provenance = useMeasurementProvenance(true);
  const regionKey = useRegionKey();
  const doc = useRegionDoc(regionKey);
  const selectedShape = useMemo<RegionShape | null>(
    () => doc.regions.find((r) => r.id === doc.selectedId)?.shape ?? null,
    [doc.regions, doc.selectedId],
  );

  const [unit, setUnit] = useState<StatisticsUnit>("raw");
  const [useRegion, setUseRegion] = useState(false);
  const [noise, setNoise] = useState(false);
  const [zeroRule, setZeroRule] = useState<ZeroRule>("auto");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<PanelResult | null>(null);
  const [copied, flagCopied] = useTimedFlag(COPIED_FEEDBACK_MS);
  const requestSeqRef = useRef(0);

  const run = useCallback(async () => {
    if (!filePath && !isShowingComposite) return;
    const seq = ++requestSeqRef.current;
    setLoading(true);
    setError(null);
    try {
      if (isShowingComposite) {
        const res = await computeStatisticsComposite(noise, rgbPath, zeroRule);
        if (requestSeqRef.current !== seq) return;
        setResult({
          channels: [
            { label: "R", body: res.r },
            { label: "G", body: res.g },
            { label: "B", body: res.b },
          ],
          unit: null,
          masked: false,
          dqExcluded: null,
          elapsedMs: res.elapsed_ms,
          regionKind: null,
          composite: true,
          noise,
          excludeDq,
          region: null,
          zeroRule,
        });
      } else if (filePath) {
        const region = useRegion ? selectedShape : null;
        const res = await computeStatistics(filePath, { excludeDq, region, noise, zeroRule });
        if (requestSeqRef.current !== seq) return;
        setResult({
          channels: [{ label: "K", body: res }],
          unit: res.unit,
          masked: res.masked,
          dqExcluded: res.dq_excluded,
          elapsedMs: res.elapsed_ms,
          regionKind: region?.shape ?? null,
          composite: false,
          noise,
          excludeDq,
          region,
          zeroRule,
        });
      }
    } catch (e: unknown) {
      if (requestSeqRef.current === seq) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (requestSeqRef.current === seq) setLoading(false);
    }
  }, [filePath, isShowingComposite, rgbPath, noise, useRegion, selectedShape, excludeDq, zeroRule]);

  const runRef = useRef(run);
  runRef.current = run;

  useEffect(() => {
    if (!selectedShape) setUseRegion(false);
  }, [selectedShape]);

  const runKey = statisticsRunKey({ filePath, composite: isShowingComposite, rgbPath, measureKey });

  useEffect(() => {
    requestSeqRef.current++;
    setResult(null);
    setError(null);
    setLoading(false);
    if (filePath || isShowingComposite) void runRef.current();
  }, [runKey, filePath, isShowingComposite]);

  const sixteenBitAvailable = useMemo(
    () => result !== null && result.channels.every((c) => fitsSixteenBit(channelRange(c.body))),
    [result],
  );

  useEffect(() => {
    if (unit === "16bit" && result && !sixteenBitAvailable) setUnit("raw");
  }, [unit, result, sixteenBitAvailable]);

  const converted = useMemo<ChannelStatistics[]>(
    () => (result ? result.channels.map((c) => convertStatistics(c.body.statistics, unit, channelRange(c.body))) : []),
    [result, unit],
  );

  const noiseSigmas = useMemo<number[]>(
    () =>
      result
        ? result.channels.map((c) => {
            const sigma = c.body.noise?.sigma;
            return sigma == null ? NaN : convertScaleValue(sigma, unit, channelRange(c.body));
          })
        : [],
    [result, unit],
  );

  const noiseNotes = useMemo<string[]>(
    () =>
      result
        ? result.channels.flatMap((c) => (c.body.noise_note ? [`${c.label}: ${c.body.noise_note}`] : []))
        : [],
    [result],
  );

  const logReady = statisticsLogReady(result, {
    composite: isShowingComposite,
    noise,
    excludeDq,
    region: useRegion && !isShowingComposite ? selectedShape : null,
    zeroRule,
  });
  const stale = result !== null && !logReady;
  const rawColumns = useMemo(
    () => (result ? result.channels.map((c) => ({ label: c.label, stats: c.body.statistics })) : []),
    [result],
  );
  const emptySelection = emptySelectionText(rawColumns);
  const zeroSummary = zeroRuleSummary(rawColumns);
  const dqGap =
    result && result.excludeDq && !result.masked && !result.composite
      ? dqExclusionGap({ planeReason: file?.path === filePath ? file.result?.plane?.dq_unavailable : null, flagTable })
      : null;

  const handleCopy = useCallback(() => {
    if (!result || stale) return;
    const columns = result.channels.map((c, i) => ({ label: c.label, stats: converted[i] }));
    const lines = [statisticsToCsv(columns, "raw")];
    if (result.channels.some((c) => c.body.noise)) {
      lines.push(["noise_sigma", ...noiseSigmas.map((s) => (Number.isFinite(s) ? String(s) : ""))].join(","));
      lines.push(["noise_fraction", ...result.channels.map((c) => String(c.body.noise?.fraction ?? ""))].join(","));
    }
    const csv = statisticsClipboardCsv({
      table: lines.join("\n"),
      file: provenance.file,
      region: result.regionKind ? `${result.regionKind} region` : "full frame",
      bunit: result.unit,
      displayUnit: unit,
      dqExcluded: result.masked ? result.dqExcluded ?? 0 : null,
      dqGap,
      noiseMethod: result.channels.find((c) => c.body.noise)?.body.noise?.method ?? null,
      exportedUtc: new Date().toISOString(),
      emptySelection,
      zeroRuleRequested: result.zeroRule,
      zeroRuleApplied: zeroRuleApplied(rawColumns),
    });
    navigator.clipboard?.writeText(csv);
    flagCopied();
  }, [result, stale, converted, noiseSigmas, unit, flagCopied, provenance.file, dqGap, emptySelection, rawColumns]);

  const handleLog = useCallback(() => {
    if (!logReady || !result) return;
    const channels = result.channels.map((c) => ({ ...c, body: { ...c.body, statistics: withoutEmptyMoments(c.body.statistics) } }));
    measurementLog.append(statisticsEntry(provenance, { ...result, channels }));
  }, [logReady, result, provenance]);

  const hasTarget = Boolean(filePath) || isShowingComposite;

  return (
    <div className="ab-panel overflow-hidden">
      <div className="flex items-center justify-between px-3 py-2 border-b border-zinc-800/50">
        <div className="flex items-center gap-2">
          <Grid3X3 size={12} className="text-sky-400" />
          <span className="text-[11px] font-semibold text-zinc-300 uppercase tracking-wider">Statistics</span>
          <MeasurementBadge measuresComposite />
        </div>
        {loading && <Loader2 size={12} className="animate-spin text-sky-400/70" />}
      </div>

      <div className="px-3 py-2 space-y-2">
        <div className="flex items-center justify-between">
          <span className="text-xs text-zinc-400">Units</span>
          <div role="group" aria-label="Statistics units" className="flex rounded overflow-hidden border border-zinc-800">
            {UNITS.map((u) => {
              const disabled = u === "16bit" && !sixteenBitAvailable;
              const active = unit === u;
              return (
                <button
                  key={u}
                  type="button"
                  disabled={disabled}
                  aria-pressed={active}
                  onClick={() => setUnit(u)}
                  title={disabled ? "16-bit units need data inside [0, 1]" : `Show values as ${UNIT_LABELS[u]}`}
                  className={`px-2 py-0.5 text-[9px] font-mono transition-colors ${
                    active ? "bg-sky-600/30 text-sky-200" : "text-zinc-400 hover:text-zinc-200"
                  } ${disabled ? "opacity-40 cursor-not-allowed" : ""}`}
                >
                  {UNIT_LABELS[u]}
                </button>
              );
            })}
          </div>
        </div>

        <div className="flex items-center justify-between">
          <span className="text-xs text-zinc-400" title={ZERO_RULE_TITLE}>
            Zeros
          </span>
          <div role="group" aria-label="Zero rule" title={ZERO_RULE_TITLE} className="flex rounded overflow-hidden border border-zinc-800">
            {ZERO_RULES.map((rule) => {
              const active = zeroRule === rule;
              return (
                <button
                  key={rule}
                  type="button"
                  aria-pressed={active}
                  onClick={() => setZeroRule(rule)}
                  className={`px-2 py-0.5 text-[9px] font-mono transition-colors ${
                    active ? "bg-sky-600/30 text-sky-200" : "text-zinc-400 hover:text-zinc-200"
                  }`}
                >
                  {ZERO_RULE_LABELS[rule]}
                </button>
              );
            })}
          </div>
        </div>

        <Toggle
          label={selectedShape ? `Selected region only (${selectedShape.shape})` : "Selected region only"}
          checked={useRegion}
          disabled={!selectedShape || isShowingComposite}
          accent="sky"
          onChange={setUseRegion}
        />
        <Toggle label="Evaluate noise (k-sigma MRS)" checked={noise} accent="sky" onChange={setNoise} />

        <RunButton
          label="Compute"
          runningLabel="Computing..."
          running={loading}
          disabled={!hasTarget}
          accent="sky"
          small
          onClick={() => void run()}
        />

        <ErrorAlert message={error} />

        {result && (
          <>
            <div className="flex items-center justify-between text-[9px] text-zinc-500 font-mono">
              <span>
                {result.elapsedMs}ms
                {result.regionKind ? ` | ${result.regionKind} region` : " | full frame"}
                {result.masked ? ` | DQ excluded: ${result.dqExcluded ?? 0}` : ""}
                {zeroSummary ? ` | ${zeroSummary}` : ""}
                {result.unit ? ` | BUNIT ${result.unit}` : ""}
              </span>
              <button
                type="button"
                onClick={handleCopy}
                disabled={stale}
                className="flex items-center gap-1 px-1.5 py-0.5 rounded text-zinc-400 hover:text-zinc-200 hover:bg-zinc-800/60 transition-colors disabled:opacity-40"
                title={stale ? "The table no longer matches the settings; press Compute" : "Copy the table as CSV"}
              >
                {copied ? <Check size={10} className="text-emerald-400" /> : <Copy size={10} />}
                <span>{copied ? "Copied" : "CSV"}</span>
              </button>
              <button
                type="button"
                onClick={handleLog}
                disabled={loading || !logReady}
                className="flex items-center gap-1 px-1.5 py-0.5 rounded text-zinc-400 hover:text-zinc-200 hover:bg-zinc-800/60 transition-colors disabled:opacity-40"
                title="Log the raw statistics on screen"
              >
                <Plus size={10} />
                <span>Log</span>
              </button>
            </div>

            {dqGap && (
              <div role="status" className="text-[10px] text-amber-300/90">
                {DQ_NOT_APPLIED_PREFIX + dqGap}
              </div>
            )}

            {emptySelection && (
              <div role="status" data-empty-selection className="text-[10px] text-amber-300/90">
                {emptySelection}
              </div>
            )}

            {stale && !loading && (
              <div role="status" className="text-[10px] text-amber-300/90">
                Settings or region changed: press Compute
              </div>
            )}

            <div
              className="overflow-x-auto rounded-lg border border-zinc-800/50 transition-opacity"
              style={stale ? { opacity: 0.4 } : undefined}
            >
              <table className="w-full text-[9px]">
                <thead>
                  <tr className="bg-zinc-900/50 text-zinc-500 uppercase tracking-wider">
                    <th className="px-2 py-1 text-left">Statistic</th>
                    {result.channels.map((c) => (
                      <th key={c.label} className="px-2 py-1 text-right">
                        {c.label}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {STATISTIC_ROWS.map((row) => (
                    <tr key={row.key} data-statistic={row.key} className="border-t border-zinc-800/30">
                      <td className="px-2 py-0.5 text-zinc-400" title={row.title}>
                        {row.label}
                      </td>
                      {converted.map((s, i) => (
                        <td key={result.channels[i].label} className="px-2 py-0.5 text-right font-mono text-zinc-200">
                          {formatStatistic(statisticValue(s, row.key), row.kind, unit)}
                        </td>
                      ))}
                    </tr>
                  ))}
                  {result.channels.some((c) => c.body.noise) && (
                    <>
                      <tr className="border-t border-zinc-700/60">
                        <td className="px-2 py-0.5 text-sky-300">noise sigma</td>
                        {noiseSigmas.map((s, i) => (
                          <td key={result.channels[i].label} className="px-2 py-0.5 text-right font-mono text-sky-200">
                            {formatStatistic(s, "scale", unit)}
                          </td>
                        ))}
                      </tr>
                      <tr className="border-t border-zinc-800/30">
                        <td className="px-2 py-0.5 text-sky-300">noise pixels</td>
                        {result.channels.map((c) => (
                          <td key={c.label} className="px-2 py-0.5 text-right font-mono text-sky-200">
                            {c.body.noise ? formatStatistic(c.body.noise.fraction, "fraction", unit) : "--"}
                          </td>
                        ))}
                      </tr>
                    </>
                  )}
                </tbody>
              </table>
            </div>

            {noiseNotes.length > 0 && (
              <div className="text-[9px] text-amber-300/80 font-mono space-y-0.5">
                {noiseNotes.map((note) => (
                  <div key={note}>{note}</div>
                ))}
              </div>
            )}
          </>
        )}

        {!result && !error && !loading && (
          <div className="text-[10px] text-zinc-600">{STATISTICS_DESCRIPTION}</div>
        )}
      </div>
    </div>
  );
}

export default memo(StatisticsPanel);
