import { useState, useCallback, useRef, useEffect } from "react";
import {
  clampViewerScale,
  fitScale,
  fitsPerRenderPx,
  isZoomPresetActive,
  keptTransform,
  keptViewFor,
  keptViewOf,
  renderScaleForFits,
  wheelZoomFactor,
  zoomPercentLabel,
  type KeptView,
} from "../utils/viewerZoom";

export interface Transform {
  scale: number;
  x: number;
  y: number;
}

const ZOOM_STEP = 1.15;
const KEY_PAN_FRACTION = 0.1;

type PanKeyAction = "pan-left" | "pan-right" | "pan-up" | "pan-down";
type ViewerKeyAction = "zoom-in" | "zoom-out" | "fit" | "one-to-one" | PanKeyAction;

const VIEWER_KEY_ACTIONS: Partial<Record<string, ViewerKeyAction>> = {
  "+": "zoom-in",
  "=": "zoom-in",
  "-": "zoom-out",
  "0": "fit",
  "1": "one-to-one",
  ArrowLeft: "pan-left",
  ArrowRight: "pan-right",
  ArrowUp: "pan-up",
  ArrowDown: "pan-down",
};

const KEY_PAN_FRACTIONS: Record<PanKeyAction, [number, number]> = {
  "pan-left": [KEY_PAN_FRACTION, 0],
  "pan-right": [-KEY_PAN_FRACTION, 0],
  "pan-up": [0, KEY_PAN_FRACTION],
  "pan-down": [0, -KEY_PAN_FRACTION],
};

export const VIEWER_KEY_SHORTCUTS = "+ = - 0 1 ArrowLeft ArrowRight ArrowUp ArrowDown";

let keptView: KeptView | null = null;

export function forgetViewerView(): void {
  keptView = null;
}

export interface UseViewerTransformOptions {
  containerRef: React.RefObject<HTMLDivElement | null>;
  renderW: number;
  renderH: number;
  fitsW?: number;
  fitsH?: number;
}

