import { useState, useCallback, useRef, useEffect, useLayoutEffect, useMemo, useSyncExternalStore } from "react";
import { Image, Cpu, Zap, Loader2, SkipBack, Palette } from "lucide-react";

import { getCubeSpectrum } from "../services/cube";
import { getHeader } from "../services/header";
import { getRampPixelSeries, rampSpectrumFromSeries } from "../services/ramp";
import { useRampIntegration } from "../hooks/useRampStore";
import { rampPixelTarget } from "../utils/rampLabels";
import { probeGpu, isGpuAvailable, onGpuLost, getGpuReason } from "../infrastructure/gpu/GpuSingleton";
import {
  fileKeyOf,
  seedRgbFileView,
  useFileContext,
  useCubeContext,
  useDisplayedImage,
  useHistContext,
  useRawPixelsContext,
  useRenderActions,
  useRenderContext,
  useStarOverlayContext,
} from "../context/PreviewContext";
import { fileEntry } from "../utils/displayMemory";
import { displayMemory } from "../utils/displayMemoryStore";
import { cpuStfRenderAllowed } from "../utils/analysisTarget";
import { useCpuStfPreview } from "../hooks/useCpuStfPreview";
import { useCompositePreview, useCompositeActions } from "../context/CompositeContext";
import { useMousePixelActions, setMousePixel, emitPixelClick, usePixelClick } from "../hooks/useMousePixelStore";
import { beginSpectrum, commitSpectrum, failSpectrum, resetSpectrum } from "../hooks/useSpectrumStore";
import { useCompositeChain, useCompositeChainSync } from "../hooks/useCompositeChain";
import { useCompositeMode } from "../hooks/useCompositeMode";
import { beginCompositeCheck, useRunLocked } from "../hooks/useProcessingRun";
import { compositeChainReset } from "../services/compositeChain";
import { compositeChainStore } from "../utils/compositeChainStore";
import { COMPOSITE_RUN_KEY, compositeResultTarget, hasCompositeReset, lastCompositeStep } from "../utils/compositeChain";
import AdvancedImageViewer from "./viewer/AdvancedImageViewer";
import { loadGpuPreference, saveGpuPreference } from "../utils/gpuPreference";
import { heldPixelsDrawable, heldPixelsSourceKey, monoPixelsAction } from "../utils/gpuMonoPixels";
import { pixelSourceVersion, scientificInputRevisionOf } from "../utils/pixelSource";
import { colorbarUnit } from "../utils/colorbar";
import { middleEllipsis } from "../utils/filenameDisplay";
import { putCapped } from "../utils/processingChain";
import { afterGpuLoss, gpuLossToggleView } from "../utils/gpuLoss";
import { useComposeWizardContext } from "../context/ComposeWizardContext";
import { parseImageRef, planeLabel } from "../utils/imageRef";
import { rgbProductPath, rgbViewOf } from "../utils/rgbProduct";
import { gpuDisplayStore } from "../hooks/useGpuDisplay";
import DqControls from "./preview/DqControls";
import DqOverlayCanvas from "./preview/DqOverlayCanvas";
import ViewerStatusStrip from "./preview/ViewerStatusStrip";
import SpectrumViewer from "./preview/SpectrumViewer";
import TableViewerNote from "./preview/TableViewerNote";
import type { TableNote, TableRouteKind } from "../utils/fileKinds";
import { dockStore } from "../hooks/useDockLayout";
import HistoryShortcuts from "./history/HistoryShortcuts";
import { useHistoryController } from "../hooks/useHistory";
import DisplayControls from "./preview/DisplayControls";
import PreviewTab from "./preview/PreviewTab";
import ViewerFrameStepper from "./preview/ViewerFrameStepper";
import { useViewerFrameStep } from "./preview/useViewerFrameKeys";
import { useShownSource } from "../hooks/useShownSource";
import "./preview/preview-layout.css";
import {
  PNG_ONLY_TITLE,
  backToFileAction,
  cpuViewerDisplayTitle,
  cubeClickOpensCube,
  cubeSpectrumClickAllowed,
  cubeSpectrumHint,
  cubeSpectrumHintShown,
  gpuAfterProbe,
  gpuDisplayOnScreen,
  gpuToggleView,
  previewViewer,
} from "../utils/previewShell";

