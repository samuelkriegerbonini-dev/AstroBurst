import { beforeEach, describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

const failing = vi.hoisted(() => ({ sources: [] as string[] }));

vi.mock("../../../hooks/useRasterFlip", () => ({
  useRasterFlip: (flip: string | undefined, src: string | null | undefined) => {
    const failed = failing.sources.some((name) => (src ?? "").includes(name));
    return { transform: failed ? undefined : flip, onError: () => {}, failed };
  },
}));

import { PreviewProvider } from "../../../context/PreviewContext";
import { CompositeProvider } from "../../../context/CompositeContext";
import CompareView from "../CompareView";

function render(): string {
  const view = createElement(CompareView, {
    originalUrl: "asset://before.png",
    resultUrl: "asset://after.png",
    originalLabel: "Original",
    resultLabel: "Corrected",
  });
  const preview = createElement(PreviewProvider, { file: null, doneFiles: [], children: view });
  return renderToStaticMarkup(createElement(CompositeProvider, { children: preview }));
}

const pictures = (html: string) => [...html.matchAll(/<img [^>]*>/g)].map(([tag]) => tag);

describe("before and after preview when a picture cannot be loaded", () => {
  beforeEach(() => {
    failing.sources = [];
  });

  it("draws both pictures, the divider and the side labels while they load", () => {
    const html = render();
    expect(pictures(html)).toHaveLength(2);
    for (const tag of pictures(html)) expect(tag).not.toContain("display:none");
    expect(html).toContain("ab-compare-divider");
    expect(html).not.toContain("failed to load");
  });

  it("says which picture failed instead of drawing a broken picture over the other one", () => {
    failing.sources = ["after.png"];
    const html = render();
    expect(html).toContain("Corrected preview failed to load");
    expect(html).not.toContain("ab-compare-divider");
    expect(html).not.toContain("ab-compare-label");
  });

  it("keeps both pictures in the page, hidden, once one has failed, so the other can still report its own failure", () => {
    failing.sources = ["after.png"];
    const tags = pictures(render());
    expect(tags).toHaveLength(2);
    for (const tag of tags) expect(tag).toContain("display:none");
  });

  it("names both pictures in one sentence when neither loads", () => {
    failing.sources = ["before.png", "after.png"];
    const html = render();
    expect(html).toContain("Original and Corrected previews failed to load");
    expect(pictures(html)).toHaveLength(2);
    for (const tag of pictures(html)) expect(tag).toContain("display:none");
    expect(html).not.toContain("ab-compare-label");
  });

  it("keeps the heading that names the two sides", () => {
    failing.sources = ["before.png"];
    const html = render();
    expect(html).toContain("Original preview failed to load");
    expect(html).toMatch(/Original<!-- --> \/ <!-- -->Corrected|Original \/ Corrected/);
  });
});
