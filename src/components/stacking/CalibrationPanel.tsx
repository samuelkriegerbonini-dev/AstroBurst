import { useState, useCallback, useMemo } from "react";
import { CheckCircle2 } from "lucide-react";
import { ErrorAlert, WarningList } from "../ui";
import StaleResultNote from "../analysis/StaleResultNote";
import { useProgress } from "../../hooks/useProgress";
import { calibrate } from "../../services/stacking";
import type { CalibrateResult } from "../../shared/types";
import { CALIBRATE_PROGRESS_EVENT } from "../../shared/types/stacking";
import { stackProgressText } from "../../utils/stackingRejection";
import { getOutputDir } from "../../infrastructure/tauri";
import SmartChannelMapper from "../compose/SmartChannelMapper";
import type { ChannelFile, CalibAssignment } from "../compose/SmartChannelMapper";
import type { ProcessedFile } from "../../shared/types";
import { displayFilterValue } from "../../utils/channelMapping";
import { frameKindOf } from "../../utils/frameKind";
import { rowOrderOf } from "../../utils/pixelMapping";
import type { RunTarget } from "./StackingTab";

export interface CalibrationMasters {
  darkPaths: string[];
  flatPaths: string[];
  biasPaths: string[];
  flatDarkPaths: string[];
}

interface CalibrationPanelProps {
  files: ProcessedFile[];
  runTarget?: RunTarget | null;
  onCalibrationDone?: (result: CalibrateResult, masters: CalibrationMasters, sciencePath: string, target: RunTarget | null) => void;
  onUseInPipeline?: (masters: CalibrationMasters) => void;
}

export const CALIBRATE_SCOPE_NOTE = "Calibrates one light; for a whole session use Pipeline";

const NO_CALIB_FRAMES: CalibAssignment = { science: null, bias: [], dark: [], flat: [], flatdark: [] };

function toChannelFiles(files: ProcessedFile[]): ChannelFile[] {
  return files.map((f) => ({
    id: f.id ?? f.path,
    path: f.path ?? "",
    name: f.name ?? "Unknown",
    filter: displayFilterValue(f) ?? undefined,
    instrument: f.result?.header?.INSTRUME as string | undefined,
    exptime: f.result?.header?.EXPTIME as number | undefined,
    previewUrl: f.result?.previewUrl,
    frameKind: frameKindOf(f.result?.header),
    rowOrder: rowOrderOf(f.result?.header),
  }));
}

function calibrationMastersOf(assignment: CalibAssignment): CalibrationMasters {
  return {
    darkPaths: assignment.dark.map((f) => f.path),
    flatPaths: assignment.flat.map((f) => f.path),
    biasPaths: assignment.bias.map((f) => f.path),
    flatDarkPaths: assignment.flatdark.map((f) => f.path),
  };
}

function calibrationRunKey(assignment: CalibAssignment): string {
  return JSON.stringify({ science: assignment.science?.path ?? null, ...calibrationMastersOf(assignment) });
}

interface CalibrationRun {
  result: CalibrateResult;
  key: string;
  lightName: string;
  lightPath: string;
}

function hasCalibrationFrames(masters: CalibrationMasters): boolean {
  return masters.darkPaths.length + masters.flatPaths.length + masters.biasPaths.length + masters.flatDarkPaths.length > 0;
}

export function PipelineHandoff({ masters, onUse }: { masters: CalibrationMasters; onUse?: (masters: CalibrationMasters) => void }) {
  const empty = !hasCalibrationFrames(masters);
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 text-[10px] text-zinc-500 leading-snug">
      <span>{CALIBRATE_SCOPE_NOTE}</span>
      {onUse && (
        <button
          type="button"
          onClick={() => onUse(masters)}
          disabled={empty}
          title={empty ? "Add bias, dark or flat frames first" : undefined}
          className="px-2 py-0.5 rounded bg-cyan-600/15 text-cyan-300 hover:bg-cyan-600/25 transition-colors disabled:opacity-40 disabled:cursor-not-allowed disabled:hover:bg-cyan-600/15"
        >
          Use these frames in Pipeline
        </button>
      )}
    </div>
  );
}

