import { useState, useCallback, useRef, useEffect, memo } from "react";
import { ZoomIn, ZoomOut, Home } from "lucide-react";
import {
  actualSizeView,
  clampZoomPanScale,
  FIT_SCALE_CAP,
  imageRenderingFor,
  screenPixelRatio,
  wheelGestureZooms,
  wheelZoomFactor,
  ZOOM_PAN_MAX,
  type WheelZoomMode,
} from "../../utils/viewerZoom";
import { viewScaleAttributes } from "../../utils/starOverlay";
import { DEFAULT_ROW_ORDER, rasterFlip, type RowOrder } from "../../utils/pixelMapping";
import { useRasterFlip } from "../../hooks/useRasterFlip";

interface ZoomPanViewProps {
  src: string;
  alt?: string;
  className?: string;
  rowOrder?: RowOrder;
  overlayCanvasRef?: React.RefObject<HTMLCanvasElement | null>;
  preserveView?: boolean;
  wheelZoom?: WheelZoomMode;
  actualSizeButton?: boolean;
  onImageLoad?: (src: string) => void;
  onImageError?: (src: string) => void;
}

const DOUBLE_CLICK_ZOOM = 3;

const CONTROL_BUTTON_CLASS = `w-7 h-7 flex items-center justify-center rounded-md
  bg-zinc-900/80 backdrop-blur-sm border border-zinc-700/50
  text-zinc-400 hover:text-zinc-100 hover:bg-zinc-800/90
  transition-all duration-150 active:scale-95`;

