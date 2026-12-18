import { useState, useCallback, useRef, useEffect, useMemo, memo } from "react";
import { ImageOff } from "lucide-react";
import { bustPreviewUrl } from "../../hooks/useProcessingRun";
import { useSelectedRowOrder } from "../../context/PreviewContext";
import { rasterFlip } from "../../utils/pixelMapping";
import { useRasterFlip } from "../../hooks/useRasterFlip";

interface CompareViewProps {
  originalUrl: string;
  resultUrl: string;
  originalLabel?: string;
  resultLabel?: string;
  accent?: string;
  height?: number | string;
}

function failedPreviewNote(labels: string[]): string | null {
  if (labels.length === 0) return null;
  return labels.length === 1 ? `${labels[0]} preview failed to load` : `${labels.join(" and ")} previews failed to load`;
}

function CompareView({
  originalUrl,
  resultUrl,
  originalLabel = "Original",
  resultLabel = "Result",
  accent = "teal",
  height,
}: CompareViewProps) {
  const rasterTransform = rasterFlip(useSelectedRowOrder());
  const [position, setPosition] = useState(50);
  const containerRef = useRef<HTMLDivElement>(null);
  const dragging = useRef(false);
  const shownResultUrl = useMemo(() => bustPreviewUrl(resultUrl, Date.now()) ?? resultUrl, [resultUrl]);
  const shownOriginalUrl = useMemo(() => bustPreviewUrl(originalUrl, Date.now()) ?? originalUrl, [originalUrl]);
  const resultFlip = useRasterFlip(rasterTransform, shownResultUrl);
  const originalFlip = useRasterFlip(rasterTransform, shownOriginalUrl);
  const failedNote = failedPreviewNote([
    ...(originalFlip.failed ? [originalLabel] : []),
    ...(resultFlip.failed ? [resultLabel] : []),
  ]);
  const pictureDisplay = failedNote ? "none" : undefined;

  const handleMouseDown = useCallback(() => {
    dragging.current = true;
  }, []);

  const handleMouseMove = useCallback((e: MouseEvent) => {
    if (!dragging.current || !containerRef.current) return;
    const rect = containerRef.current.getBoundingClientRect();
    const x = ((e.clientX - rect.left) / rect.width) * 100;
    setPosition(Math.max(0, Math.min(100, x)));
  }, []);

  const handleMouseUp = useCallback(() => {
    dragging.current = false;
  }, []);

  useEffect(() => {
    window.addEventListener("mousemove", handleMouseMove);
    window.addEventListener("mouseup", handleMouseUp);
    return () => {
      window.removeEventListener("mousemove", handleMouseMove);
      window.removeEventListener("mouseup", handleMouseUp);
    };
  }, [handleMouseMove, handleMouseUp]);

  const style: React.CSSProperties = height ? { height } : {};

  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-xs text-zinc-400">{originalLabel} / {resultLabel}</span>
      <div
        ref={containerRef}
        className="ab-compare-view"
        style={style}
        onMouseDown={handleMouseDown}
      >
        <img
          src={shownResultUrl}
          alt={resultLabel}
          className="absolute inset-0 w-full h-full object-contain"
          style={{ transform: resultFlip.transform, display: pictureDisplay }}
          onError={resultFlip.onError}
          draggable={false}
        />
        <img
          src={shownOriginalUrl}
          alt={originalLabel}
          className="absolute inset-0 w-full h-full object-contain"
          style={{ clipPath: `inset(0 ${100 - position}% 0 0)`, transform: originalFlip.transform, display: pictureDisplay }}
          onError={originalFlip.onError}
          draggable={false}
        />
        {failedNote ? (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 px-3 text-center cursor-default">
            <ImageOff size={28} strokeWidth={1.5} className="text-zinc-600" />
            <span className="text-xs text-zinc-500">{failedNote}</span>
          </div>
        ) : (
          <>
            <div
              className="ab-compare-divider"
              style={{ left: `${position}%` }}
              data-accent={accent}
            >
              <div className="ab-compare-handle">
                <svg width="12" height="12" viewBox="0 0 12 12" fill="none">
                  <path d="M3 6H1M11 6H9M3 6L5 4M3 6L5 8M9 6L7 4M9 6L7 8" stroke="#333" strokeWidth="1.5" strokeLinecap="round" />
                </svg>
              </div>
            </div>
            <div className="ab-compare-label left-2">{originalLabel}</div>
            <div className="ab-compare-label right-2">{resultLabel}</div>
          </>
        )}
      </div>
    </div>
  );
}

export default memo(CompareView);
