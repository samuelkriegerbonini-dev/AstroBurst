import { beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const { typedInvokeMock, listenMock, openUrlMock } = vi.hoisted(() => ({
  typedInvokeMock: vi.fn(),
  listenMock: vi.fn(),
  openUrlMock: vi.fn(),
}));

vi.mock("../../infrastructure/tauri", () => ({ typedInvoke: typedInvokeMock, isTauri: () => true }));
vi.mock("@tauri-apps/api/event", () => ({ listen: listenMock }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: openUrlMock }));

import {
  AUTO_CHECK_FIELD,
  UPDATER_CHECK_COMMAND,
  UPDATER_INSTALL_COMMAND,
  UPDATER_PROGRESS_EVENT,
  checkForUpdate,
  installUpdate,
  loadUpdaterSettings,
  onUpdateProgress,
  openReleasePage,
  setAutoCheck,
  type UpdateProgress,
} from "../updater";

describe("updater service", () => {
  beforeEach(() => {
    typedInvokeMock.mockReset();
    listenMock.mockReset();
    openUrlMock.mockReset();
  });

  it("asks the backend for an automatic or a manual check", async () => {
    typedInvokeMock.mockResolvedValue({ status: "up_to_date", current_version: "0.9.8" });
    expect(await checkForUpdate(true)).toEqual({ status: "up_to_date", current_version: "0.9.8" });
    await checkForUpdate(false);
    expect(typedInvokeMock.mock.calls).toEqual([
      [UPDATER_CHECK_COMMAND, { automatic: true }],
      [UPDATER_CHECK_COMMAND, { automatic: false }],
    ]);
  });

  it("installs only the version the notice showed", async () => {
    typedInvokeMock.mockResolvedValue(null);
    await installUpdate("0.9.9");
    expect(typedInvokeMock).toHaveBeenCalledWith(UPDATER_INSTALL_COMMAND, { version: "0.9.9" });
  });

  it("passes the download progress events on and returns the unlisten function", async () => {
    const unlisten = vi.fn();
    listenMock.mockImplementation(async (_event: string, handler: (event: { payload: UpdateProgress }) => void) => {
      handler({ payload: { stage: "downloading", downloaded_bytes: 10, total_bytes: 100 } });
      return unlisten;
    });
    const seen: UpdateProgress[] = [];
    const off = await onUpdateProgress((progress) => seen.push(progress));
    expect(listenMock).toHaveBeenCalledWith(UPDATER_PROGRESS_EVENT, expect.any(Function));
    expect(seen).toEqual([{ stage: "downloading", downloaded_bytes: 10, total_bytes: 100 }]);
    off();
    expect(unlisten).toHaveBeenCalled();
  });

  it("opens the release page with the opener plugin", async () => {
    openUrlMock.mockResolvedValue(undefined);
    await openReleasePage("https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/tag/v0.9.9");
    expect(openUrlMock).toHaveBeenCalledWith("https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/tag/v0.9.9");
  });

  it("reads and writes the automatic check through the settings file", async () => {
    typedInvokeMock.mockResolvedValueOnce({ updater_auto_check: true, updater_last_auto_check: 1_766_052_000, warnings: [], version: 1 });
    expect(await loadUpdaterSettings()).toEqual({ autoCheck: true, lastAutoCheck: 1_766_052_000 });
    expect(typedInvokeMock).toHaveBeenLastCalledWith("get_config");
    typedInvokeMock.mockResolvedValueOnce({ updater_auto_check: false, updater_last_auto_check: null });
    expect(await setAutoCheck(false)).toEqual({ autoCheck: false, lastAutoCheck: null });
    expect(typedInvokeMock).toHaveBeenLastCalledWith("update_config", { field: AUTO_CHECK_FIELD, value: false });
    expect(AUTO_CHECK_FIELD).toBe("updater_auto_check");
  });

  it("calls commands that lib.rs registers and an event name the Rust side emits", () => {
    const lib = readFileSync(fileURLToPath(new URL("../../../src-tauri/src/lib.rs", import.meta.url)), "utf8");
    expect(lib).toContain(`cmd::workspace::updater::${UPDATER_CHECK_COMMAND},`);
    expect(lib).toContain(`cmd::workspace::updater::${UPDATER_INSTALL_COMMAND},`);
    const module = readFileSync(fileURLToPath(new URL("../../../src-tauri/src/cmd/workspace/updater.rs", import.meta.url)), "utf8");
    expect(module).toContain(`pub const UPDATER_PROGRESS_EVENT: &str = "${UPDATER_PROGRESS_EVENT}";`);
    expect(module).toContain(`const STAGE_DOWNLOADING: &str = "downloading";`);
    expect(module).toContain(`const STAGE_INSTALLING: &str = "installing";`);
  });

  it("treats a settings file without the updater fields as automatic check on, never checked", async () => {
    typedInvokeMock.mockResolvedValueOnce({ warnings: [], version: 1 });
    expect(await loadUpdaterSettings()).toEqual({ autoCheck: true, lastAutoCheck: null });
  });
});