function ZoomPanView({
  src,
  alt = "",
  className = "",
  rowOrder = DEFAULT_ROW_ORDER,
  overlayCanvasRef,
  preserveView = false,
  wheelZoom = "always",
  actualSizeButton = false,
  onImageLoad,
  onImageError,
}: ZoomPanViewProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const [scale, setScale] = useState(1);
  const [translate, setTranslate] = useState({ x: 0, y: 0 });
  const [isPanning, setIsPanning] = useState(false);
  const dragRef = useRef<{ dragging: boolean; startX: number; startY: number; origTx: number; origTy: number }>({
    dragging: false, startX: 0, startY: 0, origTx: 0, origTy: 0,
  });
  const naturalRef = useRef<{ w: number; h: number } | null>(null);
  const userInteractedRef = useRef(false);
  const fitScaleRef = useRef(1);

  const applyFit = useCallback(() => {
    const container = containerRef.current;
    const nat = naturalRef.current;
    if (!container || !nat || nat.w === 0 || nat.h === 0) return;
    const cw = container.clientWidth;
    const ch = container.clientHeight;
    if (cw === 0 || ch === 0) return;
    const fit = Math.min(cw / nat.w, ch / nat.h, FIT_SCALE_CAP);
    fitScaleRef.current = fit;
    setScale(fit);
    setTranslate({ x: (cw - nat.w * fit) / 2, y: (ch - nat.h * fit) / 2 });
  }, []);

  const resetView = useCallback(() => {
    userInteractedRef.current = false;
    applyFit();
  }, [applyFit]);

  useEffect(() => {
    if (!preserveView) userInteractedRef.current = false;
  }, [src, preserveView]);

  const handleImgLoad = useCallback((e: React.SyntheticEvent<HTMLImageElement>) => {
    const img = e.currentTarget;
    if (img.naturalWidth > 0 && img.naturalHeight > 0) {
      naturalRef.current = { w: img.naturalWidth, h: img.naturalHeight };
      if (!userInteractedRef.current) applyFit();
    }
    onImageLoad?.(img.getAttribute("src") ?? "");
  }, [applyFit, onImageLoad]);

  const imageFlip = useRasterFlip(rasterFlip(rowOrder), src);
  const flipImageError = imageFlip.onError;
  const handleImgError = useCallback((e: React.SyntheticEvent<HTMLImageElement>) => {
    flipImageError();
    onImageError?.(e.currentTarget.getAttribute("src") ?? "");
  }, [flipImageError, onImageError]);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    const ro = new ResizeObserver(() => {
      if (!userInteractedRef.current) applyFit();
    });
    ro.observe(container);
    return () => ro.disconnect();
  }, [applyFit]);

  const wheelRafRef = useRef<number | null>(null);
  const pendingWheelRef = useRef<{ factor: number; clientX: number; clientY: number } | null>(null);

  const handleWheelNative = useCallback((e: WheelEvent) => {
    if (!wheelGestureZooms(wheelZoom, e)) return;
    e.preventDefault();
    userInteractedRef.current = true;
    const factor = wheelZoomFactor(e.deltaY, e.deltaMode);
    const prev = pendingWheelRef.current;
    pendingWheelRef.current = {
      factor: (prev?.factor ?? 1) * factor,
      clientX: e.clientX,
      clientY: e.clientY,
    };
    if (wheelRafRef.current !== null) return;
    wheelRafRef.current = requestAnimationFrame(() => {
      wheelRafRef.current = null;
      const pending = pendingWheelRef.current;
      pendingWheelRef.current = null;
      const rect = containerRef.current?.getBoundingClientRect();
      if (!pending || !rect) return;
      const mx = pending.clientX - rect.left;
      const my = pending.clientY - rect.top;
      setScale((prevScale) => {
        const next = clampZoomPanScale(prevScale * pending.factor, fitScaleRef.current);
        const ratio = next / prevScale;
        setTranslate((t) => ({
          x: mx - ratio * (mx - t.x),
          y: my - ratio * (my - t.y),
        }));
        return next;
      });
    });
  }, [wheelZoom]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    el.addEventListener("wheel", handleWheelNative, { passive: false });
    return () => {
      el.removeEventListener("wheel", handleWheelNative);
      if (wheelRafRef.current !== null) {
        cancelAnimationFrame(wheelRafRef.current);
        wheelRafRef.current = null;
        pendingWheelRef.current = null;
      }
    };
  }, [handleWheelNative]);

  const handlePointerDown = useCallback((e: React.PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    userInteractedRef.current = true;
    (e.target as HTMLElement).setPointerCapture(e.pointerId);
    setIsPanning(true);
    dragRef.current = {
      dragging: true,
      startX: e.clientX,
      startY: e.clientY,
      origTx: translate.x,
      origTy: translate.y,
    };
  }, [translate]);

  const handlePointerMove = useCallback((e: React.PointerEvent) => {
    const d = dragRef.current;
    if (!d.dragging) return;
    setTranslate({
      x: d.origTx + (e.clientX - d.startX),
      y: d.origTy + (e.clientY - d.startY),
    });
  }, []);

  const handlePointerUp = useCallback(() => {
    dragRef.current.dragging = false;
    setIsPanning(false);
  }, []);

  const handleDoubleClick = useCallback((e: React.MouseEvent) => {
    const container = containerRef.current;
    if (!container) return;
    const rect = container.getBoundingClientRect();
    const mx = e.clientX - rect.left;
    const my = e.clientY - rect.top;

    const fit = fitScaleRef.current;
    if (scale > Math.max(1, fit) * 1.05) {
      resetView();
    } else {
      userInteractedRef.current = true;
      const next = Math.min(ZOOM_PAN_MAX, Math.max(DOUBLE_CLICK_ZOOM, fit * DOUBLE_CLICK_ZOOM));
      const ratio = next / scale;
      setTranslate((t) => ({
        x: mx - ratio * (mx - t.x),
        y: my - ratio * (my - t.y),
      }));
      setScale(next);
    }
  }, [scale, resetView]);

  const zoomAt = useCallback((factor: number) => {
    const container = containerRef.current;
    if (!container) return;
    userInteractedRef.current = true;
    const cx = container.clientWidth / 2;
    const cy = container.clientHeight / 2;
    setScale((prev) => {
      const next = clampZoomPanScale(prev * factor, fitScaleRef.current);
      const ratio = next / prev;
      setTranslate((t) => ({
        x: cx - ratio * (cx - t.x),
        y: cy - ratio * (cy - t.y),
      }));
      return next;
    });
  }, []);

  const zoomIn = useCallback(() => zoomAt(1.5), [zoomAt]);
  const zoomOut = useCallback(() => zoomAt(1 / 1.5), [zoomAt]);

  const showActualSize = useCallback(() => {
    const container = containerRef.current;
    if (!container) return;
    userInteractedRef.current = true;
    const next = actualSizeView(
      scale,
      translate,
      fitScaleRef.current,
      container.clientWidth,
      container.clientHeight,
    );
    setScale(next.scale);
    setTranslate(next.pan);
  }, [scale, translate]);

  const zoomPct = `${Math.round(scale * 100)}%`;

  return (
    <div
      ref={containerRef}
      className={`relative overflow-hidden select-none ${className}`}
      style={{ cursor: isPanning ? "grabbing" : "grab" }}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerUp}
      onDoubleClick={handleDoubleClick}
    >
      <div
        className="absolute origin-top-left will-change-transform"
        style={{
          transform: `translate(${translate.x}px, ${translate.y}px) scale(${scale})`,
        }}
      >
        <img
          src={src}
          alt={alt}
          className="block max-w-none"
          draggable={false}
          onLoad={handleImgLoad}
          onError={handleImgError}
          style={{ imageRendering: imageRenderingFor(scale, screenPixelRatio()), transform: imageFlip.transform }}
        />
        {overlayCanvasRef && (
          <canvas
            ref={overlayCanvasRef}
            className="absolute inset-0 w-full h-full pointer-events-none"
            style={{ display: "none" }}
            {...viewScaleAttributes(scale)}
          />
        )}
      </div>

      <div className="absolute top-2 right-2 flex flex-col gap-1 z-10" onDoubleClick={(e) => e.stopPropagation()}>
        {[
          { icon: ZoomIn, action: zoomIn, title: "Zoom in" },
          { icon: ZoomOut, action: zoomOut, title: "Zoom out" },
          { icon: Home, action: resetView, title: "Fit to window" },
        ].map(({ icon: Icon, action, title }) => (
          <button
            key={title}
            onClick={(e) => { e.stopPropagation(); action(); }}
            title={title}
            className={CONTROL_BUTTON_CLASS}
          >
            <Icon size={13} strokeWidth={1.8} />
          </button>
        ))}
        {actualSizeButton && (
          <button
            type="button"
            onClick={(e) => { e.stopPropagation(); showActualSize(); }}
            title="One preview pixel per screen pixel"
            aria-label="Actual size, 1:1"
            className={`${CONTROL_BUTTON_CLASS} text-[9px] font-mono font-semibold`}
          >
            1:1
          </button>
        )}
      </div>

      <div className="absolute bottom-2 left-2 z-10
        text-[10px] font-mono text-zinc-600
        bg-zinc-950/70 backdrop-blur-sm rounded px-2 py-0.5
        border border-zinc-800/30 select-none pointer-events-none"
      >
        {zoomPct}
      </div>
    </div>
  );
}

export default memo(ZoomPanView);
