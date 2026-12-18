import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { UpdaterState, UpdaterStore } from "../../hooks/useUpdater";

vi.mock("react", async (original) => (await import("../../test/hookRuntime")).reactWithFakeHooks(await original()));
vi.mock("../../infrastructure/tauri", () => ({ isTauri: () => true }));

import { hooks } from "../../test/hookRuntime";
import { findElement, textOf } from "../../test/elementTree";
import configPanelSource from "../ConfigPanel.tsx?raw";
import updateSettingsSource from "../UpdateSettings.tsx?raw";
import UpdateSettings, { UpdateSettingsSection, type UpdateSettingsSectionProps } from "../UpdateSettings";

const formatCheckTime = (ms: number) => new Date(ms).toLocaleString();

type Props = Record<string, unknown>;

const STATE: UpdaterState = {
  notice: null,
  install: { phase: "idle" },
  checking: false,
  lastResult: null,
  settings: { autoCheck: true, lastAutoCheck: null },
  settingsError: null,
  linkError: null,
};

function props(state: Partial<UpdaterState> = {}): UpdateSettingsSectionProps {
  return { state: { ...STATE, ...state }, onToggle: vi.fn(), onCheck: vi.fn() };
}

const section = (p: UpdateSettingsSectionProps) => UpdateSettingsSection(p) as ReactNode;
const checkbox = (tree: ReactNode) => findElement<Props>(tree, (el) => el.type === "input" && el.props.type === "checkbox") as ReactElement<Props>;
const checkButton = (tree: ReactNode) => findElement<Props>(tree, (el) => el.type === "button") as ReactElement<Props>;
const allText = (p: UpdateSettingsSectionProps) => renderToStaticMarkup(createElement(UpdateSettingsSection, p)).replace(/<[^>]+>/g, "");

describe("Updates section of Settings", () => {
  it("switches the automatic check off and on", () => {
    const p = props();
    const tree = section(p);
    expect(checkbox(tree).props.checked).toBe(true);
    expect(checkbox(tree).props.disabled).toBe(false);
    (checkbox(tree).props.onChange as (e: { target: { checked: boolean } }) => void)({ target: { checked: false } });
    expect(p.onToggle).toHaveBeenCalledWith(false);
    expect(textOf(findElement<Props>(tree, (el) => el.type === "label")?.props.children)).toContain("Check for updates automatically");
  });

  it("keeps the switch disabled until the settings are read", () => {
    expect(checkbox(section(props({ settings: null }))).props.disabled).toBe(true);
  });

  it("names the time of the last automatic check, or says there was none", () => {
    expect(allText(props())).toContain("Last automatic check: never");
    const seconds = 1_766_052_000;
    expect(allText(props({ settings: { autoCheck: true, lastAutoCheck: seconds } }))).toContain(`Last automatic check: ${formatCheckTime(seconds * 1000)}`);
  });

  it("checks now on demand and shows that it runs", () => {
    const p = props();
    const tree = section(p);
    expect(textOf(checkButton(tree).props.children)).toContain("Check now");
    (checkButton(tree).props.onClick as () => void)();
    expect(p.onCheck).toHaveBeenCalledTimes(1);
    const running = section(props({ checking: true }));
    expect(checkButton(running).props.disabled).toBe(true);
    expect(textOf(checkButton(running).props.children)).toContain("Checking...");
  });

  it("shows the last result and a settings error", () => {
    const at = 1_766_052_000_000;
    const text = allText(props({ lastResult: { at, origin: "settings", tone: "error", text: "The update check failed: offline" }, settingsError: "Failed to write config" }));
    expect(text).toContain(`Last result (${formatCheckTime(at)}): The update check failed: offline`);
    expect(text).toContain("Failed to write config");
  });

  it("says what the check asks and that nothing is installed without a click", () => {
    const text = allText(props());
    expect(text).toContain("github.com");
    expect(text).toContain("Nothing is downloaded or installed until you click Install and restart");
    expect(text).not.toContain("\u2014");
  });

  it("is a Settings section drawn with the shared section header", () => {
    expect(updateSettingsSource).toMatch(/<SectionHeader\b/);
    expect(configPanelSource).toMatch(/<UpdateSettings \/>/);
  });
});

describe("Updates section wiring", () => {
  beforeEach(() => hooks.mount());
  afterEach(() => hooks.mount());

  it("reads the settings when it is shown and passes the toggle and the check to the store", () => {
    const store = {
      get: () => STATE,
      subscribe: () => () => {},
      loadSettings: vi.fn(async () => {}),
      setAutoCheck: vi.fn(async () => {}),
      checkNow: vi.fn(async () => {}),
    } as unknown as UpdaterStore;
    const tree = hooks.render(UpdateSettings as (props: Props) => ReactNode, { store }) as ReactElement<UpdateSettingsSectionProps>;
    expect(store.loadSettings).toHaveBeenCalledTimes(1);
    tree.props.onToggle(false);
    tree.props.onCheck();
    expect(store.setAutoCheck).toHaveBeenCalledWith(false);
    expect(store.checkNow).toHaveBeenCalledWith("settings");
  });
});