export function useViewerTransform({ containerRef, renderW, renderH, fitsW, fitsH }: UseViewerTransformOptions) {
  const [containerEl, setContainerEl] = useState<HTMLDivElement | null>(null);
  const [transform, setTransformState] = useState<Transform>({ scale: 1, x: 0, y: 0 });
  const transformRef = useRef(transform);
  transformRef.current = transform;
  const userInteractedRef = useRef(false);

  const hasRenderDims = renderW > 0 && renderH > 0;
  const fitsPerRender = fitsPerRenderPx(fitsW, renderW);
  const fitsPerRenderRef = useRef(fitsPerRender);
  fitsPerRenderRef.current = fitsPerRender;
  const gridW = fitsW ?? renderW;
  const gridH = fitsH ?? renderH;
  const viewSizesRef = useRef({ renderW, renderH, gridW, gridH });
  viewSizesRef.current = { renderW, renderH, gridW, gridH };

  const attachContainer = useCallback(
    (el: HTMLDivElement | null) => {
      containerRef.current = el;
      setContainerEl(el);
    },
    [containerRef],
  );

  const setTransform = useCallback((action: React.SetStateAction<Transform>) => {
    userInteractedRef.current = true;
    setTransformState(action);
  }, []);

  const fitToWindow = useCallback(() => {
    const container = containerRef.current;
    if (!container || !hasRenderDims) return;
    const cw = container.clientWidth;
    const ch = container.clientHeight;
    if (cw === 0 || ch === 0) return;
    const scale = fitScale(cw, ch, renderW, renderH, fitsPerRender);
    userInteractedRef.current = false;
    forgetViewerView();
    setTransformState({
      scale,
      x: (cw - renderW * scale) / 2,
      y: (ch - renderH * scale) / 2,
    });
  }, [containerRef, renderW, renderH, hasRenderDims, fitsPerRender]);

  const settleView = useCallback(() => {
    const kept = keptViewFor(keptView, gridW, gridH);
    if (!kept) {
      fitToWindow();
      return;
    }
    const container = containerRef.current;
    const restored = container
      ? keptTransform(kept, { containerW: container.clientWidth, containerH: container.clientHeight, renderW, renderH, gridW, gridH })
      : null;
    if (!restored) return;
    userInteractedRef.current = true;
    setTransformState(restored);
  }, [containerRef, fitToWindow, renderW, renderH, gridW, gridH]);

  const settleViewRef = useRef(settleView);
  settleViewRef.current = settleView;

  const zoomTo = useCallback((newScale: number, centerX?: number, centerY?: number) => {
    userInteractedRef.current = true;
    setTransformState((prev) => {
      const clamped = clampViewerScale(newScale, fitsPerRenderRef.current);
      const container = containerRef.current;
      if (!container) return { ...prev, scale: clamped };
      const rect = container.getBoundingClientRect();
      const cx = centerX ?? rect.width / 2;
      const cy = centerY ?? rect.height / 2;
      const ratio = clamped / prev.scale;
      return {
        scale: clamped,
        x: cx - (cx - prev.x) * ratio,
        y: cy - (cy - prev.y) * ratio,
      };
    });
  }, [containerRef]);

  const zoomIn = useCallback(() => zoomTo(transformRef.current.scale * ZOOM_STEP), [zoomTo]);
  const zoomOut = useCallback(() => zoomTo(transformRef.current.scale / ZOOM_STEP), [zoomTo]);
  const zoomToFits = useCallback(
    (fitsScale: number) => zoomTo(renderScaleForFits(fitsScale, fitsPerRenderRef.current)),
    [zoomTo],
  );

  const setOneToOne = useCallback(() => {
    const container = containerRef.current;
    if (!container || !hasRenderDims) return;
    userInteractedRef.current = true;
    const scale = clampViewerScale(renderScaleForFits(1, fitsPerRender), fitsPerRender);
    setTransformState({
      scale,
      x: (container.clientWidth - renderW * scale) / 2,
      y: (container.clientHeight - renderH * scale) / 2,
    });
  }, [containerRef, renderW, renderH, hasRenderDims, fitsPerRender]);

  const panByContainerFraction = useCallback((fx: number, fy: number) => {
    const container = containerRef.current;
    if (!container) return;
    const dx = fx * container.clientWidth;
    const dy = fy * container.clientHeight;
    setTransform((prev) => ({ ...prev, x: prev.x + dx, y: prev.y + dy }));
  }, [containerRef, setTransform]);

  const onKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLElement>) => {
      if (e.defaultPrevented || e.target !== e.currentTarget) return;
      if (e.ctrlKey || e.metaKey || e.altKey) return;
      const action = VIEWER_KEY_ACTIONS[e.key];
      if (!action) return;
      e.preventDefault();
      if (action === "zoom-in") zoomIn();
      else if (action === "zoom-out") zoomOut();
      else if (action === "fit") fitToWindow();
      else if (action === "one-to-one") setOneToOne();
      else panByContainerFraction(...KEY_PAN_FRACTIONS[action]);
    },
    [zoomIn, zoomOut, fitToWindow, setOneToOne, panByContainerFraction],
  );

  const wheelRafRef = useRef<number | null>(null);
  const pendingWheelRef = useRef<{ factor: number; clientX: number; clientY: number } | null>(null);

  const handleWheelNative = useCallback(
    (e: WheelEvent) => {
      e.preventDefault();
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
        const cx = pending.clientX - rect.left;
        const cy = pending.clientY - rect.top;
        userInteractedRef.current = true;
        setTransformState((t) => {
          const newScale = clampViewerScale(t.scale * pending.factor, fitsPerRenderRef.current);
          const ratio = newScale / t.scale;
          return {
            scale: newScale,
            x: cx - (cx - t.x) * ratio,
            y: cy - (cy - t.y) * ratio,
          };
        });
      });
    },
    [containerRef],
  );

  useEffect(() => {
    if (!containerEl) return;
    containerEl.addEventListener("wheel", handleWheelNative, { passive: false });
    return () => {
      containerEl.removeEventListener("wheel", handleWheelNative);
      if (wheelRafRef.current !== null) {
        cancelAnimationFrame(wheelRafRef.current);
        wheelRafRef.current = null;
        pendingWheelRef.current = null;
      }
    };
  }, [handleWheelNative, containerEl]);

  useEffect(() => {
    if (hasRenderDims) {
      userInteractedRef.current = false;
      requestAnimationFrame(() => settleViewRef.current());
    }
  }, [hasRenderDims, renderW, renderH]);

  useEffect(() => {
    const container = containerRef.current;
    if (!userInteractedRef.current || !container) return;
    const view = keptViewOf(transform, { containerW: container.clientWidth, containerH: container.clientHeight, ...viewSizesRef.current });
    if (view) keptView = view;
  }, [transform, containerRef]);

  useEffect(() => {
    if (!containerEl) return;
    let raf: number | null = null;
    const ro = new ResizeObserver(() => {
      if (raf !== null) return;
      raf = requestAnimationFrame(() => {
        raf = null;
        if (!userInteractedRef.current) settleViewRef.current();
      });
    });
    ro.observe(containerEl);
    return () => {
      ro.disconnect();
      if (raf !== null) cancelAnimationFrame(raf);
    };
  }, [containerEl]);

  return {
    attachContainer,
    transform,
    transformRef,
    setTransform,
    fitToWindow,
    zoomTo,
    zoomToFits,
    zoomIn,
    zoomOut,
    setOneToOne,
    onKeyDown,
    hasRenderDims,
    fitsPerRender,
    isPresetActive: (preset: number) => isZoomPresetActive(transform.scale, preset, fitsPerRender),
    zoomPct: zoomPercentLabel(transform.scale, fitsPerRender),
    ZOOM_STEP,
  };
}

export const ZOOM_PRESETS = [0.25, 0.5, 1, 2, 4, 8] as const;
