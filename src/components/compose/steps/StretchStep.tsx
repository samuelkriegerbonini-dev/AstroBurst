import { useState, useCallback, useEffect, useId, useRef } from "react";
import type { WizardState } from "../wizard";
import {
  autoStfBlockedReason,
  channelStretchInput,
  discardsNotice,
  rerunDiscards,
  resolveChannelPath,
  singleChannelBinId,
  starRemovalNote,
  stretchRunSummary,
  type ChannelStage,
  type CompositeOp,
  type StretchRunSummaryInput,
} from "../../../utils/wizard";
import { hasStretchBake, sameStfParams, STRETCH_COMMIT_LINE, stretchCommitState } from "../../../utils/stretchCommitState";
import { Slider, RunButton, Toggle } from "../../ui";
import { restretchComposite, renderLinearCompositePreview } from "../../../services/compose";
import { maskedStretch, applyArcsinhStretch, maskedStretchComposite, arcsinhStretchComposite, applyGhsStretch, ghsStretchComposite, removeStars, removeStarsComposite, GHS_DEFAULTS, GHS_LIMITS } from "../../../services/processing";
import type { StarRemovalResult } from "../../../services/processing";
import { getPreviewUrl } from "../../../infrastructure/tauri";
import { getOutputDir } from "../../../infrastructure/tauri";
import { useCompositeActions, useCompositePreview, useCompositeStf } from "../../../context/CompositeContext";
import { useWizardRunGuard } from "../../../context/WizardRunGuardContext";
import { WIZARD_INPUTS_CHANGED, type InputKey } from "../../../utils/wizardRunGuard";
import { useRenderActions } from "../../../context/PreviewContext";
import StfHistogram from "../StfHistogram";
import { stfTripleOf, type CompositeStfTriple } from "../../../utils/compositeStfResponse";

const HIST_RGB = [
  { key: "__composite_r", color: "#ef4444" },
  { key: "__composite_g", color: "#22c55e" },
  { key: "__composite_b", color: "#3b82f6" },
];

interface StretchStepProps {
  state: WizardState;
  onStretchChange: (mode: WizardState["stretchMode"], factor?: number, target?: number) => void;
  onMaskParams: (growth: number, protection: number) => void;
  onResult: (png: string | null, stf?: { r: ChannelStf; g: ChannelStf; b: ChannelStf }, bakedStf?: CompositeStfTriple | null) => void;
  onChannelOutput: (binId: string, stage: "starless" | "stretched", value: ChannelStage) => void;
  onCompositeOp: (op: CompositeOp) => void;
  onPreview?: (url: string, stf?: { r: ChannelStf; g: ChannelStf; b: ChannelStf }) => void;
  onStarlessComposite?: (url: string | null, stf: CompositeStfTriple) => void;
  onStarRemoval?: () => void;
}

interface ChannelStf {
  shadow: number;
  midtone: number;
  highlight: number;
}

const DEFAULT_STF: ChannelStf = { shadow: 0, midtone: 0.5, highlight: 1 };

const singleChannelInput = (input: (state: WizardState, binId: string) => string | null): InputKey => (s) => {
  const binId = singleChannelBinId(s);
  return binId ? `${binId}=${input(s, binId) ?? ""}` : "";
};

const stretchInputKey = singleChannelInput(channelStretchInput);

const starRemovalInputKey = singleChannelInput((s, binId) => resolveChannelPath(s, binId));

interface StretchRunResult {
  png_path?: string;
  fits_path?: string;
  previewUrl?: string;
  dimensions?: [number, number];
  elapsed_ms?: number;
  iterations_run?: number;
  converged?: boolean;
  stretch_factor?: number;
  channels?: StretchRunSummaryInput["channels"];
}

