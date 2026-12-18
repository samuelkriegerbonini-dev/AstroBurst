import { describe, it, expect } from "vitest";
import type { StackCompanionPlanes } from "../../shared/types/stacking";
import {
  companionPlanesLine,
  displaysFileGrid,
  drizzleOutputName,
  drizzleViewOutput,
  frameStem,
  framesLabel,
  otherGridHint,
  parksWizardComposite,
  pipelineInitialChoice,
  pipelineOutputName,
  pipelineViewOutput,
  resultsForRecipients,
  showsOutput,
  sourceLabel,
  stackedLights,
  stackOutputName,
  stackViewOutput,
  toDims,
} from "../stackingOutputs";
import type { ProcessedResult } from "../../shared/types/preview";
import type { DrizzleRgbResult, PipelineMasterOutput, PipelineResult } from "../../shared/types/stacking";

function result(fitsPath: string | null, previewUrl: string | null): ProcessedResult {
  return { fitsPath, previewUrl, dimensions: null, label: "x", kind: "stacking", inputPath: "/in/a.fits" };
}

describe("frameStem", () => {
  it("strips the directory and the extension, including a compression suffix", () => {
    expect(frameStem("C:\\data\\night1\\Ha_001.fits")).toBe("Ha_001");
    expect(frameStem("/data/OIII_002.fits.fz")).toBe("OIII_002");
    expect(frameStem("/data/lum.fit.gz")).toBe("lum");
  });

  it("replaces characters that are unsafe in a file name and never returns an empty stem", () => {
    expect(frameStem("/data/M 42 light #1.fits")).toBe("M_42_light_1");
    expect(frameStem("/data/.fits")).toBe("frame");
  });
});

describe("stackOutputName", () => {
  const t1 = new Date(2026, 8, 23, 14, 25, 30, 123);
  const t2 = new Date(2026, 8, 23, 14, 25, 30, 456);

  it("never falls back to the fixed name that made every stack overwrite the previous one", () => {
    expect(stackOutputName("/subs/Ha_001.fits", 20, t1)).not.toBe("stacked");
  });

  it("names the stack after its first frame, the frame count and the run time", () => {
    expect(stackOutputName("/subs/Ha_001.fits", 20, t1)).toBe("Ha_001_stack20_20260923-142530-123");
  });

  it("gives different names to stacks of different frames and to reruns of the same frames", () => {
    const ha = stackOutputName("/subs/Ha_001.fits", 20, t1);
    const oiii = stackOutputName("/subs/OIII_001.fits", 20, t1);
    const rerun = stackOutputName("/subs/Ha_001.fits", 20, t2);
    expect(new Set([ha, oiii, rerun]).size).toBe(3);
  });
});

describe("drizzleOutputName", () => {
  const t1 = new Date(2026, 9, 30, 10, 15, 0, 7);
  const t2 = new Date(2026, 9, 30, 10, 15, 0, 8);

  it("names a mono drizzle after its first frame, the frame count and the run time, never the backend's fixed 'drizzled'", () => {
    expect(drizzleOutputName("C:/sx13/frame_0001.fits", 6, t1)).toBe("frame_0001_drizzle6_20261030-101500-007");
    expect(drizzleOutputName("C:/sx13/frame_0001.fits", 6, t1)).not.toBe("drizzled");
  });

  it("gives a rerun of the same frames a new name", () => {
    expect(drizzleOutputName("C:/sx13/frame_0001.fits", 6, t2)).not.toBe(drizzleOutputName("C:/sx13/frame_0001.fits", 6, t1));
  });
});

describe("framesLabel", () => {
  it("says how many frames the result was computed from", () => {
    expect(framesLabel("Stack", 12)).toBe("Stack · 12 frames");
    expect(framesLabel("Drizzle RGB", 1)).toBe("Drizzle RGB · 1 frame");
  });
});

