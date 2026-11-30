import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { PreviewProvider } from "../../../context/PreviewContext";
import { CompositeProvider } from "../../../context/CompositeContext";
import CompareView from "../CompareView";
import type { ProcessedFile } from "../../../shared/types";

function selected(header: Record<string, string> | null): ProcessedFile {
  const path = "C:/data/jw02739_f444w_i2d.fits";
  return {
    id: "i2d",
    name: "jw02739_f444w_i2d.fits",
    path,
    sourcePath: path,
    imageRef: null,
    size: 1,
    status: "done",
    result: { png_path: `${path}.png`, previewUrl: "asset://i2d.png", dimensions: [64, 48], elapsed_ms: 1, is_rgb: false, header },
    error: null,
    startedAt: null,
    finishedAt: null,
  };
}

function render(file: ProcessedFile | null): string {
  const view = createElement(CompareView, { originalUrl: "asset://before.png", resultUrl: "asset://after.png" });
  const preview = createElement(PreviewProvider, { file, doneFiles: file ? [file] : [], children: view });
  return renderToStaticMarkup(createElement(CompositeProvider, { children: preview }));
}

const imagesOf = (html: string) => [...html.matchAll(/<img [^>]*>/g)].map(([tag]) => tag);

describe("before and after preview of the processing tools", () => {
  it("mirrors both stored previews of a standard FITS image, so they look like the viewer (row 0 at the bottom)", () => {
    const images = imagesOf(render(selected({ TELESCOP: "JWST" })));
    expect(images).toHaveLength(2);
    for (const img of images) expect(img).toContain("transform:scaleY(-1)");
  });

  it("shows the previews of a ROWORDER = 'TOP-DOWN' file as stored, as in 0.9.x", () => {
    for (const img of imagesOf(render(selected({ ROWORDER: "TOP-DOWN" })))) expect(img).not.toContain("scaleY(-1)");
  });

  it("treats a preview with no selected file as a standard image", () => {
    for (const img of imagesOf(render(null))) expect(img).toContain("transform:scaleY(-1)");
  });
});
