import { useState, useCallback, useId, useMemo, useEffect, useRef, useSyncExternalStore, lazy, Suspense } from "react";
import { Loader2, AlertTriangle } from "lucide-react";
import type { WizardState } from "../wizard";
import { autoWbErrorText, isNarrowbandWorkflow, scnrAutoEnable, spccBlockReason, spccInputs, type CompositeOp, type FilterDetectionRef } from "../../../utils/wizard";
import type { ProcessedFile } from "../../../shared/types";
import { Slider, RunButton, Toggle } from "../../ui";
import { calibrateAndScnr, computeAutoWb, resetWb } from "../../../services/compose";
import { getPreviewUrl } from "../../../infrastructure/tauri/client";
import { getOutputDir } from "../../../infrastructure/tauri";
import { wbSliderBounds, wbFactorsOutOfRange, WB_APPLY_MIN, WB_APPLY_MAX } from "../../../utils/whiteBalanceRange";
import { spccLevelNote } from "../../../utils/levelMatch";
import { spccWavelengths } from "../../../utils/spccWavelengths";
import { solvedWcsVersion, spccSolvedWcsPath, spccWcsSource, subscribeSolvedWcs } from "../../../utils/solvedWcs";
import { stfTripleOf, wbStretchNote, type CompositeStfTriple } from "../../../utils/compositeStfResponse";
import { useCompositeStf } from "../../../context/CompositeContext";
import { useWizardRunGuard } from "../../../context/WizardRunGuardContext";
import { WIZARD_INPUTS_CHANGED } from "../../../utils/wizardRunGuard";

const SpccPanel = lazy(() => import("../SpccPanel"));

interface ColorBalanceStepProps {
  state: WizardState;
  doneFiles: ProcessedFile[];
  filterDetections?: FilterDetectionRef[];
  onWbChange: (mode: WizardState["wbMode"], r?: number, g?: number, b?: number) => void;
  onSpccFactors: (factors: { r: number; g: number; b: number }) => void;
  onScnrChange: (enabled: boolean, amount?: number, method?: string, preserveLuminance?: boolean) => void;
  onResult: (png: string | null, stf?: CompositeStfTriple) => void;
  onCompositeOp: (op: CompositeOp) => void;
}