describe("sourceLabel", () => {
  it("keeps the bare label when the source is the displayed file, ignoring case and slashes", () => {
    expect(sourceLabel("Calibrated", "C:\\Data\\light_001.fits", "c:/data/light_001.fits")).toBe("Calibrated");
  });

  it("names the source frame when the result was computed from another file", () => {
    expect(sourceLabel("Calibrated", "/data/light_002.fits", "/data/light_001.fits")).toBe("Calibrated · light_002.fits");
  });
});

describe("resultsForRecipients", () => {
  const light1 = { key: "1|/data/light_001.fits", path: "/data/light_001.fits" };
  const light2 = { key: "2|/data/light_002.fits", path: "/data/light_002.fits" };
  const calibrated2 = {
    fitsPath: "/out/light_002_calibrated.fits",
    previewUrl: "asset://out/light_002_calibrated.png",
    dimensions: [640, 480] as [number, number],
    kind: "stacking" as const,
    inputPath: light2.path,
  };
  const calibratedLabel = (path: string) => sourceLabel("Calibrated", light2.path, path);
  const labels = (planned: { key: string; result: ProcessedResult }[]) =>
    Object.fromEntries(planned.map((p) => [p.key, p.result.label]));

  it("labels another file that shows the same output against that file, not against the run target", () => {
    const planned = resultsForRecipients(light2, [light1], calibrated2, calibratedLabel);
    expect(labels(planned)).toEqual({
      [light2.key]: "Calibrated",
      [light1.key]: "Calibrated · light_002.fits",
    });
  });

  it("does not make the source file name itself as a foreign source when the run target is another file", () => {
    const planned = resultsForRecipients(light1, [light2], calibrated2, calibratedLabel);
    expect(labels(planned)).toEqual({
      [light1.key]: "Calibrated · light_002.fits",
      [light2.key]: "Calibrated",
    });
  });

  it("publishes to the run target first and only once, with the output fields unchanged", () => {
    const planned = resultsForRecipients(light2, [light2, light1], calibrated2, calibratedLabel);
    expect(planned.map((p) => p.key)).toEqual([light2.key, light1.key]);
    for (const p of planned) expect({ ...p.result, label: undefined }).toEqual({ ...calibrated2, label: undefined });
  });

  it("gives every recipient the same label when the label does not depend on the file", () => {
    const planned = resultsForRecipients(light1, [light2], { ...calibrated2, inputPath: light1.path }, () => framesLabel("Stack", 12));
    expect(new Set(planned.map((p) => p.result.label))).toEqual(new Set(["Stack · 12 frames"]));
  });
});

describe("displaysFileGrid", () => {
  const stack = { kind: "stacking" as const, inputPath: "/d/frame_01.fits" };

  it("rejects a stack referenced to another frame as the file's pixel grid", () => {
    expect(displaysFileGrid(stack, "/d/frame_08.fits")).toBe(false);
  });

  it("accepts a stack whose reference is the viewed frame, including Windows separators", () => {
    expect(displaysFileGrid(stack, "/d/frame_01.fits")).toBe(true);
    expect(displaysFileGrid({ ...stack, inputPath: "\\d\\frame_01.fits" }, "/d/frame_01.fits")).toBe(true);
  });

  it("rejects a calibrated frame of another science file", () => {
    expect(displaysFileGrid({ kind: "stacking", inputPath: "/d/frame_03.fits" }, "/d/frame_08.fits")).toBe(false);
  });

  it("accepts the unprocessed file and geometry-preserving processing steps", () => {
    expect(displaysFileGrid(null, "/d/frame_08.fits")).toBe(true);
    expect(displaysFileGrid({ kind: "processing", inputPath: "/o/frame_08_bg.fits" }, "/d/frame_08.fits")).toBe(true);
  });

  it("tells the user that a reset alone leaves Points drawn on the stack in the stack's grid", () => {
    const hint = otherGridHint("Stack · 8 frames");
    expect(hint).toContain("Stack · 8 frames");
    expect(hint).toContain("stay in that grid after a reset");
    expect(hint).toMatch(/reset the preview, then place the Points on this frame before measuring/);
    expect(hint).not.toMatch(/Reset the preview to measure/);
    expect(otherGridHint(null)).toContain("The preview shows a result");
  });
});

