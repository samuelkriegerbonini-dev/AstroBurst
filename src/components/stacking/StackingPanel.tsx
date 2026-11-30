import { useState, useCallback, useEffect, useId, useRef, useMemo } from "react";
import { Layers, GripVertical, ArrowDown, CheckCircle2 } from "lucide-react";
import { Toggle, RunButton, ResultGrid, ErrorAlert, SectionHeader, WarningList } from "../ui";
import { noiseWeightsFor, stackFrames } from "../../services/stacking";
import type { CombineMethod, NormalizationMethod, StackResult } from "../../shared/types/stacking";
import { STACK_PROGRESS_EVENT } from "../../shared/types/stacking";
import { getOutputDir } from "../../infrastructure/tauri";
import type { ProcessedFile } from "../../shared/types";
import type { RunTarget, StackConfig } from "./StackingTab";
import { resolveEffectivePath } from "../../hooks/useFileStore";
import { companionPlanesLine, stackOutputName } from "../../utils/stackingOutputs";
import { cancelProgress } from "../../services/progress";
import { useProgress } from "../../hooks/useProgress";
import { useTimer } from "../../hooks/useTimer";
import { combineFrameWeights, effectiveWeightsOf, noiseWeightHint, weightedFrameCount, type EffectiveWeights, type NoiseWeightSummary } from "../../utils/noiseWeights";
import { formatCount } from "../../utils/formatCount";
import { FRAME_KIND_CHIPS, FRAME_KIND_NAMES, frameKindOf, imagetypLeftOutLine, isCalibrationKind, isStackedProduct, sortByFrameKind, stackedLeftOutLine, type FrameKind } from "../../utils/frameKind";
import { correctedCopySwap, listedCosmeticCopies, type CosmeticCopy } from "../../utils/cosmeticCopies";
import { openInFiles } from "./resultHandoff";
import RejectionControls from "./RejectionControls";
import { stackAlignmentLines } from "./stackAlignment";
import { isCancelledRun } from "../../utils/cancelledRun";
import { claimStackProgress, releaseStackProgress, stackProgressBusyLine, useStackProgressHolder } from "../../utils/stackProgressLock";
import {
  appendMissingPaths,
  COMBINE_OPTIONS,
  DEFAULT_STACK_SETTINGS,
  NORMALIZATION_OPTIONS,
  REJECTION_OPTIONS,
  selectableStackPaths,
  stackProgressText,
  subframeWeightsFor,
} from "../../utils/stackingRejection";

interface StackingPanelProps {
  files: ProcessedFile[];
  runTarget?: RunTarget | null;
  onResult?: (result: StackResult, inputs: string[], target: RunTarget | null) => void;
  injectedPaths?: string[];
  acceptedPaths?: string[];
  stackConfig?: StackConfig;
  onStackConfigChange?: (config: Partial<StackConfig>) => void;
  rejectedPaths?: string[];
  subframeWeights?: Record<string, number>;
  cosmeticCopies?: CosmeticCopy[];
}

const ICON = <Layers size={14} className="text-amber-400" />;
const ITEM_HEIGHT = 28;
const OVERSCAN = 6;
const NO_COSMETIC_COPIES: CosmeticCopy[] = [];
const OPEN_IN_FILES_CLASS = "shrink-0 rounded-md bg-emerald-600/20 px-2 py-1 text-[11px] text-emerald-200 transition-colors hover:bg-emerald-600/30";

type FrameRow =
  | { kind: "header"; key: string; label: string }
  | { kind: "injected"; key: string; path: string; label: string; tag: string }
  | { kind: "file"; key: string; path: string; label: string; frameKind: FrameKind };

function fileName(path: string): string {
  return path.split(/[/\\]/).pop() || path;
}

function rejectionLabel(method: string): string {
  return REJECTION_OPTIONS.find((o) => o.value === method)?.label ?? method;
}

