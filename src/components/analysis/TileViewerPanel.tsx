import { useState, useCallback, useEffect, useRef, memo } from "react";
import { createPortal } from "react-dom";
import { Grid3X3, X, Maximize2 } from "lucide-react";
import { Slider } from "../ui";
import DeepZoomViewer from "../render/DeepZoomviewer";
import MeasurementBadge from "./MeasurementBadge";
import { useMeasurementSource } from "../../hooks/useAnalysisTarget";
import { FOCUSABLE_SELECTOR, focusTrapTarget } from "../../utils/focusTrap";
import { useToolHost } from "../../context/ToolHostContext";
import { deepZoomAvailable } from "../../utils/analysisSections";
import { DEFAULT_ROW_ORDER, type RowOrder } from "../../utils/pixelMapping";

interface TileViewerPanelProps {
  filePath: string | null;
  composite: boolean;
  rgbPath: string | null;
  imageWidth?: number;
  imageHeight?: number;
  rowOrder?: RowOrder;
}

function TileViewerPanelInner({ filePath, composite, rgbPath, imageWidth, imageHeight, rowOrder = DEFAULT_ROW_ORDER }: TileViewerPanelProps) {
  const source = useMeasurementSource(true);
  const [tileSize, setTileSize] = useState(256);
  const [isOpen, setIsOpen] = useState(false);
  const openButtonRef = useRef<HTMLButtonElement>(null);
  const overlayRef = useRef<HTMLDivElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);

  const isLargeImage = deepZoomAvailable(imageWidth, imageHeight);

  const handleOpen = useCallback(() => {
    if (!filePath) return;
    setIsOpen(true);
  }, [filePath]);

  const handleClose = useCallback(() => {
    setIsOpen(false);
  }, []);

  const { active } = useToolHost();

  useEffect(() => {
    setIsOpen(false);
  }, [filePath]);

  useEffect(() => {
    if (!active) setIsOpen(false);
  }, [active]);

  useEffect(() => {
    if (!isOpen) return;
    const openButton = openButtonRef.current;
    closeButtonRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setIsOpen(false);
        return;
      }
      const overlay = overlayRef.current;
      if (e.key !== "Tab" || !overlay) return;
      const active = document.activeElement;
      if (active && active !== document.body && !overlay.contains(active)) return;
      const focusables = Array.from(overlay.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
      const target = focusTrapTarget(focusables.length, focusables.indexOf(active as HTMLElement), e.shiftKey);
      if (target === null) return;
      e.preventDefault();
      focusables[target].focus();
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      openButton?.focus();
    };
  }, [isOpen]);

  if (!filePath || !isLargeImage) return null;

  return (
    <>
      <div className="ab-panel overflow-hidden">
        <div className="ab-panel-header">
          <div className="flex items-center gap-1.5">
            <Grid3X3 size={12} style={{ color: "var(--ab-rose)" }} />
            <span className="text-[10px] font-semibold text-zinc-400 uppercase tracking-wider">
              Deep Zoom
            </span>
            <MeasurementBadge measuresComposite />
          </div>
          <span className="text-[10px] font-mono text-zinc-600">
            {imageWidth}×{imageHeight}
          </span>
        </div>

        <div className="px-3 py-3 flex flex-col gap-3">
          <p className="text-[10px] text-zinc-500">
            Pan and zoom at full resolution on large images. Tiles use an automatic STF, not the current display
            stretch, colormap or STF sliders.
          </p>

          <Slider
            label="Tile Size"
            value={tileSize}
            min={128}
            max={512}
            step={64}
            accent="teal"
            format={(v) => `${v}px`}
            onChange={setTileSize}
          />

          <button
            ref={openButtonRef}
            onClick={handleOpen}
            className="ab-run-btn"
            data-accent="teal"
            style={{ display: "flex", alignItems: "center", justifyContent: "center", gap: 8 }}
          >
            <Maximize2 size={13} />
            Open Deep Zoom
          </button>
        </div>
      </div>

      {isOpen && filePath && createPortal(
        <div
          ref={overlayRef}
          role="dialog"
          aria-modal="true"
          aria-label="Deep Zoom viewer"
          className="fixed inset-0 z-[90] bg-zinc-950"
        >
          <DeepZoomViewer
            filePath={filePath}
            composite={composite}
            rgbPath={rgbPath}
            imageWidth={imageWidth || 0}
            imageHeight={imageHeight || 0}
            rowOrder={rowOrder}
            tileSize={tileSize}
            sourceLabel={source?.text ?? null}
            className="w-full h-full"
          />

          <button
            ref={closeButtonRef}
            onClick={handleClose}
            aria-label="Close Deep Zoom viewer"
            className="absolute top-4 left-4 z-50 w-9 h-9 flex items-center justify-center rounded-lg text-zinc-400 hover:text-white transition-all duration-150 active:scale-95"
            style={{
              background: "rgba(24,24,32,0.8)",
              backdropFilter: "blur(8px)",
              border: "1px solid rgba(63,63,70,0.4)",
            }}
            title="Close viewer (Esc)"
          >
            <X size={16} strokeWidth={2} />
          </button>

          <div
            className="absolute top-4 left-16 z-50 text-[11px] text-zinc-500 rounded-md px-3 py-1.5 select-none pointer-events-none"
            style={{
              background: "rgba(24,24,32,0.7)",
              backdropFilter: "blur(8px)",
              border: "1px solid rgba(63,63,70,0.2)",
            }}
          >
            Scroll to zoom | Double-click to zoom in | Drag to pan
          </div>
        </div>,
        document.body,
      )}
    </>
  );
}

export default memo(TileViewerPanelInner);
