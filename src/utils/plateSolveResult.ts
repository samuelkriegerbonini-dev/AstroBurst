import {
  LOCAL_MISSING_HINT_CODE,
  LOCAL_NO_CATALOGUE_CODE,
  LOCAL_NO_SOLUTION_CODE,
  NOVA_PENDING_CODE,
  type PlateSolveResult,
  type PlateSolver,
} from "../services/astrometry";
import { formatSignificant } from "./formatSignificant";

export const ORIENTATION_TITLE =
  "How many degrees east of north the image's up direction (FITS +y) points, in astrometry.net's convention; (mirrored) marks a flipped parity. The WCS readout's rot is the header rotation, atan2(-CD1_2, CD2_2), plus the turn of north when LONPOLE or LATPOLE are not the default, and has the opposite sign";

export const SIP_RESIDUAL_TITLE =
  "SIPMXERR: the largest gap between the written SIP cards and the solver's distortion fit over the image. It is not the error on the sky; RMS is the fit's error at the matched stars";

const NO_VALUE = "--";
const LOCAL_SOLVER = "local";
const NOVA_SOLVER = "astrometry.net";
const DEFAULT_NOVA_HOST = "nova.astrometry.net";
const NOVA_MAX_UPLOAD_PX = 2048;
const TIER0_MIN_EXPECTED_STARS = 50;
const MIN_MATCHES = 8;
const MAX_RMS_PX = 1;
const MAX_FALSE_ALARM_LOG10 = -9;
const MS_PER_S = 1000;

const SOLVER_NAMES: Readonly<Record<string, string>> = {
  [LOCAL_SOLVER]: "Offline solver on this computer",
  [NOVA_SOLVER]: NOVA_SOLVER,
};

const TYCHO2_NAME = "Tycho-2";
const BUNDLED_SUFFIX = " (bundled)";

const CATALOGUE_NAMES: readonly (readonly [RegExp, string])[] = [
  [/tycho/i, TYCHO2_NAME],
  [/2mass/i, "2MASS"],
  [/siril/i, "Gaia DR3 (Siril extract)"],
  [/gaia|vizier/i, "Gaia DR3 online (VizieR)"],
];

const TIER_LABEL = /^tier(\d+)(?:-(.+))?$/;

function finite(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function catalogueName(text: string): string | null {
  if (!text) return null;
  return CATALOGUE_NAMES.find(([pattern]) => pattern.test(text))?.[1] ?? text;
}

export function formatDuration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / MS_PER_S));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}

export function solveTierLabel(catalog: string | null | undefined, tier?: number | null): string | null {
  const label = catalog?.trim() ?? "";
  const fromLabel = TIER_LABEL.exec(label);
  const tierNumber = fromLabel ? Number(fromLabel[1]) : finite(tier);
  const name = catalogueName(fromLabel ? (fromLabel[2] ?? "") : label);
  if (tierNumber === null) return name;
  if (name === null) return `Tier ${tierNumber}`;
  return `Tier ${tierNumber}: ${name}${tierNumber === 0 && name === TYCHO2_NAME ? BUNDLED_SUFFIX : ""}`;
}

export function orientationText(orientation: number | null | undefined, parity?: string | null): string {
  const value = finite(orientation);
  if (value === null) return NO_VALUE;
  return `${value.toFixed(2)}° E of N${parity === "flipped" ? " (mirrored)" : ""}`;
}

export interface SolveField {
  key: string;
  label: string;
  value: string;
  title?: string;
}

function matchedText(matched: number | null, predicted: number | null): string | null {
  if (matched === null) return null;
  return predicted === null ? `${matched} stars` : `${matched} of ${predicted} predicted`;
}

function distortionField(result: PlateSolveResult): SolveField | null {
  if (result.sip_order === undefined && result.solver !== LOCAL_SOLVER) return null;
  const field = { key: "sip", label: "Distortion" };
  const order = finite(result.sip_order);
  if (order === null || order < 2) return { ...field, value: "TAN only (no SIP)" };
  const maxErr = finite(result.sip_max_err_px);
  if (maxErr === null) return { ...field, value: `SIP order ${order}` };
  return { ...field, value: `SIP order ${order} (SIPMXERR ${formatSignificant(maxErr, 2)} px)`, title: SIP_RESIDUAL_TITLE };
}

export const CATALOG_HOST_TITLE =
  "The VizieR server that answered the Gaia DR3 star list of this field; the mirror answers when the main server cannot be reached";

export function catalogHostField(key: string, host: string | null | undefined): SolveField | null {
  const name = host?.trim() ?? "";
  return name ? { key, label: "Catalogue server", value: name, title: CATALOG_HOST_TITLE } : null;
}

