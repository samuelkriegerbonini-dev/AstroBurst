import { describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import FirstRun from "../FirstRun";
import { SUGGESTIONS } from "../logic/suggestions";

describe("first-run suggestions", () => {
  it("keeps the four image searches first and adds a time series, a 1D spectrum and an IFU cube", () => {
    expect(SUGGESTIONS.map((s) => s.id)).toEqual(["m16-webb", "p2739-webb", "m16-hubble", "lmc-roman", "p1366-tso", "p2072-x1d", "p1266-ifu", "betcar-cgi"]);
    expect(SUGGESTIONS.slice(4, 7).map((s) => [s.mission, s.text, s.preset])).toEqual([
      ["jwst", "1366", "tso"],
      ["jwst", "2072", "spectra_1d"],
      ["jwst", "1266", "ifu_cubes"],
    ]);
    for (const s of SUGGESTIONS.slice(0, 4)) expect(s.preset).toBeUndefined();
    expect(SUGGESTIONS.find((s) => s.mission === "jwst")?.preset).toBeUndefined();
  });

  it("offers a Roman search of the Large Magellanic Cloud by name", () => {
    const roman = SUGGESTIONS.filter((s) => s.mission === "roman");
    expect(roman).toEqual([{ id: "lmc-roman", label: "LMC, Roman WFI F213", mission: "roman", text: "LMC", filters: { instrument: "WFI", filter: "F213" } }]);
  });

  it("offers a Roman CGI search of bet Car, the named target whose file sets carry level 2 and 3 frames", () => {
    expect(SUGGESTIONS.filter((s) => s.mission === "roman_cgi")).toEqual([{ id: "betcar-cgi", label: "bet Car, Roman CGI level 3 sets", mission: "roman_cgi", text: "bet Car", filters: { level: "combined" } }]);
    const html = renderToStaticMarkup(createElement(FirstRun, { ctl: { runSuggestion: vi.fn(), searchAround: vi.fn() }, around: null }));
    expect(html).toContain('data-query="bet Car" data-mission="roman_cgi"');
    expect(html).toContain("JWST, HST, Roman, Roman CGI, IUE, CLASSY and ULLYSES need no account.");
  });

  it("marks the science chips with their preset", () => {
    const html = renderToStaticMarkup(createElement(FirstRun, { ctl: { runSuggestion: vi.fn(), searchAround: vi.fn() }, around: null }));
    expect(html.match(/data-testid="mast-suggestion"/g)).toHaveLength(8);
    expect(html).toContain('data-preset="tso"');
    expect(html).toContain('data-preset="spectra_1d"');
    expect(html).toContain('data-preset="ifu_cubes"');
    expect(html.match(/data-preset=/g)).toHaveLength(3);
    expect(html).toContain(">Programme 1366, Webb time series (WASP-39 b)<");
    expect(html).toContain('data-query="LMC" data-mission="roman"');
    expect(html).toContain(">LMC, Roman WFI F213<");
  });
});
