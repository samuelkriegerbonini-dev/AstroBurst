import { describe, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ChannelFile } from "../SmartChannelMapper";
import type { ProcessedFile } from "../../../shared/types";

const captured = vi.hoisted(() => ({ files: [] as ChannelFile[] }));

vi.mock("../SmartChannelMapper", () => ({
  default: (props: { files: ChannelFile[] }) => {
    captured.files = props.files;
    return null;
  },
}));
vi.mock("../../../hooks/useProgress", () => ({
  useProgress: () => ({ active: false, percent: 0, stage: "", reset: () => {} }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../../../services/stacking", () => ({ calibrate: vi.fn(), runCalibrationPipeline: vi.fn() }));
vi.mock("../../../infrastructure/tauri", () => ({ getOutputDir: vi.fn() }));

import CalibrationPanel from "../../stacking/CalibrationPanel";

type Mapper = typeof import("../SmartChannelMapper");
const actualMapper = () => vi.importActual<Mapper>("../SmartChannelMapper");

function light(rowOrder?: ChannelFile["rowOrder"]): ChannelFile {
  return { id: "l1", path: "C:/m31/light_001.fits", name: "light_001.fits", previewUrl: "asset://light_001.png", frameKind: "light", rowOrder };
}

async function scienceThumb(file: ChannelFile): Promise<string> {
  const { default: SmartChannelMapper } = await actualMapper();
  const html = renderToStaticMarkup(createElement(SmartChannelMapper, {
    mode: "calibration",
    files: [file],
    calibAssignment: { science: file, bias: [], dark: [], flat: [], flatdark: [] },
    onCalibAssignmentChange: vi.fn(),
  }));
  const thumbs = [...html.matchAll(/<img [^>]*class="ab-channel-thumb"[^>]*>/g)].map(([tag]) => tag);
  expect(thumbs).toHaveLength(1);
  return thumbs[0];
}

function processed(name: string, header: Record<string, string>): ProcessedFile {
  return {
    id: name,
    name,
    path: `C:/m31/${name}`,
    sourcePath: `C:/m31/${name}`,
    imageRef: null,
    size: 0,
    status: "done",
    result: { header, previewUrl: `asset://${name}.png` } as ProcessedFile["result"],
    error: null,
    startedAt: null,
    finishedAt: null,
  };
}

describe("channel thumbnails of the mapper", () => {
  it("mirrors the stored preview of a standard FITS file, so row 0 is at the bottom as in the viewer", async () => {
    expect(await scienceThumb(light("bottom-up"))).toContain("transform:scaleY(-1)");
  });

  it("treats a file with no known row order as a standard FITS file", async () => {
    expect(await scienceThumb(light())).toContain("transform:scaleY(-1)");
  });

  it("shows the preview of a ROWORDER = 'TOP-DOWN' file as stored", async () => {
    expect(await scienceThumb(light("top-down"))).not.toContain("scaleY(-1)");
  });

  it("gets the row order of each file from its header in the Calibrate tab", () => {
    renderToStaticMarkup(createElement(CalibrationPanel, {
      files: [processed("light_001.fits", { IMAGETYP: "LIGHT" }), processed("light_002.fits", { IMAGETYP: "LIGHT", ROWORDER: "TOP-DOWN" })],
    }));
    expect(captured.files.map((file) => file.rowOrder)).toEqual(["bottom-up", "top-down"]);
  });
});
