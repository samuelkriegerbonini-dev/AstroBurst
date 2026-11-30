import { useState, useCallback, useMemo, useEffect, useRef } from "react";
import { AlertTriangle } from "lucide-react";

import { blendChannels, lrgbCombineComposite, renderLinearCompositePreview } from "../../../services/compose";
import { measureChannelLevels } from "../../../services/channelLevels";
import { getOutputDir } from "../../../infrastructure/tauri";
import { useCompositeStf } from "../../../context/CompositeContext";
import { useWizardRunGuard } from "../../../context/WizardRunGuardContext";
import { blendInputKey, WIZARD_INPUTS_CHANGED } from "../../../utils/wizardRunGuard";
import { RunButton, Slider, Toggle } from "../../ui";
import type { ProcessedFile } from "../../../shared/types";
import {
  BLEND_PRESETS,
  BlendWeight,
  WizardState,
  effectiveBinFiles,
  resolveChannelPath,
  unalignedBins as findUnalignedBins,
  type CompositeOp,
  type FilterDetectionRef,
} from "../../../utils/wizard";
import {
  blendCompositeStf,
  blendRequest,
  channelLevels,
  LEVEL_MATCH_HELP,
  levelMatchChannelLabel,
  levelMatchEnabled,
  levelMatchEntries,
  levelMatchSummary,
  levelMeasureError,
  levelScales,
  levelTargets,
  scaleBlendWeights,
  spccBackgroundNote,
  type BlendCompositeStf,
  type LevelScales,
  type MeasuredLevel,
} from "../../../utils/levelMatch";
import {
  BLEND_WEIGHTS_CHANGED,
  blendMatrixError,
  blendWeightsCoverAllColumns,
  blendWeightsSignature,
  presetBinNames,
  presetPlan,
  resolvePresetWeights,
  type ColorAxes,
  unequalColumnTotalsNote,
  wavelengthAutoWeights,
  wavelengthAutoWeightsBalanced,
  weightsForFilledBins,
} from "../../../utils/blendWeights";
import { usePointingOverlap } from "../../../hooks/usePointingOverlap";
import { stfTripleOf } from "../../../utils/compositeStfResponse";
import { blendWeightsChangedSinceBlend } from "../blendWeightsChanged";

interface BlendStepProps {
  state: WizardState;
  files: readonly ProcessedFile[];
  filterDetections?: FilterDetectionRef[];
  onLevelMatchChange: (enabled: boolean) => void;
  onLevelScales: (scales: LevelScales | null) => void;
  onWeightsChange: (weights: BlendWeight[], preset: string) => void;
  onCompositeReady: (
    previewUrl: string | null,
    stf?: BlendCompositeStf,
    dimensions?: [number, number],
  ) => void;
  onCompositeOp: (op: CompositeOp) => void;
}

interface BlendRunResult {
  channel_count?: number;
  dimensions?: [number, number];
  elapsed_ms?: number;
  stf_note?: string | null;
  stf_linked?: boolean;
  weights?: ColorAxes[];
}

interface BlendColumnNoteProps {
  stfLinked: boolean | undefined;
  weights: ColorAxes[];
  balancedActive: boolean;
  onUseBalanced: () => void;
}

export function BlendColumnNote({ stfLinked, weights, balancedActive, onUseBalanced }: BlendColumnNoteProps) {
  const note = stfLinked === false ? unequalColumnTotalsNote(weights) : null;
  if (!note) return null;
  return (
    <div className="flex items-start gap-1.5 text-[10px] text-amber-300/90 bg-amber-900/15 border border-amber-700/25 rounded px-2 py-1.5">
      <AlertTriangle size={12} className="shrink-0 mt-px" />
      <div className="flex flex-col items-start gap-1">
        <span data-testid="blend-column-note">{note}</span>
        {!balancedActive && (
          <button type="button" data-testid="blend-use-balanced" onClick={onUseBalanced}
                  className="px-2 py-0.5 rounded text-[9px] font-medium bg-amber-500/15 text-amber-200 hover:bg-amber-500/25">Use Balanced (λ)</button>
        )}
      </div>
    </div>
  );
}

