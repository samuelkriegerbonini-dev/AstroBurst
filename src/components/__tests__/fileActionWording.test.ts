import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createElement, isValidElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { hooks } from "../../test/hookRuntime";
import App from "../../App";
import CommandPalette, { type PaletteAction } from "../CommandPalette";
import EmptyState from "../EmptyState";

vi.mock("react", async (original) => {
  const { reactWithFakeHooks } = await import("../../test/hookRuntime");
  return reactWithFakeHooks(await original<Record<string, unknown>>());
});

vi.mock("react-dom", async (original) => ({
  ...(await original<Record<string, unknown>>()),
  createPortal: (children: unknown) => children,
}));

const APP_SOURCE = readFileSync(fileURLToPath(new URL("../../App.tsx", import.meta.url)), "utf8");
const OLD_WORDINGS = ["Browse Files", "Select Folder", "Open FITS Files...", "Add FITS", "Select FITS Folder"];

type Node = { type: unknown; props: Record<string, unknown> };

function elements(node: ReactNode): Node[] {
  if (Array.isArray(node)) return node.flatMap(elements);
  if (!isValidElement<Record<string, unknown>>(node)) return [];
  return [{ type: node.type, props: node.props }, ...elements(node.props.children as ReactNode)];
}

function paletteLabel(id: string): string | undefined {
  hooks.mount();
  vi.useFakeTimers();
  vi.stubGlobal("window", { innerWidth: 1000, innerHeight: 800, addEventListener: vi.fn(), removeEventListener: vi.fn() });
  vi.stubGlobal("document", { body: {}, activeElement: null, addEventListener: vi.fn(), removeEventListener: vi.fn(), querySelector: () => null, querySelectorAll: () => [] });
  vi.stubGlobal("HTMLElement", class {});
  vi.stubGlobal("requestAnimationFrame", vi.fn(() => 1));
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
  hooks.render(App, {});
  const palette = elements(hooks.render(App, {}) as ReactNode).find((node) => node.type === CommandPalette);
  return (palette?.props.actions as PaletteAction[] | undefined)?.find((action) => action.id === id)?.label;
}

afterEach(() => {
  hooks.mount();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("file action wording", () => {
  it("names the palette commands Open files... and Open folder...", () => {
    expect(paletteLabel("open-files")).toBe("Open files...");
    expect(paletteLabel("open-folder")).toBe("Open folder...");
  });

  it("names the empty screen buttons Open files... and Open folder...", () => {
    vi.stubGlobal("navigator", { platform: "Win32" });
    const html = renderToStaticMarkup(createElement(EmptyState, { onBrowseFiles: () => {}, onSelectFolder: () => {} }));
    expect(html).toMatch(/<button[^>]*class="ab-btn-primary"[^>]*>(<svg.*?<\/svg>)?Open files\.\.\.<kbd/);
    expect(html).toMatch(/<button[^>]*class="ab-btn-secondary"[^>]*>(<svg.*?<\/svg>)?Open folder\.\.\.<\/button>/);
    for (const old of OLD_WORDINGS) expect(html).not.toContain(old);
  });

  it("uses the same wording for the footer button and the folder dialog", () => {
    for (const old of OLD_WORDINGS) expect(APP_SOURCE).not.toContain(old);
    expect(APP_SOURCE).toContain("title: OPEN_FOLDER_DIALOG_TITLE");
    expect(APP_SOURCE).toMatch(/<Plus size=\{11\} \/> \{OPEN_FILES_LABEL\}/);
  });
});
