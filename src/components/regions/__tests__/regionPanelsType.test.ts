import { describe, expect, it } from "vitest";
import regionsSource from "../RegionsPanel.tsx?raw";
import profilesSource from "../RegionProfilesPanel.tsx?raw";

function smallTypeLines(name: string, text: string): string[] {
  return text.split(/\r?\n/).flatMap((line, i) => (/text-\[[1-9]px\]/.test(line) && !/\buppercase\b/.test(line) ? [`${name}:${i + 1}: ${line.trim()}`] : []));
}

describe("region panels type size", () => {
  it("draws body text at 10 px or more and keeps 9 px only for uppercase labels", () => {
    expect([...smallTypeLines("RegionsPanel.tsx", regionsSource), ...smallTypeLines("RegionProfilesPanel.tsx", profilesSource)]).toEqual([]);
  });

  it("still has the uppercase labels of the profile panel at 9 px", () => {
    expect(profilesSource).toContain('const LABEL_CLASS = "text-[9px] text-zinc-500 uppercase";');
  });
});
