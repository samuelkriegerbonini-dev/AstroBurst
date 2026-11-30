import { useCallback, useMemo, lazy, Suspense, memo } from "react";
import MeasurementBadge from "./MeasurementBadge";
import SectionChips, { SectionTipNote } from "./SectionChips";
import { useSectionTip } from "./useSectionTip";
import { detectStars, detectStarsComposite } from "../../services/analysis";
import { useRenderActions, useStarOverlayContext } from "../../context/PreviewContext";
import { ANALYSIS_SECTION, toolSections } from "../../utils/analysisSections";
import { useAnalysisMeasure } from "../../hooks/useAnalysisMeasure";
import { starDetectionStore, useStarDetection } from "../../hooks/useStarDetectionStore";
import { SOLVED_WCS_LABEL, rememberSolvedWcs } from "../../utils/solvedWcs";
import type { WriteSolvedWcsResult } from "../../shared/types/astrometry";
import type { Star } from "./PlateSolvePanel";
import TabSpinner from "./TabSpinner";

const PlateSolvePanel = lazy(() => import("./PlateSolvePanel"));
const ObservationGeometryPanel = lazy(() => import("./ObservationGeometryPanel"));
const CatalogPanel = lazy(() => import("./CatalogPanel"));
const TargetsPanel = lazy(() => import("./TargetsPanel"));

const EMPTY_STARS: Star[] = [];
const ASTROMETRY_SECTIONS = toolSections("astrometry", { hasHistogram: false, isCube: false, showFft: false, showDeepZoom: false });
const SECTION_TIPS = {
  [ANALYSIS_SECTION.stars.id]: {
    title: "Detect stars and solve the field",
    body: "Detect Stars finds sources and marks them on the image for the Photometry table. Plate Solve fits sky coordinates to the image and finds its own sources. Write WCS to image stores the solution in a new FITS that Catalog and Targets use.",
  },
  [ANALYSIS_SECTION.catalog.id]: {
    title: "Compare with Gaia DR3",
    body: "Needs a WCS, solved in Stars or read from the header. Search Gaia DR3 lists the catalog stars in the field; Cross-match detected stars finds sources in the image (5 sigma, up to 500) and pairs them with Gaia DR3 to check the solution.",
  },
  [ANALYSIS_SECTION.targets.id]: {
    title: "Place targets on the image",
    body: "Needs a WCS. Enter targets one per line, choose their coordinate frame, then click Place to mark them on the image.",
  },
};

function AstrometryTool() {
  const { publishProcessed } = useRenderActions();
  const { starOverlayRef } = useStarOverlayContext();
  const { effectivePath, compositeOnScreen, rgbPath, regionKey, measureKey, targetWidth, targetHeight, filePath, fileKey, detectionScope, starsOnMeasuredImage, rowOrder } =
    useAnalysisMeasure();
  const { result: starResult, loading: starLoading, error: detectError } = useStarDetection(detectionScope);
  const sectionTip = useSectionTip(ASTROMETRY_SECTIONS, SECTION_TIPS);

  const handleDetectStars = useCallback(
    async (sigma: number) => {
      const seq = starDetectionStore.begin(detectionScope);
      try {
        const result = compositeOnScreen
          ? await detectStarsComposite(sigma, 200, rgbPath)
          : effectivePath
            ? await detectStars(effectivePath, sigma, 200)
            : null;
        starDetectionStore.commit(seq, result);
      } catch (e) {
        console.error("Star detection failed:", e);
        starDetectionStore.fail(seq, e instanceof Error ? e.message : String(e));
      }
    },
    [detectionScope, effectivePath, compositeOnScreen, rgbPath],
  );

  const handleWcsWritten = useCallback(
    (res: WriteSolvedWcsResult) => {
      const inputPath = effectivePath ?? filePath;
      if (inputPath) rememberSolvedWcs(inputPath, res.fits_path);
      if (!fileKey || !filePath) return;
      publishProcessed(fileKey, {
        fitsPath: res.fits_path,
        previewUrl: res.previewUrl ?? null,
        dimensions: res.dimensions,
        label: SOLVED_WCS_LABEL,
        kind: "processing",
        inputPath: effectivePath ?? filePath,
      });
    },
    [publishProcessed, fileKey, filePath, effectivePath],
  );

  const skyFilePath = effectivePath === null ? null : regionKey;
  const stars = starResult?.stars ?? EMPTY_STARS;
  const compositeMeasurementBadge = useMemo(() => <MeasurementBadge measuresComposite />, []);
  const solveMeasurementBadge = useMemo(() => <MeasurementBadge />, []);

  return (
    <Suspense fallback={<TabSpinner />}>
      <div className="flex flex-col gap-3 p-3">
        <SectionChips label="Astrometry" sections={ASTROMETRY_SECTIONS} tip={sectionTip} />

        <section id={ANALYSIS_SECTION.stars.id}>
          <SectionTipNote tip={sectionTip} sectionId={ANALYSIS_SECTION.stars.id} />
          <PlateSolvePanel
            stars={stars}
            isLoading={starLoading}
            onDetect={handleDetectStars}
            detectError={detectError}
            backgroundMedian={starResult?.background_median}
            backgroundSigma={starResult?.background_sigma}
            imageWidth={starResult?.image_width || targetWidth}
            imageHeight={starResult?.image_height || targetHeight}
            elapsed={starResult?.elapsed_ms || 0}
            overlayCanvasRef={starOverlayRef}
            rowOrder={rowOrder}
            filePath={regionKey}
            solvePath={effectivePath}
            sourceBadge={compositeMeasurementBadge}
            solveBadge={solveMeasurementBadge}
            detectedTotal={starResult?.n_detected ?? null}
            annotationsOnView={starsOnMeasuredImage}
            onWcsWritten={handleWcsWritten}
          />
        </section>

        <section id={ANALYSIS_SECTION.geometry.id}>
          <ObservationGeometryPanel filePath={regionKey} />
        </section>

        <section id={ANALYSIS_SECTION.catalog.id}>
          <SectionTipNote tip={sectionTip} sectionId={ANALYSIS_SECTION.catalog.id} />
          <CatalogPanel filePath={skyFilePath} measurePath={effectivePath} measureKey={measureKey} />
        </section>

        <section id={ANALYSIS_SECTION.targets.id}>
          <SectionTipNote tip={sectionTip} sectionId={ANALYSIS_SECTION.targets.id} />
          <TargetsPanel filePath={skyFilePath} measurePath={effectivePath} />
        </section>
      </div>
    </Suspense>
  );
}

export default memo(AstrometryTool);