export function CalibrationResultLines({ result }: { result: CalibrateResult }) {
  return (
    <div className="text-[10px] font-mono text-zinc-400 space-y-0.5">
      <div>{result.dimensions?.[0]}x{result.dimensions?.[1]}</div>
      {result.has_bias && <div>Bias subtracted</div>}
      {result.has_dark && <div>Dark subtracted</div>}
      {result.has_dark && typeof result.dark_scale === "number" && (
        <div data-testid="calibration-dark-scale">{`Dark scale ${result.dark_scale.toFixed(3)}`}</div>
      )}
      {result.has_flat && result.has_flat_dark && <div>Flat-dark subtracted from the flats</div>}
      {result.has_flat && <div>Flat divided</div>}
      {result.fits_path && (
        <div className="text-emerald-400/70 mt-1">Output auto-injected into Stack tab</div>
      )}
    </div>
  );
}

export default function CalibrationPanel({ files = [], runTarget = null, onCalibrationDone, onUseInPipeline }: CalibrationPanelProps) {
  const [isCalibrating, setIsCalibrating] = useState(false);
  const [finished, setFinished] = useState<CalibrationRun | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [assignment, setAssignment] = useState<CalibAssignment>(NO_CALIB_FRAMES);
  const progress = useProgress(CALIBRATE_PROGRESS_EVENT);
  const resetProgress = progress.reset;

  const channelFiles = useMemo(() => toChannelFiles(files), [files]);
  const assignedMasters = useMemo(() => calibrationMastersOf(assignment), [assignment]);
  const resultStale = finished !== null && finished.key !== calibrationRunKey(assignment);
  const handoff = useMemo(
    () => <PipelineHandoff masters={assignedMasters} onUse={onUseInPipeline} />,
    [assignedMasters, onUseInPipeline],
  );

  const handleCalibrate = useCallback(async (assignments: CalibAssignment) => {
    if (!assignments.science) return;
    const target = runTarget;
    const science = assignments.science;
    const sciencePath = science.path;
    const key = calibrationRunKey(assignments);
    setIsCalibrating(true);
    setError(null);
    setFinished(null);
    resetProgress();
    const masters = calibrationMastersOf(assignments);
    try {
      const res = await calibrate(sciencePath, await getOutputDir(), {
        biasPaths: masters.biasPaths.length > 0 ? masters.biasPaths : undefined,
        darkPaths: masters.darkPaths.length > 0 ? masters.darkPaths : undefined,
        flatPaths: masters.flatPaths.length > 0 ? masters.flatPaths : undefined,
        flatDarkPaths: masters.flatDarkPaths,
      });
      setFinished({ result: res, key, lightName: science.name, lightPath: sciencePath });
      onCalibrationDone?.(res, masters, sciencePath, target);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setIsCalibrating(false);
      resetProgress();
    }
  }, [resetProgress, runTarget, onCalibrationDone]);

  return (
    <div className="flex flex-col gap-4 h-full overflow-y-auto">
      <SmartChannelMapper
        mode="calibration"
        files={channelFiles}
        calibAssignment={assignment}
        onCalibAssignmentChange={setAssignment}
        note={handoff}
        onCalibrate={handleCalibrate}
        isLoading={isCalibrating}
      />

      {isCalibrating && progress.active && (
        <div data-testid="calibrate-progress" className="px-4 flex flex-col gap-1.5 animate-fade-in">
          <div className="w-full h-1.5 bg-zinc-800 rounded-full overflow-hidden">
            <div className="h-full rounded-full transition-all duration-300" style={{ width: `${progress.percent}%`, background: "linear-gradient(90deg, var(--ab-sky), #7dd3fc)" }} />
          </div>
          <div className="flex justify-between items-center text-[10px] text-zinc-500">
            <span>{stackProgressText(progress.stage, progress.current, progress.total)}</span>
            <span className="tabular-nums">{progress.percent}%</span>
          </div>
        </div>
      )}

      <div className="px-4">
        <ErrorAlert message={error} />
      </div>

      {finished && (
        <div
          data-testid="calibration-result"
          className={`mx-4 flex flex-col gap-2 animate-fade-in bg-emerald-500/10 border border-emerald-500/20 rounded-lg px-3 py-2.5 transition-opacity ${resultStale ? "opacity-60" : ""}`}
        >
          <div className="flex items-center gap-1.5 text-xs text-emerald-300 font-medium">
            <CheckCircle2 size={12} />
            Calibration Complete
          </div>
          <div data-testid="calibration-light" title={finished.lightPath} className="truncate text-[10px] font-mono text-zinc-300">
            {finished.lightName}
          </div>
          {resultStale && <StaleResultNote />}
          <CalibrationResultLines result={finished.result} />
          <div data-testid="calibration-warnings" className="flex flex-col gap-1.5 empty:hidden">
            <WarningList warnings={finished.result.warnings} />
          </div>
        </div>
      )}
    </div>
  );
}
