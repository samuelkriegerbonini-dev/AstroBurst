import { useMemo } from "react";
import { fileKeyOf, useFileContext, useRenderContext } from "../context/PreviewContext";
import { useCompositePreview } from "../context/CompositeContext";
import { analysisMeasureKey, detectedStarsOnMeasuredImage, starDetectionScope } from "../utils/analysisTarget";
import { useAnalysisTarget, type AnalysisTarget } from "./useAnalysisTarget";
import { useRegionKey } from "./useRegionKey";
import { useShownSource } from "./useShownSource";
import { rowOrderOf, type RowOrder } from "../utils/pixelMapping";

export interface AnalysisMeasure {
  target: AnalysisTarget;
  effectivePath: string | null;
  compositeOnScreen: boolean;
  rgbPath: string | null;
  regionKey: string | null;
  measureKey: string | null;
  targetWidth: number | undefined;
  targetHeight: number | undefined;
  filePath: string | undefined;
  fileKey: string | null;
  detectionScope: string;
  starsOnMeasuredImage: boolean;
  rowOrder: RowOrder;
}

export function useAnalysisMeasure(): AnalysisMeasure {
  const { file } = useFileContext();
  const { processed, processedVersion } = useRenderContext();
  const target = useAnalysisTarget();
  const regionKey = useRegionKey();
  const { compositeVersion } = useCompositePreview();
  const processedFitsPath = processed?.fitsPath ?? null;
  const filePath = file?.path;
  const reloads = file?.reloads ?? 0;
  const fileKey = fileKeyOf(file);
  const fileRowOrder = rowOrderOf(file?.result?.header);
  const shownRowOrder = useShownSource()?.rowOrder ?? fileRowOrder;
  const rowOrder = target.composite ? fileRowOrder : shownRowOrder;
  return useMemo(() => {
    const effectivePath = target.path;
    const compositeOnScreen = target.composite;
    const rgbPath = target.rgbPath;
    const measureKey = analysisMeasureKey({ path: effectivePath, composite: compositeOnScreen, processedFitsPath, processedVersion, filePath: filePath ?? null, reloads });
    return {
      target,
      effectivePath,
      compositeOnScreen,
      rgbPath,
      regionKey,
      measureKey,
      targetWidth: target.dimensions?.[0],
      targetHeight: target.dimensions?.[1],
      filePath,
      fileKey,
      detectionScope: starDetectionScope({ path: effectivePath, measureKey, composite: compositeOnScreen, rgbPath, compositeVersion }),
      starsOnMeasuredImage: detectedStarsOnMeasuredImage({ compositeOnScreen, measuresFilePlanes: rgbPath !== null }),
      rowOrder,
    };
  }, [target, regionKey, processedFitsPath, processedVersion, filePath, reloads, fileKey, compositeVersion, rowOrder]);
}
