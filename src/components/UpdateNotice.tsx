import { useEffect, type ReactNode } from "react";
import { isTauri } from "../infrastructure/tauri";
import { AUTO_CHECK_DELAY_MS, updaterStore, useUpdater, type InstallPhase, type UpdaterState, type UpdaterStore } from "../hooks/useUpdater";
import type { UpdateOffer } from "../services/updater";
import { SMALL_BUTTON_CLASS } from "./ui/uiClasses";

export interface UpdateNoticeActions {
  later(): void;
  askInstall(): void;
  cancelInstall(): void;
  confirmInstall(): Promise<void>;
  openReleasePage(): Promise<void>;
}

const NOTICE_CLASS = "pointer-events-auto max-w-[min(480px,calc(100vw-32px))] rounded-lg p-3 text-xs text-zinc-200 animate-fade-in";
const NOTICE_STYLE = { background: "rgba(8,8,18,0.97)", border: "1px solid var(--ab-border-strong)", boxShadow: "0 8px 30px rgba(0,0,0,0.55)" };
const PRIMARY_BUTTON_CLASS =
  "flex items-center gap-1 px-2 py-1 rounded text-[10px] border border-teal-500/40 bg-teal-500/10 text-teal-200 hover:bg-teal-500/20 disabled:opacity-40 disabled:cursor-not-allowed";
const MB = 1024 * 1024;

const megabytes = (bytes: number) => (bytes / MB).toFixed(1);
const releaseDay = (date: string | null) => (date && /^\d{4}-\d{2}-\d{2}/.test(date) ? date.slice(0, 10) : null);

function frame(role: "status" | "alert", body: ReactNode) {
  return (
    <div role={role} data-testid="update-notice" className={NOTICE_CLASS} style={NOTICE_STYLE}>
      {body}
    </div>
  );
}

function button(label: string, onClick: () => void, primary = false) {
  return (
    <button key={label} type="button" className={primary ? PRIMARY_BUTTON_CLASS : SMALL_BUTTON_CLASS} onClick={onClick}>
      {label}
    </button>
  );
}

function installSection(offer: UpdateOffer, install: InstallPhase, actions: UpdateNoticeActions): ReactNode {
  const release = button("Release page", () => void actions.openReleasePage());
  const later = button("Later", actions.later);
  if (!offer.can_install) {
    return (
      <>
        <p className="mt-2 text-amber-300">
          This copy cannot update itself: {offer.cannot_install_reason ?? "the updater refused this installation"}. Download {offer.version} from the release page.
        </p>
        <div className="mt-2 flex items-center gap-2">{[release, later]}</div>
      </>
    );
  }
  switch (install.phase) {
    case "confirming":
      return (
        <>
          <p className="mt-2 text-amber-200">AstroBurst closes, installs {offer.version} and starts again. Open files are closed.</p>
          <div className="mt-2 flex items-center gap-2">
            {[button("Install now", () => void actions.confirmInstall(), true), button("Cancel", actions.cancelInstall)]}
          </div>
        </>
      );
    case "downloading": {
      const percent = install.total ? Math.min(100, Math.round((install.downloaded / install.total) * 100)) : undefined;
      const amount = install.total ? `${megabytes(install.downloaded)} of ${megabytes(install.total)} MB` : `${megabytes(install.downloaded)} MB`;
      return (
        <>
          <p className="mt-2 text-zinc-300">Downloading {offer.version}: {amount}</p>
          <div
            role="progressbar"
            aria-label={`Download of AstroBurst ${offer.version}`}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent}
            className="mt-1 h-1 w-full overflow-hidden rounded bg-zinc-800"
          >
            <div className={percent === undefined ? "h-1 w-1/3 rounded bg-teal-500/60 animate-pulse" : "h-1 rounded bg-teal-500"} style={percent === undefined ? undefined : { width: `${percent}%` }} />
          </div>
        </>
      );
    }
    case "installing":
      return <p className="mt-2 text-zinc-300">Installing {offer.version}. AstroBurst closes and starts again.</p>;
    case "failed":
      return (
        <>
          <p className="mt-2 text-red-300">
            The update was not installed: {install.message}. AstroBurst {offer.current_version} is still installed and unchanged.
          </p>
          <div className="mt-2 flex items-center gap-2">{[button("Try again", actions.askInstall, true), later, release]}</div>
        </>
      );
    default:
      return <div className="mt-2 flex items-center gap-2">{[button("Install and restart", actions.askInstall, true), later, release]}</div>;
  }
}

export function UpdateNoticeView({ state, actions }: { state: UpdaterState; actions: UpdateNoticeActions }) {
  const notice = state.notice;
  if (!notice) return null;
  if (notice.kind === "checking") {
    return frame("status", <p className="text-zinc-300">Checking for updates...</p>);
  }
  if (notice.kind === "up_to_date") {
    return frame(
      "status",
      <>
        <p className="text-zinc-300">AstroBurst {notice.currentVersion} is the newest version.</p>
        <div className="mt-2 flex items-center gap-2">{button("Dismiss", actions.later)}</div>
      </>,
    );
  }
  if (notice.kind === "check_failed") {
    return frame(
      "alert",
      <>
        <p className="text-red-300">The update check failed: {notice.message}</p>
        <div className="mt-2 flex items-center gap-2">{button("Dismiss", actions.later)}</div>
      </>,
    );
  }
  const { offer } = notice;
  const day = releaseDay(offer.date);
  return frame(
    state.install.phase === "failed" ? "alert" : "status",
    <>
      <p className="font-semibold text-teal-300">AstroBurst {offer.version} is available</p>
      <p className="mt-1 text-zinc-400">{day ? `Released ${day} · installed: ${offer.current_version}` : `Installed: ${offer.current_version}`}</p>
      {offer.notes && (
        <pre aria-label="Release notes" className="mt-2 max-h-40 overflow-y-auto whitespace-pre-wrap break-words rounded bg-zinc-900/60 p-2 font-sans text-[11px] text-zinc-300">
          {offer.notes}
        </pre>
      )}
      {installSection(offer, state.install, actions)}
      {state.linkError && <p className="mt-2 text-red-300">{state.linkError}</p>}
    </>,
  );
}

export default function UpdateNotice({ store = updaterStore }: { store?: UpdaterStore }) {
  const state = useUpdater(store);

  useEffect(() => {
    if (!isTauri()) return;
    const timer = setTimeout(() => void store.startAutomaticCheck(), AUTO_CHECK_DELAY_MS);
    return () => clearTimeout(timer);
  }, [store]);

  return <UpdateNoticeView state={state} actions={store} />;
}
