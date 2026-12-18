import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type { ReactNode } from "react";
import type { HeaderData, ProcessedFile } from "../../../shared/types";

vi.mock("react", async (original) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await original()));

import HeaderExplorerPanel from "../HeaderExplorerPanel";
import { hooks } from "../../../test/hookRuntime";
import { elementsOf, textOf } from "../../../test/elementTree";

type Props = Record<string, unknown> & { children?: ReactNode };
type PanelProps = Parameters<typeof HeaderExplorerPanel>[0];
type BadgeProps = { detection: NonNullable<HeaderData["filter_detection"]>; onAssign?: (channel: string) => void };

const read = (rel: string) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), "utf8");
const PANEL_CSS = read("../header-panels.css");
const SOURCES = { "HduSelectorPanel.tsx": read("../HduSelectorPanel.tsx"), "HeaderExplorerPanel.tsx": read("../HeaderExplorerPanel.tsx") };
const cssRule = (selector: string) =>
  [...PANEL_CSS.matchAll(/([^{}]+)\{([^{}]*)\}/g)].find((m) => m[1].split(",").some((s) => s.trim() === selector))?.[2] ?? "";

const FILE = { id: "f1", path: "C:/d/a.fits", name: "a.fits" } as unknown as ProcessedFile;
const HEADER: HeaderData = {
  file_name: "a.fits",
  file_path: "C:/d/a.fits",
  total_cards: 2,
  cards: [
    { key: "FILTER", value: "'F444W'" },
    { key: "OBSERVER", value: "'me'" },
  ],
  categories: { observation: { FILTER: "'F444W'", OBSERVER: "'me'" } },
  filter_detection: { filter: "F444W", filter_id: "f444w", hubble_channel: "R", confidence: "High", matched_keyword: "FILTER", matched_value: "F444W" },
  filename_hint: null,
};

const render = (props: Partial<PanelProps> = {}) =>
  hooks.render(HeaderExplorerPanel, { file: FILE, onLoadHeader: vi.fn(), headerData: HEADER, onAssignChannel: vi.fn(), ...props }) as ReactNode;
const elements = (tree: ReactNode) => elementsOf<Props>(tree);

beforeEach(() => hooks.mount());
afterEach(() => hooks.mount());

describe("HeaderExplorerPanel shell", () => {
  it("highlights a card row from the stylesheet on hover and on keyboard focus, keeping the mark of an important key", () => {
    const tree = render();
    const rows = elements(tree).filter((e) => e.type === "div" && String(e.props.className).includes("group flex"));
    expect(rows.map(textOf).map((t) => t.slice(0, 6))).toEqual(["FILTER", "OBSERV"]);
    for (const row of rows) {
      expect(String(row.props.className)).toContain("ab-header-card-row");
      expect(row.props.onMouseOver).toBeUndefined();
      expect(row.props.onMouseOut).toBeUndefined();
      expect(row.props.style).toBeUndefined();
    }
    expect(rows.map((r) => r.props["data-important"])).toEqual([true, undefined]);
    expect(cssRule(".ab-header-card-row[data-important]")).toContain("background: color-mix(in srgb, var(--ab-amber) 4%, transparent)");
    expect(PANEL_CSS.indexOf(".ab-header-card-row:hover")).toBeGreaterThan(PANEL_CSS.indexOf(".ab-header-card-row[data-important]"));
  });

  it("lights the Assign button of the detected filter from the stylesheet, with no mouse handlers", () => {
    const badge = elements(render()).find((e) => typeof e.type === "function" && (e.props as unknown as BadgeProps).detection)!;
    const inner = hooks.render(badge.type as (p: BadgeProps) => ReactNode, badge.props as unknown as BadgeProps) as ReactNode;
    const assign = elements(inner).find((e) => e.type === "button" && textOf(e) === "Assign R")!;
    expect(String(assign.props.className)).toContain("ab-header-assign");
    expect(assign.props.onMouseOver).toBeUndefined();
    expect(assign.props.onMouseOut).toBeUndefined();
    const hover = cssRule(".ab-header-assign:hover");
    expect(hover).toContain("background: var(--ab-chip-bg)");
    expect(cssRule(".ab-header-assign:focus-visible")).toBe(hover);
  });

  it("keeps no hex colour literal in the two header panels; their palettes come from the tokens", () => {
    const offenders = Object.entries(SOURCES).flatMap(([name, text]) =>
      text.split(/\r?\n/).flatMap((line, i) => (/#[0-9a-f]{3,8}\b/i.test(line) ? [`${name}:${i + 1}: ${line.trim()}`] : [])),
    );
    expect(offenders).toEqual([]);
  });
});

describe("HeaderExplorerPanel read failure", () => {
  type Failure = { message: string; attempt: number; retrying: boolean };
  type AlertAction = { label: string; onClick: () => void; busy?: boolean };
  const alertOf = (tree: ReactNode) => elements(tree).find((e) => typeof e.props.message === "string" && e.props.action !== undefined);
  const failed = (failure: Failure, props: Record<string, unknown> = {}) => render({ headerData: null, isLoading: failure.retrying, failure, ...props } as Partial<PanelProps>);
  const FAILURE: Failure = { message: "not a FITS file", attempt: 1, retrying: false };

  it("says why the header could not be read in the app's error alert, as the FITS extensions panel does", () => {
    const tree = failed(FAILURE);
    const alert = alertOf(tree)!;
    expect(alert.props.message).toBe("Failed to read header: not a FITS file");
    expect(alert.props.compact).toBe(true);
    expect((alert.props.action as AlertAction).label).toBe("Retry");
    expect(elements(tree).filter((e) => typeof e.props.message === "string")).toHaveLength(1);
    expect(elements(tree).some((e) => e.type === "p" && textOf(e) === "Failed to read header")).toBe(false);
  });

  it("reads the header again from Retry", () => {
    const onLoadHeader = vi.fn();
    const tree = failed({ ...FAILURE, message: "timed out" }, { onLoadHeader });
    expect(alertOf(tree)!.props.message).toBe("Failed to read header: timed out");
    (alertOf(tree)!.props.action as AlertAction).onClick();
    expect(onLoadHeader).toHaveBeenLastCalledWith(FILE.path);
    expect(onLoadHeader).toHaveBeenCalledTimes(2);
  });

  it("keeps the alert with a busy Retry while the header is read again, instead of the reading spinner", () => {
    const tree = failed({ ...FAILURE, retrying: true });
    expect((alertOf(tree)!.props.action as AlertAction).busy).toBe(true);
    expect(elements(tree).some((e) => textOf(e) === "Reading FITS header...")).toBe(false);
  });

  it("announces a repeated failure as a new alert", () => {
    const first = alertOf(failed(FAILURE))!;
    const again = alertOf(failed({ ...FAILURE, attempt: 2 }))!;
    expect(again.key).not.toBe(first.key);
  });
});
