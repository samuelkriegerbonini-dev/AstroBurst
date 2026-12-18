import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const css = readFileSync(fileURLToPath(new URL("../index.css", import.meta.url)), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");

function blockAfter(text: string, open: number): string {
  let depth = 0;
  for (let i = open; i < text.length; i += 1) {
    if (text[i] === "{") depth += 1;
    if (text[i] === "}") {
      depth -= 1;
      if (depth === 0) return text.slice(open + 1, i);
    }
  }
  return "";
}

function keyframes(text: string): Map<string, Map<string, string>> {
  const out = new Map<string, Map<string, string>>();
  for (const m of text.matchAll(/@keyframes\s+([\w-]+)\s*\{/g)) {
    const body = blockAfter(text, m.index! + m[0].length - 1);
    const steps = new Map<string, string>();
    for (const step of body.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
      for (const selector of step[1].split(",")) steps.set(selector.trim(), step[2]);
    }
    out.set(m[1], steps);
  }
  return out;
}

function opacityIn(body: string | undefined): string | undefined {
  return body === undefined ? undefined : /(?:^|[;\s])opacity\s*:\s*([^;]+);?/.exec(body)?.[1].trim();
}

function firstStep(steps: Map<string, string>): string | undefined {
  return steps.get("from") ?? steps.get("0%");
}

function lastStep(steps: Map<string, string>): string | undefined {
  return steps.get("to") ?? steps.get("100%");
}

const frames = keyframes(css);
const entrances = [...frames]
  .filter(([, steps]) => opacityIn(firstStep(steps)) === "0" && opacityIn(lastStep(steps)) !== "0")
  .map(([name]) => name);

function animationsUsing(name: string): { selector: string; value: string }[] {
  const found: { selector: string; value: string }[] = [];
  const outside = css.replace(/@keyframes\s+[\w-]+\s*\{/g, (head) => head.replace("{", "<"));
  for (const m of outside.matchAll(/([^{}<]+)\{([^{}]*)\}/g)) {
    for (const d of m[2].matchAll(/(?:^|[;\s])animation\s*:\s*([^;]+);/g)) {
      if (d[1].split(/[\s,]+/).includes(name)) found.push({ selector: m[1].trim(), value: d[1].trim() });
    }
  }
  return found;
}

function opacityAfterEnd(animationClass: string, ownOpacity: string): string {
  const use = [...frames.keys()].flatMap(animationsUsing).find((a) => a.selector === `.${animationClass}`);
  if (!use) throw new Error(`.${animationClass} has no animation`);
  const name = use.value.split(/\s+/).find((token) => frames.has(token))!;
  const holds = /\b(forwards|both)\b/.test(use.value);
  const pinned = opacityIn(lastStep(frames.get(name)!));
  return holds && pinned !== undefined ? pinned : ownOpacity;
}

describe("entrance animations in index.css", () => {
  it("finds the entrance animations the result cards use", () => {
    expect(entrances).toEqual(expect.arrayContaining(["fade-in", "scale-in", "cmdp-in", "tool-fade", "tool-fade-y"]));
  });

  it.each(entrances)("%s never holds an opacity once it ends", (name) => {
    const uses = animationsUsing(name);
    expect(uses.length, `${name} is never used`).toBeGreaterThan(0);
    for (const use of uses) {
      expect(use.value, `${use.selector} keeps the last keyframe of ${name} after it ends`).not.toMatch(/\b(forwards|both)\b/);
    }
  });

  it.each(entrances)("%s ends at the element's own opacity, so a dimmed element fades in to its dimmed strength", (name) => {
    expect(opacityIn(lastStep(frames.get(name)!))).toBeUndefined();
  });

  it.each(["animate-fade-in", "animate-scale-in"])("a stale card with %s and opacity-60 stays dimmed after the entrance", (animationClass) => {
    expect(opacityAfterEnd(animationClass, "0.6")).toBe("0.6");
  });
});
