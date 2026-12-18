import {
  useState,
  useCallback,
  useRef,
  memo,
} from "react";
import {
  ZoomIn,
  ZoomOut,
  Maximize,
  Columns2,
  Move,
  Crosshair,
  Eye,
  EyeOff,
  Loader2,
  ImageOff,
  RefreshCw,
} from "lucide-react";
import { useViewerTransform, ZOOM_PRESETS } from "../../hooks/useViewerTransform";
import { useViewerFrameKeys, useViewerFrameStep, viewerKeyShortcuts } from "../preview/useViewerFrameKeys";
import { useImageRetry } from "../../hooks/useImageRetry";
import { rasterFlip, rowOrderOf, screenToImagePixel } from "../../utils/pixelMapping";
import { imageRenderingFor, previewTextureBadge, screenPixelRatio } from "../../utils/viewerZoom";
import {
  CANVAS_HINT_CLASS,
  OTHER_GRID_CANVAS_HINT,
  compareDividerGrabbed,
  previewTextureTitle,
  recordGrid,
  viewerClickRoute,
  viewerSizes,
} from "../../utils/previewShell";
import { viewScaleAttributes } from "../../utils/starOverlay";
import { regionToolHint } from "../../utils/regionToolHints";
import RegionToolbar from "../regions/RegionToolbar";
import RegionsLayer from "../regions/RegionsLayer";
import OverlayLayer from "./OverlayLayer";
import { useRegionKey } from "../../hooks/useRegionKey";
import { useRegionTool } from "../../hooks/useRegionStore";
import { useFileContext, useRenderContext } from "../../context/PreviewContext";
import { useShownSource } from "../../hooks/useShownSource";
import { pointerModeStore, usePointerMode } from "../../utils/pointerModeStore";

interface ViewerImage {
  url: string;
  label: string;
  width?: number;
  height?: number;
}

interface AdvancedImageViewerProps {
  original?: ViewerImage | null;
  processed?: ViewerImage | null;
  pixelValue?: { x: number; y: number; value: number } | null;
  onMousePixel?: (x: number, y: number) => void;
  onPixelClick?: (x: number, y: number) => void;
  onCanvasPixelClick?: (x: number, y: number) => void;
  onMouseLeave?: () => void;
  overlayCanvasRef?: React.RefObject<HTMLCanvasElement | null>;
  dqCanvasRef?: React.RefObject<HTMLCanvasElement | null>;
  canvasHint?: string;
  className?: string;
}

