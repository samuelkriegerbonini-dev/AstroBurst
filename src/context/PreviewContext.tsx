/* @refresh reset */
import {
  createContext,
  useContext,
  useState,
  useEffect,
  useRef,
  useMemo,
  useCallback,
} from "react";
import { computeHistogram } from "../services/analysis";
import { getCubeInfo } from "../services/cube";
import { rowOrderOf, type RowOrder } from "../utils/pixelMapping";
import { getRampInfo } from "../services/ramp";
import { getRawPixelsPreview, getRawRgbPixelsPreview } from "../services/fits";
import { detectNarrowbandFilters } from "../services/header";
import type { NarrowbandDetection, NarrowbandFilterDetection } from "../services/header";
import { fileStore } from "../hooks/useFileStore";
import { FILE_STATUS } from "../utils/constants";
import { sortByFrameKind } from "../utils/frameKind";
import { resetRampIntegration } from "../hooks/useRampStore";
import { rampOpenPlan } from "../utils/rampLabels";
import type { CubeInfoWithRamp, RampInfo, RampSource } from "../shared/types/ramp";
import { useCompositeActions, useCompositePreview } from "./CompositeContext";
import { useComposeWizardContext } from "./ComposeWizardContext";
import { fileSwitchCompositeAction, reseedsRgbFileView } from "../utils/previewShell";
import { rawPixelsHolder } from "../utils/pixelHolder";
import { pixelSourceVersion, scientificInputRevisionOf } from "../utils/pixelSource";
import { heldPixelsSourceKey, type HeldPixelsSource } from "../utils/gpuMonoPixels";
import type {
  ProcessedFile,
  ProcessResult,
  StfParams,
  HistogramData,
  RawPixelData,
  RawRgbPixelData,
  DqMaskData,
  DqOverlaySettings,
} from "../shared/types";
import type { FileRenderState, ProcessedResult, ProcessingChain } from "../shared/types/preview";
import type { CubeDims } from "../shared/types";
import { DEFAULT_DISPLAY_SETTINGS, type DisplaySettings, type ScaleLimits } from "../shared/types/display";
import { computeScaleLimits, getColormapLut, getDqFlagTable, getDqMaskPreview, type DqFlagTableResult } from "../services/display";
import { GRAY_LUT_RGBA } from "../utils/displayTransfer";
import {
  displayForRecordChange,
  fileDisplayState,
  initialHintedDisplay,
  patchHintedDisplay,
  persistableDisplay,
  type HintedDisplay,
} from "../utils/displayHint";
import {
  IDENTITY_STF,
  LEGACY_DISPLAY_KEY,
  LINEAR_HINT_TITLE,
  defaultsLook,
  displayGroupKey,
  editWithLinear,
  fileEntry,
  linearToggle,
  patchTouchesLook,
  pickLook,
  rememberLook,
  rememberStf,
  resolveFileDisplay,
  resolveStf,
  rgbSeed,
  sameRgbStf,
  sanitizeDisplaySettings,
  setDefaults,
  setSameGroup as setSameGroupDoc,
  stfSourceKey,
  touchFile,
  withLook,
  type DisplayEdit,
  type FileDisplayEntry,
  type LinearUndo,
} from "../utils/displayMemory";
import { displayMemory } from "../utils/displayMemoryStore";
import { PNG_ONLY_TITLE } from "../utils/previewShell";
import { EMPTY_CHAIN, chainForPublish, pruneRecord, putCapped, withVersionParam } from "../utils/processingChain";
import { rgbViewOf } from "../utils/rgbProduct";

export type PaletteSuggestion = NarrowbandDetection["palette"];

export interface RgbChannelMap {
  r: string | null;
  g: string | null;
  b: string | null;
}

interface FileContextValue {
  file: ProcessedFile | null;
}

interface DoneFilesContextValue {
  doneFiles: ProcessedFile[];
}

interface HistContextValue {
  histData: HistogramData | null;
  histDataPath: string | null;
  stfParams: StfParams;
  setStfParams: (p: StfParams) => void;
}

interface CubeContextValue {
  isCube: boolean;
  isSpectrum: boolean;
  isSpectralCube: boolean;
  spectralReason: string | null;
  cubeDims: CubeDims | null;
  ramp: RampInfo | null;
  rampSource: RampSource | null;
  cubeFileKey: string | null;
}

interface RgbContextValue {
  rgbChannels: RgbChannelMap | null;
  setRgbChannels: React.Dispatch<React.SetStateAction<RgbChannelMap | null>>;
}

interface RenderContextValue {
  processed: ProcessedResult | null;
  processedVersion: number;
  chain: ProcessingChain;
  stfPreviewUrl: string | null;
}

interface RenderActionsContextValue {
  currentFileKey: () => string | null;
  publishProcessed: (fileKey: string, result: ProcessedResult, chainUpdate?: (c: ProcessingChain) => ProcessingChain) => void;
  setChain: (fileKey: string, update: (c: ProcessingChain) => ProcessingChain) => void;
  resetProcessed: () => void;
  setHistoryId: (fileKey: string, historyId: string | null) => void;
  forgetOutputs: (paths: string[]) => void;
  setStfPreviewUrl: (url: string | null) => void;
}

export interface DisplayedImage {
  path: string | null;
  dimensions: [number, number] | null;
  isProcessed: boolean;
  label: string | null;
  previewOnly: boolean;
  previewUrl: string | null;
}

interface StarOverlayContextValue {
  starOverlayRef: React.RefObject<HTMLCanvasElement | null>;
}

interface RawPixelsContextValue {
  rawPixels: RawPixelData | null;
  rawPixelsLoading: boolean;
  rawPixelsError: string | null;
  rawPixelsSource: HeldPixelsSource | null;
  loadRawPixels: (force?: boolean) => void;
  clearRawPixels: () => void;
  rgbRawPixels: RawRgbPixelData | null;
  rgbRawPixelsLoading: boolean;
  rgbRawPixelsError: string | null;
  loadRgbRawPixels: (source: string | null, force?: boolean, displayReferred?: boolean) => void;
  clearRgbRawPixels: () => void;
}

interface NarrowbandContextValue {
  narrowbandPalette: PaletteSuggestion | null;
  narrowbandFilters: NarrowbandFilterDetection[];
  selectedPalette: string;
  setSelectedPalette: (p: string) => void;
}

interface DisplayContextValue {
  display: DisplaySettings;
  setDisplay: (patch: Partial<DisplaySettings>) => void;
  limits: ScaleLimits | null;
  lut: Uint8Array | null;
  limitsLoading: boolean;
  limitsError: string | null;
  histError: string | null;
  linear: LinearUndo | null;
  linearBlocked: string | null;
  toggleLinear: () => void;
  resetDisplay: () => void;
  setAsDefault: () => void;
  sameGroup: boolean;
  setSameGroup: (on: boolean) => void;
}

export type DqTarget = { kind: "file" } | { kind: "product"; label: string } | { kind: "composite" };

