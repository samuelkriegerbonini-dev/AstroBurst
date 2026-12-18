import { useCallback, useState } from "react";

export interface RasterFlip {
  transform: string | undefined;
  onError: () => void;
  failed: boolean;
}

export function useRasterFlip(flip: string | undefined, src: string | null | undefined): RasterFlip {
  const [failed, setFailed] = useState<{ src: string | null | undefined } | null>(null);
  const onError = useCallback(() => setFailed({ src }), [src]);
  const shownFailed = failed !== null && failed.src === src;
  return { transform: shownFailed ? undefined : flip, onError, failed: shownFailed };
}
