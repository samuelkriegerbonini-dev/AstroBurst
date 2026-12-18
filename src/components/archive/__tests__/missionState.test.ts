import { describe, expect, it } from "vitest";
import {
  authorizedOnlyText,
  checkedText,
  clockText,
  missionEntries,
  moreMenu,
  moreMenuView,
  notDeployedView,
  resultsGate,
  tabMissions,
  viewAvailability,
} from "../logic/missionState";
import { MISSIONS, missionById } from "./fixtures";
import type { MastError, MastMission } from "../../../shared/types/mast";

describe("missionEntries", () => {
  const entries = missionEntries(MISSIONS);
  const byId = Object.fromEntries(entries.map((e) => [e.id, e]));

  it("opens JWST and HST as tabs", () => {
    expect(byId.jwst).toMatchObject({ placement: "tab", enabled: true, reason: null, accent: "amber" });
    expect(byId.hst).toMatchObject({ placement: "tab", enabled: true, reason: null, accent: "sky" });
  });

  it("opens Roman as an ordinary tab with a violet accent when the backend reports it open", () => {
    expect(byId.roman).toEqual({ id: "roman", label: "Roman", placement: "tab", enabled: true, reason: null, accent: "violet", status: "open" });
    expect(resultsGate(missionById("roman"))).toBe("open");
  });

  it("disables a mission whose probe reports an authorized-only answer, without asking for a token", () => {
    const authorizedOnly = missionEntries(MISSIONS.map((m) => (m.id === "roman" ? { ...m, availability: "token" as const } : m))).find((e) => e.id === "roman");
    expect(authorizedOnly).toMatchObject({ enabled: false, status: "authorized users only", reason: authorizedOnlyText("Roman") });
    expect(authorizedOnly?.reason).toBe("MAST answers Roman searches only for authorized users.");
  });

  it("puts IUE, CLASSY and ULLYSES in More, enabled, with what their capabilities offer", () => {
    for (const id of ["iue", "classy", "ullyses"]) expect(byId[id]).toMatchObject({ placement: "more", enabled: true, reason: "search and metadata; no preview images at MAST", status: "open" });
    const listed = missionEntries(
      MISSIONS.map((m) => (m.id === "iue" ? { ...m, capabilities: { ...m.capabilities, products: true } } : m)),
    ).find((e) => e.id === "iue");
    expect(listed?.reason).toBe("search, metadata and downloads; no preview images at MAST");
    const listOnly = missionEntries(
      MISSIONS.map((m) => (m.id === "iue" ? { ...m, capabilities: { ...m.capabilities, products: true, downloads: false } as MastMission["capabilities"] } : m)),
    ).find((e) => e.id === "iue");
    expect(listOnly?.reason).toBe("search, metadata and product lists; no preview images at MAST");
  });

  it("opens Roman CGI in More with search, metadata and downloads and no preview images", () => {
    expect(byId.roman_cgi).toMatchObject({ placement: "more", enabled: true, status: "open", reason: "search, metadata and downloads; no preview images at MAST" });
    expect(resultsGate(missionById("roman_cgi"))).toBe("open");
    expect(viewAvailability(missionById("roman_cgi"))).toMatchObject({ gallery: false, previews: false, products: true, productsReason: null });
  });

  it("disables a mission the app does not support, Roman Spectra, TESS and All missions with the reason and a status word", () => {
    const unsupported = missionEntries(MISSIONS.map((m) => (m.id === "roman_cgi" ? { ...m, availability: "unsupported" as const, note: "not in this build" } : m))).find((e) => e.id === "roman_cgi");
    expect(unsupported).toMatchObject({ placement: "more", enabled: false, status: "not in AstroBurst", reason: "not in this build" });
    for (const id of ["roman_spectra", "tess", "multi_mission"]) {
      expect(byId[id]).toMatchObject({ placement: "more", enabled: false, reason: "not deployed by MAST (HTTP 404, checked 2026-10-16)", status: "not served by MAST" });
    }
    expect([byId.jwst.status, byId.hst.status, byId.roman.status]).toEqual(["open", "open", "open"]);
  });

  it("enables an undeployed mission once a probe finds it open", () => {
    const probed: MastMission[] = MISSIONS.map((m) => (m.id === "tess" ? { ...m, availability: "open", capabilities: { search: true, images: false, products: false } } : m));
    expect(missionEntries(probed).find((e) => e.id === "tess")).toMatchObject({ enabled: true, reason: "search and metadata; no preview images at MAST", status: "open" });
  });

  it("says what the engine says about a mission MAST does not publish, instead of an HTTP status", () => {
    const note = "MAST does not publish this mission today (checked 2026-11-25)";
    const published = MISSIONS.map((m) => (m.availability === "not_deployed" ? { ...m, note, checkedOn: "2026-11-25" } : m));
    const entries = missionEntries(published);
    for (const id of ["roman_spectra", "tess", "multi_mission"]) {
      expect(entries.find((e) => e.id === id)).toMatchObject({ enabled: false, reason: note, status: "not served by MAST" });
    }
    expect(moreMenuView(published, {}, "jwst", Date.now()).notServed.map((e) => e.reason)).toEqual([note, note, note]);
  });

  it("uses the probe date in the reason", () => {
    const probed = MISSIONS.map((m) => (m.id === "tess" ? { ...m, checkedOn: "2026-11-02" } : m));
    expect(missionEntries(probed).find((e) => e.id === "tess")?.reason).toBe("not deployed by MAST (HTTP 404, checked 2026-11-02)");
  });
});

