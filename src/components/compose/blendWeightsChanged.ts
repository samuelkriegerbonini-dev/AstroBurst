import { blendWeightsSignature, weightsForFilledBins } from "../../utils/blendWeights";
import { levelMatchEnabled } from "../../utils/levelMatch";
import type { FilterDetectionRef, WizardState } from "../../utils/wizard";

type LevelFiles = Parameters<typeof levelMatchEnabled>[1];

export function blendWeightsChangedSinceBlend(
  state: WizardState,
  files: LevelFiles,
  detections?: readonly FilterDetectionRef[],
): boolean {
  const blended = state.compositeHistory.signature;
  if (!state.compositeReady || blended === null) return false;
  const filledBins = state.bins.filter((b) => b.files.length > 0);
  const weights = weightsForFilledBins(state.blendWeights, filledBins);
  return blended !== blendWeightsSignature(weights, levelMatchEnabled(state, files, detections));
}
