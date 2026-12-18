import { describe, expect, it, vi } from "vitest";
import { createElement, type ComponentType } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ResultsRegion from "../ResultsRegion";
import QueryBar from "../QueryBar";
import DetailPane from "../DetailPane";
import { MoreMenuList } from "../MoreMenu";
import { archiveReducer, createInitialState, type ArchiveAction, type ArchiveState } from "../state/archiveReducer";
import type { ArchiveController } from "../state/archiveController";
import { clockText, moreMenuView } from "../logic/missionState";
import { MISSIONS, page, row } from "./fixtures";
import type { MastQuery } from "../../../shared/types/mast";

const IUE_QUERY: MastQuery = {
  mission: "iue",
  where: { kind: "position", raDeg: 160.9, decDeg: -59.5, radiusArcmin: 3, label: null },
  program: null,
  datasetId: null,
  filters: {},
  preset: null,
  sort: [],
  offset: 0,
  limit: 200,
};

function stubController(): ArchiveController {
  const fns: Record<string | symbol, unknown> = {};
  return new Proxy(fns, { get: (target, prop) => (target[prop] ??= vi.fn()) }) as unknown as ArchiveController;
}

const ctl = stubController();

function run(state: ArchiveState, ...actions: ArchiveAction[]): ArchiveState {
  return actions.reduce(archiveReducer, state);
}

function base(): ArchiveState {
  return run(createInitialState(), { type: "missionsLoaded", missions: MISSIONS });
}

function on(mission: MastQuery["mission"], state = base()): ArchiveState {
  return run(state, { type: "missionSwitched", form: { ...state.form, mission, filters: {} }, generation: state.generation + 1 });
}

function html<P extends object>(component: ComponentType<P>, props: P): string {
  return renderToStaticMarkup(createElement(component, props));
}

function tag(markup: string, testid: string, extra = ""): string {
  return new RegExp(`<[a-z]+[^>]*data-testid="${testid}"${extra}[^>]*>`).exec(markup)?.[0] ?? "";
}

function attrTag(markup: string, attr: string): string {
  return new RegExp(`<[a-z]+[^>]*${attr}[^>]*>`).exec(markup)?.[0] ?? "";
}

function region(state: ArchiveState): string {
  return html(ResultsRegion, { state, ctl, around: null });
}

describe("Roman tab", () => {
  it("opens the Roman results like JWST and HST, without an access panel", () => {
    const markup = region(on("roman"));
    expect(tag(markup, "mast-results")).toContain('data-state="idle"');
    expect(markup).not.toContain("mast-roman-panel");
    expect(markup).not.toMatch(/token/i);
  });

  it("shows Roman as an open tab without a lock and enables Search once there is a query", () => {
    const s = on("roman");
    const markup = html(QueryBar, { state: { ...s, form: { ...s.form, text: "M16" } }, ctl });
    const tab = attrTag(markup, 'data-mission="roman"');
    expect(tab).toContain('aria-disabled="false"');
    expect(tab).toContain('aria-label="Roman, open"');
    expect(tab).toContain('data-accent="violet"');
    expect(tab).not.toContain("data-lock");
    expect(tag(markup, "mast-search")).toContain('aria-disabled="false"');
    expect(tag(markup, "mast-search")).not.toMatch(/\sdisabled=""/);
    expect(markup).not.toContain("mast-search-hint");
    expect(markup).not.toMatch(/token/i);
  });
});

