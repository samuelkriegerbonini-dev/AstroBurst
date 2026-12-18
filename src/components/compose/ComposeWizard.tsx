import { useState, useCallback, useEffect, useId, useMemo, useRef, lazy, Suspense, type ReactNode } from "react";
import { Loader2, ChevronLeft, ChevronRight, Check, ArrowRight, RotateCcw } from "lucide-react";
import { useDoneFilesContext, useNarrowbandContext, useFileContext, useHistContext, useRenderActions, useDisplayedImage } from "../../context/PreviewContext";
import { useShownSource } from "../../hooks/useShownSource";
import { histogramOnPath } from "../../utils/previewShell";
import { useCompositeActions, useCompositeStf } from "../../context/CompositeContext";
import { useComposeWizardContext, useWizardCompositeDims } from "../../context/ComposeWizardContext";
import { useCompositeMode } from "../../hooks/useCompositeMode";
import {
  nextEnabledStep,
  STEPS,
  wizardHasProgress,
  type ChannelStage,
  type CompositeOp,
  type WizardState,
} from "../../utils/wizard";
import { stepNavLabel, wizardStepNav } from "../../utils/wizardStepNav";
import type { StfParams } from "../../shared/types";
import type { CompositeStfTriple } from "../../utils/compositeStfResponse";
import { SIGMA_MAD_LABEL, SIGMA_MAD_TITLE } from "../../utils/analysisLabels";
import { displayFilterValue } from "../../utils/channelMapping";
import { BLEND_WEIGHTS_CHANGED } from "../../utils/blendWeights";
import { blendWeightsChangedSinceBlend } from "./blendWeightsChanged";
import { rowOrderOf } from "../../utils/pixelMapping";


const ChannelStep = lazy(() => import("./steps/ChannelStep"));
const StackStep = lazy(() => import("./steps/StackStep"));
const AlignStep = lazy(() => import("./steps/AlignStep"));
const CropStep = lazy(() => import("./steps/CropStep"));
const BackgroundStep = lazy(() => import("./steps/BackgroundStep"));
const BlendStep = lazy(() => import("./steps/BlendStep"));
const ColorBalanceStep = lazy(() => import("./steps/ColorBalanceStep"));
const StretchStep = lazy(() => import("./steps/StretchStep"));
const AdjustStep = lazy(() => import("./steps/AdjustStep"));
const ExportStep = lazy(() => import("./steps/ExportStep"));

const COLOR_MAP: Record<string, { tab: string; dot: string }> = {
  violet: { tab: "bg-violet-600/20 text-violet-400 ring-1 ring-violet-500/30", dot: "bg-violet-400" },
  blue: { tab: "bg-blue-600/20 text-blue-400 ring-1 ring-blue-500/30", dot: "bg-blue-400" },
  emerald: { tab: "bg-emerald-600/20 text-emerald-400 ring-1 ring-emerald-500/30", dot: "bg-emerald-400" },
  sky: { tab: "bg-sky-600/20 text-sky-400 ring-1 ring-sky-500/30", dot: "bg-sky-400" },
  amber: { tab: "bg-amber-600/20 text-amber-400 ring-1 ring-amber-500/30", dot: "bg-amber-400" },
  cyan: { tab: "bg-cyan-600/20 text-cyan-400 ring-1 ring-cyan-500/30", dot: "bg-cyan-400" },
  rose: { tab: "bg-rose-600/20 text-rose-400 ring-1 ring-rose-500/30", dot: "bg-rose-400" },
  purple: { tab: "bg-purple-600/20 text-purple-400 ring-1 ring-purple-500/30", dot: "bg-purple-400" },
  teal: { tab: "bg-teal-600/20 text-teal-400 ring-1 ring-teal-500/30", dot: "bg-teal-400" },
};

function InfoBarRow({ children }: { children: ReactNode }) {
  return (
    <div
      className="flex items-center gap-3 px-3 py-1 text-[9px] font-mono overflow-x-auto scrollbar-hide shrink-0"
      style={{ borderBottom: "1px solid var(--ab-border)", background: "rgba(255,255,255,0.02)" }}
    >
      {children}
    </div>
  );
}

