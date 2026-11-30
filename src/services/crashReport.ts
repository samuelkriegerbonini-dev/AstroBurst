import { typedInvoke } from "../infrastructure/tauri";

export const PREVIOUS_SESSION_CRASH_COMMAND = "previous_session_crash_cmd";

export interface CrashReport {
  version: string;
  utc_time: string | null;
  thread: string | null;
  location: string | null;
  message: string | null;
  log_file: string | null;
  log_tail: string[];
  marker_readable: boolean;
  os: string;
}

let pending: Promise<CrashReport | null> | null = null;

export function previousSessionCrash(): Promise<CrashReport | null> {
  pending ??= typedInvoke<CrashReport | null>(PREVIOUS_SESSION_CRASH_COMMAND, {}).catch(() => null);
  return pending;
}

export async function gpuAdapterLabel(): Promise<string> {
  const gpu = (navigator as Navigator & { gpu?: GPU }).gpu;
  if (!gpu) return "WebGPU not available";
  try {
    const adapter = await gpu.requestAdapter();
    if (!adapter) return "no compatible adapter";
    const { vendor, architecture, device, description } = adapter.info;
    return [vendor, architecture, device, description].filter(Boolean).join(" / ") || "adapter without a name";
  } catch (error) {
    return `the adapter query failed: ${String(error)}`;
  }
}

const shown = (value: string | null) => value ?? "--";

export function crashDiagnosticText(report: CrashReport, gpu: string, webview: string): string {
  const panic = report.marker_readable ? shown(report.message) : "-- (the crash record could not be read)";
  return [
    `AstroBurst version: ${report.version}`,
    `Operating system: ${report.os}`,
    `WebView: ${webview}`,
    `GPU adapter: ${gpu}`,
    `Crashed at (UTC): ${shown(report.utc_time)}`,
    `Thread: ${shown(report.thread)}`,
    `Location: ${shown(report.location)}`,
    `Panic: ${panic}`,
    `Log file: ${shown(report.log_file)}`,
    "",
    `Last ${report.log_tail.length} lines of the log:`,
    ...report.log_tail,
  ].join("\n");
}
