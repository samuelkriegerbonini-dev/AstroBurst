import { useSyncExternalStore } from "react";
import { PackageOpen } from "lucide-react";
import type { PaletteAction } from "../components/CommandPalette";
import {
  checkForUpdate,
  installUpdate,
  loadUpdaterSettings,
  onUpdateProgress,
  openReleasePage,
  setAutoCheck,
  type UpdateCheckOutcome,
  type UpdateOffer,
  type UpdateProgress,
  type UpdaterSettings,
} from "../services/updater";

export interface UpdaterApi {
  check(automatic: boolean): Promise<UpdateCheckOutcome>;
  install(version: string): Promise<void>;
  onProgress(cb: (progress: UpdateProgress) => void): Promise<() => void>;
  openUrl(url: string): Promise<void>;
  settings(): Promise<UpdaterSettings>;
  setAutoCheck(enabled: boolean): Promise<UpdaterSettings>;
  now(): number;
}

export type CheckOrigin = "automatic" | "palette" | "settings";

export type NoticeView =
  | { kind: "available"; offer: UpdateOffer }
  | { kind: "checking" }
  | { kind: "up_to_date"; currentVersion: string }
  | { kind: "check_failed"; message: string };

export type InstallPhase =
  | { phase: "idle" }
  | { phase: "confirming" }
  | { phase: "downloading"; downloaded: number; total: number | null }
  | { phase: "installing" }
  | { phase: "failed"; message: string };

export type CheckTone = "ok" | "available" | "error";

export interface CheckResult {
  at: number;
  origin: CheckOrigin;
  tone: CheckTone;
  text: string;
}

export interface UpdaterState {
  notice: NoticeView | null;
  install: InstallPhase;
  checking: boolean;
  lastResult: CheckResult | null;
  settings: UpdaterSettings | null;
  settingsError: string | null;
  linkError: string | null;
}

export interface UpdaterStore {
  get(): UpdaterState;
  subscribe(cb: () => void): () => void;
  startAutomaticCheck(): Promise<void>;
  checkNow(origin: Exclude<CheckOrigin, "automatic">): Promise<void>;
  later(): void;
  askInstall(): void;
  cancelInstall(): void;
  confirmInstall(): Promise<void>;
  openReleasePage(): Promise<void>;
  loadSettings(): Promise<void>;
  setAutoCheck(enabled: boolean): Promise<void>;
}

export const CHECK_FOR_UPDATES_LABEL = "Check for updates";
export const AUTO_CHECK_DELAY_MS = 4000;

const SERVICE_API: UpdaterApi = {
  check: checkForUpdate,
  install: installUpdate,
  onProgress: onUpdateProgress,
  openUrl: openReleasePage,
  settings: loadUpdaterSettings,
  setAutoCheck,
  now: () => Date.now(),
};

const INITIAL: UpdaterState = {
  notice: null,
  install: { phase: "idle" },
  checking: false,
  lastResult: null,
  settings: null,
  settingsError: null,
  linkError: null,
};

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

export const upToDateText = (version: string) => `AstroBurst ${version} is the newest version.`;
export const availableText = (offer: UpdateOffer) => `AstroBurst ${offer.version} is available (you have ${offer.current_version}).`;

function failedText(origin: CheckOrigin, message: string): string {
  return origin === "automatic" ? `The automatic update check failed: ${message}` : `The update check failed: ${message}`;
}

const busyInstalling = (install: InstallPhase) => install.phase === "downloading" || install.phase === "installing";