function StfReadout({ stf }: { stf: StfParams }) {
  return (
    <span className="shrink-0">
      <span style={{ color: "rgba(239,68,68,0.5)" }}>S={stf.shadow.toFixed(4)}</span>
      {" "}
      <span style={{ color: "rgba(245,158,11,0.5)" }}>M={stf.midtone.toFixed(4)}</span>
      {" "}
      <span style={{ color: "rgba(16,185,129,0.5)" }}>H={stf.highlight.toFixed(4)}</span>
    </span>
  );
}

function CompositeInfoBar({ fileBar }: { fileBar: ReactNode }) {
  const onScreen = useCompositeMode();
  const dims = useWizardCompositeDims();
  const { compositeStfR, compositeStfLinked } = useCompositeStf();

  if (!onScreen) return fileBar;

  return (
    <InfoBarRow>
      <span className="text-zinc-400 shrink-0">Composite</span>
      {dims && (
        <span className="text-zinc-500 shrink-0">
          {dims[0]}&times;{dims[1]}
        </span>
      )}
      <span style={{ color: "var(--ab-border-strong)" }}>|</span>
      {compositeStfLinked ? <StfReadout stf={compositeStfR} /> : <span className="text-zinc-600 shrink-0">per-channel STF</span>}
    </InfoBarRow>
  );
}

function ShownImageInfoBar() {
  const { histData, histDataPath, stfParams } = useHistContext();
  const displayed = useDisplayedImage();
  const described = useShownSource()?.file ?? null;
  const dims = displayed.dimensions;
  const stats = displayed.previewOnly ? null : histogramOnPath(histData, histDataPath, displayed.path);
  const header = described?.result?.header;

  return (
    <InfoBarRow>
      {dims && (
        <span className="text-zinc-500 shrink-0">
          {dims[0]}&times;{dims[1]}
        </span>
      )}
      {stats && (
        <>
          <span className="text-zinc-600 shrink-0">
            mean={stats.mean?.toFixed(2)} median={stats.median?.toFixed(2)}{" "}
            <span title={SIGMA_MAD_TITLE}>{SIGMA_MAD_LABEL}={stats.sigma?.toFixed(2)}</span>
          </span>
          <span style={{ color: "var(--ab-border-strong)" }}>|</span>
          <StfReadout stf={stfParams} />
        </>
      )}
      {described && header && (
        <>
          <span style={{ color: "var(--ab-border-strong)" }}>|</span>
          <span className="text-zinc-600 truncate shrink-0">
            {[
              header.TELESCOP,
              header.INSTRUME,
              displayFilterValue(described),
            ].filter(Boolean).join(" ")}
          </span>
        </>
      )}
    </InfoBarRow>
  );
}

export function MiniInfoBar({ compositeReady = false }: { compositeReady?: boolean }) {
  const { file } = useFileContext();

  if (!file) return null;

  const fileBar = <ShownImageInfoBar />;

  return compositeReady ? <CompositeInfoBar fileBar={fileBar} /> : fileBar;
}

interface StepNavFooterProps {
  activeStep: string;
  state: WizardState;
  onNavigate: (stepId: string) => void;
}