describe("toDims", () => {
  it("accepts a positive width and height pair only", () => {
    expect(toDims([640, 480])).toEqual([640, 480]);
    expect(toDims([0, 480])).toBeNull();
    expect(toDims([640])).toBeNull();
    expect(toDims(undefined)).toBeNull();
  });
});

describe("showsOutput", () => {
  it("matches a record that shows the same FITS output, ignoring case and slashes", () => {
    const shown = result("C:\\out\\A_cosmetic.fits", "asset://A_cosmetic.png?v=3");
    expect(showsOutput(shown, result("c:/out/A_cosmetic.fits", "asset://A_cosmetic.png"))).toBe(true);
  });

  it("does not match a different FITS output", () => {
    expect(showsOutput(result("/out/A_cosmetic.fits", null), result("/out/B_cosmetic.fits", null))).toBe(false);
  });

  it("does not compare a FITS result with a PNG-only result", () => {
    expect(showsOutput(result(null, "asset://out/x.png?v=1"), result("/out/x.fits", "asset://out/x.png"))).toBe(false);
  });

  it("matches PNG-only results by the image URL without its version query", () => {
    const shown = result(null, "asset://out/drizzle_rgb.png?v=7");
    expect(showsOutput(shown, result(null, "asset://out/drizzle_rgb.png"))).toBe(true);
    expect(showsOutput(shown, result(null, "asset://out/other.png"))).toBe(false);
  });

  it("is false when nothing is shown", () => {
    expect(showsOutput(null, result("/out/x.fits", null))).toBe(false);
    expect(showsOutput(undefined, result("/out/x.fits", null))).toBe(false);
  });
});

describe("pipelineOutputName", () => {
  const t1 = new Date(2026, 8, 23, 14, 25, 30, 123);
  const t2 = new Date(2026, 8, 23, 14, 25, 30, 456);

  it("names the pipeline outputs after the first light, the light count and the run time", () => {
    expect(pipelineOutputName("C:\\subs\\673nmos.fits", 3, t1)).toBe("673nmos_pipeline3_20260923-142530-123");
  });

  it("never reuses the name of a stack of the same frames or of an earlier pipeline run", () => {
    const pipeline = pipelineOutputName("/subs/673nmos.fits", 3, t1);
    const stack = stackOutputName("/subs/673nmos.fits", 3, t1);
    const rerun = pipelineOutputName("/subs/673nmos.fits", 3, t2);
    expect(new Set([pipeline, stack, rerun]).size).toBe(3);
  });
});

function master(label: string, firstLight: string): PipelineMasterOutput {
  return {
    label,
    png_path: `/out/run_${label}.png`,
    fits_path: `/out/run_${label}.fits`,
    dimensions: [1600, 1500],
    input_path: firstLight,
    previewUrl: `asset://out/run_${label}.png`,
  };
}

function channelStats(label: string, lights: number) {
  return { label, lights_input: lights, mean: 1, stddev: 1 };
}

function pipelineRun(overrides: Partial<PipelineResult> = {}): PipelineResult {
  return {
    stats: {
      darks_combined: 0,
      flats_combined: 0,
      bias_combined: 0,
      channels: [channelStats("G", 2), channelStats("R", 1), channelStats("B", 3)],
    },
    channel_previews: ["G", "R", "B"].map((label) => ({ label, pixels_b64: "", width: 800, height: 750 })),
    rgb_preview: "AAAA",
    masters: [master("G", "/subs/656nmos.fits"), master("R", "/subs/673nmos.fits"), master("B", "/subs/502nmos.fits")],
    rgb_png_path: "/out/run_rgb.png",
    rgb_dimensions: [800, 750],
    rgbPreviewUrl: "asset://out/run_rgb.png",
    ...overrides,
  };
}

