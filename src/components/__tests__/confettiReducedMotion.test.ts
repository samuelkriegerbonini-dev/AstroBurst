import { afterEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { hooks } from "../../test/hookRuntime";

vi.mock("react", async (importOriginal) => {
  const { reactWithFakeHooks } = await import("../../test/hookRuntime");
  return reactWithFakeHooks(await importOriginal());
});

import Confetti from "../Confetti";

const ConfettiView = (Confetti as unknown as { type: (props: { show: boolean }) => ReactNode }).type;

function showWith(reduceMotion: boolean): ReactNode {
  vi.stubGlobal("window", { matchMedia: (query: string) => ({ matches: reduceMotion && query === "(prefers-reduced-motion: reduce)" }) });
  hooks.mount();
  hooks.render(ConfettiView, { show: true });
  return hooks.render(ConfettiView, { show: true }) as ReactNode;
}

afterEach(() => {
  hooks.mount();
  vi.unstubAllGlobals();
});

describe("Confetti", () => {
  it("throws the particles when motion is allowed", () => {
    expect(showWith(false)).not.toBeNull();
  });

  it("shows nothing when the system asks for reduced motion, instead of particles frozen on screen", () => {
    expect(showWith(true)).toBeNull();
  });
});