interface DqContextValue {
  dqRef: string | null;
  dqTarget: DqTarget;
  flagTable: DqFlagTableResult | null;
  flagTableLoading: boolean;
  flagTableError: string | null;
  retryFlagTable: () => void;
  overlay: DqOverlaySettings;
  setOverlay: (patch: Partial<DqOverlaySettings>) => void;
  excludeDq: boolean;
  setExcludeDq: (v: boolean) => void;
  dqMask: DqMaskData | null;
  dqMaskLoading: boolean;
  dqMaskError: string | null;
}

const DEFAULT_DQ_OVERLAY: DqOverlaySettings = { enabled: false, mask: 0 };

const LIMITS_DEBOUNCE_MS = 150;

function loadDisplaySettings(): DisplaySettings {
  try {
    const text = window.localStorage.getItem(LEGACY_DISPLAY_KEY);
    if (!text) return DEFAULT_DISPLAY_SETTINGS;
    return sanitizeDisplaySettings(JSON.parse(text));
  } catch {
    return DEFAULT_DISPLAY_SETTINGS;
  }
}

function saveDisplaySettings(settings: DisplaySettings): void {
  try {
    window.localStorage.setItem(LEGACY_DISPLAY_KEY, JSON.stringify(settings));
  } catch {
  }
}

const FileCtx = createContext<FileContextValue | null>(null);
const DisplayCtx = createContext<DisplayContextValue | null>(null);
const DoneFilesCtx = createContext<DoneFilesContextValue | null>(null);
const HistCtx = createContext<HistContextValue | null>(null);
const CubeCtx = createContext<CubeContextValue | null>(null);
const RgbCtx = createContext<RgbContextValue | null>(null);
const RenderCtx = createContext<RenderContextValue | null>(null);
const RenderActionsCtx = createContext<RenderActionsContextValue | null>(null);
const StarOverlayCtx = createContext<StarOverlayContextValue | null>(null);
const RawPixelsCtx = createContext<RawPixelsContextValue | null>(null);
const NarrowbandCtx = createContext<NarrowbandContextValue | null>(null);
const DqCtx = createContext<DqContextValue | null>(null);

function useCtx<T>(ctx: React.Context<T | null>, name: string): T {
  const val = useContext(ctx);
  if (!val) throw new Error(`${name} must be used within PreviewProvider`);
  return val;
}

export const useFileContext = () => useCtx(FileCtx, "useFileContext");
export const useDoneFilesContext = () => useCtx(DoneFilesCtx, "useDoneFilesContext");
export const useHistContext = () => useCtx(HistCtx, "useHistContext");
export const useCubeContext = () => useCtx(CubeCtx, "useCubeContext");
export const useRgbContext = () => useCtx(RgbCtx, "useRgbContext");
export const useRenderContext = () => useCtx(RenderCtx, "useRenderContext");
export const useRenderActions = () => useCtx(RenderActionsCtx, "useRenderActions");
export const useStarOverlayContext = () => useCtx(StarOverlayCtx, "useStarOverlayContext");
export const useRawPixelsContext = () => useCtx(RawPixelsCtx, "useRawPixelsContext");
export const useNarrowbandContext = () => useCtx(NarrowbandCtx, "useNarrowbandContext");
export const useDisplayContext = () => useCtx(DisplayCtx, "useDisplayContext");
export const useDqContext = () => useCtx(DqCtx, "useDqContext");

export function useSelectedRowOrder(): RowOrder {
  return rowOrderOf(useContext(FileCtx)?.file?.result?.header);
}

export function imagePathOf(file: ProcessedFile | null): string | null {
  return file !== null && file.status !== FILE_STATUS.SPECTRUM ? file.path : null;
}

export function useDisplayedImage(): DisplayedImage {
  const { file } = useCtx(FileCtx, "useDisplayedImage");
  const { processed } = useCtx(RenderCtx, "useDisplayedImage");
  const filePath = imagePathOf(file);
  const fileDims = file?.result?.dimensions ?? null;
  const filePreviewUrl = file?.result?.previewUrl ?? null;
  return useMemo<DisplayedImage>(
    () => ({
      path: processed?.fitsPath ?? filePath,
      dimensions: processed?.dimensions ?? fileDims,
      isProcessed: processed !== null,
      label: processed?.label ?? null,
      previewOnly: processed !== null && processed.previewUrl !== null && processed.fitsPath === null,
      previewUrl: processed?.previewUrl ?? filePreviewUrl,
    }),
    [processed, filePath, fileDims, filePreviewUrl],
  );
}

interface Props {
  file: ProcessedFile | null;
  doneFiles: ProcessedFile[];
  children: React.ReactNode;
}

const RENDER_CACHE_MAX = 50;
const renderRecords = new Map<string, FileRenderState>();
let renderVersionSeq = 0;

function nextRenderVersion(): number {
  renderVersionSeq += 1;
  return renderVersionSeq;
}

export function getRenderRecord(fileKey: string): FileRenderState | null {
  return renderRecords.get(fileKey) ?? null;
}

export function listRenderRecords(): FileRenderState[] {
  return [...renderRecords.values()];
}

interface RenderView extends FileRenderState {
  key: string | null;
}

const EMPTY_VIEW: RenderView = { key: null, processed: null, chain: EMPTY_CHAIN, version: 0, historyId: null };

function viewFor(key: string | null): RenderView {
  const record = key ? renderRecords.get(key) : undefined;
  return record ? { key, ...record } : { ...EMPTY_VIEW, key };
}

interface StfPreviewState {
  key: string | null;
  version: number;
  url: string | null;
}

const NO_STF_PREVIEW: StfPreviewState = { key: null, version: 0, url: null };

const DEFAULT_STF: StfParams = { shadow: 0, midtone: 0.5, highlight: 1 };

const PREVIEW_MAX_DIM_CAP = 2048;

function computePreviewMaxDim(): number {
  const dpr = window.devicePixelRatio || 1;
  return Math.min(Math.round(Math.max(window.innerWidth, window.innerHeight) * dpr), PREVIEW_MAX_DIM_CAP);
}

export function fileKeyOf(file: ProcessedFile | null): string | null {
  return file ? `${file.id}|${file.path}` : null;
}

type CompositeActions = ReturnType<typeof useCompositeActions>;

interface SeenFile {
  key: string | null;
  isRgb: boolean;
  previewUrl: string | null;
}

const NO_SEEN_FILE: SeenFile = { key: null, isRgb: false, previewUrl: null };

function copyStf(s: StfParams): StfParams {
  return { shadow: s.shadow, midtone: s.midtone, highlight: s.highlight };
}

export type RgbSeedActions = Pick<CompositeActions, "initRgb" | "setCompositePreviewUrl" | "setCompositeStf" | "setCompositeStfLinked">;

export function seedRgbFileView(composite: RgbSeedActions, result: ProcessResult, entry: FileDisplayEntry | null): void {
  if (result.stf_r && result.stf_g && result.stf_b) {
    const auto = { r: copyStf(result.stf_r), g: copyStf(result.stf_g), b: copyStf(result.stf_b) };
    composite.initRgb(result.previewUrl ?? null, auto.r, auto.g, auto.b);
    const seed = rgbSeed(entry, auto);
    if (sameRgbStf(seed, { ...auto, linked: false })) return;
    composite.setCompositeStf(seed.r, seed.g, seed.b);
    composite.setCompositeStfLinked(seed.linked);
  } else if (result.previewUrl) {
    composite.setCompositePreviewUrl(result.previewUrl);
  }
}

