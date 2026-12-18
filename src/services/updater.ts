import { typedInvoke } from "../infrastructure/tauri";
import { getConfig, updateConfig, type LoadedConfig } from "./config";

export const UPDATER_CHECK_COMMAND = "updater_check_cmd";
export const UPDATER_INSTALL_COMMAND = "updater_install_cmd";
export const UPDATER_PROGRESS_EVENT = "updater-progress";
export const AUTO_CHECK_FIELD = "updater_auto_check";

export interface UpdateOffer {
  current_version: string;
  version: string;
  notes: string | null;
  date: string | null;
  can_install: boolean;
  cannot_install_reason: string | null;
  release_url: string;
}

export type UpdateCheckOutcome =
  | { status: "skipped"; reason: string }
  | { status: "up_to_date"; current_version: string }
  | ({ status: "available" } & UpdateOffer);

export interface UpdateProgress {
  stage: "downloading" | "installing";
  downloaded_bytes: number;
  total_bytes: number | null;
}

export interface UpdaterSettings {
  autoCheck: boolean;
  lastAutoCheck: number | null;
}

export function checkForUpdate(automatic: boolean): Promise<UpdateCheckOutcome> {
  return typedInvoke<UpdateCheckOutcome>(UPDATER_CHECK_COMMAND, { automatic });
}

export async function installUpdate(version: string): Promise<void> {
  await typedInvoke<null>(UPDATER_INSTALL_COMMAND, { version });
}

export async function onUpdateProgress(cb: (progress: UpdateProgress) => void): Promise<() => void> {
  const { listen } = await import("@tauri-apps/api/event");
  return listen<UpdateProgress>(UPDATER_PROGRESS_EVENT, (event) => cb(event.payload));
}

export async function openReleasePage(url: string): Promise<void> {
  const { openUrl } = await import("@tauri-apps/plugin-opener");
  await openUrl(url);
}

function settingsOf(config: Partial<Pick<LoadedConfig, "updater_auto_check" | "updater_last_auto_check">>): UpdaterSettings {
  return { autoCheck: config.updater_auto_check ?? true, lastAutoCheck: config.updater_last_auto_check ?? null };
}

export async function loadUpdaterSettings(): Promise<UpdaterSettings> {
  return settingsOf(await getConfig());
}

export async function setAutoCheck(enabled: boolean): Promise<UpdaterSettings> {
  return settingsOf(await updateConfig(AUTO_CHECK_FIELD, enabled));
}
