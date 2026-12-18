import { geometryOpAsShown, geometryShowLabel } from "./geometryLabels";
import { useCallback, type ReactNode } from "react";
import { ArrowLeftRight, RefreshCw, RotateCcw } from "lucide-react";
import { ResultGrid, ErrorAlert, SectionHeader } from "../ui";
import { useDisplayedImage, type DisplayedImage } from "../../context/PreviewContext";
import { bustPreviewUrl, useProcessingRun } from "../../hooks/useProcessingRun";
import { ingestUnlessLoaded, showWhenLoaded } from "../../hooks/useFileIngest";
import { useSelectOnLoadPath } from "../../hooks/useFileStore";
import { GEOMETRY_OPS, transformGeometry, type GeometryOp, type GeometryResult } from "../../services/imageGeometry";
import { samePath } from "../../utils/processingChain";
import { rasterFlip, rowOrderOf } from "../../utils/pixelMapping";
import { useRasterFlip } from "../../hooks/useRasterFlip";
import { fileOnlyNotice, type CompositeNoticeProps } from "./compositeProps";

interface GeometryPanelProps extends CompositeNoticeProps {
  selectedFile: { path: string; name?: string; result?: { previewUrl?: string | null; header?: Record<string, string> | null } | null } | null;
  outputDir: string;
  fileKey?: string | null;
}

interface GeometryRun {
  res: GeometryResult;
  beforeUrl: string | null;
  afterUrl: string | undefined;
}

const OP_LABELS: Record<GeometryOp, { short: string; title: string; outcome: "rotated" | "flipped"; icon: ReactNode }> = {
  rot90: { short: "90° CW", title: "Rotate 90° clockwise", outcome: "rotated", icon: <RotateCcw size={12} className="-scale-x-100" /> },
  rot180: { short: "180°", title: "Rotate 180°", outcome: "rotated", icon: <RefreshCw size={12} /> },
  rot270: { short: "90° CCW", title: "Rotate 90° counter-clockwise (270° clockwise)", outcome: "rotated", icon: <RotateCcw size={12} /> },
  flip_h: { short: "Flip H", title: "Mirror left-right", outcome: "flipped", icon: <ArrowLeftRight size={12} /> },
  flip_v: { short: "Flip V", title: "Mirror top-bottom", outcome: "flipped", icon: <ArrowLeftRight size={12} className="rotate-90" /> },
};

const ICON = <RotateCcw size={14} className="text-orange-400 -scale-x-100" />;

const OPENING_LABEL = "Opening...";


function baseName(path: string): string {
  return path.split(/[/\\]/).pop() ?? path;
}

function geometryInputLabel(displayed: Pick<DisplayedImage, "previewOnly" | "label">, inputPath: string): string {
  return displayed.previewOnly ? baseName(inputPath) : (displayed.label ?? baseName(inputPath));
}

function geometryResultLine(res: Pick<GeometryResult, "fits_path" | "dimensions">): string {
  return `Written ${baseName(res.fits_path)} (${res.dimensions[0]}x${res.dimensions[1]}).`;
}

