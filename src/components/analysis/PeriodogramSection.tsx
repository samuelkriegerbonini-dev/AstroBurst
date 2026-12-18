import { memo, useEffect, useId, useMemo, useRef, useState } from "react";
import ProfilePlot, { type PlotReferenceLine } from "../regions/ProfilePlot";
import { CopyCsvButton, DecimalField, ErrorAlert, SMALL_BUTTON_CLASS } from "../ui";
import { lightCurveStore, useLightCurveView } from "../../hooks/useLightCurveStore";
import { transitFitStore } from "../../hooks/useTransitFitStore";
import { lightCurveBls, lightCurvePeriodogram, type PeriodogramSearch } from "../../services/periodogram";
import {
  blsAutomaticInputs,
  blsCsvText,
  blsEntry,
  blsInputsFromDraft,
  blsPowerLabel,
  blsRangeText,
  blsSourceFile,
  seriesSpan,
  type BlsDraft,
  type BlsTyped,
} from "../../utils/blsSearch";
import { formatSignificant } from "../../utils/formatSignificant";
import { formatWithUncertainty, MISSING_VALUE } from "../../utils/formatUncertainty";
import { docTimeLabel, periodogramEntry } from "../../utils/lightCurveDoc";
import {
  fapText,
  foldFromDraft,
  periodogramAliasWarning,
  periodogramRangeText,
  periodRangeFromDraft,
  periodStep,
} from "../../utils/lightCurveInputs";
import { periodogramInput, type LightCurveModel } from "../../utils/lightCurveViewModel";
import { measurementLog } from "../../utils/measurementLog";
import { saveCsvDialog } from "../../utils/spectrumExport";
import {
  blsStart,
  searchedPeriod,
  setupFromPeriodSearch,
  transitDraftLabel,
  type PeriodSearchStart,
  type TransitDraftName,
  type TransitFitSetup,
} from "../../utils/transitFitSetup";
import type { LightCurveViewState } from "../../shared/types/lightCurve";
import type { BlsObjective, BlsResult } from "../../shared/types/periodogram";

export interface PeriodogramSectionProps {
  group: string;
  model: LightCurveModel;
  csvName: string;
}

const PERIODOGRAM_PLOT_HEIGHT_PX = 130;
const FOLDED_PLOT_HEIGHT_PX = 150;

const INPUT_CLASS =
  "bg-zinc-900 border border-zinc-700/50 rounded px-2 py-1 text-xs text-zinc-200 font-mono focus:border-amber-500/50 w-full";
const SELECT_CLASS = "bg-zinc-900 border border-zinc-700/50 rounded px-1 py-1 text-[10px] text-zinc-200 w-full";
const LABEL_CLASS = "text-[9px] text-zinc-500";
const NOTICE_CLASS = "text-[9px] text-amber-400/90";
const AUTOMATIC_LINE_CLASS = "text-[9px] text-zinc-400 font-mono";
const CARD_CLASS = "bg-zinc-900/80 rounded px-2 py-1.5";
const TABLE_CLASS = "w-full text-[10px] bg-zinc-900/80 rounded";
const HEADER_CELL_CLASS = "text-left font-normal text-zinc-500 px-2 py-0.5";
const VALUE_CELL_CLASS = "text-right text-zinc-200 font-mono px-2 py-0.5";
const POWER_COLOR = "#67e8f9";
const FOLDED_COLOR = "#fbbf24";
const MIN_SEARCH_POINTS = 4;
const HOURS_PER_DAY = 24;
const TIME_DIGITS = 6;
const TIME_AXIS_REASON = "A period search needs a time axis.";
const FEW_POINTS_REASON = "A period search needs at least 4 points.";
const STALE_SEARCH = "The curve changed since this search; search again.";
const STALE_INPUTS = "The inputs changed since this search; search again.";
const USE_BOX_TITLE =
  "Fill the period, mid-transit time, Rp/Rs from the depth and a/Rs from the duration in the transit fit; nothing is fitted until Fit is pressed there";
const USE_PERIOD_TITLE = "Fill the period of the transit fit; nothing is fitted until Fit is pressed there";
const USE_MAG_PERIOD_TITLE =
  "Fill the period of the transit fit; the box of a curve in magnitudes is not a dip in flux, so its time, depth and duration are not sent";
