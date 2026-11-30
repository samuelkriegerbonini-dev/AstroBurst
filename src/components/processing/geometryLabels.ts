import type { GeometryOp } from "../../services/imageGeometry";
import type { RowOrder } from "../../utils/pixelMapping";

export function geometryShowLabel(op: GeometryOp): string {
  return `Show the ${op === "flip_h" || op === "flip_v" ? "flipped" : "rotated"} image`;
}

const MIRRORED_ROTATION: Partial<Record<GeometryOp, GeometryOp>> = { rot90: "rot270", rot270: "rot90" };

export function geometryOpAsShown(op: GeometryOp, rowOrder: RowOrder): GeometryOp {
  return rowOrder === "top-down" ? op : (MIRRORED_ROTATION[op] ?? op);
}
