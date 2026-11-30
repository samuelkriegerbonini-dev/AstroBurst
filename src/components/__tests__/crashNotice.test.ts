import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactElement, ReactNode } from "react";
import type { CrashReport } from "../../services/crashReport";

const backend = vi.hoisted(() => ({ crash: vi.fn(), gpu: vi.fn() }));
const clipboard = vi.hoisted(() => vi.fn<(text: string) => Promise<void>>());

vi.mock("react", async (original) => (await import("../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../infrastructure/tauri", () => ({ isTauri: () => true }));
vi.mock("../../services/crashReport", async (original) => ({
  ...(await original<typeof import("../../services/crashReport")>()),
  previousSessionCrash: backend.crash,
  gpuAdapterLabel: backend.gpu,
}));

import { hooks } from "../../test/hookRuntime";
import { elementsOf, findElement, textOf } from "../../test/elementTree";
import CrashNotice from "../CrashNotice";

type Props = Record<string, unknown>;

const REPORT: CrashReport = {
  version: "0.9.1",
  utc_time: "2026-11-26T10:00:00Z",
  thread: "main",
  location: "src\\lib.rs:10:5",
  message: "index out of bounds",
  log_file: "C:\\logs\\astroburst.1.log",
  log_tail: ["first line", "last line of the crashed session"],
  marker_readable: true,
  os: "windows x86_64 (windows)",
};

const show = () => hooks.render(CrashNotice as (props: Props) => ReactNode, {}) as ReactNode;
const notice = (tree: ReactNode) => findElement<Props>(tree, (el) => el.props["data-testid"] === "crash-notice");
const button = (tree: ReactNode, label: string) =>
  findElement<Props>(tree, (el) => el.type === "button" && textOf(el.props.children).includes(label)) as ReactElement<Props>;

describe("notice of a previous session that ended with an internal error", () => {
  beforeEach(() => {
    hooks.mount();
    backend.crash.mockReset();
    backend.gpu.mockReset().mockResolvedValue("nvidia / ampere / RTX 3060");
    clipboard.mockReset().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText: clipboard }, userAgent: "test webview" });
  });

  afterEach(() => {
    hooks.mount();
    vi.unstubAllGlobals();
  });

  it("stays hidden when the previous session ended normally", async () => {
    backend.crash.mockResolvedValue(null);
    show();
    await vi.waitFor(() => expect(backend.crash).toHaveBeenCalled());
    await Promise.resolve();
    expect(notice(show())).toBeUndefined();
  });

  it("says the previous session ended with an internal error and where its log is", async () => {
    backend.crash.mockResolvedValue(REPORT);
    show();
    await vi.waitFor(() => expect(notice(show())).toBeDefined());
    const text = textOf(notice(show())!.props.children);
    expect(text).toContain("The previous session ended with an internal error");
    expect(text).toContain("C:\\logs\\astroburst.1.log");
  });

  it("copies the diagnostic text with the version, the system, the GPU and the end of the log", async () => {
    backend.crash.mockResolvedValue(REPORT);
    show();
    await vi.waitFor(() => expect(notice(show())).toBeDefined());
    (button(show(), "Copy diagnostics").props.onClick as () => void)();
    await vi.waitFor(() => expect(clipboard).toHaveBeenCalledTimes(1));
    const copied = clipboard.mock.calls[0][0];
    for (const piece of ["AstroBurst version: 0.9.1", "Operating system: windows x86_64 (windows)", "GPU adapter: nvidia / ampere / RTX 3060", "last line of the crashed session"]) {
      expect(copied).toContain(piece);
    }
    await vi.waitFor(() => expect(textOf(notice(show())!.props.children)).toContain("Copied"));
  });

  it("goes away when dismissed", async () => {
    backend.crash.mockResolvedValue(REPORT);
    show();
    await vi.waitFor(() => expect(notice(show())).toBeDefined());
    (button(show(), "Dismiss").props.onClick as () => void)();
    expect(elementsOf(show())).toHaveLength(0);
  });
});
