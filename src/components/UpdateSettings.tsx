import { useEffect } from "react";
import { Loader2, PackageOpen, RefreshCw } from "lucide-react";
import { updaterStore, useUpdater, type CheckTone, type UpdaterState, type UpdaterStore } from "../hooks/useUpdater";
import SectionHeader from "./ui/SectionHeader";
import { SMALL_BUTTON_CLASS } from "./ui/uiClasses";

export interface UpdateSettingsSectionProps {
  state: UpdaterState;
  onToggle: (enabled: boolean) => void;
  onCheck: () => void;
}

const TONE_CLASSES: Readonly<Record<CheckTone, string>> = {
  ok: "text-emerald-400/80",
  available: "text-teal-300",
  error: "text-red-400",
};

const formatCheckTime = (ms: number) => new Date(ms).toLocaleString();

export function UpdateSettingsSection({ state, onToggle, onCheck }: UpdateSettingsSectionProps) {
  const { settings, checking, lastResult, settingsError } = state;
  const lastAutomatic = settings?.lastAutoCheck != null ? formatCheckTime(settings.lastAutoCheck * 1000) : "never";
  return (
    <div className="bg-zinc-950/50 rounded-lg border border-zinc-800/50 p-4 space-y-2">
      <SectionHeader className="" icon={<PackageOpen size={12} className="text-teal-400" />} title="Updates" />
      <label className="flex items-center gap-2 text-[11px] text-zinc-300">
        <input
          type="checkbox"
          checked={settings?.autoCheck ?? false}
          disabled={settings === null}
          onChange={(e) => onToggle(e.target.checked)}
          className="accent-teal-500"
        />
        Check for updates automatically
      </label>
      <p className="text-[10px] text-zinc-600">
        At most once a day, a few seconds after AstroBurst starts, the app asks github.com for the manifest of the latest release. Nothing is
        downloaded or installed until you click Install and restart, and the download is checked against the public key built into AstroBurst.
      </p>
      <p className="text-[10px] text-zinc-400">Last automatic check: {lastAutomatic}</p>
      <div className="flex items-center gap-2">
        <button type="button" className={SMALL_BUTTON_CLASS} onClick={onCheck} disabled={checking}>
          {checking ? <Loader2 size={10} className="animate-spin" /> : <RefreshCw size={10} />}
          {checking ? "Checking..." : "Check now"}
        </button>
      </div>
      {lastResult && (
        <p className={`text-[10px] ${TONE_CLASSES[lastResult.tone]}`}>
          Last result ({formatCheckTime(lastResult.at)}): {lastResult.text}
        </p>
      )}
      {settingsError && <p className="text-[10px] text-red-400">{settingsError}</p>}
    </div>
  );
}

export default function UpdateSettings({ store = updaterStore }: { store?: UpdaterStore }) {
  const state = useUpdater(store);

  useEffect(() => {
    void store.loadSettings();
  }, [store]);

  return <UpdateSettingsSection state={state} onToggle={(enabled) => void store.setAutoCheck(enabled)} onCheck={() => void store.checkNow("settings")} />;
}