describe("pipelineViewOutput", () => {
  it("shows the RGB as a PNG-only stacking result with the size of the RGB the run composed, on the R channel's first light, counting every light", () => {
    expect(pipelineViewOutput(pipelineRun(), "RGB")).toEqual({
      output: {
        fitsPath: null,
        previewUrl: "asset://out/run_rgb.png",
        dimensions: [1600, 1500],
        kind: "stacking",
        inputPath: "/subs/673nmos.fits",
      },
      label: "Pipeline RGB · 6 frames",
    });
  });

  it("publishes the masters' size, not the size of the strided RGB PNG, for an RGB above the preview limit", () => {
    const big = (label: string, light: string) => ({ ...master(label, light), dimensions: [4144, 2822] as [number, number] });
    const run = pipelineRun({
      masters: [big("R", "/subs/r_1.fits"), big("G", "/subs/g_1.fits"), big("B", "/subs/b_1.fits")],
      rgb_dimensions: [1382, 941],
    });
    expect(pipelineViewOutput(run, "RGB")?.output.dimensions).toEqual([4144, 2822]);
  });

  it("publishes the size the RGB is cropped to when the channel masters differ in size", () => {
    const sized = (label: string, dims: [number, number]) => ({ ...master(label, `/subs/${label}_1.fits`), dimensions: dims });
    const run = pipelineRun({ masters: [sized("R", [3000, 2500]), sized("G", [2900, 2600]), sized("B", [3100, 2400])], rgb_dimensions: [1450, 1200] });
    expect(pipelineViewOutput(run, "RGB")?.output.dimensions).toEqual([2900, 2400]);
  });

  it("falls back to the size the run reported, never the input size, when a channel master is missing", () => {
    const run = (rgb_dimensions: PipelineResult["rgb_dimensions"]) =>
      pipelineRun({ masters: [master("G", "/subs/656nmos.fits"), master("B", "/subs/502nmos.fits")], rgb_dimensions });
    expect(pipelineViewOutput(run([800, 750]), "RGB")?.output.dimensions).toEqual([800, 750]);
    expect(pipelineViewOutput(run(null), "RGB")?.output.dimensions).toBeNull();
    expect(pipelineViewOutput(run(undefined), "RGB")?.output.dimensions).toBeNull();
  });

  it("names a narrowband composite after its palette, on its red plane's first light, never on a lane it left out", () => {
    const sized = (label: string, dims: [number, number]) => ({ ...master(label, `/subs/${label.toLowerCase()}_1.fits`), dimensions: dims });
    const run = pipelineRun({
      rgb_palette: "SHO",
      stats: { darks_combined: 0, flats_combined: 0, bias_combined: 0, channels: [channelStats("L", 5), channelStats("Ha", 4), channelStats("OIII", 3), channelStats("SII", 2)] },
      masters: [sized("L", [2000, 1800]), sized("Ha", [1600, 1500]), sized("OIII", [1590, 1500]), sized("SII", [1600, 1490])],
    });
    expect(pipelineViewOutput(run, "RGB")).toEqual({
      output: { fitsPath: null, previewUrl: "asset://out/run_rgb.png", dimensions: [1590, 1490], kind: "stacking", inputPath: "/subs/sii_1.fits" },
      label: "Pipeline SHO · 9 frames",
    });
  });

  it("counts the OIII lane of an HOO composite once", () => {
    const run = pipelineRun({
      rgb_palette: "HOO",
      stats: { darks_combined: 0, flats_combined: 0, bias_combined: 0, channels: [channelStats("Ha", 3), channelStats("OIII", 5)] },
      masters: [master("Ha", "/subs/ha_1.fits"), master("OIII", "/subs/oiii_1.fits")],
    });
    expect(pipelineViewOutput(run, "RGB")?.label).toBe("Pipeline HOO · 8 frames");
    expect(pipelineViewOutput(run, "RGB")?.output.inputPath).toBe("/subs/ha_1.fits");
  });

  it("counts the lanes of an RGB composite and the L lane only when the run applied it as luminance", () => {
    const channels = [channelStats("L", 5), channelStats("R", 1), channelStats("G", 2), channelStats("B", 3), channelStats("Ha", 4)];
    const rgbMasters = [master("R", "/subs/r_1.fits"), master("G", "/subs/g_1.fits"), master("B", "/subs/b_1.fits"), master("Ha", "/subs/ha_1.fits")];
    const run = (lumDims: [number, number] | null) =>
      pipelineRun({
        rgb_palette: "RGB",
        stats: { darks_combined: 0, flats_combined: 0, bias_combined: 0, channels },
        masters: lumDims ? [{ ...master("L", "/subs/l_1.fits"), dimensions: lumDims }, ...rgbMasters] : rgbMasters,
      });
    expect(pipelineViewOutput(run(null), "RGB")?.label).toBe("Pipeline RGB · 6 frames");
    expect(pipelineViewOutput(run([1600, 1500]), "RGB")?.label).toBe("Pipeline RGB · 11 frames");
    expect(pipelineViewOutput(run([3200, 3000]), "RGB")?.label).toBe("Pipeline RGB · 6 frames");
    expect(pipelineViewOutput(run([1600, 1500]), "RGB")?.output.inputPath).toBe("/subs/r_1.fits");
  });

  it("has nothing to show when no plane of the composite has a master, rather than the first master's light", () => {
    const run = pipelineRun({ rgb_palette: "SHO", masters: [master("L", "/subs/l_1.fits")] });
    expect(pipelineViewOutput(run, "RGB")).toBeNull();
  });

  it("shows a channel as its master FITS, with the master's full size and the channel's first light", () => {
    expect(pipelineViewOutput(pipelineRun(), "B")).toEqual({
      output: {
        fitsPath: "/out/run_B.fits",
        previewUrl: "asset://out/run_B.png",
        dimensions: [1600, 1500],
        kind: "stacking",
        inputPath: "/subs/502nmos.fits",
      },
      label: "Pipeline B · 3 frames",
    });
    expect(pipelineViewOutput(pipelineRun(), "R")?.label).toBe("Pipeline R · 1 frame");
  });

  it("counts only the lights that went into the stack when alignment left some out", () => {
    const leftOut = { ...channelStats("G", 3), excluded_frames: [2] };
    const run = pipelineRun({
      stats: { darks_combined: 0, flats_combined: 0, bias_combined: 0, channels: [leftOut, channelStats("R", 1), channelStats("B", 3)] },
    });
    expect(stackedLights(leftOut)).toBe(2);
    expect(stackedLights(channelStats("R", 1))).toBe(1);
    expect(pipelineViewOutput(run, "G")?.label).toBe("Pipeline G · 2 frames");
    expect(pipelineViewOutput(run, "RGB")?.label).toBe("Pipeline RGB · 6 frames");
  });

  it("has nothing to show for a channel the run did not build or an RGB it did not write", () => {
    expect(pipelineViewOutput(pipelineRun(), "L")).toBeNull();
    expect(pipelineViewOutput(pipelineRun({ rgb_png_path: null, rgbPreviewUrl: undefined }), "RGB")).toBeNull();
    expect(pipelineViewOutput(pipelineRun({ masters: undefined }), "G")).toBeNull();
  });
});