export function StepNavFooter({ activeStep, state, onNavigate }: StepNavFooterProps) {
  const { previous, next } = wizardStepNav(activeStep, state);
  if (!previous && !next) return null;

  return (
    <nav
      aria-label="Wizard step navigation"
      data-testid="wizard-step-nav"
      className="flex items-start gap-2 px-2 py-1 shrink-0"
      style={{ borderTop: "1px solid var(--ab-border)", background: "rgba(255,255,255,0.02)" }}
    >
      {previous && (
        <button
          type="button"
          data-testid="wizard-step-prev"
          onClick={() => onNavigate(previous.id)}
          className="flex items-center gap-1 px-1.5 py-1 rounded text-[10px] text-zinc-400 hover:text-zinc-200 hover:bg-zinc-800/50 transition-colors"
        >
          <ChevronLeft size={10} className="shrink-0" />
          {stepNavLabel("Previous", previous)}
        </button>
      )}
      {next && (
        <button
          type="button"
          data-testid="wizard-step-next"
          aria-disabled={next.reason !== null}
          onClick={() => {
            if (next.reason === null) onNavigate(next.id);
          }}
          className="ml-auto flex items-center gap-1 px-1.5 py-1 rounded text-left text-[10px] text-teal-300 hover:bg-teal-500/10 aria-disabled:text-zinc-500 aria-disabled:cursor-not-allowed aria-disabled:hover:bg-transparent transition-colors"
        >
          {stepNavLabel("Next", next)}
          <ChevronRight size={10} className="shrink-0" />
        </button>
      )}
    </nav>
  );
}