function AdvancedImageViewer({
  original,
  processed,
  pixelValue,
  onMousePixel,
  onPixelClick,
  onCanvasPixelClick,
  onMouseLeave,
  overlayCanvasRef,
  dqCanvasRef,
  canvasHint,
  className = "",
}: AdvancedImageViewerProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const regionKey = useRegionKey();
  const regionTool = useRegionTool();
  const { file } = useFileContext();
  const { processed: shownRecord, chain } = useRenderContext();
  const [imgNatural, setImgNatural] = useState<{ w: number; h: number; url: string } | null>(null);
  const [compareMode, setCompareMode] = useState(false);
  const [comparePos, setComparePos] = useState(50);
  const [showOverlay, setShowOverlay] = useState(true);
  const cursorMode = usePointerMode();
  const [isPanning, setIsPanning] = useState(false);
  const isPanningRef = useRef(false);
  const panStart = useRef({ x: 0, y: 0, tx: 0, ty: 0 });
  const compareDragging = useRef(false);
  const clickStart = useRef<{ x: number; y: number } | null>(null);

  const activeImage = processed ?? original;
  const activeUrl = activeImage?.url ?? null;
  const hasComparison = !!original && !!processed;
  const naturalSize = imgNatural && imgNatural.url === activeUrl ? imgNatural : null;
  const renderW = naturalSize?.w ?? 0;
  const renderH = naturalSize?.h ?? 0;
  const grid = recordGrid({ processed: shownRecord, chain, filePath: file?.path ?? null, fileDims: file?.result?.dimensions ?? null });
  const onFileGrid = grid.matchesFile;
  const sizes = viewerSizes({
    previewOnly: grid.previewOnly,
    gridDims: grid.dims,
    imageDims: activeImage?.width && activeImage?.height ? [activeImage.width, activeImage.height] : null,
    naturalDims: naturalSize ? [naturalSize.w, naturalSize.h] : null,
  });
  const fitsW = sizes.fits?.[0] ?? renderW;
  const fitsH = sizes.fits?.[1] ?? renderH;
  const fileRowOrder = rowOrderOf(file?.result?.header);
  const shownRowOrder = useShownSource()?.rowOrder ?? fileRowOrder;
  const rowOrder = processed ? shownRowOrder : fileRowOrder;
  const rasterTransform = rasterFlip(rowOrder);
  const originalTransform = rasterFlip(fileRowOrder);

  const {
    attachContainer,
    transform, transformRef, setTransform,
    fitToWindow, zoomToFits, zoomIn, zoomOut, setOneToOne, onKeyDown: viewerKeyDown,
    hasRenderDims, zoomPct, isPresetActive,
  } = useViewerTransform({ containerRef, renderW, renderH, fitsW: sizes.fits?.[0], fitsH: sizes.fits?.[1] });
  const textureBadge = previewTextureBadge(renderW, sizes.fits?.[0]);
  const frameKeys = useViewerFrameKeys(useViewerFrameStep());
  const handleKeyDown = useCallback((e: React.KeyboardEvent<HTMLElement>) => {
    frameKeys?.onKeyDown(e);
    viewerKeyDown(e);
  }, [frameKeys, viewerKeyDown]);

  const mainRetry = useImageRetry(activeImage?.url);
  const origRetry = useImageRetry(original?.url);
  const procRetry = useImageRetry(processed?.url);
  const compareActive = compareMode && hasComparison;
  const viewerError = compareActive ? (procRetry.error || origRetry.error) : mainRetry.error;
  const viewerLoading = compareActive ? (procRetry.loading || origRetry.loading) : mainRetry.loading;
  const viewerRetrying = compareActive ? (procRetry.retrying || origRetry.retrying) : mainRetry.retrying;
  const pendingStyle = (retrying: boolean, flip: string | undefined): React.CSSProperties =>
    retrying ? { visibility: "hidden" } : { transform: flip };

  const handlePointerDown = useCallback(
    (e: React.PointerEvent) => {
      if ((e.target as Element | null)?.closest?.("button")) {
        clickStart.current = null;
        return;
      }
      const rect = containerRef.current?.getBoundingClientRect();
      const onDivider = !!rect && compareDividerGrabbed({
        compareMode,
        hasComparison,
        viewerError: !!viewerError,
        offsetX: e.clientX - rect.left,
        width: rect.width,
        comparePos,
      });
      if (onDivider) {
        clickStart.current = null;
        compareDragging.current = true;
        e.currentTarget.setPointerCapture(e.pointerId);
        return;
      }
      clickStart.current = { x: e.clientX, y: e.clientY };
      if (e.button === 1 || (e.button === 0 && cursorMode === "pan")) {
        setIsPanning(true);
        isPanningRef.current = true;
        const t = transformRef.current;
        panStart.current = { x: e.clientX, y: e.clientY, tx: t.x, ty: t.y };
        e.currentTarget.setPointerCapture(e.pointerId);
      }
    },
    [compareMode, hasComparison, viewerError, comparePos, cursorMode, transformRef],
  );

  const handlePointerMove = useCallback(
    (e: React.PointerEvent) => {
      if (compareDragging.current && containerRef.current) {
        const rect = containerRef.current.getBoundingClientRect();
        setComparePos(Math.max(2, Math.min(98, ((e.clientX - rect.left) / rect.width) * 100)));
        return;
      }
      if (isPanningRef.current) {
        const dx = e.clientX - panStart.current.x;
        const dy = e.clientY - panStart.current.y;
        setTransform((prev) => ({ ...prev, x: panStart.current.tx + dx, y: panStart.current.ty + dy }));
        return;
      }
      if (onMousePixel && hasRenderDims && onFileGrid) {
        const rect = containerRef.current?.getBoundingClientRect();
        if (!rect) return;
        const coord = screenToImagePixel(
          e.clientX, e.clientY, rect, transformRef.current,
          renderW, renderH, fitsW, fitsH, rowOrder,
        );
        if (coord) onMousePixel(coord.x, coord.y);
      }
    },
    [onMousePixel, onFileGrid, fitsW, fitsH, renderW, renderH, rowOrder, hasRenderDims, setTransform, transformRef],
  );

  const handlePointerUp = useCallback(() => {
    setIsPanning(false);
    isPanningRef.current = false;
    compareDragging.current = false;
  }, []);

  const handleClick = useCallback(
    (e: React.MouseEvent) => {
      if (!onFileGrid) return;
      const rect = hasRenderDims ? containerRef.current?.getBoundingClientRect() : undefined;
      const coord = rect
        ? screenToImagePixel(e.clientX, e.clientY, rect, transformRef.current, renderW, renderH, fitsW, fitsH, rowOrder)
        : null;
      const route = viewerClickRoute({
        press: clickStart.current,
        release: { x: e.clientX, y: e.clientY },
        cursorMode,
        onImage: coord !== null,
        hasPixelHandler: !!onPixelClick,
        hasCanvasHandler: !!onCanvasPixelClick,
      });
      if (!coord || route === "none") return;
      if (route === "pixel") onPixelClick?.(coord.x, coord.y);
      else onCanvasPixelClick?.(coord.x, coord.y);
    },
    [onFileGrid, cursorMode, onPixelClick, onCanvasPixelClick, hasRenderDims, fitsW, fitsH, renderW, renderH, rowOrder, transformRef],
  );

  const handleNaturalSize = useCallback((e: React.SyntheticEvent<HTMLImageElement>) => {
    const img = e.currentTarget;
    const nw = img.naturalWidth;
    const nh = img.naturalHeight;
    if (nw > 0 && nh > 0 && activeUrl) setImgNatural({ w: nw, h: nh, url: activeUrl });
  }, [activeUrl]);

  const { onLoad: mainRetryOnLoad } = mainRetry;
  const handleImageLoad = useCallback((e: React.SyntheticEvent<HTMLImageElement>) => {
    handleNaturalSize(e);
    mainRetryOnLoad();
  }, [handleNaturalSize, mainRetryOnLoad]);

  const regionsEnabled = sizes.fits !== null && renderW > 0 && renderH > 0 && regionKey !== null && onFileGrid;
  const hint = onFileGrid ? canvasHint : OTHER_GRID_CANVAS_HINT;
  const regionHint = regionsEnabled ? regionToolHint(regionTool) : null;
  const handleRetry = useCallback(() => {
    if (compareActive) {
      if (procRetry.error) procRetry.retry();
      if (origRetry.error) origRetry.retry();
      return;
    }
    mainRetry.retry();
  }, [compareActive, procRetry, origRetry, mainRetry]);

  const imgStyle: React.CSSProperties = {
    transform: `translate(${transform.x}px, ${transform.y}px) scale(${transform.scale})`,
    transformOrigin: "0 0",
    imageRendering: imageRenderingFor(transform.scale, screenPixelRatio()),
    willChange: "transform",
    position: "absolute",
    top: 0,
    left: 0,
  };

  if (!activeImage) {
    return (
      <div className={`ab-viewer-empty ${className}`}>
        <div className="flex flex-col items-center gap-3">
          <Eye size={40} strokeWidth={1} className="text-zinc-600 opacity-40" />
          <span className="text-xs text-[var(--ab-text-3)] tracking-wide uppercase">Select a file to preview</span>
          <span className="text-[10px] text-[var(--ab-text-4)]">or pick one in Files</span>
        </div>
      </div>
    );
  }

  return (
    <div className={`ab-viewer-root ${className}`}>
      <div className="ab-viewer-toolbar">
        <div className="ab-viewer-toolbar-group">
          <button onClick={zoomIn} className="ab-viewer-btn" title="Zoom in" aria-label="Zoom in"><ZoomIn size={14} /></button>
          <button onClick={zoomOut} className="ab-viewer-btn" title="Zoom out" aria-label="Zoom out"><ZoomOut size={14} /></button>
          <button onClick={fitToWindow} className="ab-viewer-btn" title="Fit to window" aria-label="Fit to window"><Maximize size={14} /></button>
          <button onClick={setOneToOne} className="ab-viewer-btn ab-viewer-btn-text" title="1:1 Pixel (one FITS pixel per screen pixel)" aria-label="One FITS pixel per screen pixel">1:1</button>
        </div>

        <div className="ab-viewer-toolbar-divider" />

        <div className="ab-viewer-toolbar-group" role="group" aria-label="Pointer mode">
          <button
            onClick={() => pointerModeStore.set("pan")}
            className={`ab-viewer-btn ${cursorMode === "pan" ? "ab-viewer-btn-active" : ""}`}
            title="Pan"
            aria-label="Pan"
            aria-pressed={cursorMode === "pan"}
          >
            <Move size={14} />
          </button>
          <button
            onClick={() => pointerModeStore.set("crosshair")}
            className={`ab-viewer-btn ${cursorMode === "crosshair" ? "ab-viewer-btn-active" : ""}`}
            title="Crosshair"
            aria-label="Crosshair"
            aria-pressed={cursorMode === "crosshair"}
          >
            <Crosshair size={14} />
          </button>
        </div>

        <div className="ab-viewer-toolbar-divider" />

        <div className="ab-viewer-toolbar-group">
          {hasComparison && (
            <button
              onClick={() => setCompareMode((v) => !v)}
              className={`ab-viewer-btn ${compareMode ? "ab-viewer-btn-active" : ""}`}
              title="Before / After comparison"
              aria-label="Before and after comparison"
              aria-pressed={compareMode}
            >
              <Columns2 size={14} />
            </button>
          )}
          <button
            onClick={() => setShowOverlay((v) => !v)}
            className={`ab-viewer-btn ${showOverlay ? "ab-viewer-btn-active" : ""}`}
            title="Toggle status bar"
            aria-label="Status bar"
            aria-pressed={showOverlay}
          >
            {showOverlay ? <Eye size={14} /> : <EyeOff size={14} />}
          </button>
        </div>

        {regionsEnabled && <RegionToolbar />}

        <div className="ab-viewer-toolbar-group ml-auto">
          {textureBadge && (
            <span
              className="ab-viewer-preview-badge"
              title={previewTextureTitle({ renderW, renderH, fitsW, fitsH, deepZoomOffered: !grid.previewOnly })}
            >
              {textureBadge}
            </span>
          )}
          {ZOOM_PRESETS.map((z) => (
            <button
              key={z}
              onClick={() => zoomToFits(z)}
              className={`ab-viewer-zoom-preset ${isPresetActive(z) ? "ab-viewer-zoom-preset-active" : ""}`}
              aria-pressed={isPresetActive(z)}
            >
              {z >= 1 ? `${z}x` : `${Math.round(z * 100)}%`}
            </button>
          ))}
        </div>
      </div>

      <div
        ref={attachContainer}
        className="ab-viewer-canvas"
        tabIndex={0}
        role="group"
        aria-label="Image viewer"
        aria-keyshortcuts={viewerKeyShortcuts(frameKeys)}
        onKeyDown={handleKeyDown}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerUp}
        onPointerLeave={() => { handlePointerUp(); onMouseLeave?.(); }}
        onClick={handleClick}
        style={{ cursor: isPanning ? "grabbing" : cursorMode === "pan" ? "grab" : "crosshair" }}
      >
        {!viewerError && (viewerRetrying || (viewerLoading && !hasRenderDims)) && (
          <div className="ab-viewer-loading-overlay">
            <Loader2 size={24} className="animate-spin" style={{ color: "var(--ab-teal)", opacity: 0.5 }} />
          </div>
        )}

        {viewerError && (
          <div className="ab-viewer-error-overlay">
            <ImageOff size={28} strokeWidth={1.5} className="text-zinc-600" />
            <span className="text-xs text-zinc-500 mt-2">Preview failed to load</span>
            <button onClick={handleRetry} className="ab-viewer-retry-btn">
              <RefreshCw size={12} /> Retry
            </button>
          </div>
        )}

        {!viewerError && compareActive && original && processed ? (
          <>
            <div style={{ ...imgStyle, zIndex: 1 }}>
              <img src={procRetry.src ?? ""} alt={processed.label} draggable={false}
                onLoad={(e) => { handleNaturalSize(e); procRetry.onLoad(); }} onError={procRetry.onError} style={{ display: "block", maxWidth: "none", maxHeight: "none", ...pendingStyle(procRetry.retrying, rasterTransform) }} />
            </div>
            <div style={{ position: "absolute", top: 0, left: 0, width: `${comparePos}%`, height: "100%", overflow: "hidden", zIndex: 2 }}>
              <div style={imgStyle}>
                <img src={origRetry.src ?? ""} alt={original.label} draggable={false}
                  onLoad={origRetry.onLoad} onError={origRetry.onError}
                  style={{ display: "block", maxWidth: "none", maxHeight: "none", width: renderW > 0 ? renderW : undefined, height: renderH > 0 ? renderH : undefined, ...pendingStyle(origRetry.retrying, originalTransform) }} />
              </div>
            </div>
            <div className="ab-viewer-compare-line" style={{ left: `${comparePos}%`, zIndex: 3 }}>
              <div className="ab-viewer-compare-handle">
                <svg width="10" height="10" viewBox="0 0 10 10" fill="none">
                  <path d="M2 5H0M10 5H8M2 5L4 3M2 5L4 7M8 5L6 3M8 5L6 7" stroke="#222" strokeWidth="1.5" strokeLinecap="round" />
                </svg>
              </div>
            </div>
            <div className="ab-viewer-compare-label-left" style={{ zIndex: 4 }}>{original.label}</div>
            <div className="ab-viewer-compare-label-right" style={{ zIndex: 4 }}>{processed.label}</div>
          </>
        ) : !viewerError ? (
          <div style={imgStyle}>
            <img src={mainRetry.src ?? ""} alt={activeImage.label} draggable={false}
              onLoad={handleImageLoad} onError={mainRetry.onError} style={{ display: "block", maxWidth: "none", maxHeight: "none", ...pendingStyle(mainRetry.retrying, rasterTransform) }} />
          </div>
        ) : null}
        {!viewerError && (overlayCanvasRef || dqCanvasRef) && (
          <div style={{ ...imgStyle, width: renderW, height: renderH, pointerEvents: "none", zIndex: 2, visibility: onFileGrid ? undefined : "hidden" }}>
            {overlayCanvasRef && (
              <canvas ref={overlayCanvasRef}
                style={{ position: "absolute", top: 0, left: 0, width: "100%", height: "100%", pointerEvents: "none", display: "none" }}
                {...viewScaleAttributes(transform.scale)} />
            )}
            {dqCanvasRef && (
              <canvas ref={dqCanvasRef}
                style={{ position: "absolute", top: 0, left: 0, width: "100%", height: "100%", pointerEvents: "none", display: "none", transform: rasterTransform }} />
            )}
          </div>
        )}
        <OverlayLayer
          containerRef={containerRef}
          transform={transform}
          renderW={renderW}
          renderH={renderH}
          fitsW={fitsW}
          fitsH={fitsH}
          rowOrder={rowOrder}
          enabled={regionsEnabled}
        />
        <RegionsLayer
          containerRef={containerRef}
          transform={transform}
          renderW={renderW}
          renderH={renderH}
          fitsW={fitsW}
          fitsH={fitsH}
          rowOrder={rowOrder}
          enabled={regionsEnabled}
        />
        {!viewerError && (hint || regionHint) && (
          <div className={`${CANVAS_HINT_CLASS} flex flex-col gap-0.5 max-w-[calc(100%-1rem)]`}>
            {hint && <span>{hint}</span>}
            {regionHint && <span className="whitespace-normal">{regionHint}</span>}
          </div>
        )}
      </div>

      {showOverlay && (
        <div className="ab-viewer-statusbar">
          <span className="ab-viewer-status-item">{zoomPct}</span>
          {sizes.status && (
            <span className="ab-viewer-status-item">{sizes.status[0]} x {sizes.status[1]}</span>
          )}
          {pixelValue && (
            <span className="ab-viewer-status-item">
              ({pixelValue.x}, {pixelValue.y}) = {pixelValue.value.toExponential(4)}
            </span>
          )}
          {activeImage.label && (
            <span className="ab-viewer-status-item ab-viewer-status-label">{activeImage.label}</span>
          )}
        </div>
      )}
    </div>
  );
}

export default memo(AdvancedImageViewer);
