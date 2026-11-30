import { describe, it, expect, beforeEach, vi } from "vitest";

const { typedInvokeMock } = vi.hoisted(() => ({ typedInvokeMock: vi.fn() }));

vi.mock("../../infrastructure/tauri", () => ({ typedInvoke: typedInvokeMock }));

import { computeStatistics, computeStatisticsComposite } from "../statistics";

describe("zero rule of the statistics commands", () => {
  beforeEach(() => {
    typedInvokeMock.mockReset();
    typedInvokeMock.mockResolvedValue({});
  });

  it("sends the chosen rule to the single image command", async () => {
    await computeStatistics("C:/data/counts.fits", { zeroRule: "data" });
    expect(typedInvokeMock).toHaveBeenCalledWith("compute_statistics_cmd", {
      path: "C:/data/counts.fits",
      excludeDq: false,
      region: null,
      noise: false,
      zeroRule: "data",
    });
  });

  it("sends the chosen rule to the composite command", async () => {
    await computeStatisticsComposite(false, "C:/data/m31.fits", "padding");
    expect(typedInvokeMock).toHaveBeenCalledWith("compute_statistics_composite_cmd", { noise: false, path: "C:/data/m31.fits", zeroRule: "padding" });
  });

  it("leaves the rule to the backend default, auto, when none is given", async () => {
    await computeStatistics("C:/data/counts.fits");
    expect(typedInvokeMock.mock.calls[0][1]).not.toHaveProperty("zeroRule");
  });
});