function drizzleRun(overrides: Partial<DrizzleRgbResult> = {}): DrizzleRgbResult {
  return {
    png_path: "/out/drizzle_rgb_1.png",
    fits_path: null,
    previewUrl: "asset://out/drizzle_rgb_1.png",
    dimensions: [2048, 1536],
    output_dims: [2048, 1536],
    input_dims: [1024, 768],
    frame_count_r: 2,
    frame_count_g: 3,
    frame_count_b: 1,
    rejected_pixels: 0,
    scale: 2,
    elapsed_ms: 1,
    ...overrides,
  };
}

describe("drizzleViewOutput", () => {
  const inputs = ["/subs/r_1.fits", "/subs/r_2.fits", "/subs/g_1.fits"];

  it("publishes the PNG-only result with the drizzled output size, not the input size, on the first input", () => {
    expect(drizzleViewOutput(drizzleRun(), inputs, "/subs/g_2.fits")).toEqual({
      output: {
        fitsPath: null,
        previewUrl: "asset://out/drizzle_rgb_1.png",
        dimensions: [2048, 1536],
        kind: "stacking",
        inputPath: "/subs/r_1.fits",
      },
      label: "Drizzle RGB · 6 frames",
    });
  });

  it("falls back to the run target for the reference and to the input count for the label", () => {
    const view = drizzleViewOutput(drizzleRun({ frame_count_r: 0, frame_count_g: 0, frame_count_b: 0 }), [], "/subs/g_2.fits");
    expect(view.output.inputPath).toBe("/subs/g_2.fits");
    expect(view.label).toBe("Drizzle RGB · 0 frames");
    expect(drizzleViewOutput(drizzleRun({ frame_count_r: 0, frame_count_g: 0, frame_count_b: 0 }), inputs, "/x.fits").label).toBe("Drizzle RGB · 3 frames");
  });

  it("publishes no size when the output size is not a positive pair", () => {
    expect(drizzleViewOutput(drizzleRun({ output_dims: [0, 0] }), inputs, "/x.fits").output.dimensions).toBeNull();
  });
});