const USE_NO_BOX_TITLE = "Fill the period of the transit fit; the best box is not a dip that gives a depth, so only the period is sent";
const SENT_DRAFTS: readonly TransitDraftName[] = ["t0", "rp", "a_rs", "b", "flux_ratio"];
const FAP_LINE = "Baluev 2008 upper limit for the highest peak, white Gaussian noise";
const AUTOMATIC = "automatic";
const CSV_TITLE = "Save the period search";

type Fold = LightCurveViewState["fold"];
type SearchMethod = "lomb_scargle" | "bls";

const METHOD_LABELS: Readonly<Record<SearchMethod, string>> = {
  lomb_scargle: "Lomb-Scargle",
  bls: "Box least squares (transits)",
};
const OBJECTIVE_LABELS: Readonly<Record<BlsObjective, string>> = {
  likelihood: "log likelihood",
  snr: "depth signal to noise",
};

interface FoldDraft {
  period: string;
  epoch: string;
}

interface SearchRecord {
  result: PeriodogramSearch;
  signature: string;
  minFrequency: number | null;
  maxFrequency: number | null;
}

interface BlsRecord {
  result: BlsResult;
  signature: string;
  inputs: string;
  typed: BlsTyped;
}

function messageOf(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function draftFromFold(fold: Fold, offset: number): FoldDraft {
  if (fold === null) return { period: "", epoch: "" };
  return { period: String(fold.periodDays), epoch: String(Number((fold.t0 - offset).toFixed(8))) };
}

function sameFold(a: Fold, b: Fold): boolean {
  if (a === null || b === null) return a === b;
  return a.periodDays === b.periodDays && a.t0 === b.t0;
}

function automaticText(days: number): string {
  return `${AUTOMATIC} ${formatSignificant(days, 4)} d`;
}

function bestPeriodMarker(value: number, periodDays: number): PlotReferenceLine[] {
  return [{ axis: "x", value, label: `P = ${formatSignificant(periodDays, 6)} d`, labelAt: "top" }];
}

function oddEvenText(result: BlsResult): string {
  const { depth_odd, depth_odd_err, depth_even, depth_even_err, odd_even_mismatch_sigma } = result;
  if (depth_odd === null || depth_even === null || odd_even_mismatch_sigma === null) return MISSING_VALUE;
  return `${formatWithUncertainty(depth_odd, depth_odd_err)} / ${formatWithUncertainty(depth_even, depth_even_err)}, ${formatSignificant(odd_even_mismatch_sigma, 2)} sigma apart`;
}

function sentLine(before: TransitFitSetup, after: TransitFitSetup): string {
  const filled = SENT_DRAFTS.filter((name) => before[name] !== after[name]).map(
    (name) => `${transitDraftLabel(name, after.kind)} ${after[name].text}`,
  );
  return `Sent to the transit fit: ${[`period ${after.period} d`, ...filled].join(", ")}. Nothing is fitted until Fit is pressed there.`;
}

function PeriodogramSection({ group, model, csvName }: PeriodogramSectionProps) {
  const methodId = useId();
  const objectiveId = useId();
  const minPeriodId = useId();
  const maxPeriodId = useId();
  const minDurationId = useId();
  const maxDurationId = useId();
  const foldPeriodId = useId();
  const foldEpochId = useId();
  const view = useLightCurveView(group);
  const input = useMemo(() => periodogramInput(model), [model]);
  const span = useMemo(() => seriesSpan(input.time), [input]);
  const [method, setMethod] = useState<SearchMethod>("lomb_scargle");
  const [objective, setObjective] = useState<BlsObjective>("likelihood");
  const [minPeriodText, setMinPeriodText] = useState("");
  const [maxPeriodText, setMaxPeriodText] = useState("");
  const [minDurationText, setMinDurationText] = useState("");
  const [maxDurationText, setMaxDurationText] = useState("");
  const [foldDraft, setFoldDraft] = useState<FoldDraft>(() => draftFromFold(view.fold, model.offset));
  const [record, setRecord] = useState<SearchRecord | null>(null);
  const [blsRecord, setBlsRecord] = useState<BlsRecord | null>(null);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedPath, setSavedPath] = useState<string | null>(null);
  const [handOff, setHandOff] = useState<{ shown: SearchRecord | BlsRecord; text: string } | null>(null);
  const sequence = useRef(0);
  const docKey = `${group}|${model.doc.id}`;
  const offset = model.offset;

  useEffect(() => {
    sequence.current += 1;
    setRunning(false);
  }, [docKey]);

  useEffect(() => {
    setFoldDraft((current) => {
      const typed = foldFromDraft(current.period, current.epoch, offset);
      return typed.apply && sameFold(typed.fold, view.fold) ? current : draftFromFold(view.fold, offset);
    });
  }, [view.fold, offset]);

  const bls = method === "bls";
  const range = periodRangeFromDraft(minPeriodText, maxPeriodText);
  const blsDraft: BlsDraft = { minPeriod: minPeriodText, maxPeriod: maxPeriodText, minDuration: minDurationText, maxDuration: maxDurationText };
  const blsInput = blsInputsFromDraft(blsDraft);
  const automatic = span === null ? null : blsAutomaticInputs(span, blsInput.typed);
  const blsInputs = JSON.stringify([blsInput.typed, objective]);
  const signature = `${docKey}|${model.counts.kept}|${model.normalised}`;
  const timeAxis = model.doc.timeScale !== "index";
  const inputError = bls ? blsInput.error : range.error;
  const reason = !timeAxis ? TIME_AXIS_REASON : input.value.length < MIN_SEARCH_POINTS ? FEW_POINTS_REASON : inputError;
  const foldError = foldFromDraft(foldDraft.period, foldDraft.epoch, offset).error;

  const finish = (seq: number, done: () => void) => {
    if (seq !== sequence.current) return;
    done();
    setRunning(false);
  };

  const search = () => {
    if (reason !== null) return;
    const seq = ++sequence.current;
    setRunning(true);
    setError(null);
    const failed = (e: unknown) => finish(seq, () => setError(messageOf(e)));
    if (bls) {
      const typed = blsInput.typed;
      lightCurveBls(input.time, input.value, input.err, { ...typed, objective }).then(
        (result) => finish(seq, () => setBlsRecord({ result, signature, inputs: blsInputs, typed })),
        failed,
      );
      return;
    }
    const { minFrequency, maxFrequency } = range;
    lightCurvePeriodogram(input.time, input.value, input.err, { minFrequency, maxFrequency }).then(
      (result) => finish(seq, () => setRecord({ result, signature, minFrequency, maxFrequency })),
      failed,
    );
  };

  const editFold = (draft: FoldDraft) => {
    setFoldDraft(draft);
    const typed = foldFromDraft(draft.period, draft.epoch, offset);
    if (typed.apply && !sameFold(typed.fold, view.fold)) lightCurveStore.patchView(group, { fold: typed.fold });
  };

  const foldAtPeak = (result: PeriodogramSearch) => {
    const window = view.window;
    const t0 = window !== null ? (window.start + window.end) / 2 : input.time.length > 0 ? input.time[0] : null;
    if (t0 !== null) lightCurveStore.patchView(group, { fold: { periodDays: searchedPeriod(result.best_period, result.frequency_step), t0 } });
  };

  const logSearch = (searched: SearchRecord) =>
    measurementLog.append(
      periodogramEntry({
        doc: model.doc,
        valueName: model.yLabel,
        result: searched.result,
        minFrequency: searched.minFrequency,
        maxFrequency: searched.maxFrequency,
        fold: view.fold,
      }),
    );

  const blsCsv = (result: BlsResult): string =>
    blsCsvText(result, {
      fileName: blsSourceFile(model.doc.source),
      series: model.doc.label,
      timeName: docTimeLabel(model.doc, 0),
      valueName: model.yLabel,
      exportedUtc: new Date().toISOString(),
    });

  const saveBls = async (result: BlsResult) => {
    setSavedPath(null);
    setError(null);
    try {
      setSavedPath(await saveCsvDialog(blsCsv(result), `${csvName}_bls.csv`, CSV_TITLE));
    } catch (e: unknown) {
      setError(messageOf(e));
    }
  };

  const transitFitButton = (searched: SearchRecord | BlsRecord, start: PeriodSearchStart, title: string) => {
    const changed = searched.signature !== signature;
    const send = () => {
      const before = transitFitStore.get(group, model.doc.id).setup;
      const after = setupFromPeriodSearch(before, start, offset);
      transitFitStore.setSetup(group, model.doc.id, after);
      setHandOff({ shown: searched, text: sentLine(before, after) });
    };
    return (
      <button type="button" onClick={send} disabled={changed} title={changed ? STALE_SEARCH : title} className={SMALL_BUTTON_CLASS}>
        Use in transit fit
      </button>
    );
  };

  const handOffLine = (searched: SearchRecord | BlsRecord) =>
    handOff !== null && handOff.shown === searched ? (
      <div className={LABEL_CLASS} data-handoff>
        {handOff.text}
      </div>
    ) : null;

  const staleNotice = (text: string) => (
    <div className={NOTICE_CLASS} data-stale-search>
      {text}
    </div>
  );

  const notesOf = (notes: string[], hook: string) => (
    <details className="text-[9px] text-zinc-500" {...{ [hook]: true }}>
      <summary className="cursor-pointer select-none">{`notes (${notes.length})`}</summary>
      <ul className="mt-1 space-y-0.5 list-disc pl-4">
        {notes.map((note, k) => (
          <li key={k}>{note}</li>
        ))}
      </ul>
    </details>
  );

  const searchResult = (searched: SearchRecord) => {
    const { result } = searched;
    const aliasWarning = periodogramAliasWarning(result);
    return (
      <>
        {searched.signature !== signature && staleNotice(STALE_SEARCH)}
        {result.warnings.map((warning, k) => (
          <div key={k} className={NOTICE_CLASS} data-periodogram-warning>
            {warning}
          </div>
        ))}
        <ProfilePlot
          series={[{ x: result.frequency, y: result.power, color: POWER_COLOR, label: "power", mode: "line" }]}
          xLabel="frequency (cycles per day)"
          yLabel="power"
          height={PERIODOGRAM_PLOT_HEIGHT_PX}
          toolbar
          logToggle={false}
          wheelZoom="modifier"
          csvName={`${csvName}_periodogram`}
          legend="none"
          referenceLines={bestPeriodMarker(result.best_frequency, result.best_period)}
        />
        <div className={LABEL_CLASS} data-search-range>
          {periodogramRangeText(result)}
        </div>
        {aliasWarning !== null && (
          <div className={NOTICE_CLASS} data-alias-warning>
            {aliasWarning}
          </div>
        )}
        <div className="grid grid-cols-3 gap-1.5 text-[10px]">
          <div className={CARD_CLASS} data-card="period">
            <div className="text-zinc-500">Best period</div>
            <div className="text-amber-300 font-mono">{`${formatSignificant(result.best_period, 6)} d`}</div>
            <div className={LABEL_CLASS}>
              {`frequency ${formatSignificant(result.best_frequency, 6)} per day, power ${formatSignificant(result.best_power, 3)}`}
            </div>
          </div>
          <div className={CARD_CLASS} data-card="fap">
            <div className="text-zinc-500">False-alarm probability</div>
            <div className="text-zinc-300 font-mono">{fapText(result.false_alarm_probability)}</div>
            <div className={LABEL_CLASS}>{FAP_LINE}</div>
          </div>
          <div className={CARD_CLASS} data-card="resolution">
            <div className="text-zinc-500">Grid resolution</div>
            <div className="text-zinc-300 font-mono">{`${formatSignificant(periodStep(result.best_period, result.frequency_step), 2)} d`}</div>
            <div className={LABEL_CLASS}>
              {`one step of ${result.n_frequencies} frequencies; ${result.n_points} points${result.weighted ? ", weighted by 1 / err^2" : ", equal weights"}`}
            </div>
          </div>
        </div>
        {notesOf(result.notes, "data-periodogram-notes")}
        <div className="flex flex-wrap gap-1.5">
          <button type="button" onClick={() => foldAtPeak(result)} className={SMALL_BUTTON_CLASS}>
            Fold at this period
          </button>
          <button type="button" onClick={() => logSearch(searched)} className={SMALL_BUTTON_CLASS}>
            Log period search
          </button>
          {transitFitButton(searched, { period: searchedPeriod(result.best_period, result.frequency_step), box: null }, USE_PERIOD_TITLE)}
        </div>
        {handOffLine(searched)}
      </>
    );
  };

  const blsResultView = (searched: BlsRecord) => {
    const { result } = searched;
    const rows: [string, string, string][] = [
      ["period", "period", `${formatSignificant(result.best_period, 7)} d`],
      ["mid-transit", `mid-transit time (${model.xLabel})`, String(Number((result.best_transit_time - offset).toFixed(TIME_DIGITS)))],
      [
        "duration",
        "duration",
        `${formatSignificant(result.best_duration, 4)} d (${formatSignificant(result.best_duration * HOURS_PER_DAY, 3)} h)`,
      ],
      ["depth", "depth", formatWithUncertainty(result.best_depth, result.best_depth_err)],
      ["snr", "signal to noise", formatSignificant(result.best_depth_snr, 3)],
      ["transits", "transits", `${result.n_transits} with points, ${result.n_in_transit} points in transit`],
      ["odd-even", "odd / even depth", oddEvenText(result)],
    ];
    const stale = searched.signature !== signature ? STALE_SEARCH : searched.inputs !== blsInputs ? STALE_INPUTS : null;
    const magnitudes = model.doc.quantity === "diff_mag" && !model.normalised;
    const boxStart = blsStart(result, { quantity: model.doc.quantity, normalised: model.normalised, value: input.value });
    return (
      <>
        {stale !== null && staleNotice(stale)}
        {result.warnings.map((warning, k) => (
          <div key={k} className={NOTICE_CLASS} data-bls-warning>
            {warning}
          </div>
        ))}
        <ProfilePlot
          series={[{ x: result.period, y: result.power, color: POWER_COLOR, label: "power", mode: "line" }]}
          xLabel="period (d)"
          yLabel={`power (${blsPowerLabel(result.objective)})`}
          height={PERIODOGRAM_PLOT_HEIGHT_PX}
          toolbar
          logToggle={false}
          wheelZoom="modifier"
          csvName={`${csvName}_bls`}
          legend="none"
          referenceLines={bestPeriodMarker(result.best_period, result.best_period)}
        />
        <div className={LABEL_CLASS} data-bls-range>
          {blsRangeText(result)}
        </div>
        <table className={TABLE_CLASS} data-bls-best>
          <tbody>
            {rows.map(([key, label, value]) => (
              <tr key={key} data-row={key}>
                <th className={HEADER_CELL_CLASS}>{label}</th>
                <td className={VALUE_CELL_CLASS}>{value}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {notesOf(result.notes, "data-bls-notes")}
        <div className="flex flex-wrap gap-1.5">
          <button
            type="button"
            onClick={() => lightCurveStore.patchView(group, { fold: { periodDays: boxStart.period, t0: result.best_transit_time } })}
            className={SMALL_BUTTON_CLASS}
          >
            Fold at this period
          </button>
          <button
            type="button"
            onClick={() =>
              measurementLog.append(blsEntry({ doc: model.doc, valueName: model.yLabel, result, typed: searched.typed, fold: view.fold }))
            }
            className={SMALL_BUTTON_CLASS}
          >
            Log period search
          </button>
          <button type="button" onClick={() => void saveBls(result)} className={SMALL_BUTTON_CLASS}>
            Save CSV
          </button>
          <CopyCsvButton label="Copy CSV" text={() => blsCsv(result)} className={SMALL_BUTTON_CLASS} icon={null} onError={setError} />
          {transitFitButton(searched, boxStart, boxStart.box !== null ? USE_BOX_TITLE : magnitudes ? USE_MAG_PERIOD_TITLE : USE_NO_BOX_TITLE)}
        </div>
        {handOffLine(searched)}
        {savedPath !== null && (
          <div className={LABEL_CLASS} data-bls-saved>
            {`Saved ${savedPath}`}
          </div>
        )}
      </>
    );
  };

  const periodField = (id: string, label: string, value: string, onChange: (text: string) => void, automaticDays: number | null) => (
    <div className="flex flex-col gap-0.5">
      <label htmlFor={id} className={LABEL_CLASS}>
        {label}
      </label>
      {bls && automaticDays !== null && (value.trim() === "" ? (
        <div className={AUTOMATIC_LINE_CLASS} data-automatic={label}>
          {automaticText(automaticDays)}
        </div>
      ) : (
        <div className={`${AUTOMATIC_LINE_CLASS} invisible`} aria-hidden="true" data-automatic-spacer={label}>
          {"\u00a0"}
        </div>
      ))}
      <DecimalField
        id={id}
        optional
        placeholder={AUTOMATIC}
        value={value}
        onChange={onChange}
        className={INPUT_CLASS}
      />
    </div>
  );

  return (
    <details data-periodogram className="rounded border border-zinc-800/60 px-2 py-1">
      <summary className="cursor-pointer select-none text-[10px] text-zinc-400">Period search and fold</summary>
      <div className="space-y-2 pt-1.5">
        <div className="grid grid-cols-3 gap-1.5 items-end">
          <div className="flex flex-col gap-0.5">
            <label htmlFor={methodId} className={LABEL_CLASS}>
              method
            </label>
            <select id={methodId} value={method} onChange={(e) => setMethod(e.target.value as SearchMethod)} className={SELECT_CLASS}>
              {(Object.keys(METHOD_LABELS) as SearchMethod[]).map((key) => (
                <option key={key} value={key}>
                  {METHOD_LABELS[key]}
                </option>
              ))}
            </select>
          </div>
          {bls && (
            <div className="flex flex-col gap-0.5">
              <label htmlFor={objectiveId} className={LABEL_CLASS}>
                objective
              </label>
              <select
                id={objectiveId}
                value={objective}
                onChange={(e) => setObjective(e.target.value as BlsObjective)}
                className={SELECT_CLASS}
              >
                {(Object.keys(OBJECTIVE_LABELS) as BlsObjective[]).map((key) => (
                  <option key={key} value={key}>
                    {OBJECTIVE_LABELS[key]}
                  </option>
                ))}
              </select>
            </div>
          )}
        </div>
        <div className="grid grid-cols-3 gap-1.5 items-end">
          {periodField(minPeriodId, "shortest period d", minPeriodText, setMinPeriodText, automatic?.minPeriod ?? null)}
          {periodField(maxPeriodId, "longest period d", maxPeriodText, setMaxPeriodText, automatic?.maxPeriod ?? null)}
          <button
            type="button"
            onClick={search}
            disabled={reason !== null || running}
            title={reason ?? undefined}
            className={SMALL_BUTTON_CLASS}
          >
            {running ? "Searching..." : "Search period"}
          </button>
        </div>
        {bls && (
          <div className="grid grid-cols-3 gap-1.5 items-end">
            {periodField(minDurationId, "shortest duration d", minDurationText, setMinDurationText, automatic?.minDuration ?? null)}
            {periodField(maxDurationId, "longest duration d", maxDurationText, setMaxDurationText, automatic?.maxDuration ?? null)}
          </div>
        )}
        {reason !== null && (
          <div className={NOTICE_CLASS} data-search-hint>
            {reason}
          </div>
        )}
        <ErrorAlert message={error} />
        {!bls && record !== null && searchResult(record)}
        {bls && blsRecord !== null && blsResultView(blsRecord)}
        {timeAxis && (
          <>
            <div className="grid grid-cols-3 gap-1.5 items-end">
              <div className="flex flex-col gap-0.5">
                <label htmlFor={foldPeriodId} className={LABEL_CLASS}>
                  fold period d
                </label>
                <DecimalField
                  id={foldPeriodId}
                  optional
                  value={foldDraft.period}
                  onChange={(text) => editFold({ ...foldDraft, period: text })}
                  className={INPUT_CLASS}
                />
              </div>
              <div className="flex flex-col gap-0.5">
                <label htmlFor={foldEpochId} className={LABEL_CLASS}>
                  fold epoch
                </label>
                <DecimalField
                  id={foldEpochId}
                  optional
                  value={foldDraft.epoch}
                  onChange={(text) => editFold({ ...foldDraft, epoch: text })}
                  className={INPUT_CLASS}
                />
              </div>
              {view.fold !== null && (
                <button type="button" onClick={() => lightCurveStore.patchView(group, { fold: null })} className={SMALL_BUTTON_CLASS}>
                  Unfold
                </button>
              )}
            </div>
            {foldError !== null && (
              <div className={NOTICE_CLASS} data-fold-hint>
                {foldError}
              </div>
            )}
          </>
        )}
        {model.folded !== null && view.fold !== null && (
          <ProfilePlot
            series={[
              { x: model.folded.phase, y: model.folded.y, yErr: model.folded.yErr, color: FOLDED_COLOR, label: model.doc.label, mode: "points" },
            ]}
            xLabel={`phase (period ${formatSignificant(view.fold.periodDays, 6)} d)`}
            yLabel={model.yLabel}
            invertY={model.invertY}
            height={FOLDED_PLOT_HEIGHT_PX}
            toolbar
            logToggle={false}
            wheelZoom="modifier"
            csvName={`${csvName}_folded`}
          />
        )}
      </div>
    </details>
  );
}

export default memo(PeriodogramSection);