export default function ColorBalanceStep({ state, doneFiles, filterDetections, onWbChange, onSpccFactors, onScnrChange, onResult, onCompositeOp }: ColorBalanceStepProps) {
  const narrowband = useMemo(() => isNarrowbandWorkflow(state.bins, state.blendPreset, filterDetections), [state.bins, state.blendPreset, filterDetections]);
  const spccBlocked = useMemo(() => spccBlockReason(state, doneFiles, filterDetections), [state, doneFiles, filterDetections]);
  const levelNote = useMemo(() => spccLevelNote(state), [state]);
  const wavelengths = useMemo(() => spccWavelengths(state, doneFiles), [state, doneFiles]);
  useSyncExternalStore(subscribeSolvedWcs, solvedWcsVersion, solvedWcsVersion);
  const wcsSource = spccWcsSource(state);
  const { compositeStfLinked } = useCompositeStf();
  const { beginComposite, discardLateComposite, trackRun } = useWizardRunGuard();

  const [localR, setLocalR] = useState(state.wbR);
  const [localG, setLocalG] = useState(state.wbG);
  const [localB, setLocalB] = useState(state.wbB);
  const [loading, setLoading] = useState(false);
  const wbModeId = useId();
  const scnrMethodId = useId();
  const [autoLoading, setAutoLoading] = useState(false);
  const [refChannel, setRefChannel] = useState<string | null>(null);
  const [emptyChannels, setEmptyChannels] = useState<string[]>([]);
  const [error, setError] = useState("");
  const [elapsed, setElapsed] = useState<number | null>(null);
  const [scnrApplied, setScnrApplied] = useState(false);
  const [stretchNote, setStretchNote] = useState<string | null>(null);

  const [scnrMethod, setScnrMethod] = useState<"average" | "maximum">(state.scnrMethod);
  const [preserveLum, setPreserveLum] = useState(state.scnrPreserveLuminance);

  const defaultsSet = useRef(false);

  const spccPaths = spccInputs(state);
  const rPath = spccPaths.r?.path ?? null;
  const gPath = spccPaths.g?.path ?? null;
  const bPath = spccPaths.b?.path ?? null;

  useEffect(() => {
    if (defaultsSet.current || !state.compositeReady) return;
    defaultsSet.current = true;
    if (scnrAutoEnable(narrowband, spccBlocked) && !state.scnrEnabled) {
      onScnrChange(true, 0.8, "average", false);
    }
  }, [state.compositeReady, narrowband, spccBlocked, state.scnrEnabled, onScnrChange]);

  const onWbChangeRef = useRef(onWbChange);
  onWbChangeRef.current = onWbChange;
  const spccBlockedRef = useRef(spccBlocked);
  spccBlockedRef.current = spccBlocked;

  useEffect(() => {
    if (state.wbMode !== "auto" || !state.compositeReady) return;
    let cancelled = false;
    setAutoLoading(true);
    setError("");
    computeAutoWb()
      .then((res) => {
        if (cancelled) return;
        const r = Math.round(res.r_factor * 100) / 100;
        const g = Math.round(res.g_factor * 100) / 100;
        const b = Math.round(res.b_factor * 100) / 100;
        setLocalR(r);
        setLocalG(g);
        setLocalB(b);
        setRefChannel(res.ref_channel ?? null);
        setEmptyChannels(res.empty_channels ?? []);
        onWbChangeRef.current("auto", r, g, b);
      })
      .catch((e) => {
        if (cancelled) return;
        setEmptyChannels([]);
        setRefChannel(null);
        setError(`Auto WB failed: ${autoWbErrorText(e instanceof Error ? e.message : String(e), spccBlockedRef.current === null)}`);
      })
      .finally(() => { if (!cancelled) setAutoLoading(false); });
    return () => { cancelled = true; };
  }, [state.wbMode, state.compositeReady]);

  const { min: sliderMin, max: sliderMax } = useMemo(
    () => wbSliderBounds(localR, localG, localB),
    [localR, localG, localB],
  );
  const outOfRange = useMemo(
    () => wbFactorsOutOfRange(localR, localG, localB),
    [localR, localG, localB],
  );

  const handleModeChange = useCallback((mode: WizardState["wbMode"]) => {
    setEmptyChannels([]);
    setRefChannel(null);
    onWbChange(mode, localR, localG, localB);
  }, [onWbChange, localR, localG, localB]);

  const handleManualChange = useCallback((axis: "r" | "g" | "b", val: number) => {
    const nr = axis === "r" ? val : localR;
    const ng = axis === "g" ? val : localG;
    const nb = axis === "b" ? val : localB;
    if (axis === "r") setLocalR(val);
    if (axis === "g") setLocalG(val);
    if (axis === "b") setLocalB(val);
    setEmptyChannels([]);
    onWbChange("manual", nr, ng, nb);
  }, [localR, localG, localB, onWbChange]);

  const handleSpccFactors = useCallback((r: number, g: number, b: number) => {
    onSpccFactors({ r, g, b });
  }, [onSpccFactors]);

  useEffect(() => {
    if (state.wbMode !== "spcc" || state.spccFactors === null) return;
    setLocalR(state.wbR);
    setLocalG(state.wbG);
    setLocalB(state.wbB);
  }, [state.wbMode, state.spccFactors, state.wbR, state.wbG, state.wbB]);

  const handleToggleScnr = useCallback((val: boolean) => {
    onScnrChange(val, state.scnrAmount, scnrMethod, preserveLum);
  }, [state.scnrAmount, scnrMethod, preserveLum, onScnrChange]);

  const handleAmountChange = useCallback((val: number) => {
    onScnrChange(state.scnrEnabled, val, scnrMethod, preserveLum);
  }, [state.scnrEnabled, scnrMethod, preserveLum, onScnrChange]);

  const handleMethodChange = useCallback((val: string) => {
    const m = val as "average" | "maximum";
    setScnrMethod(m);
    onScnrChange(state.scnrEnabled, state.scnrAmount, m, preserveLum);
  }, [state.scnrEnabled, state.scnrAmount, preserveLum, onScnrChange]);

  const handlePreserveLumChange = useCallback((val: boolean) => {
    setPreserveLum(val);
    onScnrChange(state.scnrEnabled, state.scnrAmount, scnrMethod, val);
  }, [state.scnrEnabled, state.scnrAmount, scnrMethod, onScnrChange]);

  const wbDisabled = state.wbMode === "none";
  const appliedR = wbDisabled ? 1.0 : localR;
  const appliedG = wbDisabled ? 1.0 : localG;
  const appliedB = wbDisabled ? 1.0 : localB;

  const handleApply = useCallback(async () => {
    setLoading(true);
    setError("");
    setElapsed(null);
    const isCurrent = beginComposite();
    try {
      const dir = await getOutputDir();
      const scnr = state.scnrEnabled
        ? { enabled: true, method: scnrMethod, amount: state.scnrAmount, preserveLuminance: preserveLum }
        : undefined;
      const res = await calibrateAndScnr(dir, appliedR, appliedG, appliedB, scnr, compositeStfLinked);
      if (!isCurrent()) {
        discardLateComposite();
        throw new Error(WIZARD_INPUTS_CHANGED);
      }
      onCompositeOp({
        kind: "colorBalance",
        mode: state.wbMode,
        r: appliedR,
        g: appliedG,
        b: appliedB,
        scnr: res.scnr_applied && scnr ? { method: scnr.method, amount: scnr.amount } : null,
      });
      setScnrApplied(res.scnr_applied);
      setStretchNote(wbStretchNote(res.blend_stf_linked ?? compositeStfLinked, [appliedR, appliedG, appliedB]));
      if (res?.png_path) {
        const url = await getPreviewUrl(res.png_path);
        onResult(url, stfTripleOf(res) ?? undefined);
      }
      if (res?.elapsed_ms) setElapsed(res.elapsed_ms);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [appliedR, appliedG, appliedB, state.wbMode, state.scnrEnabled, state.scnrAmount, scnrMethod, preserveLum, compositeStfLinked, onResult, onCompositeOp, beginComposite, discardLateComposite]);

  const handleReset = useCallback(async () => {
    setLoading(true);
    setError("");
    const isCurrent = beginComposite();
    try {
      const res = await resetWb(await getOutputDir(), compositeStfLinked);
      if (!isCurrent()) {
        discardLateComposite();
        throw new Error(WIZARD_INPUTS_CHANGED);
      }
      setLocalR(1.0);
      setLocalG(1.0);
      setLocalB(1.0);
      setEmptyChannels([]);
      setElapsed(null);
      setScnrApplied(false);
      setStretchNote(null);
      onWbChange("manual", 1.0, 1.0, 1.0);
      onCompositeOp({ kind: "resetColorBalance" });
      if (res?.png_path) {
        const url = await getPreviewUrl(res.png_path);
        onResult(url, stfTripleOf(res) ?? undefined);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [compositeStfLinked, onResult, onWbChange, onCompositeOp, beginComposite, discardLateComposite]);

  const isFactorsNeutral = appliedR === 1.0 && appliedG === 1.0 && appliedB === 1.0;

  return (
    <div className="flex flex-col gap-3 p-3">
      <div className="flex items-center gap-2">
        <span className={`px-1.5 py-0.5 rounded text-[9px] font-bold uppercase tracking-wider ${
          narrowband
            ? "bg-amber-500/15 text-amber-400 ring-1 ring-amber-500/30"
            : "bg-emerald-500/15 text-emerald-400 ring-1 ring-emerald-500/30"
        }`}>
          {narrowband ? "Narrowband" : "Broadband"}
        </span>
      </div>

      {!state.compositeReady && (
        <div className="text-[10px] text-amber-400/70 bg-amber-500/5 border border-amber-500/10 rounded-md px-2 py-1.5">
          Run Blend first to create a composite before adjusting color balance.
        </div>
      )}

      {state.compositeReady && (
        <div className="text-[10px] text-cyan-400/70 bg-cyan-500/5 border border-cyan-500/10 rounded-md px-2 py-1.5">
          Operating on blended composite (R/G/B cached). Adjust factors and apply.
        </div>
      )}

      <div className="flex items-center justify-between">
        <label htmlFor={wbModeId} className="text-xs text-zinc-400">White Balance</label>
        <select id={wbModeId} value={state.wbMode} onChange={(e) => handleModeChange(e.target.value as WizardState["wbMode"])} className="ab-select">
          <option value="auto">Auto (Stability)</option>
          <option value="spcc" disabled={spccBlocked !== null}>
            {spccBlocked ? "SPCC (broadband RGB only)" : "SPCC (blackbody approximation)"}
          </option>
          <option value="manual">Manual</option>
          <option value="none">None</option>
        </select>
      </div>

      {spccBlocked && (
        <div className="text-[9px] text-zinc-500 -mt-2">{spccBlocked}</div>
      )}

      {(state.wbMode === "manual" || state.wbMode === "auto") && (
        <div className="flex flex-col gap-2 pl-2">
          {state.wbMode === "auto" && autoLoading && (
            <div className="flex items-center gap-2 text-[10px] text-cyan-400/90">
              <Loader2 size={10} className="animate-spin" />
              Computing stability-based WB...
            </div>
          )}
          {state.wbMode === "auto" && !autoLoading && refChannel && (
            <div className="text-[9px] text-zinc-500">
              Reference channel: {refChannel} (lowest MAD/median)
            </div>
          )}
          {emptyChannels.length > 0 && (
            <div className="flex items-start gap-2 text-[10px] text-amber-400/90 bg-amber-500/10 border border-amber-500/20 rounded-md px-2 py-1.5">
              <AlertTriangle size={12} className="shrink-0 mt-0.5" />
              <span>
                No usable signal in {emptyChannels.join(", ")}. Those factors stay at 1.00:
                an empty channel cannot be recovered by scaling. Check the blend inputs.
              </span>
            </div>
          )}
          {outOfRange.length > 0 && (
            <div className="flex items-start gap-2 text-[10px] text-red-400/90 bg-red-500/10 border border-red-500/20 rounded-md px-2 py-1.5">
              <AlertTriangle size={12} className="shrink-0 mt-0.5" />
              <span>
                Factor for {outOfRange.join(", ")} is outside the applicable range
                [{WB_APPLY_MIN}, {WB_APPLY_MAX}] and will be rejected on apply.
              </span>
            </div>
          )}
          <Slider label="R" value={localR} min={sliderMin} max={sliderMax} step={0.01} accent="red"
                  format={(v) => v.toFixed(2)} onCommit={(v) => handleManualChange("r", v)} />
          <Slider label="G" value={localG} min={sliderMin} max={sliderMax} step={0.01} accent="green"
                  format={(v) => v.toFixed(2)} onCommit={(v) => handleManualChange("g", v)} />
          <Slider label="B" value={localB} min={sliderMin} max={sliderMax} step={0.01} accent="blue"
                  format={(v) => v.toFixed(2)} onCommit={(v) => handleManualChange("b", v)} />
        </div>
      )}

      {state.wbMode === "spcc" && !spccBlocked && rPath && gPath && bPath && (
        <Suspense fallback={<div className="flex items-center gap-2 py-4 text-zinc-600 text-xs"><Loader2 size={12} className="animate-spin" /> Loading SPCC...</div>}>
          <SpccPanel
            rPath={rPath}
            gPath={gPath}
            bPath={bPath}
            wcsPath={spccSolvedWcsPath(state, wcsSource)}
            wcsReason={wcsSource.reason}
            headerWcs={wcsSource.header}
            wavelengthsNm={wavelengths.nm}
            onFactorsReady={handleSpccFactors}
          />
        </Suspense>
      )}

      {levelNote && <div className="text-[9px] text-zinc-500">{levelNote}</div>}

      {state.wbMode === "spcc" && !spccBlocked && (!rPath || !gPath || !bPath) && (
        <div className="text-[10px] text-amber-400/80 py-2">
          SPCC needs R/G/B channels assigned and processed.
        </div>
      )}

      {state.wbMode === "none" && (
        <div className="text-[10px] text-zinc-500 py-1">
          White balance disabled. Factors will not be applied.
        </div>
      )}

      <div className="border-t border-zinc-800/30 pt-3 mt-1">
        <Toggle
          label="SCNR (Green Excess Reduction)"
          checked={state.scnrEnabled}
          accent="cyan"
          onChange={handleToggleScnr}
        />
      </div>

      {narrowband && state.scnrEnabled && (
        <div className="flex items-start gap-2 text-[10px] text-amber-400/90 bg-amber-500/10 border border-amber-500/20 rounded-md px-2 py-1.5">
          <AlertTriangle size={12} className="shrink-0 mt-0.5" />
          <span>
            SCNR removes green channel excess. In narrowband data, green carries real
            emission signal (Ha/SII/OIII depending on mapping). Enable only for blend
            matrix artifacts, not data-inherent green.
          </span>
        </div>
      )}

      {state.scnrEnabled && (
        <div className="flex flex-col gap-2 pl-2">
          <div className="flex items-center justify-between">
            <label htmlFor={scnrMethodId} className="text-xs text-zinc-400">Method</label>
            <select id={scnrMethodId} value={scnrMethod} onChange={(e) => handleMethodChange(e.target.value)} className="ab-select">
              <option value="average">Average Neutral</option>
              <option value="maximum">Maximum Neutral</option>
            </select>
          </div>
          <Slider
            label="Amount"
            value={state.scnrAmount}
            min={0}
            max={1}
            step={0.05}
            accent="cyan"
            format={(v) => `${(v * 100).toFixed(0)}%`}
            onCommit={handleAmountChange}
          />
          <Toggle
            label="Preserve Brightness (redistributes to R/B)"
            checked={preserveLum}
            accent="cyan"
            onChange={handlePreserveLumChange}
          />
          {narrowband && preserveLum && (
            <div className="flex items-start gap-2 text-[10px] text-amber-400/70 bg-amber-500/5 border border-amber-500/10 rounded-md px-2 py-1.5">
              <AlertTriangle size={10} className="shrink-0 mt-0.5" />
              <span>
                Preserve brightness redistributes removed green intensity to R and B.
                This may create color shifts that don't reflect actual emission spectra.
              </span>
            </div>
          )}
        </div>
      )}

      {state.compositeReady && (state.wbMode !== "none" || state.scnrEnabled) && (
        <div className="flex items-center gap-2">
          <div className="flex-1">
            <RunButton
              label={
                wbDisabled && state.scnrEnabled
                  ? "Apply SCNR (white balance off)"
                  : isFactorsNeutral && !state.scnrEnabled
                    ? "Apply Color Balance (neutral)"
                    : `Apply Color Balance (R=${appliedR.toFixed(2)} G=${appliedG.toFixed(2)} B=${appliedB.toFixed(2)}${state.scnrEnabled ? " + SCNR" : ""})`
              }
              runningLabel="Applying..."
              running={loading}
              disabled={state.wbMode === "spcc" && spccBlocked !== null}
              accent="cyan"
              onClick={() => trackRun(handleApply())}
            />
          </div>
          {!isFactorsNeutral && (
            <button
              onClick={() => trackRun(handleReset())}
              disabled={loading}
              className="px-2.5 py-1.5 rounded-md text-[10px] font-medium bg-zinc-800/60 text-zinc-400 hover:text-zinc-200 hover:bg-zinc-700/60 transition-all disabled:opacity-40"
            >
              Reset
            </button>
          )}
        </div>
      )}

      {elapsed !== null && (
        <div className="text-[9px] text-zinc-500">
          {elapsed}ms{scnrApplied ? " | SCNR applied" : ""}
        </div>
      )}
      {stretchNote && (
        <div data-testid="wb-stretch-note" className="text-[9px] text-amber-400/90">{stretchNote}</div>
      )}
      {error && <div className="text-[9px] text-red-400">{error}</div>}

      <div className="text-[9px] text-zinc-600 pt-1 border-t border-zinc-800/30">
        Current factors: R={state.wbR.toFixed(3)} G={state.wbG.toFixed(3)} B={state.wbB.toFixed(3)}
        {state.scnrEnabled && ` | SCNR ${(state.scnrAmount * 100).toFixed(0)}% ${scnrMethod}`}
      </div>
    </div>
  );
}
