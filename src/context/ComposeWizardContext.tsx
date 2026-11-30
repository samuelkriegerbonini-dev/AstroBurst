import {
  createContext,
  useContext,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { Dispatch } from "react";
import {
  applyCompositeOp,
  BlendWeight,
  droppedChannelOutputs,
  FrequencyBin,
  INITIAL_STATE,
  invalidateDownstream,
  nextAlignRun,
  STEP_ORDER,
  WizardState,
  withChannelStage,
  withExcludedFiles,
} from "../utils/wizard";
import type { AlignRunEvent, AlignRunRecord, ChannelStage, CompositeOp, SubframeAnalysisResult } from "../utils/wizard";
import type { AlignResult } from "../shared/types/compose";
import { useCompositeActions } from "./CompositeContext";
import { withSpccWb } from "../utils/levelMatch";
import { discardNoticesAfterReset, nextDiscardNotices, stackStateAfterReset, type StackRunOutcome } from "../utils/stackRun";
import { cancelProgress } from "../services/progress";
import { STACK_PROGRESS_EVENT } from "../shared/types/stacking";
import { WizardRunGuardCtx } from "./WizardRunGuardContext";
import { bumpsCompositeGeneration, lateCompositeDiscarded, type WizardRunGuard } from "../utils/wizardRunGuard";
import { compositeChainResets } from "../utils/compositeChainResets";

export type WizardAction =
  | { type: "SET_BINS"; bins: FrequencyBin[] }
  | { type: "SET_BLEND_WEIGHTS"; weights: BlendWeight[]; preset: string }
  | { type: "SET_WB"; mode: WizardState["wbMode"]; r?: number; g?: number; b?: number }
  | { type: "SET_STACKED"; channelId: string; path: string; files: string[] }
  | { type: "SET_BACKGROUND"; channelId: string; path: string }
  | { type: "SET_ALIGNED"; paths: Record<string, string> }
  | { type: "SET_CROPPED"; paths: Record<string, string> }
  | { type: "SET_MASK_PARAMS"; growth: number; protection: number }
  | { type: "SET_STRETCH"; mode: WizardState["stretchMode"]; factor?: number; target?: number }
  | { type: "SET_SCNR"; enabled: boolean; amount?: number; method?: string; preserveLuminance?: boolean }
  | { type: "SET_COMPOSITE_READY"; ready: boolean }
  | { type: "SET_SUBFRAME_RESULT"; binId: string; result: SubframeAnalysisResult }
  | { type: "SET_EXCLUDED_FILES"; binId: string; files: string[] }
  | { type: "SET_CHANNEL_STAGE"; binId: string; stage: "starless" | "stretched"; value: ChannelStage }
  | { type: "RECORD_COMPOSITE_OP"; op: CompositeOp }
  | { type: "UPDATE"; partial: Partial<WizardState> }
  | { type: "COMPLETE_STEP"; stepId: string }
  | { type: "INVALIDATE_FROM"; stepId: string }
  | { type: "RESET" };

export function wizardReducer(state: WizardState, action: WizardAction): WizardState {
  return withSpccWb(applyAction(state, action));
}

function applyAction(state: WizardState, action: WizardAction): WizardState {
  switch (action.type) {
    case "SET_BINS": {
      const hasFiles = action.bins.some((b) => b.files.length > 0);
      const completed: Record<string, boolean> = hasFiles
        ? { channels: true }
        : {};
      const changedIds = new Set<string>();
      const oldFilesById = new Map(state.bins.map((b) => [b.id, b.files.join("|")]));
      for (const b of action.bins) {
        const prev = oldFilesById.get(b.id);
        if (prev === undefined ? b.files.length > 0 : prev !== b.files.join("|")) changedIds.add(b.id);
      }
      for (const b of state.bins) {
        if (b.files.length > 0 && !action.bins.some((n) => n.id === b.id)) changedIds.add(b.id);
      }
      if (changedIds.size === 0) {
        const unchangedCompleted = hasFiles
          ? { ...state.completedSteps, channels: true }
          : state.completedSteps;
        return { ...state, bins: action.bins, completedSteps: unchangedCompleted };
      }
      const stackedPaths = { ...state.stackedPaths };
      const stackedFrom = { ...state.stackedFrom };
      const excludedFiles = { ...state.excludedFiles };
      const subframeResults = { ...state.subframeResults };
      for (const id of changedIds) {
        delete stackedPaths[id];
        delete stackedFrom[id];
        delete excludedFiles[id];
        delete subframeResults[id];
      }
      const downstream = invalidateDownstream(state, "channels");
      return {
        ...state,
        ...downstream,
        bins: action.bins,
        stackedPaths,
        stackedFrom,
        excludedFiles,
        subframeResults,
        completedSteps: completed,
        levelMatch: null,
      };
    }
    case "SET_BLEND_WEIGHTS":
      return { ...state, blendWeights: action.weights, blendPreset: action.preset };
    case "SET_WB":
      return { ...state, wbMode: action.mode, wbR: action.r ?? state.wbR, wbG: action.g ?? state.wbG, wbB: action.b ?? state.wbB };
    case "SET_STACKED": {
      const downstream = invalidateDownstream(state, "stack");
      return {
        ...state,
        ...downstream,
        stackedPaths: { ...state.stackedPaths, [action.channelId]: action.path },
        stackedFrom: { ...state.stackedFrom, [action.channelId]: action.files },
      };
    }
    case "SET_BACKGROUND": {
      const downstream = invalidateDownstream(state, "background");
      return { ...state, ...downstream, backgroundPaths: { ...state.backgroundPaths, [action.channelId]: action.path } };
    }
    case "SET_ALIGNED": {
      const downstream = invalidateDownstream(state, "align");
      return { ...state, ...downstream, alignedPaths: { ...state.alignedPaths, ...action.paths } };
    }
    case "SET_CROPPED": {
      const downstream = invalidateDownstream(state, "crop");
      return { ...state, ...downstream, croppedPaths: { ...state.croppedPaths, ...action.paths } };
    }
    case "SET_MASK_PARAMS":
      return { ...state, maskGrowth: action.growth, maskProtection: action.protection };
    case "SET_STRETCH":
      return { ...state, stretchMode: action.mode, stretchFactor: action.factor ?? state.stretchFactor, targetBackground: action.target ?? state.targetBackground };
    case "SET_SCNR":
      return {
        ...state,
        scnrEnabled: action.enabled,
        scnrAmount: action.amount ?? state.scnrAmount,
        scnrMethod: (action.method as WizardState["scnrMethod"]) ?? state.scnrMethod,
        scnrPreserveLuminance: action.preserveLuminance ?? state.scnrPreserveLuminance,
      };
    case "SET_COMPOSITE_READY":
      return { ...state, compositeReady: action.ready };
    case "SET_SUBFRAME_RESULT":
      return { ...state, subframeResults: { ...state.subframeResults, [action.binId]: action.result } };
    case "SET_EXCLUDED_FILES":
      return withExcludedFiles(state, action.binId, action.files);
    case "SET_CHANNEL_STAGE":
      return { ...state, channelResults: withChannelStage(state.channelResults, action.binId, action.stage, action.value) };
    case "RECORD_COMPOSITE_OP":
      return { ...state, compositeHistory: applyCompositeOp(state.compositeHistory, action.op) };
    case "COMPLETE_STEP": {
      const completed = { ...state.completedSteps, [action.stepId]: true };
      const idx = STEP_ORDER.indexOf(action.stepId);
      for (let i = idx + 1; i < STEP_ORDER.length; i++) {
        delete completed[STEP_ORDER[i]];
      }
      return { ...state, completedSteps: completed };
    }
    case "INVALIDATE_FROM": {
      const downstream = invalidateDownstream(state, action.stepId);
      return { ...state, ...downstream };
    }
    case "UPDATE":
      return { ...state, ...action.partial };
    case "RESET":
      return { ...INITIAL_STATE, bins: INITIAL_STATE.bins.map((b) => ({ ...b, files: [] })) };
    default:
      return state;
  }
}

export interface WizardStackRun {
  binId: string;
  startedAt: number;
  batch: { current: number; total: number; label: string } | null;
  token: number;
  files: string[];
}

export type WizardAlignRun = AlignRunRecord<AlignResult>;

interface ComposeWizardContextValue {
  state: WizardState;
  dispatch: Dispatch<WizardAction>;
  getState: () => WizardState;
  activeStep: string;
  setActiveStep: (step: string) => void;
  setOutputForgetter: (forget: (paths: string[]) => void) => void;
  setCompositeDims: (dims: [number, number]) => void;
  stackRun: WizardStackRun | null;
  setStackRun: (run: WizardStackRun | null) => void;
  finishStackRun: (token: number) => void;
  stackGeneration: number;
  getStackGeneration: () => number;
  stackDiscarded: Record<string, string>;
  recordStackOutcome: (binId: string, outcome: StackRunOutcome, generation: number) => void;
  alignRun: WizardAlignRun | null;
  startAlignRun: (run: WizardAlignRun) => void;
  finishAlignRun: (started: WizardAlignRun, run: WizardAlignRun) => boolean;
  runsInFlight: number;
  trackRun: <T>(run: Promise<T>) => Promise<T>;
}

const ComposeWizardCtx = createContext<ComposeWizardContextValue | null>(null);
const WizardCompositeDimsCtx = createContext<[number, number] | null>(null);
const WizardCompositeReadyCtx = createContext(false);
const WizardDispatchCtx = createContext<Dispatch<WizardAction> | null>(null);

export function useComposeWizardContext(): ComposeWizardContextValue {
  const val = useContext(ComposeWizardCtx);
  if (!val) throw new Error("useComposeWizardContext must be used within ComposeWizardProvider");
  return val;
}

export function useWizardCompositeDims(): [number, number] | null {
  return useContext(WizardCompositeDimsCtx);
}

export function useWizardCompositeReady(): boolean {
  return useContext(WizardCompositeReadyCtx);
}

export function useWizardDispatch(): Dispatch<WizardAction> {
  const dispatch = useContext(WizardDispatchCtx);
  if (!dispatch) throw new Error("useWizardDispatch must be used within ComposeWizardProvider");
  return dispatch;
}

interface Props {
  children: React.ReactNode;
}

export function ComposeWizardProvider({ children }: Props) {
  const [state, setState] = useState(INITIAL_STATE);
  const [activeStep, setActiveStepRaw] = useState("channels");
  const [compositeDims, setCompositeDims] = useState<[number, number] | null>(null);
  const [stackRun, setStackRunState] = useState<WizardStackRun | null>(null);
  const stackRunRef = useRef<WizardStackRun | null>(null);
  const [stackGeneration, setStackGeneration] = useState(0);
  const stackGenerationRef = useRef(0);
  const [stackDiscarded, setStackDiscarded] = useState<Record<string, string>>({});
  const [alignRun, setAlignRunState] = useState<WizardAlignRun | null>(null);
  const alignRunRef = useRef<WizardAlignRun | null>(null);
  const [runsInFlight, setRunsInFlight] = useState(0);
  const latestStateRef = useRef(INITIAL_STATE);
  const runEpochRef = useRef(0);
  const compositeGenerationRef = useRef(0);
  const { clearComposite } = useCompositeActions();

  const updateAlignRun = useCallback((event: AlignRunEvent<AlignResult>) => {
    const next = nextAlignRun(alignRunRef.current, event);
    alignRunRef.current = next;
    setAlignRunState(next);
    return next;
  }, []);

  const startAlignRun = useCallback((run: WizardAlignRun) => {
    updateAlignRun({ type: "start", run });
  }, [updateAlignRun]);

  const finishAlignRun = useCallback(
    (started: WizardAlignRun, run: WizardAlignRun) => updateAlignRun({ type: "finish", started, run }) === run,
    [updateAlignRun],
  );

  const setStackRun = useCallback((run: WizardStackRun | null) => {
    stackRunRef.current = run;
    setStackRunState(run);
  }, []);

  const finishStackRun = useCallback((token: number) => {
    if (stackRunRef.current?.token !== token) return;
    stackRunRef.current = null;
    setStackRunState(null);
  }, []);

  const trackRun = useCallback(<T,>(run: Promise<T>): Promise<T> => {
    setRunsInFlight((count) => count + 1);
    return run.finally(() => setRunsInFlight((count) => Math.max(0, count - 1)));
  }, []);

  const getStackGeneration = useCallback(() => stackGenerationRef.current, []);

  const recordStackOutcome = useCallback((binId: string, outcome: StackRunOutcome, generation: number) => {
    const run = { generation, live: stackGenerationRef.current };
    setStackDiscarded((prev) => nextDiscardNotices(prev, binId, outcome, run));
  }, []);

  const dispatch = useCallback((action: WizardAction) => {
    const before = latestStateRef.current;
    latestStateRef.current = wizardReducer(before, action);
    if (bumpsCompositeGeneration(before, latestStateRef.current, action.type)) compositeGenerationRef.current += 1;
    if (action.type === "RESET") {
      runEpochRef.current += 1;
      updateAlignRun({ type: "reset" });
      const next = stackStateAfterReset(stackGenerationRef.current, stackRunRef.current !== null);
      stackGenerationRef.current = next.generation;
      setStackGeneration(next.generation);
      setStackRun(null);
      setStackDiscarded(discardNoticesAfterReset());
      if (next.cancel) cancelProgress(STACK_PROGRESS_EVENT).catch(() => {});
    }
    setState(latestStateRef.current);
  }, [updateAlignRun, setStackRun]);

  const getState = useCallback(() => latestStateRef.current, []);

  useEffect(
    () => compositeChainResets.subscribe((restored) => dispatch({ type: "RECORD_COMPOSITE_OP", op: { kind: "chainReset", restored } })),
    [dispatch],
  );

  const runGuard = useMemo<WizardRunGuard>(() => ({
    begin: (inputs) => {
      const epoch = runEpochRef.current;
      const key = inputs(latestStateRef.current);
      return () => runEpochRef.current === epoch && inputs(latestStateRef.current) === key;
    },
    beginComposite: () => {
      const generation = compositeGenerationRef.current;
      return () => compositeGenerationRef.current === generation;
    },
    discardLateComposite: () => {
      void clearComposite();
      const current = latestStateRef.current;
      if (current.compositeReady) dispatch({ type: "UPDATE", partial: lateCompositeDiscarded(current) });
    },
    trackRun,
  }), [dispatch, clearComposite, trackRun]);
  const wasReadyRef = useRef(state.compositeReady);

  useEffect(() => {
    const wasReady = wasReadyRef.current;
    wasReadyRef.current = state.compositeReady;
    if (wasReady && !state.compositeReady) void clearComposite();
  }, [state.compositeReady, clearComposite]);

  const forgetOutputsRef = useRef<((paths: string[]) => void) | null>(null);
  const outputsStateRef = useRef(state);
  useEffect(() => {
    const dropped = droppedChannelOutputs(outputsStateRef.current, state);
    outputsStateRef.current = state;
    if (dropped.length > 0) forgetOutputsRef.current?.(dropped);
  }, [state]);

  const setOutputForgetter = useCallback((forget: (paths: string[]) => void) => {
    forgetOutputsRef.current = forget;
  }, []);

  const setActiveStep = useCallback((step: string) => {
    setActiveStepRaw(step);
  }, []);

  const value = useMemo<ComposeWizardContextValue>(() => ({
    state,
    dispatch,
    getState,
    activeStep,
    setActiveStep,
    setOutputForgetter,
    setCompositeDims,
    stackRun,
    setStackRun,
    finishStackRun,
    stackGeneration,
    getStackGeneration,
    stackDiscarded,
    recordStackOutcome,
    alignRun,
    startAlignRun,
    finishAlignRun,
    runsInFlight,
    trackRun,
  }), [state, dispatch, getState, activeStep, setActiveStep, setOutputForgetter, stackRun, setStackRun, finishStackRun, stackGeneration, getStackGeneration, stackDiscarded, recordStackOutcome, alignRun, startAlignRun, finishAlignRun, runsInFlight, trackRun]);

  return (
    <ComposeWizardCtx.Provider value={value}>
      <WizardCompositeDimsCtx.Provider value={state.compositeReady ? compositeDims : null}>
        <WizardRunGuardCtx.Provider value={runGuard}>
          <WizardDispatchCtx.Provider value={dispatch}>
            <WizardCompositeReadyCtx.Provider value={state.compositeReady}>
              {children}
            </WizardCompositeReadyCtx.Provider>
          </WizardDispatchCtx.Provider>
        </WizardRunGuardCtx.Provider>
      </WizardCompositeDimsCtx.Provider>
    </ComposeWizardCtx.Provider>
  );
}
