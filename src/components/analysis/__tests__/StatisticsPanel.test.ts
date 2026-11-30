import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { isValidElement, type ReactNode } from "react";
import type { ChannelStatistics, StatisticsResult } from "../../../shared/types/statistics";

const backend = vi.hoisted(() => ({ compute: vi.fn<(...args: unknown[]) => Promise<unknown>>(), clipboard: vi.fn() }));

vi.mock("react", async (importOriginal) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await importOriginal()));
const ctx = vi.hoisted(() => ({ dq: { excludeDq: false, flagTable: null } as { excludeDq: boolean; flagTable: unknown }, file: null as unknown }));
vi.mock("../../../context/PreviewContext", () => ({ useDqContext: () => ctx.dq, useFileContext: () => ({ file: ctx.file }) }));
vi.mock("../../../hooks/useMeasurementLog", () => ({ useMeasurementProvenance: () => ({ file: "502nmos.fits", image: "original" }) }));
vi.mock("../../../hooks/useRegionKey", () => ({ useRegionKey: () => "C:/data/502nmos.fits" }));
vi.mock("../../../hooks/useRegionStore", () => ({ useRegionDoc: () => ({ regions: [], selectedId: null }) }));
vi.mock("../../../services/statistics", () => ({ computeStatistics: backend.compute, computeStatisticsComposite: backend.compute }));

import { hooks } from "../../../test/hookRuntime";
import StatisticsPanel from "../StatisticsPanel";
import { EMPTY_SELECTION_REASON, STATISTIC_ROWS, formatStatistic, statisticValue } from "../../../utils/statisticsUnits";

const STATS: ChannelStatistics = {
  count: 5, total: 6, fraction: 5 / 6, mean: 22, median: 3, avg_dev: 20.2, mad: 1.25, bwmv_sqrt: 1.5, min: 1, max: 100,
  sum: 110, variance: 1911.5, std_dev: Math.sqrt(1911.5), nan_count: 1, padding: 0, excluded: 0,
};

const RESULT: StatisticsResult = { statistics: STATS, noise: null, noise_note: null, data_min: 1, data_max: 100, unit: null, masked: false, dq_excluded: null, elapsed_ms: 3 };

type Props = Record<string, unknown> & { children?: ReactNode };

function elements(node: ReactNode): Props[] {
  if (Array.isArray(node)) return node.flatMap(elements);
  if (!isValidElement<Props>(node)) return [];
  return [node.props, ...elements(node.props.children)];
}

function textOf(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  return isValidElement<Props>(node) ? textOf(node.props.children) : "";
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));
const PROPS = { filePath: "C:/data/502nmos.fits", composite: false, rgbPath: null, measureKey: null };
type Panel = (props: typeof PROPS) => unknown;
const show = () => hooks.render((StatisticsPanel as unknown as { type: Panel }).type, PROPS) as ReactNode;

async function computed(): Promise<ReactNode> {
  show();
  await flush();
  return show();
}