const gpuSupported = typeof navigator !== "undefined" && !!navigator.gpu;

const PREVIEW_NAME_MAX = 40;
const METADATA_CACHE_LIMIT = 64;

const currentCubeSpectrumHint = () => cubeSpectrumHint(dockStore.get());

interface ProductMetadata {
  version: number;
  header: Record<string, string> | null;
  error: string | null;
}

export default function PreviewPanel({ tableNote = null, onTableAction }: { tableNote?: TableNote | null; onTableAction?: (id: string, kind: TableRouteKind) => void } = {}) {
  const { file } = useFileContext();
  const { isCube, isSpectralCube, isSpectrum, ramp } = useCubeContext();
  const rampIntegration = useRampIntegration();
  const { rawPixels, rawPixelsLoading, rawPixelsError, rawPixelsSource, loadRawPixels, clearRawPixels,
          rgbRawPixels, rgbRawPixelsLoading, rgbRawPixelsError, loadRgbRawPixels, clearRgbRawPixels } = useRawPixelsContext();
  const { processed, processedVersion, stfPreviewUrl, chain } = useRenderContext();
  const { currentFileKey, setStfPreviewUrl } = useRenderActions();
  const history = useHistoryController();
  const { histData, histDataPath, stfParams } = useHistContext();
  const displayed = useDisplayedImage();
  const shownSource = useShownSource();
  const frameStep = useViewerFrameStep();
  const processedSourcePath = processed?.fitsPath ?? null;
  const sourceVersion = pixelSourceVersion(file, processedSourcePath, processedVersion);
  const { compositePreviewUrl, compositeVersion, canShowParked } = useCompositePreview();
  const { initRgb, setCompositePreviewUrl, clearComposite, resetComposite, setCompositeStf, setCompositeAutoStf, setCompositeStfLinked, park, replaceParked, showParkedComposite } = useCompositeActions();
  const compositeMode = useCompositeMode();
  const compositeChain = useCompositeChain();
  useCompositeChainSync();
  const compositeRunning = useRunLocked(COMPOSITE_RUN_KEY);
  const { state: wizardState } = useComposeWizardContext();
  const wizardReadyRef = useRef(wizardState.compositeReady);
  wizardReadyRef.current = wizardState.compositeReady;
  const { starOverlayRef } = useStarOverlayContext();
  const { handleLeave, reset: resetMouse } = useMousePixelActions();
  const cubeHint = useSyncExternalStore(dockStore.subscribe, currentCubeSpectrumHint, currentCubeSpectrumHint);

  const [gpuPref] = useState(() => loadGpuPreference());
  const [useGpu, setUseGpu] = useState(gpuPref ?? false);
  const [gpuAvailable, setGpuAvailable] = useState<boolean | null>(null);
  const [gpuProbing, setGpuProbing] = useState(true);
  const [gpuReason, setGpuReason] = useState<string | null>(null);
  const [gpuLost, setGpuLost] = useState(false);

  const previousInputRef = useRef<string | null>(null);
  const rgbLoadKeyRef = useRef<string | null>(null);
  const gpuLoadKeyRef = useRef<string | null>(null);
  const dqCanvasRef = useRef<HTMLCanvasElement>(null);
  const specAbortRef = useRef(0);
  const rampPixelRef = useRef<{ path: string; x: number; y: number } | null>(null);
  const lastRampIntegrationRef = useRef(rampIntegration);

  const fileKey = fileKeyOf(file);
  const inputRevision = scientificInputRevisionOf(file);
  const filePath = file?.path ?? null;
  const isRgbFile = !!file?.result?.is_rgb;
  const isFileRgbView = compositePreviewUrl !== null && isRgbFile && compositePreviewUrl === (file?.result?.previewUrl ?? null);
  const rgbView = rgbViewOf({ compositePreviewUrl, fileIsRgb: isRgbFile, filePath, filePreviewUrl: file?.result?.previewUrl ?? null, processed });
  const isRgbView = rgbView !== null && (rgbView.kind !== "result" || useGpu);
  const isCompositeView = rgbView?.kind === "composite";
  const metadataProductPath = !isCompositeView && !displayed.previewOnly ? processedSourcePath : null;
  const metadataCacheKey = JSON.stringify([metadataProductPath, processed?.label ?? null, inputRevision]);
  const [productMetadata, setProductMetadata] = useState<ReadonlyMap<string, ProductMetadata>>(() => new Map());

  useEffect(() => {
    if (metadataProductPath === null) return;
    let current = true;
    const store = (entry: ProductMetadata) => {
      if (!current) return;
      setProductMetadata((cache) => {
        const next = new Map(cache);
        putCapped(next, metadataCacheKey, entry, METADATA_CACHE_LIMIT);
        return next;
      });
    };
    getHeader(metadataProductPath).then(
      (header) => store({ version: processedVersion, header, error: null }),
      (error: unknown) => store({ version: processedVersion, header: null, error: error instanceof Error ? error.message : String(error) }),
    );
    return () => { current = false; };
  }, [metadataProductPath, metadataCacheKey, processedVersion]);

  const cachedMetadata = metadataProductPath !== null ? productMetadata.get(metadataCacheKey) ?? null : null;
  const currentProductMetadata = cachedMetadata !== null && (cachedMetadata.version === processedVersion || cachedMetadata.header !== null) ? cachedMetadata : null;
  const activeHeader = isCompositeView || displayed.previewOnly ? null : displayed.isProcessed ? currentProductMetadata?.header : file?.result?.header;
  const activeBunit = colorbarUnit(activeHeader?.BUNIT, false);
  const activeDimensions = isCompositeView || (displayed.isProcessed && processed?.dimensions == null) ? null : displayed.dimensions;
  const metadataLoading = metadataProductPath !== null && currentProductMetadata === null;
  const metadataLabel = isCompositeView ? "Composite" : displayed.isProcessed ? displayed.label : file?.name;
  const metadataPath = isCompositeView || displayed.previewOnly ? undefined : metadataProductPath ?? file?.path;
  const toggleLoading = isRgbView ? rgbRawPixelsLoading : rawPixelsLoading;
  const gpuLoadError = !useGpu || toggleLoading ? null : isRgbView ? rgbRawPixelsError : rawPixelsError;
  const shownPixelsPath = processedSourcePath ?? filePath;
  const shownPixelsKey = shownPixelsPath ? heldPixelsSourceKey(shownPixelsPath, sourceVersion) : null;
  const heldPixelsShown = rawPixels !== null && heldPixelsDrawable(rawPixelsSource, shownPixelsKey, displayed.dimensions);

  const spectrumOnScreen = isSpectrum && !displayed.isProcessed;
  const gpuDisplayInput = { hasFile: !!file, rgbView: isRgbView, useGpu, hasRawPixels: heldPixelsShown, previewOnly: displayed.previewOnly, isSpectrum: spectrumOnScreen };
  const gpuDisplay = gpuDisplayOnScreen(gpuDisplayInput);
  const viewer = previewViewer(gpuDisplayInput);
  const spectrumShown = viewer === "spectrum";
  const openCubeTool = useCallback(() => dockStore.dispatch({ type: "open", tool: "cube" }), []);
  useLayoutEffect(() => gpuDisplayStore.set(gpuDisplay), [gpuDisplay]);
  useLayoutEffect(() => () => gpuDisplayStore.set(false), []);
  const viewportRef = useRef<HTMLDivElement>(null);
  const focusInViewportRef = useRef(false);
  const noteViewportFocus = useCallback(() => {
    focusInViewportRef.current = true;
  }, []);
  const noteViewportBlur = useCallback((event: React.FocusEvent<HTMLDivElement>) => {
    const removedWithItsViewer = event.relatedTarget === null && !(event.target as Node).isConnected;
    if (!removedWithItsViewer) focusInViewportRef.current = false;
  }, []);
  useLayoutEffect(() => {
    const viewport = viewportRef.current;
    if (!focusInViewportRef.current || !viewport) return;
    const active = document.activeElement;
    if (active !== null && active !== document.body && viewport.contains(active)) return;
    viewport.querySelector<HTMLElement>(".ab-viewer-canvas")?.focus({ preventScroll: true });
  }, [viewer]);

  useCpuStfPreview({
    active:
      viewer === "cpu" &&
      cpuStfRenderAllowed({ hasRawPixels: rawPixels !== null, rawPixelsLoading, locked: isRgbView || displayed.previewOnly }),
    path: displayed.path,
    stf: stfParams,
    baseStf: (processed ? histData?.auto_stf : file?.result?.histogram?.auto_stf) ?? null,
    histReady: histDataPath !== null && histDataPath === displayed.path,
    setStfPreviewUrl,
  });

  useEffect(() => {
    probeGpu().then(() => {
      const ok = isGpuAvailable() === true;
      setGpuAvailable(ok);
      setGpuReason(getGpuReason());
      setGpuProbing(false);
      setUseGpu((current) => gpuAfterProbe(ok, gpuPref, current));
    });
  }, [gpuPref]);

  useEffect(() => {
    const unsub = onGpuLost(() => {
      if (afterGpuLoss({ rgbView: isRgbView }) === "worker") {
        setGpuLost(true);
        return;
      }
      setGpuAvailable(false);
      setGpuReason(getGpuReason());
      setUseGpu(false);
      rgbLoadKeyRef.current = null;
      gpuLoadKeyRef.current = null;
      clearRawPixels();
      clearRgbRawPixels();
    });
    return unsub;
  }, [isRgbView, clearRawPixels, clearRgbRawPixels]);

  useEffect(() => {
    if (gpuLost && !gpuDisplay) setGpuLost(false);
  }, [gpuLost, gpuDisplay]);

  useLayoutEffect(() => {
    if (inputRevision === previousInputRef.current) return;
    previousInputRef.current = inputRevision;
    specAbortRef.current++;
    rampPixelRef.current = null;
    resetSpectrum();
    resetMouse();
    rgbLoadKeyRef.current = null;
    gpuLoadKeyRef.current = null;
    clearRawPixels();
    clearRgbRawPixels();
  }, [inputRevision, clearRawPixels, clearRgbRawPixels, resetMouse]);

  const showRgbFileView = useCallback(() => {
    const r = file?.result;
    const path = file?.path ?? null;
    if (!path || !r?.is_rgb) return;
    seedRgbFileView({ initRgb, setCompositePreviewUrl, setCompositeStf, setCompositeStfLinked }, r, fileEntry(displayMemory.get(), path));
  }, [file?.path, file?.result, initRgb, setCompositePreviewUrl, setCompositeStf, setCompositeStfLinked]);

  useEffect(() => {
    if (!isRgbFile) return;
    if (processed !== null) {
      if (isFileRgbView) resetComposite();
      return;
    }
    if (compositePreviewUrl === null) showRgbFileView();
  }, [isRgbFile, processed, isFileRgbView, compositePreviewUrl, resetComposite, showRgbFileView]);

  const wantGpu = !!gpuAvailable && useGpu;
  const monoLoadKey = fileKey ? `${fileKey}|${processedSourcePath ?? filePath}|${sourceVersion}` : null;
  const pngOnlyRecord = displayed.previewOnly;
  const rgbSource = isRgbView ? rgbProductPath(rgbView) : null;
  const rgbDisplayReferred = rgbView?.kind === "result" && rgbView.displayReferred;
  const rgbVersion = rgbView?.kind === "result" ? sourceVersion : compositeVersion;
  const rgbLoadKey = fileKey && isRgbView ? `${fileKey}|${rgbSource ?? ""}|${rgbVersion}` : null;
  const rgbFileViewPending = isRgbFile && processed === null && compositePreviewUrl === null && !!file?.result?.previewUrl;
  const compositeOwnerRef = useRef<{ key: string | null; version: number } | null>(null);

  useEffect(() => {
    const owner = compositeOwnerRef.current;
    if (!owner || owner.version !== compositeVersion) compositeOwnerRef.current = { key: fileKey, version: compositeVersion };
    if (!wantGpu || !fileKey) return;
    if (compositeOwnerRef.current?.key !== fileKey || rgbFileViewPending) return;
    if (isRgbView) {
      if (!rgbLoadKey || rgbLoadKeyRef.current === rgbLoadKey) return;
      rgbLoadKeyRef.current = rgbLoadKey;
      queueMicrotask(() => {
        if (rgbLoadKeyRef.current === rgbLoadKey) loadRgbRawPixels(rgbSource, true, rgbDisplayReferred);
      });
      return;
    }
    if (rgbLoadKeyRef.current !== null) {
      rgbLoadKeyRef.current = null;
      clearRgbRawPixels();
    }
    const action = monoPixelsAction(pngOnlyRecord, monoLoadKey, gpuLoadKeyRef.current, isCube);
    if (action === "clear") {
      gpuLoadKeyRef.current = null;
      clearRawPixels();
      return;
    }
    if (action === "keep") return;
    if (action === "reload") clearRawPixels();
    gpuLoadKeyRef.current = monoLoadKey;
    queueMicrotask(() => {
      if (gpuLoadKeyRef.current === monoLoadKey) loadRawPixels(true);
    });
  }, [wantGpu, fileKey, compositeVersion, rgbFileViewPending, isRgbView, rgbLoadKey, rgbSource, rgbDisplayReferred, monoLoadKey, pngOnlyRecord, isCube, loadRawPixels, clearRawPixels, loadRgbRawPixels, clearRgbRawPixels]);

  const enableGpu = useCallback(() => {
    setUseGpu(true);
  }, []);

  const handleBackToFile = useCallback(() => {
    const action = backToFileAction({ isRgbFile, hasProcessed: processed !== null, wizardCompositeReady: wizardReadyRef.current });
    if (action === "rgb-file") {
      park();
      showRgbFileView();
      return;
    }
    if (action === "display-only") {
      park();
      return;
    }
    void clearComposite();
  }, [isRgbFile, processed, showRgbFileView, park, clearComposite]);

  const showParked = !!file && canShowParked && wizardState.compositeReady;
  const handleShowComposite = useCallback(() => {
    void showParkedComposite();
  }, [showParkedComposite]);

  const canReset = processed !== null || chain.psfKernel !== null;

  const compositeLastStep = lastCompositeStep(compositeChain);
  const compositeLastLabel = compositeLastStep ? compositeChain.steps[compositeLastStep]?.label ?? null : null;
  const canCompositeReset = compositeMode && hasCompositeReset(compositeChain);
  const handleCompositeReset = useCallback(() => {
    const base = compositeChainStore.get().base;
    compositeChainStore.reset();
    if (!base) return;
    const stillSameComposite = beginCompositeCheck(currentFileKey);
    (async () => {
      try {
        const res = await compositeChainReset();
        const target = compositeResultTarget(res.restored, stillSameComposite());
        if (target === "parked") replaceParked(base.previewUrl, base.stf);
        if (target !== "screen") return;
        setCompositeAutoStf(base.stf.r, base.stf.g, base.stf.b);
        setCompositeStf(base.stf.r, base.stf.g, base.stf.b);
        setCompositeStfLinked(base.stf.linked);
        setCompositePreviewUrl(base.previewUrl);
      } catch (e) {
        console.error("[AstroBurst] Composite chain reset failed:", e);
      }
    })();
  }, [currentFileKey, setCompositeAutoStf, setCompositeStf, setCompositeStfLinked, setCompositePreviewUrl, replaceParked]);

  const handleToggleGpu = useCallback(() => {
    if (useGpu) {
      setUseGpu(false);
      saveGpuPreference(false);
      rgbLoadKeyRef.current = null;
      gpuLoadKeyRef.current = null;
      clearRawPixels();
      clearRgbRawPixels();
      return;
    }
    if (gpuAvailable === false) {
      setGpuProbing(true);
      probeGpu().then(() => {
        const ok = isGpuAvailable() === true;
        setGpuAvailable(ok);
        setGpuReason(getGpuReason());
        setGpuProbing(false);
        if (!ok) return;
        saveGpuPreference(true);
        enableGpu();
      });
      return;
    }
    saveGpuPreference(true);
    enableGpu();
  }, [useGpu, gpuAvailable, enableGpu, clearRawPixels, clearRgbRawPixels]);

  const loadSpectrum = useCallback(async (path: string, x: number, y: number, integration: number | null) => {
    const seq = ++specAbortRef.current;
    const request = beginSpectrum({ x, y });
    const t0 = performance.now();
    try {
      const result = integration !== null
        ? rampSpectrumFromSeries(await getRampPixelSeries(path, x, y, integration))
        : await getCubeSpectrum(path, x, y);
      if (specAbortRef.current !== seq) return;
      commitSpectrum(result, Math.round(performance.now() - t0), request);
    } catch (err) {
      if (specAbortRef.current !== seq) return;
      failSpectrum(err instanceof Error ? err.message : String(err), request);
    }
  }, []);

  const displayedDims = displayed.dimensions;
  const extractSpectrum = useCallback((x: number, y: number) => {
    const path = file?.path;
    if (!path) return;
    if (!ramp) {
      rampPixelRef.current = null;
      void loadSpectrum(path, x, y, null);
      return;
    }
    const target = rampPixelTarget(x, y, ramp, displayedDims);
    if (!target.ok) {
      specAbortRef.current++;
      const request = beginSpectrum({ x, y });
      failSpectrum(target.reason, request);
      return;
    }
    rampPixelRef.current = { path, x: target.x, y: target.y };
    void loadSpectrum(path, target.x, target.y, rampIntegration);
  }, [file?.path, ramp, displayedDims, rampIntegration, loadSpectrum]);

  useEffect(() => {
    if (lastRampIntegrationRef.current === rampIntegration) return;
    lastRampIntegrationRef.current = rampIntegration;
    const pixel = rampPixelRef.current;
    if (!ramp || !pixel || pixel.path !== file?.path) return;
    void loadSpectrum(pixel.path, pixel.x, pixel.y, rampIntegration);
  }, [rampIntegration, ramp, file?.path, loadSpectrum]);

  const handleCubePixelClick = useCallback((x: number, y: number) => {
    const dims = file?.result?.dimensions;
    if (!isCube || !dims || x < 0 || x >= dims[0] || y < 0 || y >= dims[1]) return;
    if (cubeClickOpensCube(dockStore.get())) openCubeTool();
    extractSpectrum(x, y);
  }, [isCube, file?.result?.dimensions, extractSpectrum, openCubeTool]);

  const spectrumClickAllowed = cubeSpectrumClickAllowed({
    isCube,
    hasRamp: ramp !== null,
    fileDims: file?.result?.dimensions ?? null,
    displayedDims,
  });
  const spectrumClickHandler = spectrumClickAllowed ? handleCubePixelClick : undefined;

  const pixelClick = usePixelClick();
  const spectrumClickSeqRef = useRef(0);
  useEffect(() => {
    if (!pixelClick || !isCube) return;
    if (pixelClick.seq === spectrumClickSeqRef.current) return;
    spectrumClickSeqRef.current = pixelClick.seq;
    if (!spectrumClickAllowed) return;
    if (cubeClickOpensCube(dockStore.get())) openCubeTool();
    extractSpectrum(pixelClick.x, pixelClick.y);
  }, [pixelClick, isCube, spectrumClickAllowed, extractSpectrum, openCubeTool]);

  const handleViewerMousePixel = useCallback((x: number, y: number) => { setMousePixel({ x, y }); }, []);

  const originalImage = useMemo(() => {
    if (!file?.result?.previewUrl) return null;
    const base = file.result.previewUrl;
    const sep = base.includes("?") ? "&" : "?";
    return { url: `${base}${sep}_v=${file.id}`, label: "Original", width: file.result.dimensions?.[0], height: file.result.dimensions?.[1] };
  }, [file?.result?.previewUrl, file?.result?.dimensions, file?.id]);

  const displayedW = displayed.dimensions?.[0];
  const displayedH = displayed.dimensions?.[1];
  const displayedLabel = displayed.label;
  const displayedPreviewOnly = displayed.previewOnly;
  const processedPreviewUrl = processed?.previewUrl ?? null;
  const processedImage = useMemo(() => {
    if (stfPreviewUrl) {
      return { url: stfPreviewUrl, label: `${displayedLabel ?? "Original"} · STF`, width: displayedW, height: displayedH };
    }
    if (!processedPreviewUrl || !displayedLabel) return null;
    const label = displayedPreviewOnly ? `${displayedLabel} · PNG` : displayedLabel;
    return { url: processedPreviewUrl, label, width: displayedW, height: displayedH };
  }, [stfPreviewUrl, processedPreviewUrl, displayedLabel, displayedPreviewOnly, displayedW, displayedH]);

  const cpuDisplayTitle = cpuViewerDisplayTitle({ useGpu, previewOnly: displayedPreviewOnly, loadFailed: gpuLoadError !== null });
  const gpuToggle = gpuLossToggleView(gpuToggleView({
    probing: gpuProbing,
    loading: toggleLoading,
    available: gpuAvailable,
    supported: gpuSupported,
    useGpu,
    loadError: gpuLoadError,
    reason: gpuReason,
    pngOnlyMono: !isRgbView && displayedPreviewOnly,
    cpuViewerShown: viewer === "cpu" || (isRgbView && rgbRawPixels === null),
  }), gpuLost && gpuDisplay);
  const gpuToggleBusy = gpuToggle.state === "probing" || gpuToggle.state === "loading";

  const planeBadge = isCompositeView || displayed.previewOnly ? null : displayed.isProcessed
    ? activeHeader?.EXTNAME?.trim().replace(/^'(.*)'$/, "$1").trim()
    : file ? planeLabel(parseImageRef(file.path), file.result?.plane?.extname) : null;

  return (
    <div className="ab-preview-panel flex flex-col h-full overflow-hidden">
      <div className="ab-preview-header">
        <div className="flex items-center gap-2 shrink-0">
          <Image size={12} style={{ color: "var(--ab-teal)" }} />
          <span className="text-[11px] font-medium text-zinc-300">Preview</span>
        </div>
        <div className="ab-preview-metadata">
          {metadataLabel && <span className="ab-preview-name text-[10px] font-mono text-zinc-400" title={metadataPath}>{middleEllipsis(metadataLabel, PREVIEW_NAME_MAX)}</span>}
          {!isCompositeView && displayed.isProcessed && shownSource && (
            <span className="ab-preview-name text-[9px] font-mono text-zinc-500" title={shownSource.path}>Source: {middleEllipsis(shownSource.name, PREVIEW_NAME_MAX)}</span>
          )}
          {!isCompositeView && displayed.previewOnly && <span className="text-[9px] text-zinc-500" title={PNG_ONLY_TITLE}>PNG</span>}
          {planeBadge && (
            <span
              className="text-[9px] font-mono px-1.5 py-px rounded max-w-full truncate"
              style={{ background: "rgba(20,184,166,0.12)", color: "var(--ab-teal)", border: "1px solid rgba(20,184,166,0.3)" }}
              title={`${planeBadge} · ${metadataPath}`}
            >
              {planeBadge}
            </span>
          )}
          {activeDimensions && (
            <span className="ab-preview-dimensions text-[10px] font-mono text-zinc-500">
              <span className="text-zinc-400" title={`${activeDimensions[0]} × ${activeDimensions[1]} pixels`}>{activeDimensions[0]}&times;{activeDimensions[1]}</span>
              {activeHeader?.BITPIX && <span className="text-zinc-500" title={`BITPIX ${activeHeader.BITPIX}`}>BITPIX {activeHeader.BITPIX}</span>}
              {activeBunit && <span className="text-zinc-500 max-w-full truncate" title={activeBunit}>{activeBunit}</span>}
              {!displayed.isProcessed && file?.result && <span className="text-zinc-500" title="Load time">{(file.result.elapsed_ms / 1000).toFixed(2)}s</span>}
            </span>
          )}
          {metadataLoading && <span className="text-[9px] text-zinc-500 whitespace-nowrap">Loading metadata...</span>}
          {currentProductMetadata?.error && <span className="text-[9px] text-amber-400" title={currentProductMetadata.error}>Metadata unavailable</span>}
        </div>
        <div className="ab-preview-actions">
          {frameStep && <ViewerFrameStepper step={frameStep} />}
          {file && !spectrumShown && <DqControls />}
          {file && <DqOverlayCanvas canvasRef={dqCanvasRef} />}
          {canCompositeReset && (
            <button
              onClick={handleCompositeReset}
              disabled={compositeRunning}
              className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded text-zinc-400 hover:text-zinc-200 transition-colors disabled:opacity-30 disabled:cursor-not-allowed"
              style={{ border: "1px solid var(--ab-border)" }}
              title={compositeRunning ? "A step is running on the composite; revert once it finishes" : compositeLastLabel ? `Showing ${compositeLastLabel} on the composite. Revert the composite to before processing.` : "Clear the PSF kernel estimated on the composite"}
            >
              <SkipBack size={10} />
              Revert to original
            </button>
          )}
          {showParked && (
            <button
              onClick={handleShowComposite}
              className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded text-violet-300/90 hover:text-violet-200 transition-colors"
              style={{ border: "1px solid rgba(168,85,247,0.3)" }}
              title="Show the colour composite built in Compose"
            >
              <Palette size={10} />
              Show composite
            </button>
          )}
          {file && !compositeMode && canReset && (
            <button
              data-testid="revert-original"
              onClick={() => void history.revert()}
              className="flex items-center gap-1 text-[10px] px-2 py-0.5 rounded text-zinc-400 hover:text-zinc-200 transition-colors"
              style={{ border: "1px solid var(--ab-border)" }}
              title={processed ? `Showing ${processed.label}. Revert to the original image; the history keeps every step (Ctrl+Z steps back one)` : "Clear the processing chain of this file"}
            >
              <SkipBack size={10} />
              Revert to original
            </button>
          )}
          {file && !spectrumShown && (
            <button onClick={handleToggleGpu} disabled={gpuProbing || (gpuAvailable === false && !useGpu && !gpuSupported)}
                    data-testid="gpu-toggle"
                    title={gpuToggle.title}
                    data-tone={gpuToggle.tone}
                    className="ab-gpu-toggle flex items-center gap-1 text-[10px] px-2 py-0.5 rounded transition-all duration-200 disabled:opacity-30 disabled:cursor-not-allowed">
              {gpuToggleBusy ? <Loader2 size={10} className="animate-spin" /> : useGpu ? <Zap size={10} /> : <Cpu size={10} />}
              {gpuToggle.label}
            </button>
          )}
        </div>
      </div>

      <div data-dock-viewport="" ref={viewportRef} className="relative flex-1 overflow-hidden min-h-0" onFocus={noteViewportFocus} onBlur={noteViewportBlur}>
        {viewer === "empty" ? (
          tableNote ? <TableViewerNote note={tableNote} onAction={onTableAction} /> : <AdvancedImageViewer original={null} processed={null} />
        ) : viewer === "spectrum" ? (
          <SpectrumViewer name={file?.name ?? ""} onOpenTool={openCubeTool} />
        ) : viewer === "cpu" ? (
          <div className="flex flex-col h-full">
            <DisplayControls vmin={Number.NaN} vmax={Number.NaN} renderOnlyDisabled renderOnlyTitle={cpuDisplayTitle} />
            <div className="flex-1 min-h-0">
              <AdvancedImageViewer
                original={originalImage}
                processed={processedImage}
                onMousePixel={handleViewerMousePixel}
                onPixelClick={emitPixelClick}
                onCanvasPixelClick={spectrumClickHandler}
                onMouseLeave={handleLeave}
                overlayCanvasRef={starOverlayRef}
                dqCanvasRef={dqCanvasRef}
                canvasHint={cubeSpectrumHintShown({ isSpectralCube, fileDims: file?.result?.dimensions ?? null, displayedDims }) ? cubeHint : undefined}
              />
            </div>
          </div>
        ) : (
          <div className="h-full" onMouseLeave={handleLeave}>
            <PreviewTab
              useGpu={useGpu}
              activeBunit={activeBunit}
              rawPixels={heldPixelsShown ? rawPixels : null}
              rgbRawPixels={rgbRawPixels}
              onCubePixelClick={spectrumClickHandler}
              onBackToFile={handleBackToFile}
              starOverlayRef={starOverlayRef}
              dqCanvasRef={dqCanvasRef}
            />
          </div>
        )}
      </div>

      {file && !spectrumShown && <ViewerStatusStrip />}
      <HistoryShortcuts />
    </div>
  );
}