export default function BlendStep({
  state,
  files,
  filterDetections,
  onLevelMatchChange,
  onLevelScales,
  onWeightsChange,
  onCompositeReady,
  onCompositeOp,
}: BlendStepProps) {
  const { compositeStfR, compositeStfG, compositeStfB, compositeStfLinked } = useCompositeStf();
  const { begin, beginComposite, discardLateComposite, trackRun } = useWizardRunGuard();
  const [loading, setLoading] = useState(false);
  const [levelProgress, setLevelProgress] = useState<string | null>(null);
  const matchOn = useMemo(() => levelMatchEnabled(state, files, filterDetections), [state, files, filterDetections]);
  const spccBgNote = spccBackgroundNote(state, matchOn);
  const [result, setResult] = useState<BlendRunResult | null>(null);
  const [error, setError] = useState("");
  const [lrgbLightness, setLrgbLightness] = useState(1.0);
  const [lrgbChrominance, setLrgbChrominance] = useState(1.0);
  const [lrgbLoading, setLrgbLoading] = useState(false);
  const [lrgbApplied, setLrgbApplied] = useState(false);
  const [lrgbError, setLrgbError] = useState("");
  const [presetError, setPresetError] = useState("");

  const filledBins = useMemo(() => state.bins.filter((b) => b.files.length > 0), [state.bins]);
  const binNames = useMemo(() => presetBinNames(state, files), [state, files]);
  const presetPlans = useMemo(
    () => Object.entries(BLEND_PRESETS).map(([id, preset]) => ({ id, preset, plan: presetPlan(preset, filledBins, binNames) })),
    [filledBins, binNames],
  );

  const handlePreset = useCallback((presetId: string) => {
    const preset = BLEND_PRESETS[presetId];
    if (!preset) return;
    const resolved = resolvePresetWeights(preset, filledBins);
    if (!resolved) {
      setPresetError(
        `${preset.label} cannot fill R, G and B from the channels you loaded; it would leave an output channel black. Use Auto (λ) or set the weights by hand.`,
      );
      return;
    }
    setPresetError("");
    onWeightsChange(resolved, presetId);
  }, [filledBins, onWeightsChange]);

  const handleAutoWavelength = useCallback(() => {
    setPresetError("");
    onWeightsChange(wavelengthAutoWeights(filledBins), "auto_wavelength");
  }, [filledBins, onWeightsChange]);

  const handleAutoWavelengthBalanced = useCallback(() => {
    setPresetError("");
    onWeightsChange(wavelengthAutoWeightsBalanced(filledBins), "auto_wavelength_balanced");
  }, [filledBins, onWeightsChange]);

  const autoAppliedRef = useRef<string>("");
  useEffect(() => {
    if (filledBins.length < 2) return;
    const sig = filledBins.map((b) => b.id).sort().join("|");
    if (autoAppliedRef.current === sig) return;
    autoAppliedRef.current = sig;
    setPresetError("");
    const applicable = weightsForFilledBins(state.blendWeights, filledBins);
    if (!blendWeightsCoverAllColumns(applicable)) {
      onWeightsChange(wavelengthAutoWeights(filledBins), "auto_wavelength");
    }
  }, [filledBins, state.blendWeights, onWeightsChange]);

  const handleWeightChange = useCallback((channelId: string, axis: "r" | "g" | "b", value: number) => {
    const exists = state.blendWeights.some((w) => w.channelId === channelId);
    let next: BlendWeight[];
    if (exists) {
      next = state.blendWeights.map((w) =>
        w.channelId === channelId ? { ...w, [axis]: value } : w
      );
    } else {
      const created: BlendWeight = { channelId, r: 0, g: 0, b: 0 };
      created[axis] = value;
      next = [...state.blendWeights, created];
    }
    onWeightsChange(next, "custom");
  }, [state.blendWeights, onWeightsChange]);

  const activeWeights = useMemo(() => {
    const assigned = weightsForFilledBins(state.blendWeights, filledBins);
    const covered = new Set(assigned.map((w) => w.channelId));
    const unassigned: BlendWeight[] = filledBins
      .filter((b) => !covered.has(b.id))
      .map((b) => ({ channelId: b.id, r: 0, g: 0, b: 0 }));
    return [...assigned, ...unassigned];
  }, [state.blendWeights, filledBins]);

  const channelLabels = useMemo(
    () => activeWeights.map((w) => state.bins.find((b) => b.id === w.channelId)?.shortLabel ?? w.channelId),
    [activeWeights, state.bins],
  );

  const matrixError = useMemo(
    () => blendMatrixError(activeWeights, channelLabels),
    [activeWeights, channelLabels],
  );

  const channelStages = useMemo(() => {
    const stages: Record<string, "background" | "cropped" | "aligned" | "stacked" | "raw"> = {};
    for (const bin of filledBins) {
      if (state.backgroundPaths[bin.id]) stages[bin.id] = "background";
      else if (state.croppedPaths[bin.id]) stages[bin.id] = "cropped";
      else if (state.alignedPaths[bin.id]) stages[bin.id] = "aligned";
      else if (state.stackedPaths[bin.id]) stages[bin.id] = "stacked";
      else stages[bin.id] = "raw";
    }
    return stages;
  }, [filledBins, state.backgroundPaths, state.croppedPaths, state.alignedPaths, state.stackedPaths]);

  const unalignedBins = useMemo(() => findUnalignedBins(state), [state]);
  const unalignedIds = useMemo(() => new Set(unalignedBins.map((b) => b.id)), [unalignedBins]);

  const resolvedPaths = useMemo(() => {
    if (filledBins.length < 2) return [];
    const paths = filledBins
      .map((b) => resolveChannelPath(state, b.id))
      .filter((p): p is string => !!p);
    return Array.from(new Set(paths)).sort();
  }, [filledBins, state]);
  const { disjointPairs } = usePointingOverlap(resolvedPaths);

  const handleRunBlend = useCallback(async () => {
    setLoading(true);
    setError("");
    const inputsCurrent = begin(blendInputKey);
    const compositeCurrent = beginComposite();
    const isCurrent = () => inputsCurrent() && compositeCurrent();
    try {
      const request = blendRequest(state, filledBins, activeWeights);

      if (request.paths.length < 2) {
        throw new Error("Need at least 2 channel paths to blend");
      }

      const sentLabels = request.channelOrder.map(
        (id) => state.bins.find((b) => b.id === id)?.shortLabel ?? id,
      );
      const matrixProblem = blendMatrixError(request.weights, sentLabels);
      if (matrixProblem) {
        throw new Error(matrixProblem);
      }

      let scales: LevelScales | null = null;
      if (matchOn) {
        const labelOf = (binId: string) => levelMatchChannelLabel(state, binId, files);
        const targets = levelTargets(request);
        const levelsByPath: Record<string, MeasuredLevel> = {};
        for (const [i, target] of targets.entries()) {
          setLevelProgress(`Measuring levels ${i + 1}/${targets.length}`);
          try {
            const [measured] = await measureChannelLevels([target.path]);
            if (measured) levelsByPath[target.path] = { median: measured.median, mad: measured.mad };
          } catch (e) {
            throw new Error(levelMeasureError(labelOf(target.binId), target.path, e instanceof Error ? e.message : String(e)));
          }
        }
        const outcome = levelScales(channelLevels(request, levelsByPath, labelOf));
        if ("error" in outcome) throw new Error(outcome.error);
        scales = outcome.scales;
      }
      setLevelProgress(null);
      if (!isCurrent()) throw new Error(WIZARD_INPUTS_CHANGED);

      const dir = await getOutputDir();
      const res = await blendChannels(request.paths, scaleBlendWeights(request.weights, request.channelOrder, scales), dir, {
        preset: state.blendPreset,
      });
      if (!isCurrent()) {
        discardLateComposite();
        throw new Error(WIZARD_INPUTS_CHANGED);
      }

      setResult({ ...res, weights: request.weights });

      const previewUrl = res.previewUrl ?? res.png_path ?? null;
      onLevelScales(scales);
      onCompositeOp({
        kind: "blend",
        preset: state.blendPreset,
        levels: scales ? levelMatchEntries(state, files, scales) : null,
        weights: request.weights.map((w) => ({
          channel: levelMatchChannelLabel(state, request.channelOrder[w.channelIdx], files),
          r: w.r,
          g: w.g,
          b: w.b,
        })),
        signature: blendWeightsSignature(activeWeights, matchOn),
      });
      onCompositeReady(previewUrl, blendCompositeStf(res), res.dimensions);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLevelProgress(null);
      setLoading(false);
    }
  }, [filledBins, state, activeWeights, matchOn, files, onLevelScales, onCompositeReady, onCompositeOp, begin, beginComposite, discardLateComposite]);

  const lPath = useMemo(() => resolveChannelPath(state, "l"), [state]);
  const weightsChanged = blendWeightsChangedSinceBlend(state, files, filterDetections);

  const handleApplyLrgb = useCallback(async () => {
    if (!lPath) return;
    setLrgbLoading(true);
    setLrgbError("");
    const isCurrent = beginComposite();
    try {
      const dir = await getOutputDir();
      const res = await lrgbCombineComposite(lPath, dir, {
        lightness: lrgbLightness,
        chrominance: lrgbChrominance,
        stfLinked: compositeStfLinked,
      });
      if (!isCurrent()) {
        discardLateComposite();
        throw new Error(WIZARD_INPUTS_CHANGED);
      }
      setLrgbApplied(true);
      onCompositeOp({ kind: "lrgb", lightness: lrgbLightness, chrominance: lrgbChrominance });
      const recomputed = stfTripleOf(res);
      const stf = recomputed ?? { r: compositeStfR, g: compositeStfG, b: compositeStfB, linked: compositeStfLinked };
      const previewUrl = await renderLinearCompositePreview(dir, stf, stf.linked).catch((e) => {
        console.error("[AstroBurst] LRGB preview re-stretch failed:", e);
        return res.previewUrl ?? res.png_path ?? null;
      });
      onCompositeReady(previewUrl, recomputed ?? undefined);
    } catch (e) {
      setLrgbError(e instanceof Error ? e.message : String(e));
    } finally {
      setLrgbLoading(false);
    }
  }, [lPath, lrgbLightness, lrgbChrominance, compositeStfR, compositeStfG, compositeStfB, compositeStfLinked, onCompositeReady, onCompositeOp, beginComposite, discardLateComposite]);

  if (filledBins.length < 2) {
    return (
      <div className="flex items-center justify-center py-12 text-zinc-600 text-xs">
        Assign at least 2 channels in Step 1 to enable blending.
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-3 p-3">
      <div className="flex flex-wrap gap-1.5">
        <button onClick={handleAutoWavelength}
                title="Spread all channels across R/G/B by wavelength (works for any number of channels)"
                className={`px-2.5 py-1.5 rounded-md text-[10px] font-medium transition-all ${
                  state.blendPreset === "auto_wavelength"
                    ? "bg-amber-500/20 text-amber-300 ring-1 ring-amber-500/30"
                    : "bg-zinc-800/50 text-zinc-500 hover:text-zinc-300 hover:bg-zinc-800"
                }`}>
          <div className="font-semibold">Auto (λ)</div>
          <div className="text-[8px] opacity-60">Spread channels across RGB by wavelength</div>
        </button>
        <button onClick={handleAutoWavelengthBalanced}
                title="Wavelength spread with equal total weight per R/G/B (removes the green over-weighting from the spectral middle)"
                className={`px-2.5 py-1.5 rounded-md text-[10px] font-medium transition-all ${
                  state.blendPreset === "auto_wavelength_balanced"
                    ? "bg-amber-500/20 text-amber-300 ring-1 ring-amber-500/30"
                    : "bg-zinc-800/50 text-zinc-500 hover:text-zinc-300 hover:bg-zinc-800"
                }`}>
          <div className="font-semibold">Balanced (λ)</div>
          <div className="text-[8px] opacity-60">Wavelength spread, equal weight per R/G/B</div>
        </button>
        {presetPlans.map(({ id, preset, plan }) => {
          const isActive = state.blendPreset === id;
          return (
            <button key={id} onClick={() => handlePreset(id)}
                    disabled={!plan.available}
                    title={plan.available ? plan.title : plan.reason}
                    className={`px-2.5 py-1.5 rounded-md text-[10px] font-medium transition-all disabled:opacity-40 disabled:cursor-not-allowed ${
                      isActive
                        ? "bg-amber-500/20 text-amber-300 ring-1 ring-amber-500/30"
                        : "bg-zinc-800/50 text-zinc-500 enabled:hover:text-zinc-300 enabled:hover:bg-zinc-800"
                    }`}>
              <div className="font-semibold">{preset.label}</div>
              <div className="text-[8px] opacity-60">{preset.desc}</div>
              {plan.available && <div className="text-[8px] text-zinc-400" data-testid="blend-preset-mapping">{plan.mapping}</div>}
            </button>
          );
        })}
      </div>

      {presetError && (
        <div className="flex items-start gap-1.5 text-[10px] text-amber-300/90 bg-amber-900/15 border border-amber-700/25 rounded px-2 py-1.5">
          <AlertTriangle size={12} className="shrink-0 mt-px" />
          <span>{presetError}</span>
        </div>
      )}

      <div className="flex flex-col gap-0.5">
        <div className="grid grid-cols-[minmax(0,1fr)_44px_44px_44px] gap-1 px-1 text-[9px] text-zinc-600 uppercase tracking-wider">
          <span>Channel</span>
          <span className="text-center text-red-400/90">R</span>
          <span className="text-center text-green-400/90">G</span>
          <span className="text-center text-blue-400/90">B</span>
        </div>

        {activeWeights.map((w) => {
          const bin = state.bins.find((b) => b.id === w.channelId);
          if (!bin) return null;
          return (
            <div key={w.channelId} className="grid grid-cols-[minmax(0,1fr)_44px_44px_44px] gap-1 items-center py-1 border-b border-zinc-800/20">
              <div className="flex items-center gap-1.5 min-w-0">
                <span className="w-2 h-2 rounded-full shrink-0" style={{ background: bin.color }} />
                <span className="text-[10px] text-zinc-300">{bin.shortLabel}</span>
                {(() => {
                  const stage = channelStages[bin.id];
                  const risky = unalignedIds.has(bin.id);
                  const frames = effectiveBinFiles(state, bin).length;
                  const partial = stage === "raw" && frames > 1;
                  const title = partial
                    ? `Using 1 of ${frames} files: run Stack to combine them first`
                    : `Source: ${stage} output`;
                  return (
                    <span
                      className={`text-[8px] px-1 py-px rounded truncate ${risky ? "text-amber-400/90 bg-amber-900/25" : "text-zinc-500 bg-zinc-800/40"}`}
                      title={risky ? `${title}; not aligned` : title}
                    >
                      {partial ? `raw 1/${frames}` : stage}
                    </span>
                  );
                })()}
              </div>
              {(["r", "g", "b"] as const).map((axis) => {
                const val = w[axis];
                const colors = { r: "#ef4444", g: "#22c55e", b: "#3b82f6" };
                return (
                  <div key={axis} className="flex flex-col items-center gap-0.5">
                    <input
                      type="range"
                      min={0} max={1} step={0.05}
                      value={val}
                      aria-label={`${bin.shortLabel} weight into ${axis.toUpperCase()} (0-1)`}
                      onChange={(e) => handleWeightChange(w.channelId, axis, parseFloat(e.target.value))}
                      className="w-full h-1 rounded-full appearance-none cursor-pointer"
                      style={{
                        background: `linear-gradient(to right, ${colors[axis]}${Math.round(val * 255).toString(16).padStart(2, "0")} ${val * 100}%, rgba(63,63,70,0.3) ${val * 100}%)`,
                      }}
                    />
                    <span className="text-[8px] font-mono text-zinc-600">{val.toFixed(2)}</span>
                  </div>
                );
              })}
            </div>
          );
        })}
      </div>

      <div className="flex flex-col gap-0.5">
        <Toggle label="Match levels" checked={matchOn} accent="amber" onChange={onLevelMatchChange} />
        <div className="text-[9px] text-zinc-500" data-testid="blend-level-match-help">
          {LEVEL_MATCH_HELP}
        </div>
        {spccBgNote && (
          <div className="text-[9px] text-amber-300/90" data-testid="blend-spcc-bg-note">
            {spccBgNote}
          </div>
        )}
      </div>

      <div className="text-[9px] text-zinc-600 bg-zinc-900/50 rounded px-2 py-1.5">
        Blend produces a linear composite. Preview uses auto-STF for visualization.
      </div>

      {unalignedBins.length > 0 && (
        <div className="flex items-start gap-1.5 text-[10px] text-amber-300/90 bg-amber-900/15 border border-amber-700/25 rounded px-2 py-1.5">
          <AlertTriangle size={12} className="shrink-0 mt-px" />
          <span>
            {unalignedBins.map((b) => b.shortLabel).join(", ")} {unalignedBins.length === 1 ? "was" : "were"} never
            aligned; blending unregistered channels can cause color fringing. Run Align first.
          </span>
        </div>
      )}

      {disjointPairs.length > 0 && (
        <div className="flex items-start gap-1.5 text-[10px] text-amber-300/90 bg-amber-900/15 border border-amber-700/25 rounded px-2 py-1.5">
          <AlertTriangle size={12} className="shrink-0 mt-px" />
          <span>
            The selected channels cover disjoint sky regions
            {disjointPairs[0].separation_arcmin != null ? ` (~${disjointPairs[0].separation_arcmin.toFixed(1)}′ apart)` : ""}
            ; the blend will have no common signal. Check the channel assignment in step 1.
          </span>
        </div>
      )}

      {matrixError && (
        <div className="flex items-start gap-1.5 text-[10px] text-red-300/90 bg-red-900/15 border border-red-700/25 rounded px-2 py-1.5">
          <AlertTriangle size={12} className="shrink-0 mt-px" />
          <span>{matrixError}</span>
        </div>
      )}

      <RunButton
        label="Run Blend"
        runningLabel={levelProgress ?? "Blending..."}
        running={loading}
        accent="amber"
        onClick={() => trackRun(handleRunBlend())}
      />
      {weightsChanged && !loading && (
        <div className="text-[9px] text-amber-400/90" data-testid="blend-weights-changed">{BLEND_WEIGHTS_CHANGED}</div>
      )}

      <div className="flex items-center gap-2 pt-1">
        <div className="flex-1 flex items-center gap-1 text-[9px] text-zinc-600 flex-wrap">
          {activeWeights.filter((w) => w.r > 0 || w.g > 0 || w.b > 0).map((w) => {
            const bin = state.bins.find((b) => b.id === w.channelId);
            if (!bin) return null;
            const parts = [];
            if (w.r > 0) parts.push(`${(w.r * 100).toFixed(0)}%R`);
            if (w.g > 0) parts.push(`${(w.g * 100).toFixed(0)}%G`);
            if (w.b > 0) parts.push(`${(w.b * 100).toFixed(0)}%B`);
            return (
              <span key={w.channelId} className="flex items-center gap-0.5">
                <span className="w-1.5 h-1.5 rounded-full" style={{ background: bin.color }} />
                {bin.shortLabel}&rarr;{parts.join("+")}
              </span>
            );
          })}
        </div>
      </div>

      {result && (
        <div className="text-[9px] text-zinc-500">
          {result.channel_count} channels, {result.dimensions?.[0]}x{result.dimensions?.[1]}, {result.elapsed_ms}ms
        </div>
      )}
      {result?.stf_note && (
        <div className="flex items-start gap-1.5 text-[10px] text-amber-300/90 bg-amber-900/15 border border-amber-700/25 rounded px-2 py-1.5">
          <AlertTriangle size={12} className="shrink-0 mt-px" />
          <span data-testid="blend-stf-note">{result.stf_note}</span>
        </div>
      )}
      {result && (
        <BlendColumnNote
          stfLinked={result.stf_linked}
          weights={result.weights ?? []}
          balancedActive={state.blendPreset === "auto_wavelength_balanced"}
          onUseBalanced={handleAutoWavelengthBalanced}
        />
      )}
      {state.compositeReady && state.blendLevelScales && (
        <div className="text-[9px] text-zinc-500" data-testid="blend-level-summary">
          {levelMatchSummary(levelMatchEntries(state, files, state.blendLevelScales))}
        </div>
      )}
      {error && <div className="text-[9px] text-red-400">{error}</div>}

      {state.compositeReady && lPath && (
        <div className="flex flex-col gap-2 p-2 rounded-lg border border-sky-500/15 bg-sky-500/5">
          <span className="text-[10px] font-medium text-sky-300">Luminance (LRGB)</span>
          <Slider label="Lightness" value={lrgbLightness} min={0} max={1} step={0.05} accent="sky"
                  format={(v) => `${(v * 100).toFixed(0)}%`} onChange={setLrgbLightness}
                  hint="how much L replaces composite luminance" />
          <Slider label="Chrominance" value={lrgbChrominance} min={0} max={1} step={0.05} accent="sky"
                  format={(v) => `${(v * 100).toFixed(0)}%`} onChange={setLrgbChrominance}
                  hint="1.0 preserves blend colors fully" />
          <RunButton
            label={lrgbApplied ? "Re-apply Luminance" : "Apply Luminance"}
            runningLabel="Combining..."
            running={lrgbLoading}
            accent="sky"
            onClick={() => trackRun(handleApplyLrgb())}
          />
          <div className="text-[9px] text-zinc-600">
            Transfers the L channel structure onto the composite, keeping color ratios. Updates the composite cache; re-run Blend to undo.
          </div>
          {lrgbError && <div className="text-[9px] text-red-400">{lrgbError}</div>}
        </div>
      )}
    </div>
  );
}
