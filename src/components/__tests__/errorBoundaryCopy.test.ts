import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { findElement, textOf } from "../../test/elementTree";
import ErrorBoundary from "../ErrorBoundary";
import { APP_VERSION } from "../../utils/constants";

type Props = Record<string, unknown> & { children?: ReactNode };

const COPY_LABEL = "Copy error details";

function failedBoundary(error: Error, componentStack: string): ErrorBoundary {
  const instance = new ErrorBoundary({ children: null });
  instance.setState = ((update: Partial<typeof instance.state>) => {
    instance.state = { ...instance.state, ...update };
  }) as typeof instance.setState;
  instance.state = { ...instance.state, ...ErrorBoundary.getDerivedStateFromError(error) };
  const log = vi.spyOn(console, "error").mockImplementation(() => {});
  instance.componentDidCatch(error, { componentStack });
  log.mockRestore();
  return instance;
}

function button(instance: ErrorBoundary, label: string): Props | undefined {
  return findElement<Props>(instance.render(), (el) => el.type === "button" && textOf(el).includes(label))?.props;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("ErrorBoundary", () => {
  it("offers Copy error details next to Restart App", () => {
    const instance = failedBoundary(new Error("boom"), "\n    at Viewer");
    expect(button(instance, "Restart App")).toBeDefined();
    expect(button(instance, COPY_LABEL)).toBeDefined();
  });

  it("copies the version, the user agent, the message, the stack and the component stack, and says it did", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    vi.stubGlobal("navigator", { clipboard: { writeText }, userAgent: "WebView2 test agent" });
    const error = new TypeError("Cannot read properties of null (reading 'zero_point')");
    error.stack = "TypeError: Cannot read properties of null (reading 'zero_point')\n    at PhotometryPanel (PhotometryPanel.tsx:12:3)";
    const instance = failedBoundary(error, "\n    at PhotometryPanel\n    at DockShell");

    (button(instance, COPY_LABEL)?.onClick as () => void)();

    await vi.waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
    const text = String((writeText.mock.calls[0] as unknown[])[0]);
    expect(text).toContain(`AstroBurst ${APP_VERSION}`);
    expect(text).toContain("WebView2 test agent");
    expect(text).toContain("TypeError: Cannot read properties of null (reading 'zero_point')");
    expect(text).toContain("at PhotometryPanel (PhotometryPanel.tsx:12:3)");
    expect(text).toContain("at DockShell");
    await vi.waitFor(() => expect(textOf(instance.render())).toContain("Copied"));
  });

  it("says when the copy failed", async () => {
    vi.stubGlobal("navigator", { clipboard: { writeText: () => Promise.reject(new Error("denied")) }, userAgent: "agent" });
    const instance = failedBoundary(new Error("boom"), "");
    (button(instance, COPY_LABEL)?.onClick as () => void)();
    await vi.waitFor(() => expect(textOf(instance.render())).toContain("Copy failed"));
  });
});
