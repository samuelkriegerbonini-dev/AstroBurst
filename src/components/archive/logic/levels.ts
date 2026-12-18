import type { MastLevel, MastMissionId } from "../../../shared/types/mast";

export interface LevelChoice {
  value: MastLevel;
  label: string;
  title: string;
}

export const LEVEL_CHOICES: readonly LevelChoice[] = [
  { value: "combined", label: "Combined L3", title: "Level 3: combined mosaics, cubes and spectra of several exposures, including source-based products (2bs, 3)" },
  { value: "exposures", label: "Exposures L1-2", title: "Levels 1b to 2c: single exposures, from uncalibrated ramps to calibrated frames" },
  { value: "all", label: "All levels", title: "Every level, including the source-based sets that carry only 2bs" },
];

const ROMAN_CGI_LEVEL_CHOICES: readonly LevelChoice[] = [
  { value: "combined", label: "With L3", title: "File sets that carry a level 3 frame; MAST lists levels 1, 2a, 2b and 3 for each Roman CGI file set" },
  { value: "all", label: "All levels", title: "Every file set, including those that carry level 1 frames only" },
];

export function levelChoices(mission?: MastMissionId): readonly LevelChoice[] {
  return mission === "roman_cgi" ? ROMAN_CGI_LEVEL_CHOICES : LEVEL_CHOICES;
}

export function levelOf(value: unknown): MastLevel | null {
  return LEVEL_CHOICES.find((choice) => choice.value === value)?.value ?? null;
}

export function narrowsLevel(level: MastLevel | null | undefined): level is Exclude<MastLevel, "all"> {
  return level === "combined" || level === "exposures";
}

export function levelChipLabel(level: MastLevel | null | undefined, mission?: MastMissionId): string | null {
  return narrowsLevel(level) ? (levelChoices(mission).find((choice) => choice.value === level)?.label ?? null) : null;
}
