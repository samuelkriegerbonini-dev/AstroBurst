import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type { ReactElement, ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { FitsExtension } from "../../../services/header";
import type { PlaneInfo } from "../../../shared/types/fits.types";

const mocks = vi.hoisted(() => ({ extensions: vi.fn(), header: vi.fn() }));

vi.mock("react", async (original) => (await import("../../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../../services/header", () => ({ getFitsExtensions: mocks.extensions, getHeaderByHdu: mocks.header }));
vi.mock("../CompanionAssign", () => ({
  default: function CompanionAssign() {
    return null;
  },
}));

import HduSelectorPanel from "../HduSelectorPanel";
import CompanionAssign from "../CompanionAssign";
import { hooks } from "../../../test/hookRuntime";
import { elementsOf, textOf } from "../../../test/elementTree";
import ErrorAlert from "../../ui/ErrorAlert";
import { hduTypeChipStyle } from "../hduPalette";

const FILE = "C:/d/a.fits";
const SHOWN = `${FILE}#hdu=1`;
const BASE: PlaneInfo = {
  kind: "hdu",
  index: 1,
  key: null,
  extname: "IMAGE",
  extver: null,
  is_dq: false,
  is_err: false,
  dq_ref: null,
  err_ref: null,
  source_path: FILE,
  dq_table: null,
};
const IN_USE: PlaneInfo = {
  ...BASE,
  err_ref: `${FILE}#hdu=3`,
  dq_ref: `${FILE}#hdu=2`,
  err_origin: { role: "variance", source: "EXTNAME VARIANCE, HDU 3: square root", assumed: false, n_no_data: 12, origin: "same_file" },
  dq_origin: "EXTNAME MASK, HDU 2",
  dq_origin_kind: "same_file",
};

function hdu(index: number, extname: string | null, patch: Partial<FitsExtension> = {}): FitsExtension {
  return {
    index,
    extname,
    naxis: 2,
    naxis1: 4,
    naxis2: 4,
    naxis3: 0,
    bitpix: -32,
    has_data: true,
    extver: null,
    ref: `${FILE}#hdu=${index}`,
    kind: "hdu",
    is_dq: false,
    is_err: false,
    role: "other",
    role_basis: `EXTNAME ${extname}`,
    role_assumed: false,
    bunit: null,
    ...patch,
  };
}

const AFW: FitsExtension[] = [
  hdu(0, null, { naxis: 0, naxis1: 0, naxis2: 0, has_data: false, role_basis: "no image data" }),
  hdu(1, "IMAGE", { role: "science", bunit: "nJy" }),
  hdu(2, "MASK", { role: "mask", is_dq: true, bitpix: 32 }),
  hdu(3, "VARIANCE", { role: "variance", bunit: "nJy^2" }),
  hdu(4, "WHT", { role: "other" }),
];

type Props = Record<string, unknown> & { children?: ReactNode };
type PanelProps = Parameters<typeof HduSelectorPanel>[0];

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const render = (props: Partial<PanelProps> = {}) =>
  hooks.render(HduSelectorPanel, { filePath: FILE, activePath: SHOWN, onActivate: vi.fn(), ...props }) as ReactNode;
async function loaded(props: Partial<PanelProps> = {}): Promise<ReactNode> {
  render(props);
  await settle();
  return render(props);
}
const elements = (tree: ReactNode) => elementsOf<Props>(tree);
const rowOf = (tree: ReactNode, index: number) => elements(tree).find((e) => e.key === `${FILE}#hdu=${index}`)!;
const markup = (node: ReactNode) => renderToStaticMarkup(node as ReactElement);
const block = (tree: ReactNode) => elements(tree).find((e) => e.type === CompanionAssign);
const alertText = (tree: ReactNode) =>
  elements(tree).flatMap((e) => (e.type === ErrorAlert ? [String(e.props.message)] : e.type === "p" && e.props.role === "alert" ? [textOf(e)] : []));

beforeEach(() => {
  hooks.mount();
  vi.clearAllMocks();
  vi.spyOn(console, "error").mockImplementation(() => {});
  mocks.extensions.mockResolvedValue({ extensions: AFW });
});

afterEach(() => {
  hooks.mount();
  vi.restoreAllMocks();
});

describe("HduSelectorPanel layer roles", () => {
  it("tags each HDU with its role and unit", async () => {
    const tree = await loaded({ activePlane: IN_USE });
    const image = markup(rowOf(tree, 1));
    const mask = markup(rowOf(tree, 2));
    const variance = markup(rowOf(tree, 3));
    const wht = markup(rowOf(tree, 4));
    expect(variance).toContain('title="variance layer, from EXTNAME VARIANCE">VAR</span>');
    expect(variance).toContain('title="BUNIT nJy^2">nJy^2</span>');
    expect(variance).toContain('title="Error layer of the shown image">error layer</span>');
    expect(mask).toContain('title="mask layer, from EXTNAME MASK">MASK</span>');
    expect(mask).toContain('title="Mask of the shown image">mask</span>');
    expect(image).toContain('title="BUNIT nJy">nJy</span>');
    expect(wht).toContain(">Use as ERR</button>");
    expect(wht).toContain(">Use as DQ</button>");
    expect(wht).toContain('title="Use HDU 4 (WHT) as the error layer of the shown image"');
    expect(wht).toContain('title="Use HDU 4 (WHT) as the mask of the shown image"');
    expect(wht).not.toContain("layer, from");
    for (const other of [markup(rowOf(tree, 0)), image, mask, variance]) expect(other).not.toContain("Use as");
    expect(markup(rowOf(tree, 0))).not.toContain("BUNIT");
  });

  it("hands the HDU to the layers block", async () => {
    const tree = await loaded({ activePlane: BASE });
    const useAsErr = elements(rowOf(tree, 3)).find((e) => e.type === "button" && textOf(e) === "Use as ERR")!;
    (useAsErr.props.onClick as () => void)();
    const chosen = block(render({ activePlane: BASE }))!;
    expect(chosen.props.pending).toEqual({ role: "err", source: `${FILE}#hdu=3`, name: "HDU 3 (VARIANCE)" });
    expect(chosen.props.imagePath).toBe(SHOWN);
    expect(chosen.props.plane).toBe(BASE);
    (chosen.props.onPendingChange as (pending: null) => void)(null);
    expect(block(render({ activePlane: BASE }))!.props.pending).toBeNull();
    const list = elements(tree).find((e) => String(e.props.className).includes("max-h-[240px]"))!;
    const order = elements(tree);
    expect(order.indexOf(block(tree)!)).toBeLessThan(order.indexOf(list));
  });

  it("offers no row action while the shown plane is itself a layer", async () => {
    const variance: PlaneInfo = { ...BASE, index: 3, extname: "VARIANCE", layer: { role: "variance", basis: "EXTNAME VARIANCE", assumed: false } };
    const tree = await loaded({ activePath: `${FILE}#hdu=3`, activePlane: variance });
    expect(markup(tree)).not.toContain("Use as");
    expect(block(tree)!.props.plane).toBe(variance);
  });

  it("shows the layers block for a file with one HDU", async () => {
    mocks.extensions.mockResolvedValue({ extensions: [hdu(0, "SCI", { role: "science" })] });
    const tree = await loaded({ activePath: `${FILE}#hdu=0`, activePlane: { ...BASE, index: 0 } });
    expect(tree).not.toBeNull();
    expect(block(tree)).toBeDefined();
    expect(textOf(tree)).toContain("Layers");
    expect(textOf(tree)).not.toContain("HDUs");

    for (const activePlane of [null, undefined]) {
      hooks.mount();
      expect(await loaded({ activePath: `${FILE}#hdu=0`, activePlane })).toBeNull();
    }
  });

  it("shows the spinner, not a one-HDU frame, before the list arrives", () => {
    const first = render({ activePlane: IN_USE });
    expect(block(first)).toBeUndefined();
    expect(markup(first)).toContain("animate-spin");
  });

  it("announces a failed read", async () => {
    mocks.extensions.mockRejectedValue(new Error("locked"));
    expect(alertText(await loaded({ activePlane: BASE }))).toEqual(["Failed to read extensions: locked"]);

    hooks.mount();
    mocks.extensions.mockResolvedValue({ extensions: AFW });
    expect(alertText(await loaded({ activePlane: BASE, activateError: "bad plane" }))).toEqual(["Failed to display plane: bad plane"]);

    hooks.mount();
    mocks.header.mockRejectedValue(new Error("gone"));
    const tree = await loaded({ activePlane: BASE });
    const open = elements(rowOf(tree, 2)).find((e) => e.type === "button" && e.props.title === "Show this HDU's header")!;
    (open.props.onClick as () => void)();
    await settle();
    expect(alertText(render({ activePlane: BASE }))).toEqual(["Failed to read HDU header: gone"]);
  });

  it("says above the HDU list where and why the walk of the file stopped", async () => {
    const stop = "the HDU list stops at offset 8640, after HDU 1: not an HDU header (JUNKJUNK); the rest of the file was not read";
    mocks.extensions.mockResolvedValue({ extensions: AFW.slice(0, 2), walk_warning: stop });
    render({ activePlane: BASE });
    const tree = await vi.waitFor(() => {
      const next = render({ activePlane: BASE });
      expect(alertText(next)).toEqual([`Not every HDU could be read: ${stop}`]);
      return next;
    });
    const order = elements(tree);
    const warning = order.find((e) => e.type === "p" && e.props.role === "alert")!;
    const list = order.find((e) => String(e.props.className).includes("max-h-[240px]"))!;
    expect(order.indexOf(warning)).toBeLessThan(order.indexOf(list));

    hooks.mount();
    mocks.extensions.mockResolvedValue({ extensions: AFW.slice(0, 1), walk_warning: stop });
    render({ activePlane: null });
    await vi.waitFor(() => expect(alertText(render({ activePlane: null }))).toEqual([`Not every HDU could be read: ${stop}`]));

    hooks.mount();
    mocks.extensions.mockResolvedValue({ extensions: AFW, walk_warning: null });
    render({ activePlane: BASE });
    await vi.waitFor(() => expect(textOf(render({ activePlane: BASE }))).toContain("5 HDUs"));
    expect(alertText(render({ activePlane: BASE }))).toEqual([]);
  });
});

const CUT = "C:/d/cut.fits";
const bandsOf = (index: number) =>
  [..."griz"].map((label, plane) => ({ plane, label, key: `${CUT}#hdu=${index}&plane=${plane}` }));
function cutHdu(index: number, patch: Partial<FitsExtension>): FitsExtension {
  return hdu(index, null, {
    naxis: 3,
    naxis1: 4,
    naxis2: 3,
    naxis3: 4,
    ref: `${CUT}#hdu=${index}`,
    bands: bandsOf(index),
    ...patch,
  });
}
const CUTOUT: FitsExtension[] = [
  cutHdu(0, { role: "science", role_basis: "IMAGETYP IMAGE" }),
  cutHdu(1, { role: "inverse_variance", role_basis: "IMAGETYP INVVAR" }),
  cutHdu(2, { naxis: 2, naxis3: 0, role: "mask", role_basis: "IMAGETYP MASKBITS", bands: [] }),
];
const CUT_PLANE: PlaneInfo = { ...BASE, index: 0, extname: null, source_path: CUT };
const R_SHOWN: PlaneInfo = {
  ...CUT_PLANE,
  band_plane: { hdu: 0, plane: 1, label: "r" },
  err_ref: `${CUT}#hdu=1&plane=1`,
  dq_ref: `${CUT}#hdu=2`,
};
const bandGroup = (tree: ReactNode, index: number) =>
  elements(tree).find((e) => e.props.role === "group" && e.props["aria-label"] === `Bands of HDU ${index}`);
const bandButtons = (tree: ReactNode) =>
  elements(tree).filter((e) => e.type === "button" && String(e.props.title ?? "").startsWith("Display band "));
const cutRow = (tree: ReactNode, index: number) => elements(tree).find((e) => e.key === `${CUT}#hdu=${index}`)!;

describe("HduSelectorPanel band planes", () => {
  beforeEach(() => {
    mocks.extensions.mockResolvedValue({ extensions: CUTOUT });
  });

  it("lists the bands of a cube and displays the one that is clicked", async () => {
    const onActivate = vi.fn();
    const tree = await loaded({ filePath: CUT, activePath: `${CUT}#hdu=0`, activePlane: CUT_PLANE, onActivate });
    const first = bandGroup(tree, 0);
    expect(first).toBeDefined();
    const buttons = elements(first!).filter((e) => e.type === "button");
    expect(buttons.map(textOf)).toEqual(["g", "r", "i", "z"]);
    expect(buttons[1].props.title).toBe("Display band r (plane 1 of HDU 0)");
    expect(bandGroup(tree, 1)).toBeDefined();
    expect(bandGroup(tree, 2)).toBeUndefined();
    (buttons[1].props.onClick as () => void)();
    expect(onActivate).toHaveBeenCalledWith(`${CUT}#hdu=0&plane=1`);
  });

  it("marks the band on screen and keeps the whole cube one click away", async () => {
    const tree = await loaded({ filePath: CUT, activePath: `${CUT}#hdu=0&plane=1`, activePlane: R_SHOWN });
    const buttons = elements(bandGroup(tree, 0)!).filter((e) => e.type === "button");
    expect(buttons.map((b) => b.props["aria-pressed"])).toEqual([false, true, false, false]);
    expect(buttons.map((b) => b.props.disabled)).toEqual([false, true, false, false]);
    const inSecond = elements(bandGroup(tree, 1)!).filter((e) => e.type === "button");
    expect(inSecond.map((b) => b.props["aria-pressed"])).toEqual([false, false, false, false]);
    const cube = markup(cutRow(tree, 0));
    expect(cube).toContain(">Display</button>");
    expect(cube).not.toContain("Currently displayed plane");
    const invvar = markup(cutRow(tree, 1));
    expect(invvar).toContain('title="Error layer of the shown image">error layer</span>');
    expect(invvar).not.toContain("Use as ERR");
    expect(markup(cutRow(tree, 2))).toContain('title="Mask of the shown image">mask</span>');
  });

  it("bands wait while a plane is being displayed", async () => {
    const busy = await loaded({ filePath: CUT, activePath: `${CUT}#hdu=0`, activePlane: CUT_PLANE, activating: true });
    expect(bandButtons(busy)).toHaveLength(8);
    expect(bandButtons(busy).every((b) => b.props.disabled === true)).toBe(true);

    hooks.mount();
    const idle = await loaded({ filePath: CUT, activePath: `${CUT}#hdu=0`, activePlane: CUT_PLANE, onActivate: undefined });
    expect(bandButtons(idle)).toHaveLength(8);
    expect(bandButtons(idle).every((b) => b.props.disabled === true)).toBe(true);
  });
});

const PANEL_CSS = readFileSync(fileURLToPath(new URL("../header-panels.css", import.meta.url)), "utf8");
const cssRule = (selector: string) =>
  [...PANEL_CSS.matchAll(/([^{}]+)\{([^{}]*)\}/g)].find((m) => m[1].split(",").some((s) => s.trim() === selector))?.[2] ?? "";
const errorAlerts = (tree: ReactNode) => elements(tree).filter((e) => e.type === ErrorAlert);

describe("HduSelectorPanel shell", () => {
  it("shows a failed read of the extensions in the shared error alert, with a Retry that reads the file again", async () => {
    mocks.extensions.mockRejectedValue(new Error("locked"));
    const tree = await loaded({ activePlane: BASE });
    const alerts = errorAlerts(tree);
    expect(alerts.map((a) => a.props.message)).toEqual(["Failed to read extensions: locked"]);
    const action = alerts[0].props.action as { label: string; onClick: () => void };
    expect(action.label).toBe("Retry");
    mocks.extensions.mockResolvedValue({ extensions: AFW });
    action.onClick();
    render({ activePlane: BASE });
    await vi.waitFor(() => expect(textOf(render({ activePlane: BASE }))).toContain("5 HDUs"));
    expect(mocks.extensions).toHaveBeenCalledTimes(2);
  });

  it("shows a failed HDU header and a failed display in the shared error alert", async () => {
    mocks.header.mockRejectedValueOnce(new Error("gone"));
    const tree = await loaded({ activePlane: BASE, activateError: "bad plane" });
    const open = elements(rowOf(tree, 2)).find((e) => e.type === "button" && e.props.title === "Show this HDU's header")!;
    (open.props.onClick as () => void)();
    const failed = await vi.waitFor(() => {
      const next = render({ activePlane: BASE, activateError: "bad plane" });
      expect(errorAlerts(next).map((a) => a.props.message)).toEqual(["Failed to display plane: bad plane", "Failed to read HDU header: gone"]);
      return next;
    });
    const [display, header] = errorAlerts(failed);
    expect(display.props.action).toBeUndefined();
    mocks.header.mockResolvedValue({ index: { EXTNAME: "MASK" } });
    (header.props.action as { label: string; onClick: () => void }).onClick();
    await vi.waitFor(() => expect(textOf(render({ activePlane: BASE }))).toContain("1 keys"));
    expect(mocks.header).toHaveBeenLastCalledWith(FILE, 2);
  });

  it("highlights a header key row from the stylesheet on hover and on keyboard focus, with no mouse handlers", async () => {
    mocks.header.mockResolvedValue({ index: { EXTNAME: "MASK", BITPIX: "32" } });
    const tree = await loaded({ activePlane: BASE });
    const open = elements(rowOf(tree, 2)).find((e) => e.type === "button" && e.props.title === "Show this HDU's header")!;
    (open.props.onClick as () => void)();
    const rows = await vi.waitFor(() => {
      const found = elements(render({ activePlane: BASE })).filter((e) => e.key === "EXTNAME" || e.key === "BITPIX");
      expect(found).toHaveLength(2);
      return found;
    });
    for (const row of rows) {
      expect(String(row.props.className)).toContain("ab-header-card-row");
      expect(row.props.onMouseOver).toBeUndefined();
      expect(row.props.onMouseOut).toBeUndefined();
    }
    expect(cssRule(".ab-header-card-row:hover")).toContain("background: var(--ab-bg-hover)");
    expect(cssRule(".ab-header-card-row:focus-within")).toContain("background: var(--ab-bg-hover)");
  });

  it("leaves the row chevron hidden while the workspace layer behind the archive is hidden", async () => {
    const tree = await loaded({ activePlane: BASE });
    const chevrons = elements(tree).filter((e) => e.type === "span" && typeof (e.props.style as Record<string, unknown> | undefined)?.transform === "string");
    expect(chevrons).toHaveLength(AFW.length);
    for (const chevron of chevrons) expect((chevron.props.style as Record<string, unknown>).visibility).not.toBe("visible");
    expect(markup(tree)).not.toMatch(/visibility:\s*visible/);
  });

  it("colours the HDU type chips from the shared token palette", async () => {
    const tree = await loaded({ activePlane: BASE });
    const chip = (index: number, label: string) =>
      elements(rowOf(tree, index)).find((e) => e.type === "span" && textOf(e) === label)!.props.style as Record<string, string>;
    expect(chip(0, "PRIMARY")).toEqual(hduTypeChipStyle("PRIMARY"));
    expect(chip(1, "IMAGE")).toEqual(hduTypeChipStyle("IMAGE"));
    expect(hduTypeChipStyle("IMAGE").background).toBe("color-mix(in srgb, var(--ab-blue) 10%, transparent)");
    expect(hduTypeChipStyle("PRIMARY").border).toBe("1px solid color-mix(in srgb, var(--ab-violet) 25%, transparent)");
    expect(hduTypeChipStyle("BINTABLE").color).toBe("color-mix(in srgb, var(--ab-amber) 55%, var(--ab-text-1))");
  });
});