describe("stackViewOutput", () => {
  it("publishes a mono drizzle as a stack does: its FITS at its own size on the first input, named after the filter", () => {
    const reply = { png_path: "/out/ha_drizzle3.png", fits_path: "/out/ha_drizzle3.fits", previewUrl: "asset://out/ha_drizzle3.png", dimensions: [3200, 3000] as [number, number], frame_count: 3, scale: 2, elapsed_ms: 5 };
    expect(stackViewOutput(reply, ["/subs/ha_1.fits", "/subs/ha_2.fits", "/subs/ha_3.fits"], "/subs/r_1.fits", "Drizzle Ha (mono)")).toEqual({
      output: { fitsPath: "/out/ha_drizzle3.fits", previewUrl: "asset://out/ha_drizzle3.png", dimensions: [3200, 3000], kind: "stacking", inputPath: "/subs/ha_1.fits" },
      label: "Drizzle Ha (mono) · 3 frames",
    });
  });

  it("falls back to the run target for the reference and to the input count for the label", () => {
    expect(stackViewOutput({ png_path: "/out/s.png", dimensions: [0, 0], elapsed_ms: 1 }, [], "/subs/r_1.fits", "Stack")).toEqual({
      output: { fitsPath: null, previewUrl: null, dimensions: null, kind: "stacking", inputPath: "/subs/r_1.fits" },
      label: "Stack · 0 frames",
    });
  });
});

describe("pipelineInitialChoice", () => {
  it("shows the RGB after a run that composed one", () => {
    expect(pipelineInitialChoice(pipelineRun())).toBe("RGB");
  });

  it("shows the first channel when no RGB was composed, and nothing when no channel was built", () => {
    expect(pipelineInitialChoice(pipelineRun({ rgb_preview: undefined, rgb_png_path: null, rgbPreviewUrl: undefined }))).toBe("G");
    expect(pipelineInitialChoice(pipelineRun({ rgb_preview: undefined, channel_previews: [] }))).toBeNull();
  });
});

describe("parksWizardComposite", () => {
  const onScreen = { targetKey: "1|/d/673nmos.fits", currentKey: "1|/d/673nmos.fits", wizardCompositeOnScreen: true, wizardCompositeReady: true };

  it("parks a finished wizard composite that would hide an output published to the file on screen", () => {
    expect(parksWizardComposite(onScreen)).toBe(true);
  });

  it("leaves the composite on screen when the output goes to another file", () => {
    expect(parksWizardComposite({ ...onScreen, currentKey: "2|/d/656nmos.fits" })).toBe(false);
    expect(parksWizardComposite({ ...onScreen, currentKey: null })).toBe(false);
  });

  it("does nothing when no wizard composite is on screen", () => {
    expect(parksWizardComposite({ ...onScreen, wizardCompositeOnScreen: false })).toBe(false);
  });

  it("does not park a composite the wizard has not finished building", () => {
    expect(parksWizardComposite({ ...onScreen, wizardCompositeReady: false })).toBe(false);
  });
});