describe("tabMissions and moreMenu", () => {
  const entries = missionEntries(MISSIONS);

  it("shows JWST, HST and Roman, plus the current More mission as a fourth tab", () => {
    expect(tabMissions(entries, "jwst").map((e) => e.id)).toEqual(["jwst", "hst", "roman"]);
    expect(tabMissions(entries, "iue").map((e) => e.id)).toEqual(["jwst", "hst", "roman", "iue"]);
  });

  it("lists enabled More missions first, then the disabled ones", () => {
    const menu = moreMenu(entries);
    expect(menu.enabled.map((e) => e.id)).toEqual(["iue", "classy", "ullyses", "roman_cgi"]);
    expect(menu.disabled.map((e) => e.id)).toEqual(["roman_spectra", "tess", "multi_mission"]);
  });
});

describe("viewAvailability", () => {
  it("offers gallery, previews and products for JWST and HST", () => {
    expect(viewAvailability(missionById("jwst"))).toEqual({
      gallery: true,
      galleryReason: null,
      previews: true,
      previewsReason: null,
      products: true,
      productsReason: null,
    });
  });

  it("makes IUE table only, with Previews and Products disabled and their reasons", () => {
    expect(viewAvailability(missionById("iue"))).toEqual({
      gallery: false,
      galleryReason: "MAST's IUE search API serves no thumbnails or previews.",
      previews: false,
      previewsReason: "MAST's IUE search API serves no thumbnails or previews.",
      products: false,
      productsReason: "MAST lists no products for IUE in AstroBurst yet.",
    });
  });
});

describe("resultsGate", () => {
  it("opens Roman and Roman CGI like any open mission and leaves an unsupported mission unavailable", () => {
    expect(resultsGate(missionById("roman"))).toBe("open");
    expect(resultsGate(missionById("roman_cgi"))).toBe("open");
    expect(resultsGate({ ...missionById("roman_cgi"), availability: "unsupported" })).toBe("unavailable");
    expect(resultsGate({ ...missionById("hst"), availability: "token" })).toBe("locked");
  });

  it("marks undeployed missions unavailable and image-less missions as table missions", () => {
    expect(resultsGate(missionById("tess"))).toBe("unavailable");
    expect(resultsGate(missionById("iue"))).toBe("open");
    expect(resultsGate(missionById("jwst"))).toBe("open");
  });
});

describe("check times", () => {
  const now = new Date(2026, 9, 16, 15, 0).getTime();

  it("shows a check made today as a clock time and an older one with its date", () => {
    expect(clockText(new Date(2026, 9, 16, 9, 5).getTime())).toBe("09:05");
    expect(checkedText(new Date(2026, 9, 16, 10, 42).getTime(), now)).toBe("10:42 today");
    expect(checkedText(new Date(2026, 9, 15, 23, 59).getTime(), now)).toBe("2026-10-15 23:59");
  });
});

