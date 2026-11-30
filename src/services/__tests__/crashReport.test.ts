import { beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const { typedInvokeMock } = vi.hoisted(() => ({ typedInvokeMock: vi.fn() }));

vi.mock("../../infrastructure/tauri", () => ({ typedInvoke: typedInvokeMock, isTauri: () => true }));

import { PREVIOUS_SESSION_CRASH_COMMAND, crashDiagnosticText, gpuAdapterLabel, previousSessionCrash, type CrashReport } from "../crashReport";

const REPORT: CrashReport = {
  version: "0.9.1",
  utc_time: "2026-11-26T10:00:00Z",
  thread: "main",
  location: "src\\core\\stacking\\integration\\drizzle.rs:120:9",
  message: "index out of bounds",
  log_file: "C:\\Users\\a\\AppData\\Roaming\\com.astroburst\\logs\\astroburst.1.log",
  log_tail: ["[2026-11-26T09:59:59Z INFO] stacking 12 frames", "[2026-11-26T10:00:00Z ERROR] internal error: thread 'main' panicked"],
  marker_readable: true,
  os: "windows x86_64 (windows)",
};

describe("crash report of the previous session", () => {
  beforeEach(() => {
    typedInvokeMock.mockReset();
    vi.unstubAllGlobals();
  });

  it("asks the backend once, even when the shell mounts twice", async () => {
    typedInvokeMock.mockResolvedValue(REPORT);
    const [first, second] = await Promise.all([previousSessionCrash(), previousSessionCrash()]);
    expect(first).toEqual(REPORT);
    expect(second).toEqual(REPORT);
    expect(typedInvokeMock).toHaveBeenCalledTimes(1);
    expect(typedInvokeMock).toHaveBeenCalledWith(PREVIOUS_SESSION_CRASH_COMMAND, {});
  });

  it("registers the command it calls in lib.rs", () => {
    const lib = readFileSync(fileURLToPath(new URL("../../../src-tauri/src/lib.rs", import.meta.url)), "utf8");
    expect(lib).toContain(`cmd::workspace::app_log_crash::${PREVIOUS_SESSION_CRASH_COMMAND},`);
  });

  it("writes a diagnostic text with the version, the system, the GPU adapter and the end of the log", () => {
    const text = crashDiagnosticText(REPORT, "nvidia / ampere / RTX 3060", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Edg/131.0");
    const lines = text.split("\n");
    expect(lines).toContain("AstroBurst version: 0.9.1");
    expect(lines).toContain("Operating system: windows x86_64 (windows)");
    expect(lines).toContain("WebView: Mozilla/5.0 (Windows NT 10.0; Win64; x64) Edg/131.0");
    expect(lines).toContain("GPU adapter: nvidia / ampere / RTX 3060");
    expect(lines).toContain("Panic: index out of bounds");
    expect(lines).toContain(`Log file: ${REPORT.log_file}`);
    expect(lines.slice(-2)).toEqual(REPORT.log_tail);
    expect(text).not.toContain("\u2014");
  });

  it("says so when the crash record could not be read", () => {
    const unreadable: CrashReport = { ...REPORT, utc_time: null, thread: null, location: null, message: null, log_file: null, log_tail: [], marker_readable: false };
    const lines = crashDiagnosticText(unreadable, "no compatible adapter", "test").split("\n");
    expect(lines).toContain("Panic: -- (the crash record could not be read)");
    expect(lines).toContain("Log file: --");
  });

  it("names the GPU adapter from WebGPU, or why there is none", async () => {
    const info = { vendor: "nvidia", architecture: "ampere", device: "", description: "RTX 3060" };
    vi.stubGlobal("navigator", { gpu: { requestAdapter: vi.fn().mockResolvedValue({ info }) } });
    expect(await gpuAdapterLabel()).toBe("nvidia / ampere / RTX 3060");
    vi.stubGlobal("navigator", { gpu: { requestAdapter: vi.fn().mockResolvedValue(null) } });
    expect(await gpuAdapterLabel()).toBe("no compatible adapter");
    vi.stubGlobal("navigator", {});
    expect(await gpuAdapterLabel()).toBe("WebGPU not available");
  });
});
