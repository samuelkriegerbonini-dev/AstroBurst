import type { StackFrameAlignment } from "../../shared/types/stacking";

const UNALIGNED_METHODS = new Set(["reference", "none"]);

function baseName(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

function starFitText(frame: StackFrameAlignment): string {
  if (frame.matched_stars == null || frame.inliers == null) return "";
  const residual = frame.residual_px != null && Number.isFinite(frame.residual_px) ? `, ${frame.residual_px.toFixed(2)} px` : "";
  return `, ${frame.inliers} of ${frame.matched_stars} stars${residual}`;
}

function leftOutText(frame: StackFrameAlignment): string {
  if (frame.included) return "";
  return frame.star_match_rejection ? `, left out: ${frame.star_match_rejection}` : ", left out";
}

export function stackAlignmentLines(alignment: readonly StackFrameAlignment[] | undefined): string[] {
  if (!alignment || !alignment.some((frame) => !UNALIGNED_METHODS.has(frame.method_used) || !frame.included)) return [];
  return alignment.map((frame) => `${baseName(frame.path)}: ${frame.method_used.replace(/_/g, " ")}${starFitText(frame)}${leftOutText(frame)}`);
}
