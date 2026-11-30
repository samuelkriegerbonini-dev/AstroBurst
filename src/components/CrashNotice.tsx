import { useCallback, useEffect, useState } from "react";
import { isTauri } from "../infrastructure/tauri";
import { crashDiagnosticText, gpuAdapterLabel, previousSessionCrash, type CrashReport } from "../services/crashReport";
import { SMALL_BUTTON_CLASS } from "./ui/uiClasses";

type CopyState = "idle" | "copied" | "failed";

export default function CrashNotice() {
  const [report, setReport] = useState<CrashReport | null>(null);
  const [copy, setCopy] = useState<CopyState>("idle");

  useEffect(() => {
    if (!isTauri()) return;
    let live = true;
    void previousSessionCrash().then((found) => {
      if (live) setReport(found);
    });
    return () => {
      live = false;
    };
  }, []);

  const copyDiagnostics = useCallback(async () => {
    if (!report) return;
    try {
      const text = crashDiagnosticText(report, await gpuAdapterLabel(), navigator.userAgent);
      await navigator.clipboard.writeText(text);
      setCopy("copied");
    } catch {
      setCopy("failed");
    }
  }, [report]);

  const dismiss = useCallback(() => setReport(null), []);

  if (!report) return null;
  return (
    <div
      role="alert"
      data-testid="crash-notice"
      className="fixed bottom-4 right-4 z-[130] max-w-[min(480px,calc(100vw-32px))] rounded-lg p-3 text-xs text-zinc-200 animate-fade-in"
      style={{ background: "rgba(8,8,18,0.97)", border: "1px solid var(--ab-border-strong)", boxShadow: "0 8px 30px rgba(0,0,0,0.55)" }}
    >
      <p className="font-semibold text-red-300">The previous session ended with an internal error.</p>
      <p className="mt-1 text-zinc-400 break-all">
        {report.log_file ? `Its log is ${report.log_file}` : "Its log is no longer available."}
      </p>
      <div className="mt-2 flex items-center gap-2">
        <button type="button" className={SMALL_BUTTON_CLASS} onClick={() => void copyDiagnostics()}>
          Copy diagnostics
        </button>
        <button type="button" className={SMALL_BUTTON_CLASS} onClick={dismiss}>
          Dismiss
        </button>
        {copy === "copied" && <span className="text-zinc-400">Copied</span>}
        {copy === "failed" && <span className="text-red-300">Copy failed</span>}
      </div>
    </div>
  );
}