describe("moreMenuView", () => {
  const now = new Date(2026, 9, 16, 15, 0).getTime();
  const at = new Date(2026, 9, 16, 10, 42).getTime();
  const byId = (view: ReturnType<typeof moreMenuView>) => Object.fromEntries([...view.enabled, ...view.disabled, ...view.notServed].map((e) => [e.id, e]));

  it("lists the offers first and the disabled missions with their reasons, and offers Check again only where MAST may deploy later", () => {
    const view = moreMenuView(MISSIONS, {}, "jwst", now);
    expect(view.enabled.map((e) => [e.id, e.reason, e.check])).toEqual([
      ["iue", "search and metadata; no preview images at MAST", null],
      ["classy", "search and metadata; no preview images at MAST", null],
      ["ullyses", "search and metadata; no preview images at MAST", null],
      ["roman_cgi", "search, metadata and downloads; no preview images at MAST", null],
    ]);
    expect(byId(view).roman_cgi.note).toBe("products open as plain FITS images, without coronagraphic processing (checked 2026-12-18)");
    for (const id of ["iue", "classy", "ullyses"]) expect(byId(view)[id].note).toBeNull();
    expect(view.disabled).toEqual([]);
    expect(view.notServed.map((e) => [e.id, e.check])).toEqual([
      ["roman_spectra", "idle"],
      ["tess", "idle"],
      ["multi_mission", "idle"],
    ]);
    expect(byId(view).tess.reason).toBe("not deployed by MAST (HTTP 404, checked 2026-10-16)");
    expect(byId(view).tess.note).toBeNull();
  });

  it("marks the current mission", () => {
    const view = moreMenuView(MISSIONS, {}, "classy", now);
    expect(byId(view).classy.current).toBe(true);
    expect(byId(view).iue.current).toBe(false);
  });

  it("shows a check in flight, the time of a finished check and why a check failed", () => {
    const network: MastError = { code: "mast_network", message: "connection refused", context: {} };
    const view = moreMenuView(
      MISSIONS,
      { tess: { stage: "checking", at, error: null }, multi_mission: { stage: "done", at, error: null }, roman_spectra: { stage: "failed", at, error: network } },
      "jwst",
      now,
    );
    const entries = byId(view);
    expect(entries.tess.check).toBe("checking");
    expect(entries.multi_mission).toMatchObject({ check: "idle", reason: "not deployed by MAST (HTTP 404, checked 10:42 today)", note: null });
    expect(entries.roman_spectra).toMatchObject({ check: "idle", reason: "not deployed by MAST (HTTP 404, checked 2026-10-16)", note: "Could not check again (network)" });
  });

  it("moves a mission MAST serves again to the offers", () => {
    const probed: MastMission[] = MISSIONS.map((m) => (m.id === "tess" ? { ...m, availability: "open", capabilities: { search: true, images: false, products: false } } : m));
    const view = moreMenuView(probed, { tess: { stage: "done", at, error: null } }, "jwst", now);
    expect(view.enabled.map((e) => e.id)).toEqual(["iue", "classy", "ullyses", "roman_cgi", "tess"]);
    expect(byId(view).tess.check).toBeNull();
  });
});

describe("notDeployedView", () => {
  const now = new Date(2026, 9, 16, 15, 0).getTime();

  it("names the mission and the API MAST does not serve, with the time of the last check", () => {
    expect(notDeployedView({ label: "TESS", operation: "search/tess/api/v0.1/search", at: new Date(2026, 9, 16, 10, 42).getTime(), status: 404, checkedOn: "2026-10-16", now })).toEqual({
      title: "MAST does not serve the TESS Mission Search API right now",
      text: "Checked 10:42 today (HTTP 404). AstroBurst will show it once MAST deploys it.",
    });
  });

  it("falls back to the date of the capability matrix and to the Mission Search API", () => {
    expect(notDeployedView({ label: "Roman Spectra", at: null, status: null, checkedOn: "2026-10-16", now })).toEqual({
      title: "MAST does not serve the Roman Spectra Mission Search API right now",
      text: "Checked 2026-10-16 (HTTP 404). AstroBurst will show it once MAST deploys it.",
    });
  });
});
