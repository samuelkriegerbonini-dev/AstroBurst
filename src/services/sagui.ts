import { listen } from "@tauri-apps/api/event";
import { readFile } from "@tauri-apps/plugin-fs";
import { typedInvoke } from "../infrastructure/tauri";
import { cancelProgress } from "./progress";
import type { SaguiConfig, SaguiDqPolicy, SaguiInputInfo, SaguiInstallation, SaguiProgress, SaguiResult, SaguiRuntimeInfo, SaguiSavedResult } from "../shared/types/sagui";

export function loadSaguiResult(manifestPath: string): Promise<SaguiSavedResult> {
  return typedInvoke("load_sagui_result_cmd", { manifestPath });
}

export async function readSaguiLabels(path: string, width: number, height: number): Promise<Uint32Array> {
  const bytes = await readFile(path);
  const expected = 4 * width * height;
  if (bytes.byteLength !== expected) throw new Error(`${path} holds ${bytes.byteLength} bytes, but a ${width} x ${height} label map needs ${expected}`);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const labels = new Uint32Array(width * height);
  for (let index = 0; index < labels.length; index++) labels[index] = view.getUint32(4 * index, true);
  return labels;
}

export function inspectSaguiInput(path: string, policy?: SaguiDqPolicy): Promise<SaguiInputInfo> {
  return typedInvoke("inspect_sagui_input_cmd", policy ? { path, dqExcludeBits: policy.dq_exclude_bits, dqExcludeByTable: policy.dq_exclude_by_table ?? null } : { path });
}

export function inspectSaguiRuntime(rscriptPath: string, libraryPath: string): Promise<SaguiRuntimeInfo> {
  return typedInvoke("inspect_sagui_runtime_cmd", { rscriptPath, libraryPath });
}

export function runSagui(config: SaguiConfig, runId: string): Promise<SaguiResult> {
  return typedInvoke("run_sagui_cmd", { config, runId });
}

export function onSaguiProgress(runId: string, callback: (progress: SaguiProgress) => void): Promise<() => void> {
  return listen<SaguiProgress>(`sagui-progress-${runId}`, (event) => callback(event.payload));
}

export function cancelSagui(runId: string): Promise<boolean> {
  return cancelProgress(`sagui-progress-${runId}`);
}

export function installSaguiRuntime(rscriptPath: string, outputDir: string, runId: string): Promise<SaguiInstallation> {
  return typedInvoke("install_sagui_runtime_cmd", { rscriptPath, outputDir, runId });
}

export function onSaguiInstallProgress(runId: string, callback: (progress: SaguiProgress) => void): Promise<() => void> {
  return listen<SaguiProgress>(`sagui-install-progress-${runId}`, (event) => callback(event.payload));
}

export function cancelSaguiInstall(runId: string): Promise<boolean> {
  return cancelProgress(`sagui-install-progress-${runId}`);
}
