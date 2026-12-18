import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { UpdateOffer } from "../../services/updater";
import type { UpdaterState, UpdaterStore } from "../../hooks/useUpdater";

const tauri = vi.hoisted(() => ({ live: true }));

vi.mock("react", async (original) => (await import("../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../infrastructure/tauri", () => ({ isTauri: () => tauri.live }));

import { hooks } from "../../test/hookRuntime";
import { findElement, textOf } from "../../test/elementTree";
import { AUTO_CHECK_DELAY_MS } from "../../hooks/useUpdater";
import UpdateNotice, { UpdateNoticeView, type UpdateNoticeActions } from "../UpdateNotice";
import appSource from "../../App.tsx?raw";
import crashNoticeSource from "../CrashNotice.tsx?raw";

type Props = Record<string, unknown>;

const OFFER: UpdateOffer = {
  current_version: "0.9.8",
  version: "0.9.9",
  notes: "### Fixed\n- A crash when opening a cube",
  date: "2026-12-20T10:00:00Z",
  can_install: true,
  cannot_install_reason: null,
  release_url: "https://github.com/samuelkriegerbonini-dev/AstroBurst/releases/tag/v0.9.9",
};

const BASE: UpdaterState = {
  notice: { kind: "available", offer: OFFER },
  install: { phase: "idle" },
  checking: false,
  lastResult: null,
  settings: null,
  settingsError: null,
  linkError: null,
};

function actions(): UpdateNoticeActions {
  return {
    later: vi.fn(),
    askInstall: vi.fn(),
    cancelInstall: vi.fn(),
    confirmInstall: vi.fn(async () => {}),
    openReleasePage: vi.fn(async () => {}),
  };
}

const view = (state: Partial<UpdaterState>, acts = actions()) => UpdateNoticeView({ state: { ...BASE, ...state }, actions: acts }) as ReactNode;
const notice = (tree: ReactNode) => findElement<Props>(tree, (el) => el.props["data-testid"] === "update-notice");
const textIn = (tree: ReactNode) => textOf(notice(tree)?.props.children);
const buttonLabels = (tree: ReactNode) => {
  const labels: string[] = [];
  findElement<Props>(tree, (el) => {
    if (el.type === "button") labels.push(textOf(el.props.children).trim());
    return false;
  });
  return labels;
};
const click = (tree: ReactNode, label: string) => {
  const button = findElement<Props>(tree, (el) => el.type === "button" && textOf(el.props.children).trim() === label) as ReactElement<Props>;
  (button.props.onClick as () => void)();
};

describe("update notice", () => {
  it("stays hidden while there is nothing to say", () => {
    expect(view({ notice: null })).toBeNull();
  });

  it("names the installed and the new version, shows the release notes and offers install, later and the release page", () => {
    const acts = actions();
    const tree = view({}, acts);
    const text = textIn(tree);
    expect(text).toContain("AstroBurst 0.9.9 is available");
    expect(text).toContain("Released 2026-12-20 · installed: 0.9.8");
    expect(text).not.toContain("0.9.8 · released");
    expect(text).toContain("- A crash when opening a cube");
    expect(buttonLabels(tree)).toEqual(["Install and restart", "Later", "Release page"]);
    click(tree, "Install and restart");
    click(tree, "Later");
    click(tree, "Release page");
    expect(acts.askInstall).toHaveBeenCalledTimes(1);
    expect(acts.later).toHaveBeenCalledTimes(1);
    expect(acts.openReleasePage).toHaveBeenCalledTimes(1);
    expect(acts.confirmInstall).not.toHaveBeenCalled();
  });

  it("names only the installed version when the release has no date", () => {
    const text = textIn(view({ notice: { kind: "available", offer: { ...OFFER, date: null } } }));
    expect(text).toContain("Installed: 0.9.8");
    expect(text).not.toContain("Released");
  });

  it("says that AstroBurst closes and starts again before anything is installed", () => {
    const acts = actions();
    const tree = view({ install: { phase: "confirming" } }, acts);
    expect(textIn(tree)).toContain("AstroBurst closes, installs 0.9.9 and starts again");
    expect(buttonLabels(tree)).toEqual(["Install now", "Cancel"]);
    click(tree, "Install now");
    click(tree, "Cancel");
    expect(acts.confirmInstall).toHaveBeenCalledTimes(1);
    expect(acts.cancelInstall).toHaveBeenCalledTimes(1);
  });

  it("shows the download progress and offers no button while it runs", () => {
    const tree = view({ install: { phase: "downloading", downloaded: 25 * 1024 * 1024, total: 100 * 1024 * 1024 } });
    expect(textIn(tree)).toContain("Downloading 0.9.9: 25.0 of 100.0 MB");
    const bar = findElement<Props>(tree, (el) => el.props.role === "progressbar");
    expect(bar?.props["aria-valuenow"]).toBe(25);
    expect(buttonLabels(tree)).toEqual([]);
    const unknownSize = view({ install: { phase: "downloading", downloaded: 3 * 1024 * 1024, total: null } });
    expect(textIn(unknownSize)).toContain("Downloading 0.9.9: 3.0 MB");
    expect(findElement<Props>(unknownSize, (el) => el.props.role === "progressbar")?.props["aria-valuenow"]).toBeUndefined();
    expect(textIn(view({ install: { phase: "installing" } }))).toContain("Installing 0.9.9");
  });

  it("shows a failed install as an error that keeps the installed version, and lets the user try again", () => {
    const acts = actions();
    const tree = view({ install: { phase: "failed", message: "the signature does not match" } }, acts);
    expect(notice(tree)?.props.role).toBe("alert");
    expect(textIn(tree)).toContain("The update was not installed: the signature does not match");
    expect(textIn(tree)).toContain("AstroBurst 0.9.8 is still installed and unchanged");
    expect(buttonLabels(tree)).toEqual(["Try again", "Later", "Release page"]);
    click(tree, "Try again");
    expect(acts.askInstall).toHaveBeenCalledTimes(1);
  });

  it("links to the release page instead of installing where this copy cannot update itself, and says why", () => {
    const offer = { ...OFFER, can_install: false, cannot_install_reason: "it was installed from the .deb package" };
    const tree = view({ notice: { kind: "available", offer } });
    expect(textIn(tree)).toContain("This copy cannot update itself: it was installed from the .deb package");
    expect(buttonLabels(tree)).toEqual(["Release page", "Later"]);
  });

  it("answers a check from the palette while it runs, when up to date and when it failed", () => {
    const acts = actions();
    expect(textIn(view({ notice: { kind: "checking" } }))).toContain("Checking for updates...");
    const current = view({ notice: { kind: "up_to_date", currentVersion: "0.9.8" } }, acts);
    expect(textIn(current)).toContain("AstroBurst 0.9.8 is the newest version.");
    click(current, "Dismiss");
    expect(acts.later).toHaveBeenCalledTimes(1);
    const failed = view({ notice: { kind: "check_failed", message: "github.com could not be reached" } });
    expect(notice(failed)?.props.role).toBe("alert");
    expect(textIn(failed)).toContain("The update check failed: github.com could not be reached");
  });

  it("shows why the release page did not open", () => {
    expect(textIn(view({ linkError: "The release page could not be opened: no browser" }))).toContain("no browser");
  });

  it("writes no em dash in any state", () => {
    const states: Partial<UpdaterState>[] = [
      {},
      { install: { phase: "confirming" } },
      { install: { phase: "downloading", downloaded: 1, total: 2 } },
      { install: { phase: "installing" } },
      { install: { phase: "failed", message: "x" } },
      { notice: { kind: "available", offer: { ...OFFER, can_install: false, cannot_install_reason: "y" } } },
      { notice: { kind: "checking" } },
      { notice: { kind: "up_to_date", currentVersion: "0.9.8" } },
      { notice: { kind: "check_failed", message: "z" } },
    ];
    for (const state of states) {
      const markup = renderToStaticMarkup(createElement(UpdateNoticeView, { state: { ...BASE, ...state }, actions: actions() }));
      expect(markup).not.toContain("\u2014");
    }
  });
});

describe("place in the app shell", () => {
  it("stacks the update notice and the crash notice in the bottom right corner, so the two never cover each other", () => {
    const stack = /<div className="fixed bottom-4 right-4 z-\[130\] flex flex-col items-end gap-2 pointer-events-none">\s*<UpdateNotice \/>\s*<CrashNotice \/>\s*<\/div>/;
    expect(appSource).toMatch(stack);
    expect(crashNoticeSource).not.toMatch(/className="[^"]*\bfixed\b/);
    expect(crashNoticeSource).toMatch(/className="pointer-events-auto /);
  });

  it("offers Check for updates in the command palette", () => {
    expect(appSource).toMatch(/const UPDATE_PALETTE_ACTION = updatePaletteAction\(updaterStore\);/);
    expect(appSource).toMatch(/acts\.push\(UPDATE_PALETTE_ACTION\);/);
  });
});

describe("automatic check at start", () => {
  const store = () =>
    ({
      get: () => ({ ...BASE, notice: null }),
      subscribe: () => () => {},
      startAutomaticCheck: vi.fn(async () => {}),
    }) as unknown as UpdaterStore & { startAutomaticCheck: ReturnType<typeof vi.fn> };

  beforeEach(() => {
    hooks.mount();
    vi.useFakeTimers();
  });

  afterEach(() => {
    hooks.mount();
    vi.useRealTimers();
    tauri.live = true;
  });

  it("starts the automatic check a moment after the window is up, without blocking the first render", () => {
    const fake = store();
    const tree = hooks.render(UpdateNotice as (props: Props) => ReactNode, { store: fake });
    expect(renderToStaticMarkup(tree as ReactElement)).toBe("");
    expect(fake.startAutomaticCheck).not.toHaveBeenCalled();
    vi.advanceTimersByTime(AUTO_CHECK_DELAY_MS);
    expect(fake.startAutomaticCheck).toHaveBeenCalledTimes(1);
  });

  it("does not check outside the desktop app", () => {
    tauri.live = false;
    const fake = store();
    hooks.render(UpdateNotice as (props: Props) => ReactNode, { store: fake });
    vi.advanceTimersByTime(AUTO_CHECK_DELAY_MS * 2);
    expect(fake.startAutomaticCheck).not.toHaveBeenCalled();
  });
});