describe("companionPlanesLine", () => {
  const planes = (over: Partial<StackCompanionPlanes> = {}): StackCompanionPlanes => ({
    error_extension: "ERR",
    weight_extension: "WHT",
    weight_kind: "frames",
    dq_frames: 4,
    error_frames: 4,
    weight_frames: 0,
    excluded_pixels: 12,
    ...over,
  });

  it("says nothing for frames without companion planes", () => {
    expect(companionPlanesLine(null)).toBeNull();
    expect(companionPlanesLine(undefined)).toBeNull();
  });

  it("names the extensions, what WHT counts, the pixels DQ left out and the frames with each plane", () => {
    expect(companionPlanesLine(planes())).toBe(
      "ERR and WHT extensions written (WHT: frames per pixel). 12 flagged pixels left out; DQ planes in 4 frames, error planes in 4, weight planes in 0.",
    );
  });

  it("says when only WHT was written and points to the warnings", () => {
    expect(companionPlanesLine(planes({ error_extension: null, weight_kind: "weights", error_frames: 2, excluded_pixels: 1 }))).toBe(
      "WHT extension written (WHT: sum of frame weights), no ERR (see warnings). 1 flagged pixel left out; DQ planes in 4 frames, error planes in 2, weight planes in 0.",
    );
  });

  it("says when neither extension was written", () => {
    expect(companionPlanesLine(planes({ error_extension: null, weight_extension: null, weight_kind: "mixed", excluded_pixels: 1234567 }))).toBe(
      "No ERR or WHT extension written (see warnings). 1,234,567 flagged pixels left out; DQ planes in 4 frames, error planes in 4, weight planes in 0.",
    );
  });

  it("describes every weight kind of WHTTYPE", () => {
    const kinds: [StackCompanionPlanes["weight_kind"], string][] = [
      ["frames", "frames per pixel"],
      ["weights", "sum of frame weights"],
      ["ivar", "sum of inverse variances"],
      ["weights_ivar", "sum of frame weight times inverse variance"],
      ["overlap", "sum of drop overlap areas"],
      ["overlap_ivar", "sum of drop overlap times inverse variance"],
      ["relative", "sum of relative weights"],
      ["weights_relative", "sum of frame weight times relative weight"],
      ["overlap_relative", "sum of drop overlap times relative weight"],
      ["mixed", "differs between channels"],
    ];
    for (const [kind, text] of kinds) expect(companionPlanesLine(planes({ weight_kind: kind }))).toContain(`(WHT: ${text})`);
  });

  it("counts the WHT planes of frames that carry one", () => {
    expect(companionPlanesLine(planes({ weight_kind: "relative", dq_frames: 2, error_frames: 2, weight_frames: 2, excluded_pixels: 18 }))).toBe(
      "ERR and WHT extensions written (WHT: sum of relative weights). 18 flagged pixels left out; DQ planes in 2 frames, error planes in 2, weight planes in 2.",
    );
  });

  it("says frame, not frames, when one frame has a DQ plane", () => {
    expect(companionPlanesLine(planes({ dq_frames: 1, error_frames: 1, weight_frames: 1 }))).toBe(
      "ERR and WHT extensions written (WHT: frames per pixel). 12 flagged pixels left out; DQ planes in 1 frame, error planes in 1, weight planes in 1.",
    );
  });

  it("keeps frames for no frame and for several frames with a DQ plane", () => {
    expect(companionPlanesLine(planes({ dq_frames: 0 }))).toContain("DQ planes in 0 frames, error planes in 4");
    expect(companionPlanesLine(planes({ dq_frames: 3 }))).toContain("DQ planes in 3 frames, error planes in 4");
  });
});
