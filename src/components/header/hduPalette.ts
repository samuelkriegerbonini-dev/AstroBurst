import type { CSSProperties } from "react";
import type { ChipTone } from "../../utils/layerLabels";

export function tint(token: string, percent: number): string {
  return `color-mix(in srgb, var(${token}) ${percent}%, transparent)`;
}

export function softText(token: string): string {
  return `color-mix(in srgb, var(${token}) 55%, var(--ab-text-1))`;
}

function chip(token: string, fill: number, edge: number): CSSProperties {
  return { background: tint(token, fill), border: `1px solid ${tint(token, edge)}`, color: softText(token) };
}

const TYPE_TOKENS: Record<string, string> = {
  IMAGE: "--ab-blue",
  ARRAY: "--ab-blue",
  TABLE: "--ab-amber",
  BINTABLE: "--ab-amber",
  PRIMARY: "--ab-violet",
};

const TYPE_CHIPS: Record<string, CSSProperties> = Object.fromEntries(
  Object.entries(TYPE_TOKENS).map(([label, token]) => [label, chip(token, 10, 25)]),
);

const NEUTRAL_TYPE_CHIP: CSSProperties = {
  background: tint("--ab-text-4", 10),
  border: `1px solid ${tint("--ab-text-4", 20)}`,
  color: "var(--ab-text-3)",
};

export function hduTypeChipStyle(typeLabel: string): CSSProperties {
  return TYPE_CHIPS[typeLabel] ?? NEUTRAL_TYPE_CHIP;
}

export const LAYER_TAG_STYLES: Record<ChipTone, CSSProperties> = {
  dq: chip("--ab-rose", 12, 30),
  err: chip("--ab-amber", 12, 30),
};

export const TEAL_BADGE_STYLE: CSSProperties = {
  background: tint("--ab-teal", 12),
  border: `1px solid ${tint("--ab-teal", 30)}`,
  color: "var(--ab-teal)",
};

export const ROW_BUTTON_STYLE: CSSProperties = {
  color: "var(--ab-text-2)",
  border: `1px solid ${tint("--ab-text-4", 30)}`,
};

export interface ToneStyle {
  bg: string;
  border: string;
  text: string;
  glow: string;
}

function tone(token: string): ToneStyle {
  return { bg: tint(token, 8), border: tint(token, 25), text: softText(token), glow: tint(token, 12) };
}

export const CHANNEL_TONES: Record<string, ToneStyle> = {
  R: tone("--ab-rose"),
  G: tone("--ab-green"),
  B: tone("--ab-blue"),
};

export const CONFIDENCE_TONES: Record<string, { bg: string; text: string }> = {
  High: { bg: tint("--ab-emerald", 15), text: softText("--ab-emerald") },
  Medium: { bg: tint("--ab-amber", 15), text: softText("--ab-amber") },
  Low: { bg: tint("--ab-text-4", 15), text: "var(--ab-text-3)" },
};

export const FAILURE_TEXT = softText("--ab-rose");