export default function StretchStep({ state, onStretchChange, onMaskParams, onResult, onChannelOutput, onCompositeOp, onPreview, onStarlessComposite, onStarRemoval }: StretchStepProps) {
  const {
    compositeAutoStfR, compositeAutoStfG, compositeAutoStfB,
    compositeStfR, compositeStfG, compositeStfB, compositeStfLinked,
    wizardStfR, wizardStfG, wizardStfB, wizardStfLinked,
  } = useCompositeStf();
  const { setCompositeStf, setCompositeStfLinked } = useCompositeActions();
  const { compositeVersion } = useCompositePreview();
  const { begin, beginComposite, discardLateComposite, trackRun } = useWizardRunGuard();
  const linked = compositeStfLinked;
  const { currentFileKey, publishProcessed } = useRenderActions();
  const channelBinId = state.compositeReady ? null : singleChannelBinId(state);
  const channelLabel = state.bins.find((b) => b.id === channelBinId)?.shortLabel ?? "";
  const filledBinCount = state.bins.filter((b) => b.files.length > 0).length;
  const autoStfBlocked = autoStfBlockedReason(state);
  const [loading, setLoading] = useState(false);
  const [result, setResult] = useState<StretchRunResult | null | undefined>(null);
  const [error, setError] = useState("");
  const [sharedMask, setSharedMask] = useState(true);
  const stretchModeId = useId();
  const [detectionSigma, setDetectionSigma] = useState(8.0);
  const [maxEccentricity, setMaxEccentricity] = useState(0.85);
  const [srOpen, setSrOpen] = useState(false);
  const [srSigma, setSrSigma] = useState(4.0);
  const [srGrowth, setSrGrowth] = useState(3.0);
  const [srLoading, setSrLoading] = useState(false);
  const [srResult, setSrResult] = useState<StarRemovalResult | null>(null);
  const [srError, setSrError] = useState("");
  const [ghsD, setGhsD] = useState(GHS_DEFAULTS.stretchFactor);
  const [ghsB, setGhsB] = useState(GHS_DEFAULTS.localIntensity);
  const [ghsSp, setGhsSp] = useState(GHS_DEFAULTS.symmetryPoint);
  const [ghsLp, setGhsLp] = useState(GHS_DEFAULTS.shadowProtect);
  const [ghsHp, setGhsHp] = useState(GHS_DEFAULTS.highlightProtect);
  const [stfR, setStfR] = useState<ChannelStf>(() => ({ ...wizardStfR }));
  const [stfG, setStfG] = useState<ChannelStf>(() => ({ ...wizardStfG }));
  const [stfB, setStfB] = useState<ChannelStf>(() => ({ ...wizardStfB }));
  const seededStf = useRef({ r: wizardStfR, g: wizardStfG, b: wizardStfB });

  useEffect(() => {
    const seeded = seededStf.current;
    if (sameStfParams(seeded.r, wizardStfR) && sameStfParams(seeded.g, wizardStfG) && sameStfParams(seeded.b, wizardStfB)) return;
    seededStf.current = { r: wizardStfR, g: wizardStfG, b: wizardStfB };
    setStfR({ ...wizardStfR });
    setStfG({ ...wizardStfG });
    setStfB({ ...wizardStfB });
  }, [wizardStfR, wizardStfG, wizardStfB]);

  const handleLinkedChange = useCallback((v: boolean) => {
    setCompositeStfLinked(v);
    if (v) {
      seededStf.current = { r: compositeStfR, g: compositeStfR, b: compositeStfR };
      setCompositeStf(compositeStfR, compositeStfR, compositeStfR);
      setStfG({ ...stfR });
      setStfB({ ...stfR });
    }
  }, [stfR, compositeStfR, setCompositeStf, setCompositeStfLinked]);

  const updateChannel = useCallback((ch: "r" | "g" | "b", param: keyof ChannelStf, val: number) => {
    const update = (prev: ChannelStf) => ({ ...prev, [param]: val });
    if (linked) {
      const synced = update(stfR);
      setStfR(synced);
      setStfG(synced);
      setStfB(synced);
    } else {
      if (ch === "r") setStfR(update);
      if (ch === "g") setStfG(update);
      if (ch === "b") setStfB(update);
    }
  }, [linked, stfR]);

  const handleModeChange = useCallback((mode: WizardState["stretchMode"]) => {
    onStretchChange(mode, state.stretchFactor, state.targetBackground);
  }, [state.stretchFactor, state.targetBackground, onStretchChange]);

  const handleFactorChange = useCallback((v: number) => {
    onStretchChange(state.stretchMode, v, state.targetBackground);
  }, [state.stretchMode, state.targetBackground, onStretchChange]);

  const handleTargetChange = useCallback((v: number) => {
    onStretchChange(state.stretchMode, state.stretchFactor, v);
  }, [state.stretchMode, state.stretchFactor, onStretchChange]);

  const publishChannelOutput = useCallback(async (
    runKey: string | null,
    binId: string,
    stage: "starless" | "stretched",
    inputPath: string,
    out: StretchRunResult,
    note: string,
    title: string,
  ) => {
    if (!out.fits_path) throw new Error("The command returned no FITS output for this channel");
    const previewUrl = runKey ? out.previewUrl ?? (out.png_path ? await getPreviewUrl(out.png_path) : null) : null;
    onChannelOutput(binId, stage, { path: out.fits_path, note });
    if (!runKey) return;
    const binLabel = state.bins.find((b) => b.id === binId)?.shortLabel ?? binId;
    publishProcessed(runKey, {
      fitsPath: out.fits_path,
      previewUrl,
      dimensions: out.dimensions ?? null,
      label: `Wizard ${binLabel} · ${title}`,
      kind: "wizard",
      inputPath,
    });
  }, [state.bins, onChannelOutput, publishProcessed]);

  const handleRun = useCallback(async () => {
    setLoading(true);
    setError("");
    const runKey = currentFileKey();
    const onComposite = state.compositeReady;
    const isCurrent = onComposite ? beginComposite() : begin(stretchInputKey);
    try {
      let res: StretchRunResult | undefined;
      const dir = await getOutputDir();
      const stfBundle = linked ? { r: stfR, g: stfR, b: stfR } : { r: stfR, g: stfG, b: stfB };
      if (state.stretchMode === "auto_stf" && !state.compositeReady) {
        throw new Error("Run Blend first: Auto STF re-stretch operates on the blended composite");
      }
      const binId = state.compositeReady ? null : singleChannelBinId(state);
      const input = binId ? channelStretchInput(state, binId) : null;
      if (!state.compositeReady && !input) throw new Error("No channel path found");
      let note = "";
      let title = "";

      if (state.stretchMode === "masked") {
        note = `masked stretch (target bg ${state.targetBackground.toFixed(2)})`;
        title = "Masked Stretch";
        if (state.compositeReady) {
          res = await maskedStretchComposite(dir, {
            iterations: 10,
            targetBackground: state.targetBackground,
            maskGrowth: state.maskGrowth,
            protectionAmount: state.maskProtection,
            sharedMask,
            detectionSigma,
            maxEccentricity,
          });
        } else if (input) {
          res = await maskedStretch(input, dir, {
            iterations: 10,
            targetBackground: state.targetBackground,
            maskGrowth: state.maskGrowth,
            protectionAmount: state.maskProtection,
            detectionSigma,
            maxEccentricity,
          });
        }
      } else if (state.stretchMode === "arcsinh") {
        note = `arcsinh stretch (factor ${state.stretchFactor})`;
        title = "Arcsinh Stretch";
        if (state.compositeReady) {
          res = await arcsinhStretchComposite(state.stretchFactor, dir);
        } else if (input) {
          res = await applyArcsinhStretch(input, dir, state.stretchFactor);
        }
      } else if (state.stretchMode === "ghs") {
        const ghsOptions = {
          stretchFactor: ghsD,
          localIntensity: ghsB,
          symmetryPoint: ghsSp,
          shadowProtect: ghsLp,
          highlightProtect: ghsHp,
        };
        note = `GHS stretch (D=${ghsD.toFixed(2)} b=${ghsB.toFixed(1)} SP=${ghsSp.toFixed(3)} LP=${ghsLp.toFixed(3)} HP=${ghsHp.toFixed(3)})`;
        title = "GHS Stretch";
        if (state.compositeReady) {
          res = await ghsStretchComposite(dir, ghsOptions);
        } else if (input) {
          res = await applyGhsStretch(input, dir, ghsOptions);
        }
      } else {
        res = await restretchComposite(dir, stfBundle.r, stfBundle.g, stfBundle.b, undefined, true, linked);
      }

      if (!isCurrent()) {
        if (onComposite) discardLateComposite();
        throw new Error(WIZARD_INPUTS_CHANGED);
      }

      if (state.compositeReady) {
        const url = res?.png_path ? await getPreviewUrl(res.png_path) : res?.previewUrl ?? null;
        if (url) onResult(url, stfBundle, state.stretchMode === "auto_stf" ? { ...stfBundle, linked } : null);
      } else if (binId && input && res) {
        await publishChannelOutput(runKey, binId, "stretched", input, res, note, title);
      }

      setResult(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [state, stfR, stfG, stfB, linked, ghsD, ghsB, ghsSp, ghsLp, ghsHp, sharedMask, detectionSigma, maxEccentricity, onResult, currentFileKey, publishChannelOutput, begin, beginComposite, discardLateComposite]);

  const handleRemoveStars = useCallback(async () => {
    setSrLoading(true);
    setSrError("");
    const runKey = currentFileKey();
    const onComposite = state.compositeReady;
    const isCurrent = onComposite ? beginComposite() : begin(starRemovalInputKey);
    try {
      const dir = await getOutputDir();
      const opts = { detectionSigma: srSigma, growthFactor: srGrowth };
      if (state.compositeReady) {
        const res = await removeStarsComposite(dir, opts, compositeStfLinked);
        if (!isCurrent()) {
          discardLateComposite();
          throw new Error(WIZARD_INPUTS_CHANGED);
        }
        setSrResult(res);
        onCompositeOp({ kind: "starRemoval", sigma: srSigma, growth: srGrowth });
        const recomputed = stfTripleOf(res);
        const stf = recomputed ?? { r: compositeStfR, g: compositeStfG, b: compositeStfB, linked: compositeStfLinked };
        const url = await renderLinearCompositePreview(dir, stf, stf.linked).catch((e) => {
          console.error("[AstroBurst] Starless composite re-stretch failed:", e);
          return res.previewUrl ?? null;
        });
        if (recomputed) onStarlessComposite?.(url, recomputed);
        else if (url) onPreview?.(url);
        onStarRemoval?.();
        return;
      }
      const binId = singleChannelBinId(state);
      const input = binId ? resolveChannelPath(state, binId) : null;
      if (!binId || !input) throw new Error("No channel path found");
      const res = await removeStars(input, dir, opts);
      if (!isCurrent()) throw new Error(WIZARD_INPUTS_CHANGED);
      setSrResult(res);
      await publishChannelOutput(runKey, binId, "starless", input, res, starRemovalNote(srSigma, srGrowth), "Starless");
    } catch (e) {
      setSrError(e instanceof Error ? e.message : String(e));
    } finally {
      setSrLoading(false);
    }
  }, [state, srSigma, srGrowth, compositeStfR, compositeStfG, compositeStfB, compositeStfLinked, onPreview, onStarlessComposite, onStarRemoval, onCompositeOp, currentFileKey, publishChannelOutput, begin, beginComposite, discardLateComposite]);

  const handleResetStf = useCallback(() => {
    const autoR = (compositeAutoStfR ?? DEFAULT_STF) as ChannelStf;
    const autoG = (compositeAutoStfG ?? compositeAutoStfR ?? DEFAULT_STF) as ChannelStf;
    const autoB = (compositeAutoStfB ?? compositeAutoStfR ?? DEFAULT_STF) as ChannelStf;
    setStfR({ ...autoR });
    setStfG({ ...autoG });
    setStfB({ ...autoB });
    setResult(null);
  }, [compositeAutoStfR, compositeAutoStfG, compositeAutoStfB]);

  const isSaturated = state.compositeReady && (state.wbR > 1.3 || state.wbG > 1.3 || state.wbB > 1.3);

  const hasBake = hasStretchBake(state);
  const committedStf = hasBake ? state.bakedStf : { r: wizardStfR, g: wizardStfG, b: wizardStfB, linked: wizardStfLinked };
  const sliderStf = linked ? { r: stfR, g: stfR, b: stfR, linked } : { r: stfR, g: stfG, b: stfB, linked };
  const commitState = stretchCommitState(committedStf, sliderStf, hasBake, !!state.completedSteps.adjust);
  const commitLine = state.stretchMode === "auto_stf" && state.compositeReady ? STRETCH_COMMIT_LINE[commitState] : null;
  const discards = discardsNotice("Apply stretch", rerunDiscards(state, "stretch"));

  const ghsInput = channelBinId ? channelStretchInput(state, channelBinId) : null;
  const histogramVersion = state.compositeReady ? compositeVersion : undefined;
  const ghsHistogramChannels = state.compositeReady
    ? HIST_RGB
    : ghsInput
      ? [{ key: ghsInput, color: state.bins.find((b) => b.id === channelBinId)?.color ?? "#f59e0b" }]
      : [];

  const channelSuffix = channelLabel ? ` · ${channelLabel}` : "";
  const runLabel =
    state.stretchMode === "masked"
      ? `Apply Masked Stretch${channelSuffix}`
      : state.stretchMode === "arcsinh"
        ? `Apply Arcsinh Stretch${channelSuffix}`
        : state.stretchMode === "ghs"
          ? `Apply GHS Stretch${channelSuffix}`
          : state.compositeReady
            ? "Apply stretch"
            : "Apply Auto STF";

  return (
    <div className="flex flex-col gap-3 p-3">
      {state.compositeReady && (
        <div className="text-[10px] text-emerald-400/70 bg-emerald-500/5 border border-emerald-500/10 rounded-md px-2 py-1.5">
          Operating on blended composite (R/G/B cached). {state.stretchMode === "auto_stf" ? "Adjust STF params to re-stretch." : "Stretch applies per-channel."}
        </div>
      )}

      {channelLabel && (
        <div className="text-[10px] text-amber-400/80 bg-amber-500/5 border border-amber-500/10 rounded-md px-2 py-1.5">
          No blended composite: Star Removal and Stretch apply to the {channelLabel} channel only, and Export uses the result for that channel.
          {filledBinCount > 1 ? " Run Blend to process the colour composite." : ""}
        </div>
      )}

      {isSaturated && (
        <div className="text-[10px] text-amber-400/90 bg-amber-500/10 border border-amber-500/20 rounded-md px-2 py-1.5">
          WB factors &gt; 1.3 detected (R={state.wbR.toFixed(2)} G={state.wbG.toFixed(2)} B={state.wbB.toFixed(2)}). Consider reducing factors in Color Balance.
        </div>
      )}

      <div className="flex flex-col gap-2 p-2 rounded-lg border border-violet-500/15 bg-violet-500/5">
        <button
          onClick={() => setSrOpen((v) => !v)}
          className="flex items-center justify-between text-[10px] font-medium text-violet-300 hover:text-violet-200 transition-colors"
        >
          <span>Star Removal (experimental)</span>
          <span className="text-zinc-600">{srOpen ? "−" : "+"}</span>
        </button>
        {srOpen && (
          <>
            <Slider label="Detection Sigma" value={srSigma} min={2} max={10} step={0.5} accent="violet"
                    format={(v) => `${v.toFixed(1)}σ`} onChange={setSrSigma}
                    hint="lower = more stars removed" />
            <Slider label="Mask Growth" value={srGrowth} min={1} max={8} step={0.25} accent="violet"
                    format={(v) => `${v.toFixed(2)}x FWHM`} onChange={setSrGrowth}
                    hint="covers halos, may eat nebula if too high" />
            <RunButton
              label={state.compositeReady ? "Remove Stars from Composite" : `Remove Stars${channelSuffix}`}
              runningLabel="Removing stars..."
              running={srLoading}
              disabled={loading}
              accent="violet"
              onClick={() => trackRun(handleRemoveStars())}
            />
            {srResult && (
              <div className="text-[9px] text-zinc-500">
                {srResult.stars_masked} stars removed, {(srResult.mask_coverage * 100).toFixed(1)}% masked, {srResult.elapsed_ms}ms.
                Stars layer saved separately{srResult.stars_fits_path ? " (FITS)" : ""}.
              </div>
            )}
            <div className="text-[9px] text-zinc-600">
              {state.compositeReady
                ? "Classic detection + inpaint on linear data; the composite cache becomes starless, so stretches below apply to it. Re-run Blend to restore stars."
                : `Classic detection + inpaint on the linear ${channelLabel} channel; stretches below apply to the starless result until an earlier step changes the channel.`}
              {" "}Big saturated stars and diffraction spikes may leave residue.
            </div>
            {srError && <div className="text-[9px] text-red-400">{srError}</div>}
          </>
        )}
      </div>

      <div className="flex items-center justify-between">
        <label htmlFor={stretchModeId} className="text-xs text-zinc-400">Stretch Mode</label>
        <select id={stretchModeId} value={state.stretchMode} onChange={(e) => handleModeChange(e.target.value as WizardState["stretchMode"])} className="ab-select">
          <option value="masked">Masked Stretch (star-protected)</option>
          <option value="arcsinh">Arcsinh Stretch</option>
          <option value="ghs">GHS (Generalized Hyperbolic)</option>
          <option value="auto_stf" disabled={autoStfBlocked !== null}>
            {autoStfBlocked ? "Auto STF (needs a blended composite)" : "Auto STF"}
          </option>
        </select>
      </div>

      {state.stretchMode === "masked" && (
        <div className="flex flex-col gap-2">
          <Slider label="Target Background" value={state.targetBackground} min={0.05} max={0.5} step={0.01} accent="amber"
                  format={(v) => v.toFixed(2)} onCommit={handleTargetChange} />
          <Slider label="Mask Growth" value={state.maskGrowth} min={0.5} max={10.0} step={0.1} accent="rose"
                  format={(v) => `${v.toFixed(1)}x FWHM`} onCommit={(v) => onMaskParams(v, state.maskProtection)} />
          <Slider label="Star Protection" value={state.maskProtection} min={0.0} max={1.0} step={0.01} accent="rose"
                  format={(v) => `${(v * 100).toFixed(0)}%`} onCommit={(v) => onMaskParams(state.maskGrowth, v)} />
          <Slider label="Detection Sigma" value={detectionSigma} min={3} max={15} step={0.5} accent="rose"
                  format={(v) => `${v.toFixed(1)}σ`} onChange={setDetectionSigma}
                  hint="higher = only strong stars masked" />
          <Slider label="Max Eccentricity" value={maxEccentricity} min={0.5} max={1.0} step={0.01} accent="rose"
                  format={(v) => v.toFixed(2)} onChange={setMaxEccentricity}
                  hint="lower = reject elongated blobs" />
          {state.compositeReady && (
            <Toggle label="Shared star mask" checked={sharedMask} accent="rose" onChange={setSharedMask} />
          )}
          <div className="text-[9px] text-zinc-600">
            Star mask protects bright stars during the stretch.
          </div>
        </div>
      )}

      {state.stretchMode === "arcsinh" && (
        <Slider label="Stretch Factor" value={state.stretchFactor} min={1} max={500} step={1} accent="amber"
                format={(v) => `${v}`} onCommit={handleFactorChange} />
      )}

      {state.stretchMode === "ghs" && (
        <div className="flex flex-col gap-2">
          {ghsHistogramChannels.length > 0 && <StfHistogram channels={ghsHistogramChannels} symmetryPoint={ghsSp} version={histogramVersion} />}
          <Slider label="Stretch (D)" value={ghsD} {...GHS_LIMITS.stretchFactor} accent="amber"
                  format={(v) => v.toFixed(2)} onChange={setGhsD} />
          <Slider label="Local Intensity (b)" value={ghsB} {...GHS_LIMITS.localIntensity} accent="amber"
                  format={(v) => v.toFixed(1)} onChange={setGhsB} />
          <Slider label="Symmetry Point (SP)" value={ghsSp} {...GHS_LIMITS.symmetryPoint} accent="amber"
                  format={(v) => v.toFixed(3)}
                  onChange={(v) => {
                    setGhsSp(v);
                    if (ghsLp > v) setGhsLp(v);
                    if (ghsHp < v) setGhsHp(v);
                  }} />
          <Slider label="Shadow Protect (LP)" value={ghsLp} {...GHS_LIMITS.shadowProtect} accent="amber"
                  format={(v) => v.toFixed(3)} onChange={(v) => setGhsLp(Math.min(v, ghsSp))} />
          <Slider label="Highlight Protect (HP)" value={ghsHp} {...GHS_LIMITS.highlightProtect} accent="amber"
                  format={(v) => v.toFixed(3)} onChange={(v) => setGhsHp(Math.max(v, ghsSp))} />
          <div className="text-[9px] text-zinc-600">
            On linear data set SP near the background (often 0.002 to 0.02), then raise D; an SP above the faint signal leaves it black.
            b below 0 lifts faint signal hardest (b = -1 is logarithmic), b = 0 is exponential, b above 0 focuses contrast near SP.
            LP and HP keep shadows and highlights linear.
          </div>
        </div>
      )}

      {state.stretchMode === "auto_stf" && state.compositeReady && (
        <>
          <Toggle label="Link channels" checked={linked} accent="amber" onChange={handleLinkedChange} />

          {linked ? (
            <div className="flex flex-col gap-2">
              <StfHistogram channels={HIST_RGB} shadow={stfR.shadow} midtone={stfR.midtone} highlight={stfR.highlight} version={histogramVersion} />
              <Slider label="Shadow" value={stfR.shadow} min={0} max={0.5} step={0.0001} accent="amber"
                      format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("r", "shadow", v)} />
              <Slider label="Midtone" value={stfR.midtone} min={0.0001} max={1} step={0.0001} scale="log" accent="amber"
                      format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("r", "midtone", v)} />
              <Slider label="Highlight" value={stfR.highlight} min={0.5} max={1} step={0.001} accent="amber"
                      format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("r", "highlight", v)} />
            </div>
          ) : (
            <div className="flex flex-col gap-3">
              <div className="flex flex-col gap-1.5">
                <span className="text-[10px] font-medium text-red-400">R Channel</span>
                <StfHistogram channels={[HIST_RGB[0]]} shadow={stfR.shadow} midtone={stfR.midtone} highlight={stfR.highlight} height={32} version={histogramVersion} />
                <Slider label="Shadow" value={stfR.shadow} min={0} max={0.5} step={0.0001} accent="red"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("r", "shadow", v)} />
                <Slider label="Midtone" value={stfR.midtone} min={0.0001} max={1} step={0.0001} scale="log" accent="red"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("r", "midtone", v)} />
                <Slider label="Highlight" value={stfR.highlight} min={0.5} max={1} step={0.001} accent="red"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("r", "highlight", v)} />
              </div>
              <div className="flex flex-col gap-1.5">
                <span className="text-[10px] font-medium text-green-400">G Channel</span>
                <StfHistogram channels={[HIST_RGB[1]]} shadow={stfG.shadow} midtone={stfG.midtone} highlight={stfG.highlight} height={32} version={histogramVersion} />
                <Slider label="Shadow" value={stfG.shadow} min={0} max={0.5} step={0.0001} accent="green"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("g", "shadow", v)} />
                <Slider label="Midtone" value={stfG.midtone} min={0.0001} max={1} step={0.0001} scale="log" accent="green"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("g", "midtone", v)} />
                <Slider label="Highlight" value={stfG.highlight} min={0.5} max={1} step={0.001} accent="green"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("g", "highlight", v)} />
              </div>
              <div className="flex flex-col gap-1.5">
                <span className="text-[10px] font-medium text-blue-400">B Channel</span>
                <StfHistogram channels={[HIST_RGB[2]]} shadow={stfB.shadow} midtone={stfB.midtone} highlight={stfB.highlight} height={32} version={histogramVersion} />
                <Slider label="Shadow" value={stfB.shadow} min={0} max={0.5} step={0.0001} accent="blue"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("b", "shadow", v)} />
                <Slider label="Midtone" value={stfB.midtone} min={0.0001} max={1} step={0.0001} scale="log" accent="blue"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("b", "midtone", v)} />
                <Slider label="Highlight" value={stfB.highlight} min={0.5} max={1} step={0.001} accent="blue"
                        format={(v) => v.toFixed(4)} onChange={(v) => updateChannel("b", "highlight", v)} />
              </div>
            </div>
          )}
        </>
      )}

      {state.stretchMode === "auto_stf" && autoStfBlocked && (
        <div className="text-[10px] text-amber-400/80">
          {autoStfBlocked}
        </div>
      )}

      {commitLine && (
        <div className={`text-[10px] ${commitState === "changed" ? "text-amber-400/90" : "text-zinc-400"}`}>{commitLine}</div>
      )}
      {discards && !loading && <div className="text-[9px] text-amber-400/80">{discards}</div>}

      <div className="flex items-center gap-2">
        <div className="flex-1">
          <RunButton
            label={runLabel}
            runningLabel="Stretching..."
            running={loading}
            disabled={srLoading || (state.stretchMode === "auto_stf" && autoStfBlocked !== null)}
            accent="amber"
            onClick={() => trackRun(handleRun())}
          />
        </div>
        {state.stretchMode === "auto_stf" && state.compositeReady && (
          <button
            onClick={handleResetStf}
            disabled={loading || srLoading}
            className="px-2.5 py-1.5 rounded-md text-[10px] font-medium bg-zinc-800/60 text-zinc-400 hover:text-zinc-200 hover:bg-zinc-700/60 transition-all disabled:opacity-40"
          >
            Reset to Auto STF
          </button>
        )}
      </div>

      {result && (
        <div className="text-[9px] text-zinc-500">
          {stretchRunSummary(result)}
        </div>
      )}
      {error && <div className="text-[9px] text-red-400">{error}</div>}
    </div>
  );
}
