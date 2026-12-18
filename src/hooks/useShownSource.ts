import { useMemo, useSyncExternalStore } from "react";
import { useFileContext, useRenderContext } from "../context/PreviewContext";
import { fileStore } from "./useFileStore";
import { shownSourceOf, type ShownSource } from "../utils/shownSource";

export function useShownSource(): ShownSource | null {
  const { file } = useFileContext();
  const { processed, chain } = useRenderContext();
  const files = useSyncExternalStore(fileStore.subscribe, fileStore.getFiles, fileStore.getFiles);
  return useMemo(() => shownSourceOf(file, processed, chain, files), [file, processed, chain, files]);
}