export default function GeometryPanel({ selectedFile, outputDir, fileKey, compositeMode, fileName }: GeometryPanelProps) {
  const displayed = useDisplayedImage();
  const { running, blocked, busyTitle, result, error, run } = useProcessingRun<GeometryRun>("geometry", fileKey ?? null);
  const inputPath = selectedFile ? displayed.path : null;
  const inputLabel = inputPath ? geometryInputLabel(displayed, inputPath) : null;
  const canRun = inputPath !== null;
  const awaitedPath = useSelectOnLoadPath();
  const opening = result !== null && awaitedPath !== null && samePath(awaitedPath, result.res.fits_path);
  const rowOrder = rowOrderOf(selectedFile?.result?.header);
  const thumbnailTransform = rasterFlip(rowOrder);
  const beforeFlip = useRasterFlip(thumbnailTransform, result?.beforeUrl);
  const afterFlip = useRasterFlip(thumbnailTransform, result?.afterUrl);

  const handleOp = useCallback(
    (shownOp: GeometryOp) => {
      if (!inputPath) return;
      const path = inputPath;
      const op = geometryOpAsShown(shownOp, rowOrder);
      const beforeUrl = displayed.previewOnly ? (selectedFile?.result?.previewUrl ?? null) : displayed.previewUrl;
      void run(async () => {
        const res = await transformGeometry(path, outputDir, op);
        ingestUnlessLoaded(res.fits_path);
        return { res, beforeUrl, afterUrl: bustPreviewUrl(res.previewUrl, Date.now()) };
      });
    },
    [inputPath, rowOrder, displayed.previewOnly, displayed.previewUrl, selectedFile, outputDir, run],
  );
  const shownResultOp = result ? geometryOpAsShown(result.res.op, rowOrder) : null;

  return (
    <div className="flex flex-col gap-3 p-3">
      <SectionHeader icon={ICON} title="Geometry" subtitle="Exact rotations and flips, written as a new file with the WCS updated" />

      {compositeMode && (
        <div className="rounded-md border border-amber-500/30 bg-amber-500/10 px-2 py-1 text-[11px] text-amber-300">
          {fileOnlyNotice("Geometry acts on", inputLabel ?? fileName)}
        </div>
      )}
      {!selectedFile && <div className="text-[10px] text-zinc-500 italic">Select a FITS file first.</div>}
      {inputPath && (
        <div className="text-[10px] text-zinc-500 truncate" title={inputPath}>
          Input: <span className="text-zinc-300">{inputLabel}</span>
        </div>
      )}

      <div className="grid grid-cols-5 gap-1.5" title={busyTitle}>
        {GEOMETRY_OPS.map((op) => (
          <button
            key={op}
            type="button"
            data-testid={`geometry-op-${op}`}
            title={OP_LABELS[op].title}
            disabled={!canRun || running || blocked}
            onClick={() => handleOp(op)}
            className="flex flex-col items-center gap-1 rounded-md bg-zinc-800/50 px-1 py-2 text-[10px] text-zinc-300 transition-colors hover:bg-orange-600/20 hover:text-orange-300 disabled:opacity-40 disabled:hover:bg-zinc-800/50 disabled:hover:text-zinc-300"
          >
            {OP_LABELS[op].icon}
            {OP_LABELS[op].short}
          </button>
        ))}
      </div>
      {running && <div className="text-[10px] text-zinc-500">Writing the transformed file...</div>}
      <ErrorAlert message={error} />

      {result && (
        <div className="flex flex-col gap-2 animate-fade-in">
          <div data-testid="geometry-result" className="text-[11px] text-emerald-300">{geometryResultLine(result.res)}</div>
          <button
            type="button"
            data-testid="geometry-show"
            onClick={() => showWhenLoaded(result.res.fits_path)}
            className="self-start rounded-md bg-orange-600/20 px-2 py-1 text-[11px] text-orange-200 transition-colors hover:bg-orange-600/30"
          >
            {opening ? OPENING_LABEL : geometryShowLabel(result.res.op)}
          </button>
          <ResultGrid items={[
            { label: "Operation", value: (shownResultOp && OP_LABELS[shownResultOp]?.title) ?? result.res.op },
            { label: "WCS", value: result.res.wcs_updated ? "updated" : "none" },
            { label: "Time", value: `${(result.res.elapsed_ms / 1000).toFixed(2)}s` },
          ]} />
          {result.beforeUrl && result.afterUrl && (
            <div className="grid grid-cols-2 gap-2">
              <figure className="flex flex-col gap-1">
                <img src={result.beforeUrl} alt="Before" className="h-36 w-full rounded bg-zinc-900 object-contain" draggable={false} style={{ transform: beforeFlip.transform }} onError={beforeFlip.onError} />
                <figcaption className="text-center text-[10px] text-zinc-500">Before</figcaption>
              </figure>
              <figure className="flex flex-col gap-1">
                <img src={result.afterUrl} alt="After" className="h-36 w-full rounded bg-zinc-900 object-contain" draggable={false} style={{ transform: afterFlip.transform }} onError={afterFlip.onError} />
                <figcaption className="text-center text-[10px] text-zinc-500">After</figcaption>
              </figure>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
