import { describe, expect, it } from "vitest";
import configSource from "../ConfigPanel.tsx?raw";
import catalogsSource from "../CatalogsSettings.tsx?raw";
import regionsSource from "../regions/RegionsPanel.tsx?raw";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import SectionHeader from "../ui/SectionHeader";

const SOURCES = { "ConfigPanel.tsx": configSource, "CatalogsSettings.tsx": catalogsSource, "regions/RegionsPanel.tsx": regionsSource };

describe("one section header style in the shell", () => {
  it("draws the section titles of Settings, Catalogs and Regions with ui/SectionHeader, not a hand-made uppercase heading", () => {
    for (const [name, text] of Object.entries(SOURCES)) {
      expect(text, name).toMatch(/<SectionHeader\b/);
      expect(text.match(/<h4 className="[^"]*uppercase/g) ?? [], name).toEqual([]);
    }
    expect(regionsSource).not.toContain('uppercase tracking-wider">Regions</span>');
  });

  it("keeps its bottom margin unless the caller gives another class", () => {
    const icon = createElement("span");
    expect(renderToStaticMarkup(createElement(SectionHeader, { icon, title: "Masks" }))).toMatch(/^<div class="flex items-center gap-2 mb-1">/);
    expect(renderToStaticMarkup(createElement(SectionHeader, { icon, title: "Regions", className: "min-w-0" }))).toMatch(/^<div class="flex items-center gap-2 min-w-0">/);
  });
});
