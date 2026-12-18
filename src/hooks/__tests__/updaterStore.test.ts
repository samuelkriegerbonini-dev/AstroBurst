import { describe, expect, it, vi, type Mock } from "vitest";
import type { UpdateCheckOutcome, UpdateOffer, UpdateProgress, UpdaterSettings } from "../../services/updater";
import { CHECK_FOR_UPDATES_LABEL, createUpdaterStore, updatePaletteAction, type UpdaterApi } from "../useUpdater";

const OFFER: UpdateOffer = {
  current_version: "0.9.8",
  version: "0.9.9",
  notes: "### Fixed\n- A crash",
  date: "2026-12-20T10:00:00Z",
  can_install: true,
  cannot_install_reason: null,
  release_url: "https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/tag/v0.9.9",
};

const AVAILABLE: UpdateCheckOutcome = { status: "available", ...OFFER };
const UP_TO_DATE: UpdateCheckOutcome = { status: "up_to_date", current_version: "0.9.8" };
const NOW = 1_766_052_000_000;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((ok, fail) => {
    resolve = ok;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function fakeApi(over: { check?: Mock<UpdaterApi["check"]> } = {}) {
  let progress: ((update: UpdateProgress) => void) | null = null;
  const unlisten = vi.fn(() => {
    progress = null;
  });
  const api = {
    check: vi.fn<UpdaterApi["check"]>().mockResolvedValue(UP_TO_DATE),
    install: vi.fn<UpdaterApi["install"]>().mockResolvedValue(undefined),
    onProgress: vi.fn<UpdaterApi["onProgress"]>(async (cb) => {
      progress = cb;
      return unlisten;
    }),
    openUrl: vi.fn<UpdaterApi["openUrl"]>().mockResolvedValue(undefined),
    settings: vi.fn<UpdaterApi["settings"]>().mockResolvedValue({ autoCheck: true, lastAutoCheck: null }),
    setAutoCheck: vi.fn<UpdaterApi["setAutoCheck"]>(async (enabled: boolean): Promise<UpdaterSettings> => ({ autoCheck: enabled, lastAutoCheck: null })),
    now: () => NOW,
    ...over,
  };
  return { api, unlisten, emit: (update: UpdateProgress) => progress?.(update) };
}

describe("updater store", () => {
  it("runs the automatic check once per session and shows the notice when a version is available", async () => {
    const { api } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockResolvedValue(AVAILABLE) });
    const store = createUpdaterStore(api);
    await Promise.all([store.startAutomaticCheck(), store.startAutomaticCheck()]);
    expect(api.check).toHaveBeenCalledTimes(1);
    expect(api.check).toHaveBeenCalledWith(true);
    expect(store.get().notice).toEqual({ kind: "available", offer: OFFER });
    expect(store.get().lastResult).toEqual({ at: NOW, origin: "automatic", tone: "available", text: "AstroBurst 0.9.9 is available (you have 0.9.8)." });
  });

  it("keeps a failed automatic check out of sight and only notes it for the Settings section", async () => {
    const { api } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockRejectedValue(new Error("github.com could not be reached")) });
    const store = createUpdaterStore(api);
    await store.startAutomaticCheck();
    expect(store.get().notice).toBeNull();
    expect(store.get().lastResult).toEqual({ at: NOW, origin: "automatic", tone: "error", text: "The automatic update check failed: github.com could not be reached" });
  });

  it("shows nothing when the automatic check is off or was done less than a day ago, and nothing when up to date", async () => {
    const skipped = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockResolvedValue({ status: "skipped", reason: "the automatic check is off" }) });
    const store = createUpdaterStore(skipped.api);
    await store.startAutomaticCheck();
    expect(store.get().notice).toBeNull();
    expect(store.get().lastResult).toBeNull();
    const current = createUpdaterStore(fakeApi().api);
    await current.startAutomaticCheck();
    expect(current.get().notice).toBeNull();
    expect(current.get().lastResult?.text).toBe("AstroBurst 0.9.8 is the newest version.");
  });

  it("reloads the time of the last automatic check after the automatic check when Settings showed it", async () => {
    const { api } = fakeApi();
    api.settings.mockResolvedValueOnce({ autoCheck: true, lastAutoCheck: null }).mockResolvedValueOnce({ autoCheck: true, lastAutoCheck: 1_766_052_000 });
    const store = createUpdaterStore(api);
    await store.loadSettings();
    await store.startAutomaticCheck();
    expect(store.get().settings).toEqual({ autoCheck: true, lastAutoCheck: 1_766_052_000 });
  });

  it("answers a check from the palette in the notice, up to date or failed", async () => {
    const pending = deferred<UpdateCheckOutcome>();
    const { api } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockReturnValueOnce(pending.promise).mockRejectedValueOnce("offline") });
    const store = createUpdaterStore(api);
    const running = store.checkNow("palette");
    expect(store.get().notice).toEqual({ kind: "checking" });
    expect(store.get().checking).toBe(true);
    pending.resolve(UP_TO_DATE);
    await running;
    expect(api.check).toHaveBeenCalledWith(false);
    expect(store.get().notice).toEqual({ kind: "up_to_date", currentVersion: "0.9.8" });
    expect(store.get().checking).toBe(false);
    await store.checkNow("palette");
    expect(store.get().notice).toEqual({ kind: "check_failed", message: "offline" });
    expect(store.get().lastResult).toEqual({ at: NOW, origin: "palette", tone: "error", text: "The update check failed: offline" });
  });

  it("answers a check from Settings in Settings, and opens the notice only for an available version", async () => {
    const { api } = fakeApi({
      check: vi.fn<UpdaterApi["check"]>().mockResolvedValueOnce(UP_TO_DATE).mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce(AVAILABLE),
    });
    const store = createUpdaterStore(api);
    await store.checkNow("settings");
    expect(store.get().notice).toBeNull();
    expect(store.get().lastResult?.tone).toBe("ok");
    await store.checkNow("settings");
    expect(store.get().notice).toBeNull();
    expect(store.get().lastResult?.text).toBe("The update check failed: offline");
    await store.checkNow("settings");
    expect(store.get().notice).toEqual({ kind: "available", offer: OFFER });
  });

  it("ignores a second check while one runs", async () => {
    const pending = deferred<UpdateCheckOutcome>();
    const { api } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockReturnValue(pending.promise) });
    const store = createUpdaterStore(api);
    const first = store.checkNow("settings");
    await store.checkNow("palette");
    pending.resolve(UP_TO_DATE);
    await first;
    expect(api.check).toHaveBeenCalledTimes(1);
  });

  it("asks before installing, then downloads with progress and installs the version the notice showed", async () => {
    const { api, unlisten, emit } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockResolvedValue(AVAILABLE) });
    const done = deferred<void>();
    api.install.mockReturnValue(done.promise);
    const store = createUpdaterStore(api);
    await store.checkNow("palette");
    store.askInstall();
    expect(store.get().install).toEqual({ phase: "confirming" });
    expect(api.install).not.toHaveBeenCalled();
    const installing = store.confirmInstall();
    await vi.waitFor(() => expect(api.install).toHaveBeenCalledWith("0.9.9"));
    expect(api.onProgress.mock.invocationCallOrder[0]).toBeLessThan(api.install.mock.invocationCallOrder[0]);
    expect(store.get().install).toEqual({ phase: "downloading", downloaded: 0, total: null });
    emit({ stage: "downloading", downloaded_bytes: 25, total_bytes: 100 });
    expect(store.get().install).toEqual({ phase: "downloading", downloaded: 25, total: 100 });
    store.later();
    expect(store.get().notice?.kind).toBe("available");
    emit({ stage: "installing", downloaded_bytes: 100, total_bytes: 100 });
    expect(store.get().install).toEqual({ phase: "installing" });
    done.resolve();
    await installing;
    expect(store.get().install).toEqual({ phase: "installing" });
    expect(unlisten).toHaveBeenCalledTimes(1);
  });

  it("shows a failed download or a signature that does not verify, keeps the offer and lets the user try again", async () => {
    const { api, unlisten } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockResolvedValue(AVAILABLE) });
    api.install.mockRejectedValueOnce(new Error("the signature of the download does not match the public key"));
    const store = createUpdaterStore(api);
    await store.checkNow("palette");
    store.askInstall();
    await store.confirmInstall();
    expect(store.get().install).toEqual({ phase: "failed", message: "the signature of the download does not match the public key" });
    expect(store.get().notice).toEqual({ kind: "available", offer: OFFER });
    expect(unlisten).toHaveBeenCalledTimes(1);
    store.askInstall();
    expect(store.get().install).toEqual({ phase: "confirming" });
    store.cancelInstall();
    expect(store.get().install).toEqual({ phase: "idle" });
  });

  it("never offers to install where this installation cannot update itself", async () => {
    const offer = { ...OFFER, can_install: false, cannot_install_reason: "this copy was installed from the .deb package" };
    const { api } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockResolvedValue({ status: "available", ...offer }) });
    const store = createUpdaterStore(api);
    await store.checkNow("palette");
    store.askInstall();
    expect(store.get().install).toEqual({ phase: "idle" });
    await store.confirmInstall();
    expect(api.install).not.toHaveBeenCalled();
  });

  it("opens the release page of the offered version and shows when it cannot", async () => {
    const { api } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockResolvedValue(AVAILABLE) });
    api.openUrl.mockRejectedValueOnce(new Error("no browser"));
    const store = createUpdaterStore(api);
    await store.checkNow("palette");
    await store.openReleasePage();
    expect(api.openUrl).toHaveBeenCalledWith(OFFER.release_url);
    expect(store.get().linkError).toBe("The release page could not be opened: no browser");
    await store.openReleasePage();
    expect(store.get().linkError).toBeNull();
  });

  it("hides the notice on Later", async () => {
    const { api } = fakeApi({ check: vi.fn<UpdaterApi["check"]>().mockResolvedValue(AVAILABLE) });
    const store = createUpdaterStore(api);
    await store.checkNow("palette");
    store.askInstall();
    store.later();
    expect(store.get().notice).toBeNull();
    expect(store.get().install).toEqual({ phase: "idle" });
  });

  it("switches the automatic check and goes back with the reason when the settings file refuses", async () => {
    const { api } = fakeApi();
    const store = createUpdaterStore(api);
    await store.loadSettings();
    expect(store.get().settings).toEqual({ autoCheck: true, lastAutoCheck: null });
    await store.setAutoCheck(false);
    expect(api.setAutoCheck).toHaveBeenCalledWith(false);
    expect(store.get().settings?.autoCheck).toBe(false);
    api.setAutoCheck.mockRejectedValueOnce(new Error("Failed to write config"));
    const turning = store.setAutoCheck(true);
    expect(store.get().settings?.autoCheck).toBe(true);
    await turning;
    expect(store.get().settings?.autoCheck).toBe(false);
    expect(store.get().settingsError).toBe("Failed to write config");
  });

  it("notifies subscribers on every change", async () => {
    const { api } = fakeApi();
    const store = createUpdaterStore(api);
    const listener = vi.fn();
    const off = store.subscribe(listener);
    await store.checkNow("settings");
    expect(listener).toHaveBeenCalled();
    off();
    listener.mockClear();
    await store.checkNow("settings");
    expect(listener).not.toHaveBeenCalled();
  });

  it("gives the palette a Check for updates action that checks and answers in the notice", () => {
    const checkNow = vi.fn(async () => {});
    const action = updatePaletteAction({ checkNow });
    expect(action.label).toBe(CHECK_FOR_UPDATES_LABEL);
    expect(CHECK_FOR_UPDATES_LABEL).toBe("Check for updates");
    expect(action.keywords).toEqual(expect.arrayContaining(["Update", "Version"]));
    action.run();
    expect(checkNow).toHaveBeenCalledWith("palette");
  });
});