interface DisplayToken {
  fileKey: string | null;
  groupKey: string | null;
  sameGroup: boolean;
}

function sameDisplayToken(a: DisplayToken | null, b: DisplayToken): boolean {
  return a !== null && a.fileKey === b.fileKey && a.groupKey === b.groupKey && a.sameGroup === b.sameGroup;
}

function useOptionalWizardCompositeReady(): boolean {
  try {
    return useComposeWizardContext().state.compositeReady;
  } catch {
    return false;
  }
}

export function PreviewProvider({ file, doneFiles, children }: Props) {
  const composite = useCompositeActions();
  const { compositePreviewUrl } = useCompositePreview();
  const wizardCompositeReady = useOptionalWizardCompositeReady();

  const [histData, setHistData] = useState<HistogramData | null>(null);
  const [histDataPath, setHistDataPath] = useState<string | null>(null);
  const [stfParams, setStfParams] = useState<StfParams>(DEFAULT_STF);
  const [isCube, setIsCube] = useState(false);
  const [isSpectralCube, setIsSpectralCube] = useState(false);
  const [spectralReason, setSpectralReason] = useState<string | null>(null);
  const [cubeDims, setCubeDims] = useState<CubeDims | null>(null);
  const [ramp, setRamp] = useState<RampInfo | null>(null);
  const [rampSource, setRampSource] = useState<RampSource | null>(null);
  const [cubeFileKey, setCubeFileKey] = useState<string | null>(null);
  const [rgbChannels, setRgbChannels] = useState<RgbChannelMap | null>(null);
  const [view, setView] = useState<RenderView>(EMPTY_VIEW);
  const [stfPreview, setStfPreview] = useState<StfPreviewState>(NO_STF_PREVIEW);
  const [rawPixels, setRawPixels] = useState<RawPixelData | null>(null);
  const [rawPixelsLoading, setRawPixelsLoading] = useState(false);
  const [rawPixelsError, setRawPixelsError] = useState<string | null>(null);
  const [rawPixelsSource, setRawPixelsSource] = useState<HeldPixelsSource | null>(null);
  const [rgbRawPixels, setRgbRawPixels] = useState<RawRgbPixelData | null>(null);
  const [rgbRawPixelsLoading, setRgbRawPixelsLoading] = useState(false);
  const [rgbRawPixelsError, setRgbRawPixelsError] = useState<string | null>(null);
  const [narrowbandPalette, setNarrowbandPalette] = useState<PaletteSuggestion | null>(null);
  const [narrowbandFilters, setNarrowbandFilters] = useState<NarrowbandFilterDetection[]>([]);
  const [selectedPalette, setSelectedPaletteRaw] = useState("SHO");
  const [displayState, setDisplayState] = useState<HintedDisplay>(() =>
    initialHintedDisplay(withLook(loadDisplaySettings(), displayMemory.get().defaults)),
  );
  const display = displayState.display;
  const [linear, setLinear] = useState<LinearUndo | null>(null);
  const [sameGroup, setSameGroupState] = useState(() => displayMemory.get().sameGroup);
  const [displayToken, setDisplayToken] = useState<DisplayToken | null>(null);
  const autoStfRef = useRef<StfParams | null>(null);
  const [limits, setLimits] = useState<ScaleLimits | null>(null);
  const [limitsSource, setLimitsSource] = useState<string | null>(null);
  const [limitsLoading, setLimitsLoading] = useState(false);
  const [limitsError, setLimitsError] = useState<string | null>(null);
  const [histError, setHistError] = useState<{ source: string; message: string } | null>(null);
  const [lut, setLut] = useState<Uint8Array | null>(GRAY_LUT_RGBA);
  const [flagTable, setFlagTable] = useState<DqFlagTableResult | null>(null);
  const [flagTableSource, setFlagTableSource] = useState<string | null>(null);
  const [flagTableError, setFlagTableError] = useState<string | null>(null);
  const [flagTableErrorSource, setFlagTableErrorSource] = useState<string | null>(null);
  const [flagTableRefetch, setFlagTableRefetch] = useState(0);
  const [dqMaskSource, setDqMaskSource] = useState<string | null>(null);
  const [overlay, setOverlayRaw] = useState<DqOverlaySettings>(DEFAULT_DQ_OVERLAY);
  const [excludeDq, setExcludeDq] = useState(false);
  const [dqMask, setDqMask] = useState<DqMaskData | null>(null);
  const [dqMaskLoading, setDqMaskLoading] = useState(false);
  const [dqMaskError, setDqMaskError] = useState<string | null>(null);
  const [dqMaskRefetch, setDqMaskRefetch] = useState(0);

  const fileKey = fileKeyOf(file);
  const inputRevision = scientificInputRevisionOf(file);
  const selected = view.key === fileKey ? view : fileKey ? viewFor(fileKey) : EMPTY_VIEW;
  let current = view.key === fileKey ? view : EMPTY_VIEW;
  if (selected.processed?.kind === "cube" && selected.processed.inputRevision !== inputRevision) {
    const record: FileRenderState = { processed: null, chain: EMPTY_CHAIN, version: nextRenderVersion(), historyId: selected.historyId };
    current = { ...record, key: fileKey };
    if (fileKey) {
      if (record.historyId === null) renderRecords.delete(fileKey);
      else putCapped(renderRecords, fileKey, record, RENDER_CACHE_MAX);
    }
    setView(current);
    setStfPreview(NO_STF_PREVIEW);
  } else if (view.key !== fileKey) {
    setView(selected);
    setStfPreview(NO_STF_PREVIEW);
  }
  const processed = current.processed;
  const processedVersion = current.version;
  const processedPath = processed?.fitsPath ?? null;
  const filePath = file?.path ?? null;
  const imagePath = imagePathOf(file);
  const isSpectrum = file?.status === FILE_STATUS.SPECTRUM;
  const groupKey = useMemo(() => displayGroupKey(file), [file]);
  const stfSource = stfSourceKey({ filePath, processedPath, version: processedVersion, excludeDq });
  const nextDisplayToken: DisplayToken = { fileKey, groupKey, sameGroup };
  if (!sameDisplayToken(displayToken, nextDisplayToken)) {
    setDisplayToken(nextDisplayToken);
    const doc = displayMemory.get();
    const resolved = resolveFileDisplay(doc, filePath, groupKey);
    setDisplayState((s) => fileDisplayState(s, resolved.look, processed));
    setLinear(resolved.linear);
    if (displayToken !== null && displayToken.fileKey === fileKey) {
      const stf = resolveStf(fileEntry(doc, filePath), stfSource, processedPath !== null, autoStfRef.current, resolved.linear !== null);
      if (stf) setStfParams(stf);
    }
  }
  const [hintSource, setHintSource] = useState<ProcessedResult | null>(processed);
  if (hintSource !== processed) {
    setHintSource(processed);
    setDisplayState((s) => displayForRecordChange(s, hintSource, processed));
  }
  const chain = current.chain;
  const sourceVersion = pixelSourceVersion(file, processedPath, processedVersion);
  const limitsKey = imagePath ? heldPixelsSourceKey(processedPath ?? imagePath, sourceVersion) : null;
  const histKey = imagePath ? `${heldPixelsSourceKey(processedPath ?? imagePath, sourceVersion)}|${excludeDq}` : null;
  const displayedDims = processed?.dimensions ?? file?.result?.dimensions ?? null;
  const processedPreviewOnly = processed !== null && processed.fitsPath === null && processed.previewUrl !== null;
  const stfPreviewUrl =
    !processedPreviewOnly && stfPreview.key === fileKey && stfPreview.version === processedVersion ? stfPreview.url : null;

  const previousFileRevisionRef = useRef<string | null>(null);
  const histSeqRef = useRef(0);
  const flagTableSeqRef = useRef(0);
  const overlayTableLabelRef = useRef<string | null>(null);
  const dqMaskSeqRef = useRef(0);
  const dqMaskKeyRef = useRef("");
  const excludeDqRef = useRef(excludeDq);
  excludeDqRef.current = excludeDq;
  const limitsSeqRef = useRef(0);
  const seqRef = useRef(0);
  const rawPixelsAbortRef = useRef(0);
  const rgbRawPixelsAbortRef = useRef(0);
  const lastFetchMaxDimRef = useRef(0);
  const rgbSourceRef = useRef<{ path: string | null; displayReferred: boolean }>({ path: null, displayReferred: false });
  const narrowbandKeyRef = useRef("");
  const narrowbandSeqRef = useRef(0);
  const starOverlayRef = useRef<HTMLCanvasElement>(null);

  const rawPixelsRef = useRef(rawPixels);
  rawPixelsRef.current = rawPixels;
  const rawPixelsSourceRef = useRef(rawPixelsSource);
  rawPixelsSourceRef.current = rawPixelsSource;
  const rgbHeldSourceRef = useRef<string | null>(null);
  const sourceVersionRef = useRef(sourceVersion);
  sourceVersionRef.current = sourceVersion;
  const displayedDimsRef = useRef(displayedDims);
  displayedDimsRef.current = displayedDims;
  const rawPixelsLoadingRef = useRef(rawPixelsLoading);
  rawPixelsLoadingRef.current = rawPixelsLoading;
  const rgbRawPixelsRef = useRef(rgbRawPixels);
  rgbRawPixelsRef.current = rgbRawPixels;
  const rgbRawPixelsLoadingRef = useRef(rgbRawPixelsLoading);
  rgbRawPixelsLoadingRef.current = rgbRawPixelsLoading;
  const filePathRef = useRef(file?.path);
  filePathRef.current = file?.path;
  const imagePathRef = useRef(imagePath);
  imagePathRef.current = imagePath;
  const fileKeyRef = useRef(fileKey);
  fileKeyRef.current = fileKey;
  const fileRef = useRef(file);
  fileRef.current = file;
  const compositeRef = useRef(composite);
  compositeRef.current = composite;
  const isSpectrumRef = useRef(isSpectrum);
  isSpectrumRef.current = isSpectrum;
  const viewRef = useRef<RenderView>(current);
  viewRef.current = current;
  const processedRef = useRef<ProcessedResult | null>(processed);
  processedRef.current = processed;
  const liveCompositeUrlRef = useRef(compositePreviewUrl);
  liveCompositeUrlRef.current = compositePreviewUrl;
  const wizardReadyRef = useRef(wizardCompositeReady);
  wizardReadyRef.current = wizardCompositeReady;
  const seenFileRef = useRef<SeenFile>(NO_SEEN_FILE);
  const displayStateRef = useRef(displayState);
  displayStateRef.current = displayState;
  const linearRef = useRef(linear);
  linearRef.current = linear;
  const sourceKeyRef = useRef(stfSource);
  sourceKeyRef.current = stfSource;
  const groupKeyRef = useRef(groupKey);
  groupKeyRef.current = groupKey;
  const isProcessedRef = useRef(processedPath !== null);
  isProcessedRef.current = processedPath !== null;

  const currentFileKey = useCallback(() => fileKeyRef.current, []);

  const commitView = useCallback((next: RenderView) => {
    viewRef.current = next;
    processedRef.current = next.processed;
    setView(next);
  }, []);

  const publishProcessed = useCallback(
    (key: string, result: ProcessedResult, chainUpdate?: (c: ProcessingChain) => ProcessingChain) => {
      const isCurrent = key === fileKeyRef.current;
      const base = renderRecords.get(key) ?? (isCurrent ? viewRef.current : null);
      const baseChain = base?.chain ?? EMPTY_CHAIN;
      const version = nextRenderVersion();
      const processed: ProcessedResult = {
        ...result,
        previewUrl: result.previewUrl ? withVersionParam(result.previewUrl, version) : null,
      };
      const record: FileRenderState = {
        processed,
        chain: chainForPublish(baseChain, processed, chainUpdate),
        version,
        historyId: base?.historyId ?? null,
      };
      putCapped(renderRecords, key, record, RENDER_CACHE_MAX);
      if (isCurrent) commitView({ key, ...record });
    },
    [commitView],
  );

  const setChain = useCallback(
    (key: string, update: (c: ProcessingChain) => ProcessingChain) => {
      const isCurrent = key === fileKeyRef.current;
      const base = renderRecords.get(key) ?? (isCurrent ? viewRef.current : null);
      const record: FileRenderState = {
        processed: base?.processed ?? null,
        chain: update(base?.chain ?? EMPTY_CHAIN),
        version: base?.version ?? 0,
        historyId: base?.historyId ?? null,
      };
      putCapped(renderRecords, key, record, RENDER_CACHE_MAX);
      if (isCurrent) commitView({ key, ...record });
    },
    [commitView],
  );

  const resetProcessed = useCallback(() => {
    const key = fileKeyRef.current;
    if (!key) return;
    const historyId = (renderRecords.get(key) ?? viewRef.current).historyId;
    const record: FileRenderState = { processed: null, chain: EMPTY_CHAIN, version: nextRenderVersion(), historyId };
    if (historyId === null) renderRecords.delete(key);
    else putCapped(renderRecords, key, record, RENDER_CACHE_MAX);
    commitView({ key, ...record });
  }, [commitView]);

  const setHistoryId = useCallback(
    (key: string, historyId: string | null) => {
      const isCurrent = key === fileKeyRef.current;
      const base = renderRecords.get(key) ?? (isCurrent ? viewRef.current : null);
      if (!base || base.historyId === historyId) return;
      const record: FileRenderState = { processed: base.processed, chain: base.chain, version: base.version, historyId };
      putCapped(renderRecords, key, record, RENDER_CACHE_MAX);
      if (isCurrent) commitView({ key, ...record });
    },
    [commitView],
  );

  const forgetOutputs = useCallback(
    (paths: string[]) => {
      if (paths.length === 0) return;
      for (const [key, record] of [...renderRecords]) {
        const pruned = pruneRecord(record, paths);
        if (pruned === null) renderRecords.delete(key);
        else if (pruned !== record) renderRecords.set(key, pruned);
      }
      const key = fileKeyRef.current;
      if (!key) return;
      const live = viewRef.current;
      const pruned = pruneRecord(live, paths);
      if (pruned === null) {
        resetProcessed();
        return;
      }
      if (pruned !== live) commitView({ ...pruned, key });
    },
    [commitView, resetProcessed],
  );

  const setStfPreviewUrl = useCallback(
    (url: string | null) => {
      if (fileKeyRef.current !== fileKey || viewRef.current.version !== processedVersion) return;
      setStfPreview({ key: fileKey, version: processedVersion, url });
    },
    [fileKey, processedVersion],
  );

  const setOverlay = useCallback((patch: Partial<DqOverlaySettings>) => {
    setOverlayRaw((prev) => ({ ...prev, ...patch }));
  }, []);

  const retryFlagTable = useCallback(() => {
    setFlagTableRefetch((count) => count + 1);
  }, []);

  const setSelectedPalette = useCallback((p: string) => {
    setSelectedPaletteRaw(p);
    narrowbandKeyRef.current = "";
  }, []);

  const commitDisplayEdit = useCallback((edit: DisplayEdit, lookTouched: boolean) => {
    const next = patchHintedDisplay(displayStateRef.current, edit.patch);
    displayStateRef.current = next;
    setDisplayState(next);
    const persisted = persistableDisplay(next);
    if (persisted) saveDisplaySettings(persisted);
    const path = filePathRef.current ?? null;
    if (persisted && path && lookTouched) {
      const look = pickLook(persisted);
      const group = groupKeyRef.current;
      displayMemory.update((d) => rememberLook(d, path, group, look, edit.linear));
    }
    linearRef.current = edit.linear;
    setLinear(edit.linear);
    if (edit.restoreStf) {
      const restored = resolveStf(fileEntry(displayMemory.get(), path), sourceKeyRef.current, isProcessedRef.current, autoStfRef.current, false);
      setStfParams(restored ?? DEFAULT_STF);
    }
  }, []);

  const setDisplay = useCallback(
    (patch: Partial<DisplaySettings>) => {
      const edit: DisplayEdit = displayStateRef.current.snapshot
        ? { patch, linear: linearRef.current, restoreStf: false }
        : editWithLinear(patch, linearRef.current);
      commitDisplayEdit(edit, patchTouchesLook(patch));
    },
    [commitDisplayEdit],
  );

  const toggleLinear = useCallback(() => {
    const state = displayStateRef.current;
    if (!filePathRef.current || state.snapshot) return;
    const edit = linearToggle(state.display, linearRef.current);
    commitDisplayEdit(edit, true);
    if (edit.linear) setStfParams(IDENTITY_STF);
  }, [commitDisplayEdit]);

  const resetDisplay = useCallback(() => {
    commitDisplayEdit({ patch: DEFAULT_DISPLAY_SETTINGS, linear: null, restoreStf: false }, true);
    const path = filePathRef.current;
    if (path) {
      const slot = isProcessedRef.current ? "stfProcessed" : "stf";
      displayMemory.update((d) => rememberStf(d, path, slot, null));
    }
    setStfParams(autoStfRef.current ?? DEFAULT_STF);
  }, [commitDisplayEdit]);

  const setAsDefault = useCallback(() => {
    const state = displayStateRef.current;
    const look = defaultsLook(pickLook(state.snapshot ?? state.display));
    displayMemory.update((d) => setDefaults(d, look));
  }, []);

  const setSameGroup = useCallback((on: boolean) => {
    setSameGroupState(on);
    displayMemory.update((d) => setSameGroupDoc(d, on));
  }, []);

  const setUserStf = useCallback((p: StfParams) => {
    setStfParams(p);
    const path = filePathRef.current;
    if (!path) return;
    const slot = isProcessedRef.current ? "stfProcessed" : "stf";
    const value = { source: sourceKeyRef.current, params: p };
    const persisted = linearRef.current ? persistableDisplay(displayStateRef.current) : null;
    const group = groupKeyRef.current;
    displayMemory.update((d) => {
      const withStf = rememberStf(d, path, slot, value);
      return persisted ? rememberLook(withStf, path, group, pickLook(persisted), null) : withStf;
    });
    if (persisted) {
      linearRef.current = null;
      setLinear(null);
    }
  }, []);

  const {
    stretch: displayStretch,
    limits: displayLimits,
    percentileLow,
    percentileHigh,
    zscaleContrast,
    userLo,
    userHi,
    colormap: displayColormap,
    symmetric: displaySymmetric,
    centre: displayCentre,
  } = display;

  useEffect(() => {
    const seq = ++limitsSeqRef.current;
    if (!imagePath || displayStretch === "mtf") {
      setLimitsLoading(false);
      setLimitsError(null);
      return;
    }
    setLimitsLoading(true);
    const requestKey = limitsKey;
    const timer = window.setTimeout(() => {
      computeScaleLimits(processedPath ?? imagePath, {
        ...DEFAULT_DISPLAY_SETTINGS,
        limits: displayLimits,
        percentileLow,
        percentileHigh,
        zscaleContrast,
        userLo,
        userHi,
        symmetric: displaySymmetric,
        centre: displayCentre,
      }, excludeDq)
        .then((res) => {
          if (limitsSeqRef.current !== seq) return;
          setLimits(res);
          setLimitsSource(requestKey);
          setLimitsError(null);
        })
        .catch((err) => {
          if (limitsSeqRef.current !== seq) return;
          console.error("[AstroBurst] Scale limits failed:", err);
          setLimits(null);
          setLimitsSource(null);
          setLimitsError(err instanceof Error ? err.message : String(err));
        })
        .finally(() => {
          if (limitsSeqRef.current !== seq) return;
          setLimitsLoading(false);
        });
    }, LIMITS_DEBOUNCE_MS);
    return () => {
      window.clearTimeout(timer);
    };
  }, [imagePath, processedPath, sourceVersion, limitsKey, excludeDq, displayStretch, displayLimits, percentileLow, percentileHigh, zscaleContrast, userLo, userHi, displaySymmetric, displayCentre]);

  useEffect(() => {
    let cancelled = false;
    getColormapLut(displayColormap)
      .then((rgba) => {
        if (cancelled) return;
        setLut(rgba);
      })
      .catch((err) => {
        if (cancelled) return;
        console.warn("[AstroBurst] Colormap LUT fetch failed, using gray:", err);
        setLut(GRAY_LUT_RGBA);
      });
    return () => {
      cancelled = true;
    };
  }, [displayColormap]);

  useEffect(() => {
    const lights = sortByFrameKind(doneFiles).lights;
    if (lights.length < 2) return;
    const paths = lights.map((f) => f.path);
    const key = paths.join("|") + "|" + selectedPalette;
    if (key === narrowbandKeyRef.current) return;
    let timer = 0;
    const attempt = () => {
      if (fileStore.getIsProcessing()) {
        timer = window.setTimeout(attempt, 400);
        return;
      }
      const seq = ++narrowbandSeqRef.current;
      detectNarrowbandFilters(paths, selectedPalette)
        .then((result) => {
          if (narrowbandSeqRef.current !== seq) return;
          narrowbandKeyRef.current = key;
          if (result?.palette) setNarrowbandPalette(result.palette);
          if (result?.filters) setNarrowbandFilters(result.filters);
        })
        .catch(() => {});
    };
    timer = window.setTimeout(attempt, 250);
    return () => window.clearTimeout(timer);
  }, [doneFiles, selectedPalette]);

  const loadRawPixels = useCallback((force = false) => {
    const path = processedRef.current?.fitsPath ?? imagePathRef.current;
    if (!path) return;
    if (!force && (rawPixelsRef.current || rawPixelsLoadingRef.current)) return;
    setRawPixelsLoading(true);
    setRawPixelsError(null);
    const seq = ++rawPixelsAbortRef.current;
    const maxDim = computePreviewMaxDim();
    lastFetchMaxDimRef.current = maxDim;
    const source: HeldPixelsSource = { key: heldPixelsSourceKey(path, sourceVersionRef.current), dims: displayedDimsRef.current };
    getRawPixelsPreview(path, maxDim)
      .then((result) => {
        if (rawPixelsAbortRef.current !== seq) return;
        setRawPixels(rawPixelsHolder(result));
        setRawPixelsSource(source);
      })
      .catch((err) => {
        if (rawPixelsAbortRef.current !== seq) return;
        console.error("[AstroBurst] Raw pixels load failed:", err);
        setRawPixelsError(err instanceof Error ? err.message : String(err));
        if (rawPixelsSourceRef.current?.key === source.key) return;
        setRawPixels(null);
        setRawPixelsSource(null);
      })
      .finally(() => {
        if (rawPixelsAbortRef.current !== seq) return;
        setRawPixelsLoading(false);
      });
  }, []);

  const clearRawPixels = useCallback(() => {
    rawPixelsAbortRef.current++;
    setRawPixels(null);
    setRawPixelsSource(null);
    setRawPixelsLoading(false);
    setRawPixelsError(null);
  }, []);

  const loadRgbRawPixels = useCallback((source: string | null, force = false, displayReferred = false) => {
    if (!force && (rgbRawPixelsRef.current || rgbRawPixelsLoadingRef.current)) return;
    setRgbRawPixelsLoading(true);
    setRgbRawPixelsError(null);
    const seq = ++rgbRawPixelsAbortRef.current;
    const maxDim = computePreviewMaxDim();
    lastFetchMaxDimRef.current = maxDim;
    rgbSourceRef.current = { path: source, displayReferred };
    getRawRgbPixelsPreview(source, maxDim, displayReferred)
      .then((result) => {
        if (rgbRawPixelsAbortRef.current !== seq) return;
        rgbHeldSourceRef.current = source;
        setRgbRawPixels(result);
      })
      .catch((err) => {
        if (rgbRawPixelsAbortRef.current !== seq) return;
        console.error("[AstroBurst] RGB raw pixels load failed:", err);
        setRgbRawPixelsError(err instanceof Error ? err.message : String(err));
        if (rgbHeldSourceRef.current === source) return;
        rgbHeldSourceRef.current = null;
        setRgbRawPixels(null);
      })
      .finally(() => {
        if (rgbRawPixelsAbortRef.current !== seq) return;
        setRgbRawPixelsLoading(false);
      });
  }, []);

  const clearRgbRawPixels = useCallback(() => {
    rgbRawPixelsAbortRef.current++;
    rgbHeldSourceRef.current = null;
    setRgbRawPixels(null);
    setRgbRawPixelsLoading(false);
    setRgbRawPixelsError(null);
  }, []);

  useEffect(() => {
    let timer = 0;
    const onResize = () => {
      window.clearTimeout(timer);
      timer = window.setTimeout(() => {
        const prev = lastFetchMaxDimRef.current;
        if (prev === 0 || prev >= PREVIEW_MAX_DIM_CAP) return;
        const next = computePreviewMaxDim();
        if (next <= prev * 1.25) return;
        if (rawPixelsRef.current) {
          loadRawPixels(true);
          setDqMaskRefetch((c) => c + 1);
        }
        if (rgbRawPixelsRef.current) loadRgbRawPixels(rgbSourceRef.current.path, true, rgbSourceRef.current.displayReferred);
      }, 300);
    };
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("resize", onResize);
      window.clearTimeout(timer);
    };
  }, [loadRawPixels, loadRgbRawPixels]);

  useEffect(() => {
    const file = fileRef.current;
    const fileKey = fileKeyRef.current;
    const composite = compositeRef.current;
    const isSpectrum = isSpectrumRef.current;
    const processedPath = processedRef.current?.fitsPath ?? null;
    if (!file?.path || inputRevision === previousFileRevisionRef.current) return;
    previousFileRevisionRef.current = inputRevision;

    setHistData(null);
    setHistDataPath(null);
    setFlagTable(null);
    setOverlayRaw(DEFAULT_DQ_OVERLAY);
    overlayTableLabelRef.current = null;
    setDqMask(null);
    setDqMaskLoading(false);
    setDqMaskError(null);
    dqMaskKeyRef.current = "";
    dqMaskSeqRef.current++;
    flagTableSeqRef.current++;
    histSeqRef.current++;
    autoStfRef.current = null;
    setStfParams(DEFAULT_STF);
    displayMemory.update((d) => touchFile(d, file.path));
    setIsCube(false);
    setIsSpectralCube(false);
    setSpectralReason(null);
    setCubeDims(null);
    setRamp(null);
    setRampSource(null);
    setCubeFileKey(fileKey);
    resetRampIntegration();
    setRawPixels(null);
    setRawPixelsSource(null);
    setRawPixelsLoading(false);
    setRawPixelsError(null);
    rgbHeldSourceRef.current = null;
    setRgbRawPixels(null);
    setRgbRawPixelsLoading(false);
    setRgbRawPixelsError(null);
    setNarrowbandPalette(null);
    setLimits(null);
    setLimitsSource(null);
    setHistError(null);
    rawPixelsAbortRef.current++;
    rgbRawPixelsAbortRef.current++;

    const isRgbFits = file.result?.is_rgb === true;
    const previous = seenFileRef.current;
    seenFileRef.current = { key: fileKey, isRgb: isRgbFits, previewUrl: file.result?.previewUrl ?? null };

    const compositeAction = fileSwitchCompositeAction({
      livePreviewUrl: liveCompositeUrlRef.current,
      previousFileRgbUrl: previous.isRgb ? previous.previewUrl : null,
      wizardCompositeReady: wizardReadyRef.current,
    });
    if (compositeAction === "park") composite.park();
    else composite.resetComposite();

    const seq = ++seqRef.current;
    const stale = () => seqRef.current !== seq;
    if (isSpectrum) return;

    if (isRgbFits && file.result) seedRgbFileView(composite, file.result, fileEntry(displayMemory.get(), file.path));

    const precomputedAutoStf = file.result?.histogram?.auto_stf ?? null;
    if (excludeDqRef.current && !processedPath && precomputedAutoStf) {
      autoStfRef.current = precomputedAutoStf;
      const source = stfSourceKey({ filePath: file.path, processedPath: null, version: 0, excludeDq: true });
      const stf = resolveStf(fileEntry(displayMemory.get(), file.path), source, false, precomputedAutoStf, linearRef.current !== null);
      if (stf) setStfParams(stf);
    }

    const naxis3 = file.result?.header?.NAXIS3;
    const n3 = naxis3 ? parseInt(naxis3, 10) : 0;
    const openPlan = rampOpenPlan(file.path, n3, isRgbFits);
    const probeRamp = () =>
      getRampInfo(file.path)
        .then((info) => {
          if (stale() || !info.ramp) return;
          setRamp(info.ramp);
          setRampSource(info.source);
        })
        .catch(() => {});
    if (openPlan === "cube") {
      setIsCube(true);
      getCubeInfo(file.path)
        .then((info) => {
          if (stale()) return;
          setCubeDims(info);
          if (info?.spectral_classification) {
            setIsSpectralCube(info.spectral_classification.is_spectral || false);
            setSpectralReason(info.spectral_classification.reason || null);
          }
          const cubeRamp = (info as CubeInfoWithRamp).ramp ?? null;
          setRamp(cubeRamp);
          setRampSource(cubeRamp ? "fits" : null);
        })
        .catch(() => {
          if (!stale()) probeRamp();
        });
    } else if (openPlan === "asdf_ramp") {
      setIsCube(true);
      probeRamp();
    }
  }, [inputRevision]);

  const fileResult = file?.result ?? null;

  useEffect(() => {
    const seen = seenFileRef.current;
    const sameFile = seen.key === fileKey;
    const isRgb = fileResult?.is_rgb === true;
    const nextPreviewUrl = fileResult?.previewUrl ?? null;
    const reseed = reseedsRgbFileView({
      sameFile,
      isRgb,
      previousPreviewUrl: seen.previewUrl,
      nextPreviewUrl,
      livePreviewUrl: liveCompositeUrlRef.current,
    });
    if (sameFile) seenFileRef.current = { key: fileKey, isRgb, previewUrl: nextPreviewUrl };
    if (reseed && fileResult) seedRgbFileView(composite, fileResult, fileEntry(displayMemory.get(), filePathRef.current ?? null));
  }, [fileKey, fileResult, composite]);

  const precomputedHist = file?.result?.histogram ?? null;

  useEffect(() => {
    if (!fileKey || !imagePath) return;
    const seq = ++histSeqRef.current;
    const precomputed = processedPath || excludeDq ? null : precomputedHist;
    const histPath = processedPath ?? imagePath;
    const source = stfSourceKey({ filePath: imagePath, processedPath, version: sourceVersion, excludeDq });
    const requestKey = histKey;
    const applyAutoStf = (auto: StfParams | null) => {
      autoStfRef.current = auto;
      const stf = resolveStf(fileEntry(displayMemory.get(), imagePath), source, processedPath !== null, auto, linearRef.current !== null);
      if (stf) setStfParams(stf);
    };
    if (precomputed?.bins) {
      setHistData(precomputed);
      setHistDataPath(histPath);
      setHistError(null);
      applyAutoStf(precomputed.auto_stf ?? null);
      return;
    }
    computeHistogram(histPath, excludeDq)
      .then((data) => {
        if (histSeqRef.current !== seq) return;
        setHistData(data);
        setHistDataPath(histPath);
        setHistError(null);
        applyAutoStf(data.auto_stf ?? null);
      })
      .catch((err) => {
        if (histSeqRef.current !== seq) return;
        console.error("[AstroBurst] Histogram fetch failed:", err);
        autoStfRef.current = null;
        const stf = resolveStf(fileEntry(displayMemory.get(), imagePath), source, processedPath !== null, null, linearRef.current !== null);
        setStfParams(stf ?? DEFAULT_STF);
        if (requestKey !== null) setHistError({ source: requestKey, message: err instanceof Error ? err.message : String(err) });
      });
  }, [fileKey, imagePath, processedPath, sourceVersion, excludeDq, precomputedHist, histKey]);

  const plane = file?.result?.plane ?? null;
  const dqRgbView = rgbViewOf({ compositePreviewUrl, fileIsRgb: !!file?.result?.is_rgb, filePath: imagePath, filePreviewUrl: file?.result?.previewUrl ?? null, processed });
  const dqPath = processedPreviewOnly || dqRgbView !== null ? null : processedPath ?? imagePath;
  const dqSource = dqPath ? `${dqPath}|${sourceVersion}` : null;
  const flagTablePath = dqPath !== null && (processed !== null || !!plane?.dq_ref) ? dqPath : null;
  const activeFlagTable = dqSource !== null && flagTableSource === dqSource ? flagTable : null;
  const activeFlagTableError = dqSource !== null && flagTableErrorSource === dqSource ? flagTableError : null;
  const flagTableLoading = flagTablePath !== null && activeFlagTable === null && activeFlagTableError === null;
  const dqRef = dqPath === null ? null : activeFlagTable ? activeFlagTable.dq_ref : processed === null ? plane?.dq_ref ?? null : null;
  const activeDqMask = dqSource !== null && dqMaskSource === `${dqSource}|${overlay.mask}` ? dqMask : null;
  const compositeShown = dqRgbView?.kind === "composite";
  const processedLabel = processed?.label ?? null;
  const dqTarget = useMemo<DqTarget>(
    () => (compositeShown ? { kind: "composite" } : processedLabel !== null ? { kind: "product", label: processedLabel } : { kind: "file" }),
    [compositeShown, processedLabel],
  );

  useEffect(() => {
    const dqMaskSeq = dqMaskSeqRef;
    ++dqMaskSeqRef.current;
    dqMaskKeyRef.current = "";
    setDqMask(null);
    setDqMaskSource(null);
    setDqMaskLoading(false);
    setDqMaskError(null);
    return () => { ++dqMaskSeq.current; };
  }, [dqSource]);

  useEffect(() => {
    const flagTableSeq = flagTableSeqRef;
    const seq = ++flagTableSeqRef.current;
    setFlagTable(null);
    setFlagTableSource(null);
    setFlagTableError(null);
    setFlagTableErrorSource(null);
    if (!flagTablePath) return;
    getDqFlagTable(flagTablePath)
      .then((table) => {
        if (flagTableSeqRef.current !== seq) return;
        setFlagTable(table);
        setFlagTableSource(dqSource);
        if (overlayTableLabelRef.current === table.label) return;
        overlayTableLabelRef.current = table.label;
        setOverlayRaw((prev) => ({ ...prev, mask: table.default_mask }));
      })
      .catch((err) => {
        if (flagTableSeqRef.current !== seq) return;
        console.error("[AstroBurst] DQ flag table fetch failed:", err);
        setFlagTableError(err instanceof Error ? err.message : String(err));
        setFlagTableErrorSource(dqSource);
      });
    return () => { ++flagTableSeq.current; };
  }, [dqSource, flagTablePath, flagTableRefetch]);

  const overlayEnabled = overlay.enabled;
  const overlayMask = overlay.mask;

  useEffect(() => {
    const dqMaskSeq = dqMaskSeqRef;
    if (!dqPath || !dqRef || !overlayEnabled) {
      setDqMaskLoading(false);
      return;
    }
    const maxDim = computePreviewMaxDim();
    const key = `${dqSource}|${overlayMask}|${maxDim}`;
    if (dqMaskKeyRef.current === key) return;
    dqMaskKeyRef.current = key;
    const seq = ++dqMaskSeqRef.current;
    setDqMaskLoading(true);
    setDqMask(null);
    getDqMaskPreview(dqPath, overlayMask, maxDim)
      .then((mask) => {
        if (dqMaskSeqRef.current !== seq) return;
        setDqMask(mask);
        setDqMaskSource(`${dqSource}|${overlayMask}`);
        setDqMaskError(null);
      })
      .catch((err) => {
        if (dqMaskSeqRef.current !== seq) return;
        dqMaskKeyRef.current = "";
        setDqMaskError(err instanceof Error ? err.message : String(err));
        console.error("[AstroBurst] DQ mask fetch failed:", err);
      })
      .finally(() => {
        if (dqMaskSeqRef.current !== seq) return;
        setDqMaskLoading(false);
      });
    return () => { ++dqMaskSeq.current; dqMaskKeyRef.current = ""; };
  }, [dqSource, dqPath, dqRef, overlayEnabled, overlayMask, dqMaskRefetch]);

  const fileValue = useMemo<FileContextValue>(
    () => ({ file }),
    [file],
  );

  const doneFilesValue = useMemo<DoneFilesContextValue>(
    () => ({ doneFiles }),
    [doneFiles],
  );

  const histValue = useMemo<HistContextValue>(
    () => ({ histData, histDataPath, stfParams, setStfParams: setUserStf }),
    [histData, histDataPath, stfParams, setUserStf],
  );

  const cubeValue = useMemo<CubeContextValue>(
    () => ({ isCube, isSpectrum, isSpectralCube, spectralReason, cubeDims, ramp, rampSource, cubeFileKey }),
    [isCube, isSpectrum, isSpectralCube, spectralReason, cubeDims, ramp, rampSource, cubeFileKey],
  );

  const rgbValue = useMemo<RgbContextValue>(
    () => ({ rgbChannels, setRgbChannels }),
    [rgbChannels],
  );

  const renderValue = useMemo<RenderContextValue>(
    () => ({ processed, processedVersion, chain, stfPreviewUrl }),
    [processed, processedVersion, chain, stfPreviewUrl],
  );

  const renderActionsValue = useMemo<RenderActionsContextValue>(
    () => ({ currentFileKey, publishProcessed, setChain, resetProcessed, setHistoryId, forgetOutputs, setStfPreviewUrl }),
    [currentFileKey, publishProcessed, setChain, resetProcessed, setHistoryId, forgetOutputs, setStfPreviewUrl],
  );

  const rawPixelsValue = useMemo<RawPixelsContextValue>(
    () => ({
      rawPixels, rawPixelsLoading, rawPixelsError, rawPixelsSource, loadRawPixels, clearRawPixels,
      rgbRawPixels, rgbRawPixelsLoading, rgbRawPixelsError, loadRgbRawPixels, clearRgbRawPixels,
    }),
    [
      rawPixels, rawPixelsLoading, rawPixelsError, rawPixelsSource, loadRawPixels, clearRawPixels,
      rgbRawPixels, rgbRawPixelsLoading, rgbRawPixelsError, loadRgbRawPixels, clearRgbRawPixels,
    ],
  );

  const narrowbandValue = useMemo<NarrowbandContextValue>(
    () => ({ narrowbandPalette, narrowbandFilters, selectedPalette, setSelectedPalette }),
    [narrowbandPalette, narrowbandFilters, selectedPalette, setSelectedPalette],
  );

  const starOverlayValue = useMemo<StarOverlayContextValue>(
    () => ({ starOverlayRef }),
    [],
  );

  const linearBlocked = displayState.snapshot ? LINEAR_HINT_TITLE : processedPreviewOnly ? PNG_ONLY_TITLE : null;
  const activeLimits = limitsKey !== null && limitsSource === limitsKey ? limits : null;
  const activeHistError = histKey !== null && histError?.source === histKey ? histError.message : null;
  const displayValue = useMemo<DisplayContextValue>(
    () => ({
      display, setDisplay, limits: activeLimits, lut, limitsLoading, limitsError, histError: activeHistError,
      linear, linearBlocked, toggleLinear, resetDisplay, setAsDefault, sameGroup, setSameGroup,
    }),
    [
      display, setDisplay, activeLimits, lut, limitsLoading, limitsError, activeHistError,
      linear, linearBlocked, toggleLinear, resetDisplay, setAsDefault, sameGroup, setSameGroup,
    ],
  );

  const dqValue = useMemo<DqContextValue>(
    () => ({
      dqRef, dqTarget, flagTable: activeFlagTable, flagTableLoading, flagTableError: activeFlagTableError, retryFlagTable,
      overlay, setOverlay, excludeDq, setExcludeDq, dqMask: activeDqMask, dqMaskLoading, dqMaskError,
    }),
    [
      dqRef, dqTarget, activeFlagTable, flagTableLoading, activeFlagTableError, retryFlagTable,
      overlay, setOverlay, excludeDq, activeDqMask, dqMaskLoading, dqMaskError,
    ],
  );

  return (
    <FileCtx.Provider value={fileValue}>
      <DoneFilesCtx.Provider value={doneFilesValue}>
        <HistCtx.Provider value={histValue}>
          <CubeCtx.Provider value={cubeValue}>
            <RgbCtx.Provider value={rgbValue}>
              <RenderCtx.Provider value={renderValue}>
                <RenderActionsCtx.Provider value={renderActionsValue}>
                <RawPixelsCtx.Provider value={rawPixelsValue}>
                  <NarrowbandCtx.Provider value={narrowbandValue}>
                    <StarOverlayCtx.Provider value={starOverlayValue}>
                      <DisplayCtx.Provider value={displayValue}>
                        <DqCtx.Provider value={dqValue}>
                          {children}
                        </DqCtx.Provider>
                      </DisplayCtx.Provider>
                    </StarOverlayCtx.Provider>
                  </NarrowbandCtx.Provider>
                </RawPixelsCtx.Provider>
                </RenderActionsCtx.Provider>
              </RenderCtx.Provider>
            </RgbCtx.Provider>
          </CubeCtx.Provider>
        </HistCtx.Provider>
      </DoneFilesCtx.Provider>
    </FileCtx.Provider>
  );
}