function FrameKindChip({ kind }: { kind: FrameKind }) {
  const chip = FRAME_KIND_CHIPS[kind];
  if (!chip) return null;
  const name = `${FRAME_KIND_NAMES[kind]} frame`;
  const tone = isCalibrationKind(kind) ? "text-sky-300/90 bg-sky-500/10" : "text-zinc-400 bg-zinc-800";
  return (
    <span data-testid="stack-frame-kind" title={`${name} (IMAGETYP)`} className={`shrink-0 rounded px-1 text-[9px] font-mono leading-tight ${tone}`}>
      <span aria-hidden="true">{chip}</span>
      <span className="sr-only">{name}</span>
    </span>
  );
}

export function NoiseWeightHintLine({ effective }: { effective: EffectiveWeights | null }) {
  return (
    <p data-testid="stack-noise-hint" className="text-[10px] text-zinc-500 leading-snug">
      {noiseWeightHint(effective?.range ?? null, effective?.frames ?? 0, effective?.subframeCount ?? 0, effective?.noise)}
    </p>
  );
}

export default function StackingPanel({
  files = [],
  runTarget = null,
  onResult,
  injectedPaths = [],
  acceptedPaths,
  stackConfig,
  onStackConfigChange,
  rejectedPaths = [],
  subframeWeights,
  cosmeticCopies = NO_COSMETIC_COPIES,
}: StackingPanelProps) {
  const [selectedPaths, setSelectedPaths] = useState<string[]>([]);
  const [isStacking, setIsStacking] = useState(false);
  const [result, setResult] = useState<StackResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [noiseWeighting, setNoiseWeighting] = useState(false);
  const [effectiveWeights, setEffectiveWeights] = useState<EffectiveWeights | null>(null);
  const prevInjectedRef = useRef<string[]>([]);
  const cancelRequestedRef = useRef(false);
  const [cancelling, setCancelling] = useState(false);
  const [lastRunKey, setLastRunKey] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const listRafRef = useRef<number | null>(null);
  const [listScrollTop, setListScrollTop] = useState(0);
  const [listHeight, setListHeight] = useState(240);
  const progress = useProgress(STACK_PROGRESS_EVENT);
  const resetProgress = progress.reset;
  const combineId = useId();
  const normalizationId = useId();
  const alignMethodId = useId();
  const leftOutId = useId();
  const stackedLineId = useId();
  const busyId = useId();
  const busyLine = stackProgressBusyLine(useStackProgressHolder(), isStacking ? "stack" : null);
  const timer = useTimer();
  const startTimer = timer.start;
  const stopTimer = timer.stop;
  const resetTimer = timer.reset;

  const replaceSelection = useCallback((update: (prev: string[]) => string[]) => {
    setEffectiveWeights(null);
    setSelectedPaths(update);
  }, []);

  const config: StackConfig = { ...DEFAULT_STACK_SETTINGS, ...stackConfig };
  const {
    sigmaLow,
    sigmaHigh,
    maxIterations,
    align,
    rejection,
    combine,
    normalization,
    winsorCutoff,
    percentileLow,
    percentileHigh,
    minmaxLow,
    minmaxHigh,
    rejectionMaps,
  } = config;
  const alignMethod = config.alignMethod ?? "phase_correlation";

  useEffect(() => {
    if (injectedPaths.length === 0) return;
    const newPaths = injectedPaths.filter((p) => !prevInjectedRef.current.includes(p));
    if (newPaths.length === 0) return;
    prevInjectedRef.current = injectedPaths;
    replaceSelection((prev) => appendMissingPaths(prev, newPaths));
  }, [injectedPaths, replaceSelection]);

  const prevAcceptedRef = useRef<string[] | null>(null);
  useEffect(() => {
    if (!acceptedPaths) return;
    if (prevAcceptedRef.current === acceptedPaths) return;
    prevAcceptedRef.current = acceptedPaths;
    if (acceptedPaths.length === 0) return;
    replaceSelection(() => [...acceptedPaths]);
  }, [acceptedPaths, replaceSelection]);

  const prevRejectedRef = useRef<string>("");
  useEffect(() => {
    const key = rejectedPaths.join("|");
    if (key === prevRejectedRef.current) return;
    prevRejectedRef.current = key;
    if (rejectedPaths.length === 0) return;
    const rejected = new Set(rejectedPaths);
    replaceSelection((prev) => prev.filter((p) => !rejected.has(p)));
  }, [rejectedPaths, replaceSelection]);

  const selectedSet = useMemo(() => new Set(selectedPaths), [selectedPaths]);
  const rejectedSet = useMemo(() => new Set(rejectedPaths), [rejectedPaths]);

  const toggleFile = useCallback((path: string) => {
    replaceSelection((prev) =>
      prev.includes(path) ? prev.filter((p) => p !== path) : [...prev, path],
    );
  }, [replaceSelection]);

  const framesByKind = useMemo(() => sortByFrameKind(files), [files]);
  const leftOutLine = useMemo(() => imagetypLeftOutLine(framesByKind.calibration), [framesByKind]);
  const stackedPaths = useMemo(
    () => new Set(framesByKind.lights.filter((f) => isStackedProduct(f.result?.header)).map((f) => f.path)),
    [framesByKind],
  );
  const stackedLine = stackedLeftOutLine(stackedPaths.size, "All");
  const selectAllNotes = [leftOutLine ? leftOutId : null, stackedLine ? stackedLineId : null].filter(Boolean).join(" ") || undefined;

  const selectAll = useCallback(() => {
    const lights = framesByKind.lights.filter((f) => !stackedPaths.has(f.path)).map((f) => f.path);
    replaceSelection(() => selectableStackPaths(lights, injectedPaths, rejectedPaths));
  }, [framesByKind, stackedPaths, injectedPaths, rejectedPaths, replaceSelection]);

  const selectNone = useCallback(() => replaceSelection(() => []), [replaceSelection]);

  const loadedPaths = useMemo(() => files.map((f) => f.path), [files]);
  const copySwap = useMemo(
    () => correctedCopySwap(selectedPaths, cosmeticCopies, rejectedPaths, loadedPaths),
    [selectedPaths, cosmeticCopies, rejectedPaths, loadedPaths],
  );
  const swapInCorrectedCopies = useCallback(() => {
    replaceSelection((prev) => correctedCopySwap(prev, cosmeticCopies, rejectedPaths, loadedPaths).paths);
  }, [cosmeticCopies, rejectedPaths, loadedPaths, replaceSelection]);

  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const observer = new ResizeObserver(([entry]) => setListHeight(entry.contentRect.height));
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const handleListScroll = useCallback(() => {
    if (listRafRef.current) return;
    listRafRef.current = requestAnimationFrame(() => {
      listRafRef.current = null;
      if (listRef.current) setListScrollTop(listRef.current.scrollTop);
    });
  }, []);

  useEffect(() => {
    return () => { if (listRafRef.current) cancelAnimationFrame(listRafRef.current); };
  }, []);

  const weights = useMemo(() => subframeWeightsFor(selectedPaths, subframeWeights), [selectedPaths, subframeWeights]);
  useEffect(() => setEffectiveWeights(null), [weights]);
  const weightedCount = weightedFrameCount(weights);

  const stackProgressLabel = stackProgressText(progress.stage, progress.current, progress.total);

  const runKey = useMemo(
    () => JSON.stringify([
      selectedPaths, sigmaLow, sigmaHigh, maxIterations, align, alignMethod, rejection, combine, normalization,
      winsorCutoff, percentileLow, percentileHigh, minmaxLow, minmaxHigh, noiseWeighting, weights ?? null,
    ]),
    [selectedPaths, sigmaLow, sigmaHigh, maxIterations, align, alignMethod, rejection, combine, normalization,
      winsorCutoff, percentileLow, percentileHigh, minmaxLow, minmaxHigh, noiseWeighting, weights],
  );

  const handleStack = useCallback(async () => {
    if (selectedPaths.length < 2 || !claimStackProgress("stack")) return;
    const target = runTarget;
    const inputs = [...selectedPaths];
    const name = stackOutputName(inputs[0], inputs.length, new Date());
    cancelRequestedRef.current = false;
    setCancelling(false);
    setIsStacking(true);
    setError(null);
    setResult(null);
    setEffectiveWeights(null);
    resetProgress();
    resetTimer();
    startTimer();
    try {
      const paths = inputs.map(resolveEffectivePath);
      let frameWeights = weights;
      let noise: NoiseWeightSummary | null = null;
      if (noiseWeighting) {
        noise = await noiseWeightsFor(paths);
        frameWeights = combineFrameWeights(weights, noise.weights);
      }
      const outputDir = await getOutputDir();
      if (cancelRequestedRef.current) return;
      const res = await stackFrames(paths, outputDir, {
        name,
        sigmaLow,
        sigmaHigh,
        maxIterations,
        align,
        alignMethod,
        weights: frameWeights,
        rejection,
        combine,
        normalization,
        winsorCutoff,
        percentileLow,
        percentileHigh,
        minmaxLow,
        minmaxHigh,
        rejectionMaps,
      });
      setResult(res);
      setLastRunKey(runKey);
      if (noise) setEffectiveWeights(effectiveWeightsOf(res.weights_applied ?? [], weights, noise));
      onResult?.(res, inputs, target);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      if (!isCancelledRun(msg)) setError(msg);
    } finally {
      setIsStacking(false);
      setCancelling(false);
      stopTimer();
      resetProgress();
      releaseStackProgress("stack");
    }
  }, [
    selectedPaths,
    runKey,
    resetProgress,
    resetTimer,
    startTimer,
    stopTimer,
    sigmaLow,
    sigmaHigh,
    maxIterations,
    align,
    alignMethod,
    weights,
    noiseWeighting,
    rejection,
    combine,
    normalization,
    winsorCutoff,
    percentileLow,
    percentileHigh,
    minmaxLow,
    minmaxHigh,
    rejectionMaps,
    runTarget,
    onResult,
  ]);

  const resultOutOfDate = result !== null && lastRunKey !== runKey;

  const rows = useMemo<FrameRow[]>(() => {
    const filePaths = new Set(loadedPaths);
    const injectedOnly = injectedPaths.filter((p) => !filePaths.has(p));
    const copies = listedCosmeticCopies(cosmeticCopies, loadedPaths);
    const list: FrameRow[] = [];
    if (injectedOnly.length > 0) {
      list.push({ kind: "header", key: "__calibration_header", label: "From Calibration" });
      for (const path of injectedOnly) {
        list.push({ kind: "injected", key: `inj:${path}`, path, label: fileName(path), tag: "calibrated" });
      }
    }
    if (copies.length > 0) {
      list.push({ kind: "header", key: "__cosmetic_header", label: "From Cosmetic" });
      for (const copy of copies) {
        list.push({ kind: "injected", key: `cos:${copy.corrected}`, path: copy.corrected, label: fileName(copy.corrected), tag: "corrected" });
      }
    }
    for (const f of files) {
      list.push({ kind: "file", key: f.id, path: f.path, label: f.name, frameKind: frameKindOf(f.result?.header) });
    }
    return list;
  }, [files, loadedPaths, injectedPaths, cosmeticCopies]);

  const startIdx = Math.max(0, Math.floor(listScrollTop / ITEM_HEIGHT) - OVERSCAN);
  const endIdx = Math.min(rows.length, Math.ceil((listScrollTop + listHeight) / ITEM_HEIGHT) + OVERSCAN);
  const visibleRows = useMemo(() => rows.slice(startIdx, endIdx), [rows, startIdx, endIdx]);
  const alignmentLines = stackAlignmentLines(result?.alignment);

  return (
    <div className="flex flex-col gap-4 p-4 h-full min-h-0 overflow-y-auto">
      <div className="flex items-center justify-between">
        <SectionHeader icon={ICON} title="Frames to Stack" subtitle={selectedPaths.length > 0 ? `${selectedPaths.length} selected` : undefined} />
        <div className="flex gap-2">
          <button data-testid="stack-select-all" onClick={selectAll} disabled={isStacking} aria-describedby={selectAllNotes} className="text-[10px] text-zinc-500 hover:text-zinc-300 transition-colors disabled:opacity-40 disabled:cursor-not-allowed">All</button>
          <button data-testid="stack-select-none" onClick={selectNone} disabled={isStacking} className="text-[10px] text-zinc-500 hover:text-zinc-300 transition-colors disabled:opacity-40 disabled:cursor-not-allowed">None</button>
        </div>
      </div>
      {leftOutLine && (
        <p id={leftOutId} data-testid="stack-left-out" className="-mt-3 text-[10px] text-zinc-500 leading-snug">{leftOutLine}</p>
      )}
      {stackedLine && (
        <p id={stackedLineId} data-testid="stack-stacked-left-out" className="-mt-3 text-[10px] text-zinc-500 leading-snug">{stackedLine}</p>
      )}
      {cosmeticCopies.length > 0 && (
        <div className="-mt-2 flex justify-end">
          <button
            type="button"
            data-testid="stack-use-corrected"
            onClick={swapInCorrectedCopies}
            disabled={isStacking || copySwap.count === 0}
            title={copySwap.count === 0 ? "The corrected copies are already selected" : "Select the corrected copies in place of their originals"}
            className="text-[10px] text-emerald-400/80 hover:text-emerald-300 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
          >
            {`Use corrected copies (${copySwap.count})`}
          </button>
        </div>
      )}

      <div ref={listRef} onScroll={handleListScroll} className="flex-1 min-h-[160px] overflow-y-auto">
        <div style={{ height: rows.length * ITEM_HEIGHT, position: "relative" }}>
          <div style={{ position: "absolute", top: startIdx * ITEM_HEIGHT, left: 0, right: 0 }}>
            {visibleRows.map((row) => {
              if (row.kind === "header") {
                return (
                  <div key={row.key} data-testid="stack-frame-group" style={{ height: ITEM_HEIGHT }} className="flex items-center gap-1.5 px-2 text-[10px] text-emerald-400/80">
                    <ArrowDown size={10} />
                    {row.label}
                  </div>
                );
              }
              const isSelected = selectedSet.has(row.path);
              if (row.kind === "injected") {
                return (
                  <button key={row.key} data-testid="stack-frame-row" onClick={() => toggleFile(row.path)} disabled={isStacking} style={{ height: ITEM_HEIGHT }} className={`w-full flex items-center gap-2 px-2.5 rounded text-[11px] transition-all text-left disabled:cursor-not-allowed ${isSelected ? "bg-emerald-500/10 text-zinc-200 ring-1 ring-emerald-500/30" : "text-zinc-500 hover:bg-zinc-800/40 hover:text-zinc-300"}`}>
                    <GripVertical size={10} className="text-zinc-700 shrink-0" />
                    <span className={`w-3 h-3 rounded-sm border flex items-center justify-center shrink-0 ${isSelected ? "bg-emerald-500/20 border-emerald-500" : "border-zinc-600"}`}>
                      {isSelected && <CheckCircle2 size={10} className="text-emerald-400" />}
                    </span>
                    <span className="truncate">{row.label}</span>
                    <span className="ml-auto text-[9px] text-emerald-500/90 shrink-0">{row.tag}</span>
                  </button>
                );
              }
              const isRejected = rejectedSet.has(row.path);
              const weight = subframeWeights?.[row.path];
              return (
                <button key={row.key} data-testid="stack-frame-row" onClick={() => toggleFile(row.path)} disabled={isStacking} style={{ height: ITEM_HEIGHT }} className={`w-full flex items-center gap-2 px-2.5 rounded text-[11px] transition-all text-left disabled:cursor-not-allowed ${isSelected ? "bg-amber-500/10 text-zinc-200 ring-1 ring-amber-500/30" : "text-zinc-500 hover:bg-zinc-800/40 hover:text-zinc-300"} ${isRejected && !isSelected ? "opacity-50" : ""}`}>
                  <GripVertical size={10} className="text-zinc-700 shrink-0" />
                  <span className={`w-3 h-3 rounded-sm border flex items-center justify-center shrink-0 ${isSelected ? "bg-amber-500/20 border-amber-500" : "border-zinc-600"}`}>
                    {isSelected && <CheckCircle2 size={10} className="text-amber-400" />}
                  </span>
                  <span className="truncate">{row.label}</span>
                  <FrameKindChip kind={row.frameKind} />
                  {stackedPaths.has(row.path) ? (
                    <span data-testid="stack-frame-stacked" className="ml-auto text-[9px] text-sky-300/70 shrink-0" title="Already a stacked result: All leaves it out; select it by hand to stack it again">stacked</span>
                  ) : isRejected ? (
                    <span className="ml-auto text-[9px] text-red-400/90 shrink-0" title="Rejected by subframe quality analysis">rejected</span>
                  ) : weight !== undefined ? (
                    <span className="ml-auto text-[9px] text-teal-400/70 shrink-0 font-mono" title="Subframe quality weight">{(weight * 100).toFixed(0)}%</span>
                  ) : null}
                </button>
              );
            })}
          </div>
        </div>
      </div>

      <div className="flex flex-col gap-3 border-t border-zinc-800/50 pt-3">
        <span className="text-xs font-semibold text-zinc-400 uppercase tracking-wider">Pixel Rejection</span>
        <RejectionControls settings={config} onChange={(change) => onStackConfigChange?.(change)} frameCount={selectedPaths.length} accent="amber" />

        <div className="flex items-center justify-between">
          <label htmlFor={combineId} className="text-xs text-zinc-400">Combine</label>
          <select id={combineId} value={combine} onChange={(e) => onStackConfigChange?.({ combine: e.target.value as CombineMethod })} className="ab-select">
            {COMBINE_OPTIONS.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
          </select>
        </div>
        {combine === "median" && (weightedCount > 0 || noiseWeighting) && (
          <p className="text-[10px] text-amber-400/80 leading-snug">Median combination ignores frame weights.</p>
        )}
        <div className="flex items-center justify-between">
          <label htmlFor={normalizationId} className="text-xs text-zinc-400">Normalization</label>
          <select id={normalizationId} value={normalization} onChange={(e) => onStackConfigChange?.({ normalization: e.target.value as NormalizationMethod })} className="ab-select">
            {NORMALIZATION_OPTIONS.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
          </select>
        </div>
        <Toggle label="Save rejection maps" checked={rejectionMaps} accent="amber" onChange={(v) => onStackConfigChange?.({ rejectionMaps: v })} />
        {weightedCount > 0 && (
          <p className="text-[10px] text-teal-400/80 leading-snug">Subframe quality weights apply to {weightedCount} selected frame(s).</p>
        )}
        <Toggle label="Weight frames by noise (1/sigma^2)" checked={noiseWeighting} accent="amber" onChange={setNoiseWeighting} />
        {noiseWeighting && (
          <NoiseWeightHintLine effective={effectiveWeights} />
        )}
      </div>

      <div className="flex flex-col gap-3 border-t border-zinc-800/50 pt-3">
        <Toggle label="Auto-align before stacking" checked={align} accent="amber" onChange={(v) => onStackConfigChange?.({ align: v })} />
        {align && (
          <div className="flex items-center justify-between">
            <label htmlFor={alignMethodId} className="text-xs text-zinc-400">Alignment method</label>
            <select id={alignMethodId} value={alignMethod} onChange={(e) => onStackConfigChange?.({ alignMethod: e.target.value })} className="ab-select">
              <option value="phase_correlation">Phase Correlation (translation)</option>
              <option value="affine">Star-based Affine (rotation)</option>
            </select>
          </div>
        )}
      </div>

      <RunButton label={`Stack ${selectedPaths.length} Frames`} runningLabel="Stacking..." running={isStacking} disabled={selectedPaths.length < 2 || busyLine !== null} describedBy={busyLine ? busyId : undefined} accent="amber" onClick={handleStack} />
      {busyLine && <p id={busyId} data-testid="stack-progress-busy" className="-mt-3 text-[10px] text-amber-400/90 leading-snug">{busyLine}</p>}

      {isStacking && (
        <div className="flex flex-col gap-1.5 animate-fade-in">
          <div className="w-full h-1.5 bg-zinc-800 rounded-full overflow-hidden">
            <div className="h-full rounded-full transition-all duration-300" style={{ width: `${progress.percent}%`, background: "linear-gradient(90deg, var(--ab-amber), #fcd34d)" }} />
          </div>
          <div className="flex justify-between items-center text-[10px] text-zinc-500">
            <span>{stackProgressLabel}</span>
            <span className="flex items-center gap-2">
              <span className="font-mono">{timer.formatted}</span>
              <button
                type="button"
                onClick={() => {
                  cancelRequestedRef.current = true;
                  setCancelling(true);
                  cancelProgress(STACK_PROGRESS_EVENT).catch(() => {});
                }}
                disabled={cancelling}
                title="Cancel stacking"
                aria-label="Cancel stacking"
                className="px-1.5 py-0.5 rounded text-[10px] text-zinc-400 hover:text-red-400 hover:bg-red-500/10 transition-colors disabled:opacity-60 disabled:hover:text-zinc-400 disabled:hover:bg-transparent"
              >
                {cancelling ? "Cancelling..." : "Cancel"}
              </button>
            </span>
          </div>
        </div>
      )}

      <ErrorAlert message={error} />

      {result && (
        <div className={`flex flex-col gap-2 animate-fade-in bg-emerald-500/10 border border-emerald-500/20 rounded-lg px-3 py-2.5 transition-opacity ${resultOutOfDate ? "opacity-60" : ""}`}>
          <div className="flex items-center gap-1.5 text-xs text-emerald-300 font-medium">
            <CheckCircle2 size={12} />
            Stacking Complete
          </div>
          <p className="text-[10px] text-zinc-400">
            Last stack ({result.frame_count ?? "--"} frames, {rejectionLabel(result.rejection ?? rejection)}, {result.combine ?? combine})
          </p>
          {resultOutOfDate && (
            <p className="text-[10px] text-amber-300/90">The selection or settings changed since this stack.</p>
          )}
          <ResultGrid columns={3} items={[
            { label: "Dimensions", value: result.dimensions ? `${result.dimensions[0]}×${result.dimensions[1]}` : "--" },
            { label: "Frames", value: result.frame_count },
            { label: "Rejected", value: result.rejected_pixels ? formatCount(result.rejected_pixels) : "0" },
            { label: "Rejection", value: result.rejection ?? rejection },
            { label: "Combine", value: result.combine ?? combine },
            { label: "Normalization", value: result.normalization ?? normalization },
          ]} />
          {result.companion_planes && (
            <p className="text-[10px] text-zinc-400" data-companion-planes>{companionPlanesLine(result.companion_planes)}</p>
          )}
          <WarningList warnings={result.warnings} />
          {alignmentLines.length > 0 && (
            <ul data-testid="stack-alignment" aria-label="Frame alignment" className="flex flex-col gap-0.5 text-[10px] text-zinc-500 font-mono">
              {alignmentLines.map((line, i) => <li key={i}>{line}</li>)}
            </ul>
          )}
          {result.fits_path && (
            <div className="flex items-center justify-between gap-2">
              <div className="min-w-0 text-[10px] text-zinc-500 truncate" title={result.fits_path}>
                FITS: <span className="text-zinc-300">{fileName(result.fits_path)}</span>
              </div>
              <button type="button" onClick={() => { if (result.fits_path) openInFiles([result.fits_path]); }} className={OPEN_IN_FILES_CLASS}>Open in Files</button>
            </div>
          )}
          {(result.rejection_low_fits || result.rejection_high_fits) && (
            <div className="flex flex-col gap-0.5 text-[10px] text-zinc-500 font-mono">
              {result.rejection_low_fits && <span title={result.rejection_low_fits}>low map: {fileName(result.rejection_low_fits)}</span>}
              {result.rejection_high_fits && <span title={result.rejection_high_fits}>high map: {fileName(result.rejection_high_fits)}</span>}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