describe("StatisticsPanel table (UX-35)", () => {
  beforeEach(() => {
    hooks.mount();
    ctx.dq = { excludeDq: false, flagTable: null };
    ctx.file = null;
    backend.compute.mockReset().mockResolvedValue(RESULT);
    vi.stubGlobal("navigator", { clipboard: { writeText: backend.clipboard } });
    vi.stubGlobal("window", { setTimeout, clearTimeout });
  });

  afterEach(() => {
    hooks.mount();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("tags each row with its key, gives the label cell the row title and reads every cell through statisticValue", async () => {
    const rows = elements(await computed()).filter((p) => typeof p["data-statistic"] === "string");
    expect(rows.map((row) => row["data-statistic"])).toEqual(STATISTIC_ROWS.map((row) => row.key));
    for (const [i, row] of rows.entries()) {
      const spec = STATISTIC_ROWS[i];
      const [label, value] = elements(row.children).filter((p) => p.children !== undefined && !Array.isArray(p.children));
      expect(label.title, spec.key).toBe(spec.title);
      expect(textOf(label.children as ReactNode), spec.key).toBe(spec.label);
      expect(textOf(value.children as ReactNode), spec.key).toBe(formatStatistic(statisticValue(STATS, spec.key), spec.kind, "raw"));
    }
    const sigma = rows.find((row) => row["data-statistic"] === "sigma_mad")!;
    expect(textOf(sigma.children as ReactNode)).toContain(formatStatistic(1.4826 * 1.25, "scale", "raw"));
  });

  it("keeps the Copied tick for its full time after a second copy", async () => {
    await computed();
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    vi.stubGlobal("window", { setTimeout, clearTimeout });
    const copy = () => (elements(show()).find((p) => p.title === "Copy the table as CSV")!.onClick as () => void)();
    const ticked = () => textOf(show()).includes("Copied");
    copy();
    expect(ticked()).toBe(true);
    vi.advanceTimersByTime(1_000);
    copy();
    vi.advanceTimersByTime(1_000);
    expect(ticked(), "1 s after the second copy").toBe(true);
    vi.advanceTimersByTime(600);
    expect(ticked()).toBe(false);
    expect(backend.clipboard).toHaveBeenCalledTimes(2);
  });

  it("copies the provenance with the table", async () => {
    backend.compute.mockResolvedValue({ ...RESULT, unit: "MJy/sr" });
    backend.clipboard.mockClear();
    await computed();
    (elements(show()).find((p) => p.title === "Copy the table as CSV")!.onClick as () => void)();
    const text = String(backend.clipboard.mock.calls[0][0]);
    expect(text.startsWith("# software: AstroBurst")).toBe(true);
    for (const part of ["# file: 502nmos.fits", "# region: full frame", "# bunit: MJy/sr", "# display_unit: raw", "statistic,K"]) expect(text).toContain(part);
    expect(text).not.toContain("unit,raw");
  });

  it("shows no numbers and the reason for a selection with no usable pixel, on screen and in the CSV", async () => {
    const empty: ChannelStatistics = {
      ...STATS, count: 0, fraction: 0, mean: 0, median: 0, avg_dev: 0, mad: 0, bwmv_sqrt: 0, min: 0, max: 0, sum: 0, variance: 0, std_dev: 0, nan_count: 6,
    };
    backend.compute.mockResolvedValue({ ...RESULT, statistics: empty });
    backend.clipboard.mockClear();
    const tree = await computed();
    const rows = elements(tree).filter((p) => typeof p["data-statistic"] === "string");
    const cell = (key: string) => textOf(rows.find((row) => row["data-statistic"] === key)!.children as ReactNode);
    for (const key of ["mean", "median", "std_dev", "min", "max", "sum"]) expect(cell(key), key).toBe(`${STATISTIC_ROWS.find((r) => r.key === key)!.label}--`);
    expect(cell("count")).toBe("count0");
    const status = elements(tree).find((p) => p["data-empty-selection"] !== undefined);
    expect(textOf(status?.children as ReactNode)).toBe(EMPTY_SELECTION_REASON);
    (elements(show()).find((p) => p.title === "Copy the table as CSV")!.onClick as () => void)();
    const text = String(backend.clipboard.mock.calls[0][0]);
    expect(text).toContain(`# empty_selection: ${EMPTY_SELECTION_REASON}`);
    expect(text).toContain("\nmean,\n");
    expect(text).not.toContain("mean,0");
  });

  it("sends the chosen zero rule, shows the rule applied with the zeros left out and writes both to the CSV", async () => {
    const padded: ChannelStatistics = {
      ...STATS,
      padding: 812,
      zero_rule: { requested: "auto", applied: "padding", zeros_left_out: 812, nonfinite_left_out: 1 },
    };
    backend.compute.mockResolvedValue({ ...RESULT, statistics: padded });
    backend.clipboard.mockClear();
    show();
    await vi.waitFor(() => expect(textOf(show())).toContain("zeros: padding (auto), 812 left out"));
    expect(backend.compute).toHaveBeenLastCalledWith(PROPS.filePath, { excludeDq: false, region: null, noise: false, zeroRule: "auto" });
    (elements(show()).find((p) => p.title === "Copy the table as CSV")!.onClick as () => void)();
    const text = String(backend.clipboard.mock.calls[0][0]);
    expect(text).toContain("# zero_rule_requested: auto");
    expect(text).toContain("# zero_rule_applied: padding");
    expect(text).toContain("\npadding,812\n");

    const group = () => elements(show()).find((p) => p.role === "group" && p["aria-label"] === "Zero rule");
    const buttons = () => elements(group()?.children).filter((p) => "aria-pressed" in p);
    expect(buttons().map((b) => textOf(b.children as ReactNode))).toEqual(["auto", "data", "padding"]);
    expect(buttons().map((b) => b["aria-pressed"])).toEqual([true, false, false]);
    (buttons()[1].onClick as () => void)();
    expect(textOf(show())).toContain("Settings or region changed: press Compute");
    backend.compute.mockResolvedValue({
      ...RESULT,
      statistics: { ...STATS, zero_rule: { requested: "data", applied: "data", zeros_left_out: 0, nonfinite_left_out: 1 } },
    });
    (elements(show()).find((p) => p.label === "Compute")!.onClick as () => void)();
    await vi.waitFor(() => expect(textOf(show())).toContain("zeros: data (forced)"));
    expect(backend.compute).toHaveBeenLastCalledWith(PROPS.filePath, { excludeDq: false, region: null, noise: false, zeroRule: "data" });
    expect(textOf(show())).not.toContain("press Compute");
  });

  it("gives the counts and the zero rule as the reason of a selection with no usable pixel", async () => {
    const onlyPadding: ChannelStatistics = {
      ...STATS, count: 0, fraction: 0, mean: 0, median: 0, avg_dev: 0, mad: 0, bwmv_sqrt: 0, min: 0, max: 0, sum: 0, variance: 0, std_dev: 0,
      nan_count: 2, padding: 4, excluded: 0,
      zero_rule: { requested: "padding", applied: "padding", zeros_left_out: 4, nonfinite_left_out: 2 },
    };
    backend.compute.mockResolvedValue({ ...RESULT, statistics: onlyPadding });
    show();
    const reason = "No usable pixel in the selection: 2 non-finite, 0 excluded by DQ, 4 exact zeros left out as padding (zero rule padding, forced), so no statistic is given.";
    await vi.waitFor(() => {
      const status = elements(show()).find((p) => p["data-empty-selection"] !== undefined);
      expect(textOf(status?.children as ReactNode)).toBe(reason);
    });
    const rows = elements(show()).filter((p) => typeof p["data-statistic"] === "string");
    expect(textOf(rows.find((row) => row["data-statistic"] === "mean")!.children as ReactNode)).toBe("mean--");
  });

  it("says how the zero rule treats exact zeros", async () => {
    const first = textOf(show());
    expect(first).toContain("Exact zeros follow the zero rule");
    expect(first).not.toContain("exact zeros are counted as padding (0)");
    backend.compute.mockResolvedValue({ ...RESULT, statistics: { ...STATS, padding: 812 } });
    hooks.mount();
    expect(textOf(await computed())).toContain("zeros left out: 812");
    backend.compute.mockResolvedValue(RESULT);
    hooks.mount();
    expect(textOf(await computed())).not.toContain("zeros left out");
  });

  it("says why a requested DQ exclusion was not applied", async () => {
    const statuses = (tree: ReactNode) => elements(tree).filter((p) => p.role === "status").map((p) => textOf(p.children as ReactNode));
    ctx.dq = {
      excludeDq: true,
      flagTable: { table: "unknown", label: "unknown (raw bits)", flags: [], default_mask: 0, exclusion_mask: 0, dq_ref: "C:/data/502nmos.fits#hdu=2", err_ref: null, bits_present: 5 },
    };
    expect(statuses(await computed())).toContain(
      "DQ exclusion requested but not applied: the flag layer has no usable bit names (unknown (raw bits)), so nothing is excluded until bits are chosen",
    );
    const floatMask = "mask layer HDU 2 is a floating-point plane (BITPIX -32): flag bits cannot be read exactly";
    ctx.dq = { excludeDq: true, flagTable: null };
    ctx.file = { path: "C:/data/502nmos.fits", result: { plane: { dq_unavailable: floatMask } } };
    hooks.mount();
    expect(statuses(await computed())).toContain(`DQ exclusion requested but not applied: ${floatMask}`);
    backend.compute.mockResolvedValue({ ...RESULT, masked: true, dq_excluded: 3 });
    hooks.mount();
    expect(statuses(await computed()).some((t) => t.startsWith("DQ exclusion requested"))).toBe(false);
    backend.compute.mockResolvedValue(RESULT);
    ctx.dq = { excludeDq: false, flagTable: null };
    hooks.mount();
    expect(statuses(await computed()).some((t) => t.startsWith("DQ exclusion requested"))).toBe(false);
  });

  it("exposes the selected unit", async () => {
    await computed();
    const group = () => elements(show()).find((p) => p.role === "group" && p["aria-label"] === "Statistics units");
    const buttons = () => elements(group()?.children).filter((p) => "aria-pressed" in p);
    expect(group()).toBeDefined();
    expect(buttons()).toHaveLength(3);
    expect(buttons().map((b) => b["aria-pressed"])).toEqual([true, false, false]);
    (buttons()[1].onClick as () => void)();
    expect(buttons().map((b) => b["aria-pressed"])).toEqual([false, true, false]);
  });
});