export default function ComposeWizard() {
  const { doneFiles } = useDoneFilesContext();
  const { file: selectedFile } = useFileContext();
  const rowOrder = rowOrderOf(selectedFile?.result?.header);
  const {
    setCompositePreviewUrl,
    setCompositeAutoStf,
    setCompositeStf,
    setCompositeStfLinked,
  } = useCompositeActions();
  const { forgetOutputs } = useRenderActions();
  const { narrowbandPalette, narrowbandFilters: filterDetections } = useNarrowbandContext();

  const { state, dispatch, activeStep, setActiveStep, setOutputForgetter, setCompositeDims, stackRun, alignRun, runsInFlight } = useComposeWizardContext();
  const stepRunning = !!stackRun || (alignRun?.running ?? false) || runsInFlight > 0;
  const [suggestedStep, setSuggestedStep] = useState<string | null>(null);
  const suggestedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [blockedStepId, setBlockedStepId] = useState<string | null>(null);
  const blockedNoteId = useId();

  const filledBins = useMemo(() => state.bins.filter((b) => b.files.length > 0), [state.bins]);
  const totalFiles = useMemo(() => state.bins.reduce((a, b) => a + b.files.length, 0), [state.bins]);

  const completedStepRef = useRef<string | null>(null);
  const [resetArmed, setResetArmed] = useState(false);
  const resetTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    const from = completedStepRef.current;
    if (!from) return;
    completedStepRef.current = null;
    const next = nextEnabledStep(from, state);
    if (!next) return;
    if (suggestedTimerRef.current) clearTimeout(suggestedTimerRef.current);
    setSuggestedStep(next);
    suggestedTimerRef.current = setTimeout(() => setSuggestedStep(null), 4000);
  }, [state]);

  useEffect(() => () => {
    if (suggestedTimerRef.current) clearTimeout(suggestedTimerRef.current);
    if (resetTimerRef.current) clearTimeout(resetTimerRef.current);
  }, []);

  const completeStep = useCallback((stepId: string) => {
    completedStepRef.current = stepId;
    dispatch({ type: "COMPLETE_STEP", stepId });
  }, [dispatch]);

  const handleStepClick = useCallback((stepId: string) => {
    setActiveStep(stepId);
    setBlockedStepId(null);
    if (suggestedTimerRef.current) clearTimeout(suggestedTimerRef.current);
    setSuggestedStep(null);
  }, [setActiveStep]);

  const handleCompositePreview = useCallback((previewUrl: string | null, stfR?: StfParams, stfG?: StfParams, stfB?: StfParams, linked?: boolean) => {
    if (previewUrl) {
      setCompositePreviewUrl(previewUrl);
    }
    if (stfR && stfG && stfB) {
      setCompositeAutoStf(stfR, stfG, stfB);
      setCompositeStf(stfR, stfG, stfB);
    }
    if (linked !== undefined) {
      setCompositeStfLinked(linked);
    }
    dispatch({ type: "SET_COMPOSITE_READY", ready: true });
    completeStep("blend");
  }, [setCompositePreviewUrl, setCompositeAutoStf, setCompositeStf, setCompositeStfLinked, completeStep, dispatch]);

  const handleRestretchPreview = useCallback((previewUrl: string | null, stf?: { r: StfParams; g: StfParams; b: StfParams }) => {
    if (previewUrl) {
      setCompositePreviewUrl(previewUrl);
    }
    if (stf) {
      setCompositeStf(stf.r, stf.g, stf.b);
    }
  }, [setCompositePreviewUrl, setCompositeStf]);

  const handleRecomputedStf = useCallback((previewUrl: string | null, stf: CompositeStfTriple) => {
    if (previewUrl) {
      setCompositePreviewUrl(previewUrl);
    }
    setCompositeAutoStf(stf.r, stf.g, stf.b);
    setCompositeStf(stf.r, stf.g, stf.b);
    setCompositeStfLinked(stf.linked);
  }, [setCompositePreviewUrl, setCompositeAutoStf, setCompositeStf, setCompositeStfLinked]);

  useEffect(() => {
    setOutputForgetter(forgetOutputs);
  }, [setOutputForgetter, forgetOutputs]);

  const disarmReset = useCallback(() => {
    if (resetTimerRef.current) clearTimeout(resetTimerRef.current);
    resetTimerRef.current = null;
    setResetArmed(false);
  }, []);

  const handleReset = useCallback(() => {
    if (!resetArmed && (wizardHasProgress(state) || stepRunning)) {
      if (resetTimerRef.current) clearTimeout(resetTimerRef.current);
      setResetArmed(true);
      resetTimerRef.current = setTimeout(() => setResetArmed(false), 4000);
      return;
    }
    disarmReset();
    dispatch({ type: "RESET" });
    setActiveStep("channels");
  }, [resetArmed, state, stepRunning, disarmReset, dispatch, setActiveStep]);

  const handleCompositeOp = useCallback((op: CompositeOp) => {
    dispatch({ type: "RECORD_COMPOSITE_OP", op });
  }, [dispatch]);

  const handleChannelOutput = useCallback((binId: string, stage: "starless" | "stretched", value: ChannelStage) => {
    dispatch({ type: "SET_CHANNEL_STAGE", binId, stage, value });
  }, [dispatch]);

  const stepContent = useMemo(() => {
    switch (activeStep) {
      case "channels":
        return (
          <ChannelStep
            state={state}
            doneFiles={doneFiles}
            onBinsChange={(bins) => dispatch({ type: "SET_BINS", bins })}
            narrowbandPalette={narrowbandPalette}
            filterDetections={filterDetections}
          />
        );
      case "stack":
        return (
          <StackStep
            state={state}
            dispatch={dispatch}
            onStacked={(channelId, path, files) => {
              dispatch({ type: "SET_STACKED", channelId, path, files });
              completeStep("stack");
            }}
          />
        );
      case "align":
        return (
          <AlignStep
            state={state}
            rowOrder={rowOrder}
            onAligned={(paths) => {
              dispatch({ type: "SET_ALIGNED", paths });
              completeStep("align");
            }}
          />
        );
      case "crop":
        return (
          <CropStep
            state={state}
            rowOrder={rowOrder}
            onCropped={(paths) => {
              dispatch({ type: "SET_CROPPED", paths });
              completeStep("crop");
            }}
          />
        );
      case "background":
        return (
          <BackgroundStep
            state={state}
            onBackground={(channelId: string, path: string) => {
              dispatch({ type: "SET_BACKGROUND", channelId, path });
              completeStep("background");
            }}
          />
        );
      case "blend":
        return (
          <BlendStep
            state={state}
            files={doneFiles}
            filterDetections={filterDetections}
            onLevelMatchChange={(enabled) => dispatch({ type: "UPDATE", partial: { levelMatch: enabled } })}
            onLevelScales={(scales) => dispatch({ type: "UPDATE", partial: { blendLevelScales: scales } })}
            onWeightsChange={(weights, preset) => dispatch({ type: "SET_BLEND_WEIGHTS", weights, preset })}
            onCompositeReady={(url, stf, dimensions) => {
              if (dimensions) setCompositeDims(dimensions);
              if (stf) {
                handleCompositePreview(url, stf.r, stf.g, stf.b, stf.linked);
              } else {
                handleCompositePreview(url);
              }
            }}
            onCompositeOp={handleCompositeOp}
          />
        );
      case "colorbalance":
        return (
          <ColorBalanceStep
            state={state}
            doneFiles={doneFiles}
            filterDetections={filterDetections}
            onWbChange={(mode, r, g, b) => dispatch({ type: "SET_WB", mode, r, g, b })}
            onSpccFactors={(factors) => dispatch({ type: "UPDATE", partial: { wbMode: "spcc", spccFactors: factors } })}
            onScnrChange={(enabled, amount, method, preserveLuminance) =>
              dispatch({ type: "SET_SCNR", enabled, amount, method, preserveLuminance })
            }
            onResult={(url, stf) => {
              if (stf) {
                handleRecomputedStf(url, stf);
              } else {
                handleRestretchPreview(url);
              }
              completeStep("colorbalance");
            }}
            onCompositeOp={handleCompositeOp}
          />
        );
      case "stretch":
        return (
          <StretchStep
            state={state}
            onStretchChange={(mode, factor, target) => dispatch({ type: "SET_STRETCH", mode, factor, target })}
            onMaskParams={(growth, protection) => dispatch({ type: "SET_MASK_PARAMS", growth, protection })}
            onResult={(url, stf, bakedStf) => {
              dispatch({ type: "UPDATE", partial: { bakedStf: bakedStf ?? null } });
              handleRestretchPreview(url, stf);
              completeStep("stretch");
            }}
            onPreview={handleRestretchPreview}
            onStarlessComposite={handleRecomputedStf}
            onStarRemoval={() => dispatch({ type: "INVALIDATE_FROM", stepId: "stretch" })}
            onChannelOutput={(binId, stage, value) => {
              handleChannelOutput(binId, stage, value);
              if (stage === "stretched") {
                completeStep("stretch");
              } else {
                dispatch({ type: "INVALIDATE_FROM", stepId: "stretch" });
              }
            }}
            onCompositeOp={handleCompositeOp}
          />
        );
      case "adjust":
        return (
          <AdjustStep
            state={state}
            onResult={(url) => {
              handleRestretchPreview(url);
              completeStep("adjust");
            }}
          />
        );
      case "export":
        return <ExportStep state={state} rowOrder={rowOrder} />;
      default:
        return null;
    }
  }, [activeStep, state, doneFiles, handleCompositePreview, handleRestretchPreview, handleRecomputedStf, handleCompositeOp, handleChannelOutput, narrowbandPalette, filterDetections, completeStep, dispatch, setCompositeDims, rowOrder]);

  const blockedStep = STEPS.find((s) => s.id === blockedStepId);
  const blockedNote = blockedStep ? blockedStep.blockedReason(state) : null;
  const weightsChanged = blendWeightsChangedSinceBlend(state, doneFiles, filterDetections);

  return (
    <div className="flex flex-col h-full">
      <MiniInfoBar compositeReady={state.compositeReady} />

      <div className="flex items-start gap-1 px-2 pt-1.5 pb-1 shrink-0">
        <div className="flex flex-wrap items-center gap-0.5 flex-1 min-w-0">
          {STEPS.map((step, idx) => {
            const isActive = activeStep === step.id;
            const blockedReason = step.blockedReason(state);
            const isEnabled = blockedReason === null;
            const badge = step.badge?.(state);
            const isDone = !!state.completedSteps[step.id];
            const isSuggested = suggestedStep === step.id;
            const colors = COLOR_MAP[step.color] ?? COLOR_MAP.violet;
            const isNoted = blockedNote !== null && blockedStepId === step.id;
            return (
              <button
                key={step.id}
                onClick={() => (isEnabled ? handleStepClick(step.id) : setBlockedStepId(step.id))}
                onFocus={() => {
                  if (!isEnabled) setBlockedStepId(step.id);
                }}
                onBlur={() => setBlockedStepId((shown) => (shown === step.id ? null : shown))}
                aria-disabled={isEnabled ? undefined : true}
                aria-describedby={isNoted ? blockedNoteId : undefined}
                data-testid={`step-${step.id}`}
                aria-current={isActive ? "step" : undefined}
                data-complete={isDone ? "true" : undefined}
                className={`ab-step-pill ${
                  isActive ? colors.tab : "text-zinc-500 hover:text-zinc-300 hover:bg-zinc-800/50"
                } ${isSuggested ? "ab-step-suggested" : ""}`}
                title={blockedReason ? `${step.label}: ${blockedReason}` : step.label}
              >
                <span className="text-[9px] text-zinc-600 font-mono">{idx + 1}</span>
                {step.shortLabel}
                {isDone && !badge && (
                  <span className="ab-step-done-badge">
                    <Check size={8} strokeWidth={3} />
                  </span>
                )}
                {badge && (
                  <span className={`w-4 h-4 flex items-center justify-center rounded-full text-[8px] font-bold ${isDone ? "bg-emerald-500 text-zinc-900" : colors.dot + " text-zinc-900"}`}>
                    {isDone && badge === "✓" ? <Check size={8} strokeWidth={3} /> : badge}
                  </span>
                )}
                {isSuggested && (
                  <ArrowRight size={10} className="ab-step-arrow" />
                )}
              </button>
            );
          })}
        </div>

        <button
          onClick={handleReset}
          onBlur={() => { if (resetArmed) disarmReset(); }}
          className={`shrink-0 flex items-center gap-1 px-1.5 py-1 rounded text-[9px] transition-all ${
            resetArmed
              ? "text-amber-300 bg-amber-500/15 ring-1 ring-amber-500/30"
              : "text-zinc-600 hover:text-red-400 hover:bg-red-500/10"
          }`}
          title={resetArmed
            ? `Click again to clear every channel, step result and setting${stepRunning ? "; the running step's result is discarded" : ""}`
            : "Reset Wizard"}
          aria-label={resetArmed
            ? stepRunning ? "Confirm resetting all wizard steps while a step is running" : "Confirm resetting all wizard steps"
            : "Reset Wizard"}
        >
          <RotateCcw size={10} />
          {resetArmed && (stepRunning ? "A step is running: reset anyway?" : "Reset all steps?")}
        </button>
      </div>

      {blockedStep && blockedNote && (
        <p role="note" id={blockedNoteId} className="px-3 pb-1 text-[10px] text-zinc-400">
          {`${blockedStep.label}: ${blockedNote}`}
        </p>
      )}

      {totalFiles > 0 && (
        <div className="flex items-center gap-1 px-3 py-1 text-[9px] font-mono text-zinc-600 border-b border-zinc-800/30 overflow-x-auto shrink-0">
          {filledBins.map((bin, i) => (
            <span key={bin.id} className="flex items-center gap-0.5">
              {i > 0 && <ChevronRight size={8} className="text-zinc-700" />}
              <span className="flex items-center gap-1">
                <span className="w-1.5 h-1.5 rounded-full" style={{ background: bin.color }} />
                <span>{bin.shortLabel}</span>
                <span className="text-[var(--ab-text-4)]">({bin.files.length})</span>
              </span>
            </span>
          ))}
          {state.compositeReady && (weightsChanged ? (
            <span className="ml-auto text-amber-400/90 flex items-center gap-1" title={BLEND_WEIGHTS_CHANGED}>
              <Check size={9} /> composite ready, weights changed
            </span>
          ) : (
            <span className="ml-auto text-emerald-500/90 flex items-center gap-1">
              <Check size={9} /> composite ready
            </span>
          ))}
        </div>
      )}

      <div className="flex-1 min-h-[96px] overflow-y-auto">
        <Suspense fallback={<div className="flex items-center justify-center py-12"><Loader2 size={20} className="animate-spin text-zinc-500" /></div>}>
          {stepContent}
        </Suspense>
      </div>

      <StepNavFooter activeStep={activeStep} state={state} onNavigate={handleStepClick} />
    </div>
  );
}
