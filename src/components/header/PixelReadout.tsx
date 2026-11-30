import { useState, useEffect, memo } from "react";
import { Crosshair } from "lucide-react";
import { probePixel } from "../../services/display";
import type { PixelProbeResult } from "../../shared/types/analysis";
import { ZERO_BASED_PIXEL_TITLE, zeroBasedPixelText } from "../../utils/regionGeometry";
import { errorOriginLine } from "../../utils/pixelTable";

interface PixelReadoutProps {
  filePath: string | null;
  mouseX: number | null;
  mouseY: number | null;
}

const HOVER_DEBOUNCE_MS = 40;
const BOX_SIZE = 5;

function fmt(v: number | null): string {
  if (v === null || !Number.isFinite(v)) return "--";
  const abs = Math.abs(v);
  if (abs !== 0 && (abs < 1e-3 || abs >= 1e6)) return v.toExponential(3);
  if (Number.isInteger(v)) return String(v);
  return v.toFixed(abs >= 100 ? 2 : 4);
}

function PixelReadoutInner({ filePath, mouseX, mouseY }: PixelReadoutProps) {
  const [result, setResult] = useState<{ filePath: string; probe: PixelProbeResult } | null>(null);
  const probe = result?.filePath === filePath ? result.probe : null;

  useEffect(() => {
    if (!filePath || mouseX === null || mouseY === null) {
      setResult(null);
      return;
    }
    let cancelled = false;
    const timer = setTimeout(() => {
      probePixel(filePath, mouseX, mouseY, BOX_SIZE)
        .then((res) => {
          if (cancelled) return;
          setResult({ filePath, probe: res });
        })
        .catch(() => {
          if (cancelled) return;
          setResult(null);
        });
    }, HOVER_DEBOUNCE_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [filePath, mouseX, mouseY]);

  if (!probe) return null;

  const n = probe.neighborhood;
  const err = probe.err && probe.err.value !== null ? probe.err : null;
  const errOrigin = errorOriginLine(err?.source);
  return (
    <div className="flex flex-col gap-1 text-[10px] font-mono" style={{ color: "var(--ab-readout-value)" }}>
      <div className="flex items-center gap-2 flex-wrap">
        <Crosshair size={10} />
        <span title={err?.source ? `Error layer: ${err.source}` : undefined}>
          {fmt(probe.value)}
          {probe.unit ? ` ${probe.unit}` : ""}
          {err ? ` ± ${fmt(err.value)}${err.unit ? ` ${err.unit}` : ""}` : ""}
        </span>
        <span className="text-zinc-400" title={ZERO_BASED_PIXEL_TITLE}>
          {zeroBasedPixelText(probe.x, probe.y)}
        </span>
      </div>
      {errOrigin && (
        <div className="text-zinc-400 truncate" title={errOrigin}>
          {errOrigin}
        </div>
      )}
      {probe.dq && (
        <div className="flex items-center gap-2 flex-wrap" style={{ color: "rgba(248,113,113,0.8)" }} title={probe.dq.source ?? probe.dq.table}>
          <span>DQ = {probe.dq.text}</span>
        </div>
      )}
      <div className="flex items-center gap-2 flex-wrap text-zinc-400">
        <span>box {probe.box}×{probe.box}:</span>
        <span>min {fmt(n.min)}</span>
        <span>max {fmt(n.max)}</span>
        <span>mean {fmt(n.mean)}</span>
        <span>median {fmt(n.median)}</span>
        <span className="text-zinc-400">({n.n_pixels}, nan {n.n_nan})</span>
      </div>
    </div>
  );
}

export default memo(PixelReadoutInner);
