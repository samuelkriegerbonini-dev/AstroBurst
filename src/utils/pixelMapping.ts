export interface PixelCoord {
  x: number;
  y: number;
}

export interface ViewerTransform {
  scale: number;
  x: number;
  y: number;
}

export interface ViewerRect {
  left: number;
  top: number;
}

export type RowOrder = "bottom-up" | "top-down";

export const DEFAULT_ROW_ORDER: RowOrder = "bottom-up";

export function rowOrderOf(header: Readonly<Record<string, unknown>> | null | undefined): RowOrder {
  const raw = header?.ROWORDER;
  const value = typeof raw === "string" ? raw.trim().replace(/^'+|'+$/g, "").trim().toUpperCase() : "";
  return value === "TOP-DOWN" ? "top-down" : "bottom-up";
}

export function rowFromTop(y: number, height: number, rowOrder: RowOrder): number {
  return rowOrder === "top-down" ? y : height - y;
}

export function pixelRowFromTop(row: number, height: number, rowOrder: RowOrder): number {
  return rowOrder === "top-down" ? row : height - 1 - row;
}

export function rasterFlip(rowOrder: RowOrder): string | undefined {
  return rowOrder === "top-down" ? undefined : "scaleY(-1)";
}

export function screenToImagePixel(
  clientX: number,
  clientY: number,
  containerRect: ViewerRect,
  transform: ViewerTransform,
  renderW: number,
  renderH: number,
  fitsW: number,
  fitsH: number,
  rowOrder: RowOrder,
): PixelCoord | null {
  const imgX = (clientX - containerRect.left - transform.x) / transform.scale;
  const imgY = (clientY - containerRect.top - transform.y) / transform.scale;
  if (imgX < 0 || imgX >= renderW || imgY < 0 || imgY >= renderH) return null;
  const shownRow = Math.min(fitsH - 1, Math.floor((imgY / renderH) * fitsH));
  return {
    x: Math.floor((imgX / renderW) * fitsW),
    y: pixelRowFromTop(shownRow, fitsH, rowOrder),
  };
}

export interface ImageCoord {
  x: number;
  y: number;
}

export function screenToImageCoord(
  clientX: number,
  clientY: number,
  containerRect: ViewerRect,
  transform: ViewerTransform,
  renderW: number,
  renderH: number,
  fitsW: number,
  fitsH: number,
  rowOrder: RowOrder,
): ImageCoord | null {
  const imgX = (clientX - containerRect.left - transform.x) / transform.scale;
  const imgY = (clientY - containerRect.top - transform.y) / transform.scale;
  if (imgX < 0 || imgX >= renderW || imgY < 0 || imgY >= renderH) return null;
  return {
    x: (imgX / renderW) * fitsW,
    y: rowFromTop((imgY / renderH) * fitsH, fitsH, rowOrder),
  };
}

export function imageCoordToScreen(
  x: number,
  y: number,
  transform: ViewerTransform,
  renderW: number,
  renderH: number,
  fitsW: number,
  fitsH: number,
  rowOrder: RowOrder,
): { x: number; y: number } {
  return {
    x: (x / fitsW) * renderW * transform.scale + transform.x,
    y: (rowFromTop(y, fitsH, rowOrder) / fitsH) * renderH * transform.scale + transform.y,
  };
}

export function edgeToCentre(c: number): number {
  return c - 0.5;
}

export function centreToEdge(c: number): number {
  return c + 0.5;
}

export function screenPxPerImagePx(transform: ViewerTransform, renderW: number, fitsW: number): number {
  return (transform.scale * renderW) / fitsW;
}