export function resultBlockFields(result: PlateSolveResult): SolveField[] {
  const rms = finite(result.rms_px);
  const elapsed = finite(result.elapsed_ms);
  const entries: (SolveField | null)[] = [
    result.solver ? { key: "solver", label: "Solved by", value: SOLVER_NAMES[result.solver] ?? result.solver } : null,
    ((tier) => (tier ? { key: "catalog", label: "Catalogue", value: tier } : null))(solveTierLabel(result.catalog, result.tier)),
    catalogHostField("catalog-host", result.catalog_host),
    ((text) => (text ? { key: "matched", label: "Matched", value: text } : null))(
      matchedText(finite(result.matched), finite(result.predicted)),
    ),
    rms === null ? null : { key: "rms", label: "RMS", value: `${rms.toFixed(3)} px` },
    distortionField(result),
    { key: "orientation", label: "Orientation", value: orientationText(result.orientation, result.parity), title: ORIENTATION_TITLE },
    result.hint_source ? { key: "hint", label: "Hint", value: result.hint_source } : null,
    elapsed === null ? null : { key: "elapsed", label: "Time", value: `${(elapsed / MS_PER_S).toFixed(2)} s` },
  ];
  return entries.filter((entry): entry is SolveField => entry !== null);
}

export interface FailureCandidate {
  matched: number | null;
  predicted: number | null;
  rmsPx: number | null;
  falseAlarmLog10: number | null;
  covered: boolean | null;
}

export type LocalFailureKind = "no_solution" | "missing_hint" | "no_catalogue" | "deadline";

export interface LocalFailure {
  kind: LocalFailureKind;
  message: string;
  best: FailureCandidate | null;
  expectedTier0Stars: number | null;
  centresTried: number | null;
  detections: number | null;
  canFallback: boolean;
  apiKeyStored: boolean | null;
  minMatches: number | null;
  maxRmsPx: number | null;
  maxFalseAlarmLog10: number | null;
  tier0MinExpectedStars: number | null;
}

const FAILURE_KINDS: Readonly<Record<string, LocalFailureKind>> = {
  [LOCAL_NO_SOLUTION_CODE]: "no_solution",
  [LOCAL_MISSING_HINT_CODE]: "missing_hint",
  [LOCAL_NO_CATALOGUE_CODE]: "no_catalogue",
};

const FAILURE_HEADINGS: Readonly<Record<LocalFailureKind, string>> = {
  no_solution: "No offline solution",
  missing_hint: "Not enough hints to solve offline",
  no_catalogue: "No offline catalogue",
  deadline: "The offline solve ran out of time",
};

const SOLVER_LABEL_IN_TEXT = /\btier\d+(?:-[a-z0-9]+)+/gi;
const REQUEST_URL_IN_TEXT = /\burl \((https?:\/\/[^\s)]+)\)/gi;
const BARE_URL_IN_TEXT = /https?:\/\/[^\s);]+/gi;
const SENTENCE_END = /[.!?]$/;

