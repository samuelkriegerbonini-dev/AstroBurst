import type { ProcessedFile } from "../shared/types";
import type { ProcessedResult, ProcessingChain } from "../shared/types/preview";
import { gridSourceOf, samePath } from "./processingChain";
import { displaysFileGrid } from "./stackingOutputs";
import { DEFAULT_ROW_ORDER, rowOrderOf, type RowOrder } from "./pixelMapping";

export interface ShownSource {
  path: string;
  name: string;
  file: ProcessedFile | null;
  rowOrder: RowOrder;
}

function baseName(path: string): string {
  return path.split(/[/\\]/).pop() || path;
}

function sourceOfFile(file: ProcessedFile, path = file.path): ShownSource {
  return { path, name: file.name, file, rowOrder: rowOrderOf(file.result?.header) };
}

export function shownSourceOf(
  file: ProcessedFile | null,
  processed: ProcessedResult | null,
  chain: ProcessingChain,
  files: readonly ProcessedFile[],
): ShownSource | null {
  if (!file) return null;
  const source = processed ? gridSourceOf(processed, chain) : null;
  if (!source || displaysFileGrid(source, file.path)) return sourceOfFile(file);
  const path = source.inputPath;
  const light = files.find((f) => samePath(f.path, path) || (!!f.sourcePath && samePath(f.sourcePath, path)));
  return light ? sourceOfFile(light, path) : { path, name: baseName(path), file: null, rowOrder: DEFAULT_ROW_ORDER };
}