export function createUpdaterStore(api: UpdaterApi = SERVICE_API): UpdaterStore {
  let state = INITIAL;
  let automaticStarted = false;
  const listeners = new Set<() => void>();

  const set = (change: Partial<UpdaterState>) => {
    state = { ...state, ...change };
    listeners.forEach((listener) => listener());
  };

  const result = (origin: CheckOrigin, tone: CheckTone, text: string): CheckResult => ({ at: api.now(), origin, tone, text });

  const offered = (): UpdateOffer | null => (state.notice?.kind === "available" ? state.notice.offer : null);

  async function loadSettings(): Promise<void> {
    try {
      set({ settings: await api.settings(), settingsError: null });
    } catch (e: unknown) {
      set({ settingsError: errorText(e) });
    }
  }

  function settle(origin: CheckOrigin, outcome: UpdateCheckOutcome): void {
    if (outcome.status === "skipped") {
      set({ checking: false, notice: origin === "palette" ? null : state.notice });
      return;
    }
    if (outcome.status === "up_to_date") {
      const shown = origin === "palette" ? { kind: "up_to_date" as const, currentVersion: outcome.current_version } : state.notice;
      set({ checking: false, notice: shown, lastResult: result(origin, "ok", upToDateText(outcome.current_version)) });
      return;
    }
    const { status: _status, ...offer } = outcome;
    set({ checking: false, notice: { kind: "available", offer }, install: { phase: "idle" }, linkError: null, lastResult: result(origin, "available", availableText(offer)) });
  }

  function fail(origin: CheckOrigin, e: unknown): void {
    const message = errorText(e);
    const shown = origin === "palette" ? { kind: "check_failed" as const, message } : state.notice;
    set({ checking: false, notice: shown, lastResult: result(origin, "error", failedText(origin, message)) });
  }

  async function check(origin: CheckOrigin): Promise<void> {
    if (state.checking || busyInstalling(state.install)) return;
    set({ checking: true, notice: origin === "palette" && !offered() ? { kind: "checking" } : state.notice });
    try {
      settle(origin, await api.check(origin === "automatic"));
    } catch (e: unknown) {
      fail(origin, e);
    }
  }

  async function startAutomaticCheck(): Promise<void> {
    if (automaticStarted) return;
    automaticStarted = true;
    await check("automatic");
    if (state.settings) await loadSettings();
  }

  function later(): void {
    if (busyInstalling(state.install)) return;
    set({ notice: null, install: { phase: "idle" }, linkError: null });
  }

  function askInstall(): void {
    const offer = offered();
    if (!offer?.can_install || busyInstalling(state.install)) return;
    set({ install: { phase: "confirming" } });
  }

  function cancelInstall(): void {
    if (state.install.phase === "confirming") set({ install: { phase: "idle" } });
  }

  function progress(update: UpdateProgress): void {
    if (!busyInstalling(state.install)) return;
    if (update.stage === "installing") {
      set({ install: { phase: "installing" } });
      return;
    }
    set({ install: { phase: "downloading", downloaded: update.downloaded_bytes, total: update.total_bytes } });
  }

  async function confirmInstall(): Promise<void> {
    const offer = offered();
    if (!offer?.can_install || state.install.phase !== "confirming") return;
    set({ install: { phase: "downloading", downloaded: 0, total: null } });
    let unlisten: (() => void) | null = null;
    try {
      unlisten = await api.onProgress(progress);
      await api.install(offer.version);
      set({ install: { phase: "installing" } });
    } catch (e: unknown) {
      set({ install: { phase: "failed", message: errorText(e) } });
    } finally {
      unlisten?.();
    }
  }

  async function openRelease(): Promise<void> {
    const offer = offered();
    if (!offer) return;
    try {
      await api.openUrl(offer.release_url);
      set({ linkError: null });
    } catch (e: unknown) {
      set({ linkError: `The release page could not be opened: ${errorText(e)}` });
    }
  }

  async function changeAutoCheck(enabled: boolean): Promise<void> {
    const previous = state.settings;
    set({ settings: { autoCheck: enabled, lastAutoCheck: previous?.lastAutoCheck ?? null }, settingsError: null });
    try {
      set({ settings: await api.setAutoCheck(enabled) });
    } catch (e: unknown) {
      set({ settings: previous, settingsError: errorText(e) });
    }
  }

  return {
    get: () => state,
    subscribe: (cb) => {
      listeners.add(cb);
      return () => {
        listeners.delete(cb);
      };
    },
    startAutomaticCheck,
    checkNow: (origin) => check(origin),
    later,
    askInstall,
    cancelInstall,
    confirmInstall,
    openReleasePage: openRelease,
    loadSettings,
    setAutoCheck: changeAutoCheck,
  };
}

export const updaterStore = createUpdaterStore();

export function useUpdater(store: UpdaterStore = updaterStore): UpdaterState {
  return useSyncExternalStore(store.subscribe, store.get, store.get);
}

export function updatePaletteAction(store: Pick<UpdaterStore, "checkNow">): PaletteAction {
  return {
    id: "check-updates",
    label: CHECK_FOR_UPDATES_LABEL,
    keywords: ["Update", "Version", "Upgrade", "Release", "Install"],
    icon: PackageOpen,
    run: () => void store.checkNow("palette"),
  };
}