function record(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

function firstNumber(source: Record<string, unknown>, ...keys: string[]): number | null {
  for (const key of keys) {
    const value = finite(source[key]);
    if (value !== null) return value;
  }
  return null;
}

function firstBoolean(source: Record<string, unknown>, ...keys: string[]): boolean | null {
  const key = keys.find((name) => typeof source[name] === "boolean");
  return key === undefined ? null : (source[key] as boolean);
}

export function localFailure(error: unknown): LocalFailure | null {
  const raised = record(error);
  const kind = raised && typeof raised.code === "string" ? FAILURE_KINDS[raised.code] : undefined;
  if (!raised || kind === undefined) return null;
  const context = record(raised.context) ?? {};
  const best = record(context.best);
  return {
    kind,
    message: typeof raised.message === "string" ? raised.message : String(raised.message ?? ""),
    best: best
      ? {
          matched: firstNumber(best, "matched"),
          predicted: firstNumber(best, "predicted"),
          rmsPx: firstNumber(best, "rms_px", "rmsPx"),
          falseAlarmLog10: firstNumber(best, "falseAlarmLog10", "false_alarm_log10"),
          covered: firstBoolean(best, "covered"),
        }
      : null,
    expectedTier0Stars: firstNumber(context, "expectedTier0Stars", "expected_tier0_stars"),
    centresTried: firstNumber(context, "centresTried", "centres_tried"),
    detections: firstNumber(context, "detections"),
    canFallback: firstBoolean(context, "canFallback", "can_fallback") ?? true,
    apiKeyStored: firstBoolean(context, "apiKeyStored", "api_key_stored"),
    minMatches: firstNumber(context, "minMatches", "min_matches"),
    maxRmsPx: firstNumber(context, "maxRmsPx", "max_rms_px"),
    maxFalseAlarmLog10: firstNumber(context, "maxFalseAlarmLog10", "max_false_alarm_log10"),
    tier0MinExpectedStars: firstNumber(context, "tier0MinExpectedStars", "tier0_min_expected_stars"),
  };
}

export function deadlineFailure(message: string): LocalFailure {
  return {
    kind: "deadline",
    message,
    best: null,
    expectedTier0Stars: null,
    centresTried: null,
    detections: null,
    canFallback: true,
    apiKeyStored: null,
    minMatches: null,
    maxRmsPx: null,
    maxFalseAlarmLog10: null,
    tier0MinExpectedStars: null,
  };
}

export function failureHeading(failure: LocalFailure): string {
  return FAILURE_HEADINGS[failure.kind];
}

function urlHost(url: string): string {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}

function readableLabels(text: string): string {
  return text
    .replace(REQUEST_URL_IN_TEXT, (_, url: string) => urlHost(url))
    .replace(BARE_URL_IN_TEXT, (url) => urlHost(url))
    .replace(SOLVER_LABEL_IN_TEXT, (label) => solveTierLabel(label.toLowerCase()) ?? label);
}

function reasonLine(failure: LocalFailure): string | null {
  const heading = `${FAILURE_HEADINGS[failure.kind]}.`;
  const body = failure.message.trim().startsWith(heading) ? failure.message.trim().slice(heading.length) : failure.message;
  const text = readableLabels(body.trim());
  if (!text) return null;
  return SENTENCE_END.test(text) ? text : `${text}.`;
}

function andList(items: readonly string[]): string {
  if (items.length < 2) return items.join("");
  return `${items.slice(0, -1).join(", ")} and ${items[items.length - 1]}`;
}

function bestLine(failure: LocalFailure): string | null {
  const best = failure.best;
  if (!best || best.matched === null) return null;
  const predicted = best.predicted === null ? "" : ` of ${best.predicted} predicted`;
  const rms = best.rmsPx === null ? "" : `, RMS ${best.rmsPx.toFixed(2)} px`;
  const minMatches = failure.minMatches ?? MIN_MATCHES;
  const maxRmsPx = failure.maxRmsPx ?? MAX_RMS_PX;
  const maxFalseAlarmLog10 = failure.maxFalseAlarmLog10 ?? MAX_FALSE_ALARM_LOG10;
  const tooFew = best.matched < minMatches;
  const chance = best.falseAlarmLog10 !== null && best.falseAlarmLog10 >= maxFalseAlarmLog10 ? best.falseAlarmLog10 : null;
  const uneven = !tooFew && chance === null && best.covered === false;
  const odds = chance === null ? "" : `, false-alarm probability 10^${chance.toFixed(1)}`;
  const spread = uneven ? ", too few matches in part of the image" : "";
  const missed = [
    tooFew ? `${minMatches} matches` : null,
    best.rmsPx !== null && best.rmsPx > maxRmsPx ? `an RMS of ${maxRmsPx} px or less` : null,
    chance === null ? null : `a false-alarm probability below 10^${formatSignificant(maxFalseAlarmLog10, 3)}`,
    uneven ? "matches across the whole image" : null,
  ].filter((item): item is string => item !== null);
  const needs = missed.length === 0 ? "" : `; a solution needs ${andList(missed)}`;
  return `Best candidate: ${best.matched}${predicted} stars matched${rms}${odds}${spread}${needs}.`;
}

function searchLine(centres: number | null, detections: number | null): string | null {
  if (centres === null) return null;
  const stars = detections === null ? "" : ` with ${detections} detected stars`;
  return `Searched ${centres} centre${centres === 1 ? "" : "s"}${stars}.`;
}

function tierLine(failure: LocalFailure): string | null {
  const expected = failure.expectedTier0Stars;
  const needed = failure.tier0MinExpectedStars ?? TIER0_MIN_EXPECTED_STARS;
  if (failure.kind !== "no_solution" || expected === null || expected >= needed) return null;
  return `About ${Math.round(expected)} Tycho-2 stars are expected in this field, fewer than tier 0 needs; add a deeper catalogue in Settings > Catalogs, such as a Siril Gaia DR3 extract.`;
}

export function failureLines(failure: LocalFailure): string[] {
  return [searchLine(failure.centresTried, failure.detections), bestLine(failure), reasonLine(failure), tierLine(failure)].filter(
    (line): line is string => line !== null && line !== "",
  );
}

export interface FallbackOffer {
  offered: boolean;
  note: string;
}

export const NO_API_KEY_NOTICE =
  "No astrometry.net API key is saved, so nothing was uploaded. Save it in Settings, then click Try astrometry.net again.";

const NOT_OFFERED: FallbackOffer = { offered: false, note: "" };

export const NOVA_OFF_NOTE = "Offer astrometry.net after a failure is off in Solve options, so this image is not uploaded.";
const NOVA_OFF: FallbackOffer = { offered: false, note: NOVA_OFF_NOTE };

function hostOf(apiUrl: string | null | undefined): string {
  if (!apiUrl) return DEFAULT_NOVA_HOST;
  try {
    return new URL(apiUrl).host || DEFAULT_NOVA_HOST;
  } catch {
    return DEFAULT_NOVA_HOST;
  }
}

export function fallbackOffer(
  failure: LocalFailure | null,
  lastSolver: PlateSolver | null,
  hasApiKey: boolean,
  apiUrl?: string | null,
  allowed = true,
): FallbackOffer {
  if (!failure || !failure.canFallback || lastSolver === null || lastSolver === NOVA_SOLVER) return NOT_OFFERED;
  if (!allowed) return NOVA_OFF;
  const upload = `Uploads only the pixels of this image plane to ${hostOf(apiUrl)}, with no header and no other extension of the file (an image larger than ${NOVA_MAX_UPLOAD_PX} px on a side is reduced first),`;
  return hasApiKey
    ? { offered: true, note: `${upload} together with your API key and the solve hints; the solve runs there.` }
    : {
        offered: true,
        note: `${upload} and needs an astrometry.net API key: save it in Settings, then click Try astrometry.net.`,
      };
}

export function solvingText(solver: PlateSolver, limit: string): string {
  if (solver === NOVA_SOLVER) return `Queued on astrometry.net; the request gives up after ${limit}.`;
  if (solver === LOCAL_SOLVER) {
    return `Solving on this computer with the offline catalogues; nothing is uploaded. Gives up after ${limit}.`;
  }
  return `Solving on this computer; the image is not uploaded. When the offline catalogues are not deep enough, the Gaia DR3 star list of the field is fetched from VizieR. Gives up after ${limit}.`;
}

const DEFAULT_NOVA_URL = `https://${DEFAULT_NOVA_HOST}`;

export const NOVA_CHECK_AGAIN_NOTE = "Check again follows this job on astrometry.net without uploading the image again.";
const NOVA_STAGE = /^astrometry\.net:(?:(uploading)|queued:(\d+)|solving:(\d+):(\d+))$/;

export interface NovaPending {
  message: string;
  submissionId: number;
  jobId: number | null;
  statusUrl: string | null;
}

export function novaPending(error: unknown): NovaPending | null {
  const raised = record(error);
  if (!raised || raised.code !== NOVA_PENDING_CODE) return null;
  const context = record(raised.context) ?? {};
  const submissionId = finite(context.submissionId);
  if (submissionId === null) return null;
  return {
    message: typeof raised.message === "string" ? raised.message : String(raised.message ?? ""),
    submissionId,
    jobId: finite(context.jobId),
    statusUrl: typeof context.statusUrl === "string" ? context.statusUrl : null,
  };
}

export interface NovaProgress {
  kind: "uploading" | "queued" | "solving";
  submissionId: number | null;
  jobId: number | null;
}

export function novaProgress(stage: string | null | undefined): NovaProgress | null {
  const match = NOVA_STAGE.exec(stage ?? "");
  if (!match) return null;
  if (match[1] !== undefined) return { kind: "uploading", submissionId: null, jobId: null };
  if (match[2] !== undefined) return { kind: "queued", submissionId: Number(match[2]), jobId: null };
  return { kind: "solving", submissionId: Number(match[3]), jobId: Number(match[4]) };
}

export function novaProgressText(progress: NovaProgress): string {
  switch (progress.kind) {
    case "uploading":
      return "Uploading the image to astrometry.net";
    case "queued":
      return `Queued on astrometry.net as submission ${progress.submissionId}; waiting for a job`;
    case "solving":
      return `astrometry.net is solving job ${progress.jobId} (submission ${progress.submissionId})`;
  }
}

export function novaStatusUrl(apiUrl: string | null | undefined, submissionId: number): string {
  const base = (apiUrl?.trim() || DEFAULT_NOVA_URL).replace(/\/+$/, "");
  return `${base}/status/${submissionId}`;
}

export function deadlineText(solver: PlateSolver, limit: string): string {
  return solver === NOVA_SOLVER
    ? `Plate solve gave up after ${limit} (Settings > Timeout). astrometry.net may still finish the job; try again later.`
    : `The offline solve gave up after ${limit} (Settings > Timeout).`;
}