describe("More menu", () => {
  it("has a More button after the mission tabs", () => {
    const markup = html(QueryBar, { state: base(), ctl });
    const more = tag(markup, "mast-more");
    expect(more).toContain('aria-expanded="false"');
    expect(more).not.toContain("aria-controls");
    expect(markup.indexOf('data-testid="mast-more"')).toBeGreaterThan(markup.lastIndexOf('data-testid="mast-mission-tab"'));
  });

  it("lists IUE, CLASSY, ULLYSES and Roman CGI enabled with a status, Roman CGI with its note, and folds the missions MAST does not serve into one line", () => {
    const markup = html(MoreMenuList, { view: moreMenuView(MISSIONS, {}, "jwst", Date.now()), onPick: vi.fn(), onCheck: vi.fn() });
    expect(tag(markup, "mast-more-menu")).not.toBe("");
    for (const id of ["iue", "classy", "ullyses", "roman_cgi"]) expect(attrTag(markup, `data-mission="${id}"`)).toContain('aria-disabled="false"');
    for (const id of ["roman_spectra", "tess", "multi_mission"]) expect(attrTag(markup, `data-mission="${id}"`)).toBe("");
    expect(markup).toContain("search and metadata; no preview images at MAST");
    expect(markup).toContain("search, metadata and downloads; no preview images at MAST");
    expect(markup).toContain("products open as plain FITS images, without coronagraphic processing (checked 2026-12-18)");
    expect(markup).toContain('data-status="open"');
    expect(markup).not.toContain('data-status="not in AstroBurst"');
    expect(tag(markup, "mast-more-not-served")).not.toBe("");
    expect(markup).toContain("Not served by MAST today (3)");
    expect(markup).toContain("Roman Spectra, TESS, All missions");
    expect(markup).toContain('data-check-missions="roman_spectra tess multi_mission"');
    expect(markup.split("data-check-mission=").length - 1).toBe(0);
    expect(markup).toContain('role="separator"');
  });

  it("shows a check in flight on the one Check again of the missions MAST does not serve", () => {
    const at = Date.now();
    const view = moreMenuView(MISSIONS, { tess: { stage: "checking", at, error: null }, multi_mission: { stage: "done", at, error: null } }, "jwst", at);
    const markup = html(MoreMenuList, { view, onPick: vi.fn(), onCheck: vi.fn() });
    expect(attrTag(markup, 'data-check-missions="roman_spectra tess multi_mission"')).toContain('aria-disabled="true"');
    expect(markup).toContain("Checking");
    expect(view.notServed.find((e) => e.id === "multi_mission")?.reason).toBe(`not deployed by MAST (HTTP 404, checked ${clockText(at)} today)`);
  });
});

describe("missions that are not deployed or have no images", () => {
  it("shows the not-deployed panel with the time of the last check, Check again and Back to JWST", () => {
    const at = Date.now();
    const s = run(on("tess"), { type: "missionProbeStarted", mission: "tess", at }, { type: "missionProbed", mission: MISSIONS.find((m) => m.id === "tess") ?? MISSIONS[0], at });
    const markup = region(s);
    expect(tag(markup, "mast-results")).toContain('data-state="unavailable"');
    expect(markup).toContain("MAST does not serve the TESS Mission Search API right now");
    expect(markup).toContain(`Checked ${clockText(at)} today (HTTP 404). AstroBurst will show it once MAST deploys it.`);
    expect(tag(markup, "mast-check-again")).toContain('data-checking="false"');
    expect(markup).toContain("Back to JWST");
  });

  it("offers the same query in the missions MAST serves openly instead of only Back to JWST", () => {
    const s = on("tess");
    const markup = region({ ...s, form: { ...s.form, text: "M16" } });
    expect(markup).toContain(">Search JWST instead<");
    expect(markup).toContain(">Search HST instead<");
    expect(markup).toContain(">Search Roman instead<");
    expect(markup).not.toContain("Back to JWST");
  });

  it("marks Check again busy while the probe runs", () => {
    const markup = region(run(on("tess"), { type: "missionProbeStarted", mission: "tess", at: Date.now() }));
    const check = tag(markup, "mast-check-again");
    expect(check).toContain('data-checking="true"');
    expect(check).toContain('aria-disabled="true"');
  });

  it("says in the detail that an image-less mission has no previews", () => {
    const s = run(
      on("iue"),
      { type: "searchStarted", generation: 2, text: "160.9 -59.5", kind: "coordinates", name: null, query: IUE_QUERY, at: 0 },
      { type: "pageLoaded", generation: 2, page: page([row("SWP01234", { levelClass: "unknown", level: null, instrument: "SWP" })], { mission: "iue" }) },
    );
    const markup = html(DetailPane, { state: s, ctl });
    expect(tag(markup, "mast-tab-previews")).toContain('aria-disabled="true"');
    expect(tag(markup, "mast-no-previews")).not.toBe("");
    expect(markup).toContain("MAST&#x27;s IUE search API serves no thumbnails or previews.");
  });
});
