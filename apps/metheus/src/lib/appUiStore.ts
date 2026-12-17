import { createStore, useSelector } from "@tanstack/react-store";
import type { AgentBot } from "./agentDaemon.ts";
import type { ConnectionGeneration, ConnectionScope, NotificationTarget } from "./generated/bindings.ts";
import { savedMotion, type MotionLevel } from "./motion.ts";

export type SettingsSectionId = "general" | "providers" | "connect-apps" | "credential-vault" | "bot" | "about";
export type ReturnFocus = () => HTMLElement | null | false;

type SettingsState = {
  open: boolean;
  section: SettingsSectionId;
  connectorId?: string | undefined;
  returnFocus?: ReturnFocus | undefined;
};

export type ColorMode = "system" | "light" | "dark";
type OnboardingConnectionTab = "local" | "remote";
export type BotAction = { kind: "create" }
  | { kind: "rename"; bot: AgentBot; returnFocus: ReturnFocus }
  | { kind: "delete"; bot: AgentBot; returnFocus?: ReturnFocus };
type BotDetailsTab = "overview" | "library" | "settings";
export type BotDetailsState = { botId: string | undefined; tab: BotDetailsTab };

type QueuedNotification = { scope: ConnectionScope; target: NotificationTarget };

type AppUiState = {
  settings: SettingsState;
  aboutOpen: boolean;
  appearanceMode: ColorMode;
  motion: MotionLevel;
  automaticUpdateChecks: boolean;
  dismissedUpdateVersion: string | null;
  dismissedDaemonUpdateVersions: Readonly<Record<string, string | undefined>>;
  dismissedCombinedUpdates: Readonly<Record<string, string | undefined>>;
  currentSpaces: Readonly<Record<string, string | undefined>>;
  selectedBots: Readonly<Record<string, string | undefined>>;
  connectionGeneration?: ConnectionGeneration;
  providerStepSkipped: boolean;
  onboardingConnectionTab: OnboardingConnectionTab;
  notificationTargets: readonly QueuedNotification[];
  botDetails: BotDetailsState;
  botAction: BotAction | undefined;
};

const appearanceKey = "metheus.appearance";
const motionKey = "metheus.motion";
const automaticUpdateChecksKey = "metheus.automaticUpdateChecks";
const dismissedUpdateVersionKey = "metheus.dismissedUpdateVersion";
const dismissedDaemonUpdateKey = (origin: string) => `metheus.dismissedDaemonUpdateVersion:${origin}`;
const dismissedCombinedUpdateKey = (origin: string) => `metheus.dismissedCombinedUpdate:${origin}`;
const currentSpaceKey = (baseUrl: string) => `metheus.agent-space:${baseUrl}`;
const selectedBotKey = (baseUrl: string) => `metheus.agent-bot:${baseUrl}`;
const closedSettings: SettingsState = { open: false, section: "general" };
// A new object identifies each navigation, including another visit to the same tab.
function openedDetails(botId: string, tab: BotDetailsTab = "overview"): BotDetailsState {
  return { botId, tab };
}

function closedDetails(previous?: BotDetailsState): BotDetailsState {
  // Keep the last tab visible while the sidebar slides out.
  return { botId: undefined, tab: previous?.tab ?? "overview" };
}

const appUiStore = createStore<AppUiState>({
  settings: closedSettings, aboutOpen: false, appearanceMode: "system", motion: "full",
  automaticUpdateChecks: true, dismissedUpdateVersion: null,
  dismissedDaemonUpdateVersions: {}, dismissedCombinedUpdates: {}, selectedBots: {}, currentSpaces: {}, providerStepSkipped: false,
  onboardingConnectionTab: "local", notificationTargets: [], botDetails: closedDetails(), botAction: undefined,
});

export function useAppUi<T>(select: (state: AppUiState) => T): T {
  return useSelector(appUiStore, select);
}

export function setUiConnectionGeneration(connectionGeneration: ConnectionGeneration) {
  appUiStore.setState(state => state.connectionGeneration === connectionGeneration ? state : {
    ...state, connectionGeneration,
    providerStepSkipped: false, onboardingConnectionTab: "local",
    settings: closedSettings, botDetails: closedDetails(), botAction: undefined,
    notificationTargets: state.notificationTargets.filter(entry => entry.scope.connectionGeneration === connectionGeneration),
  });
}

export function skipProviderStep(connectionGeneration: ConnectionGeneration) {
  appUiStore.setState(state => state.connectionGeneration === connectionGeneration
    ? { ...state, providerStepSkipped: true } : state);
}

export function useProviderStepSkipped(connectionGeneration: ConnectionGeneration) {
  return useAppUi(state => state.connectionGeneration === connectionGeneration && state.providerStepSkipped);
}

export function setOnboardingConnectionTab(onboardingConnectionTab: OnboardingConnectionTab) {
  appUiStore.setState(state => ({ ...state, onboardingConnectionTab }));
}

export function setAboutOpen(aboutOpen: boolean) {
  appUiStore.setState(state => state.aboutOpen === aboutOpen ? state : { ...state, aboutOpen });
}

export function openBotDetails(botId: string, tab: BotDetailsTab = "overview") {
  appUiStore.setState(state => ({ ...state, botDetails: openedDetails(botId, tab) }));
}

export function closeBotDetails(expected?: BotDetailsState) {
  appUiStore.setState(state => expected && expected !== state.botDetails ? state : {
    ...state, botDetails: closedDetails(state.botDetails),
  });
}

export function setBotAction(botAction: BotAction | undefined, expected?: BotAction) {
  appUiStore.setState(state => expected && state.botAction !== expected ? state : { ...state, botAction });
}

export function queueNotificationTarget(scope: ConnectionScope, target: NotificationTarget) {
  const entry: QueuedNotification = { scope, target };
  appUiStore.setState(state => ({ ...state, notificationTargets: [...state.notificationTargets, entry] }));
}

export function useNotificationTarget(scope: ConnectionScope) {
  return useAppUi(state => state.notificationTargets.find(entry => entry.scope.expectedOrigin === scope.expectedOrigin &&
    entry.scope.connectionGeneration === scope.connectionGeneration));
}

export function consumeNotificationTarget(entry: QueuedNotification) {
  if (!appUiStore.get().notificationTargets.includes(entry)) return false;
  appUiStore.setState(state => ({ ...state, notificationTargets: state.notificationTargets.filter(target => target !== entry) }));
  return true;
}

export function isColorMode(value: unknown): value is ColorMode {
  return value === "system" || value === "light" || value === "dark";
}

export function restoreAppearancePreference() {
  const saved = readPreference(appearanceKey);
  const appearanceMode = isColorMode(saved) ? saved : "system";
  appUiStore.setState(state => state.appearanceMode === appearanceMode ? state : { ...state, appearanceMode });
}

export function restoreMotionPreference() {
  const motion = savedMotion(readPreference(motionKey), readPreference("metheus.animateBotAvatars"));
  appUiStore.setState(state => state.motion === motion ? state : { ...state, motion });
}

export function setMotion(motion: MotionLevel) {
  writePreference(motionKey, motion);
  appUiStore.setState(state => ({ ...state, motion }));
}

export function setAppearanceMode(appearanceMode: ColorMode) {
  writePreference(appearanceKey, appearanceMode);
  appUiStore.setState(state => ({ ...state, appearanceMode }));
}

export function getAutomaticUpdateChecks(): boolean {
  return appUiStore.get().automaticUpdateChecks;
}

export function restoreAutomaticUpdateChecksPreference() {
  const enabled = readPreference(automaticUpdateChecksKey) !== "false";
  appUiStore.setState(state => state.automaticUpdateChecks === enabled ? state : { ...state, automaticUpdateChecks: enabled });
}

export function setAutomaticUpdateChecks(enabled: boolean) {
  writePreference(automaticUpdateChecksKey, String(enabled));
  appUiStore.setState(state => ({ ...state, automaticUpdateChecks: enabled }));
}

export function restoreDismissedUpdatePreference() {
  const dismissedUpdateVersion = readPreference(dismissedUpdateVersionKey);
  appUiStore.setState(state => state.dismissedUpdateVersion === dismissedUpdateVersion ? state : { ...state, dismissedUpdateVersion });
}

export function dismissAppUpdate(dismissedUpdateVersion: string) {
  writePreference(dismissedUpdateVersionKey, dismissedUpdateVersion);
  appUiStore.setState(state => ({ ...state, dismissedUpdateVersion }));
}

export function useDismissedDaemonUpdateVersion(origin: string | undefined) {
  const version = useAppUi(state => origin === undefined ? undefined : state.dismissedDaemonUpdateVersions[origin]);
  return version ?? (origin === undefined ? null : readPreference(dismissedDaemonUpdateKey(origin)));
}

export function dismissDaemonUpdate(origin: string, version: string) {
  writePreference(dismissedDaemonUpdateKey(origin), version);
  appUiStore.setState(state => ({
    ...state, dismissedDaemonUpdateVersions: { ...state.dismissedDaemonUpdateVersions, [origin]: version },
  }));
}

export function useDismissedCombinedUpdate(origin: string | undefined, appVersion: string | undefined, daemonVersion: string | undefined) {
  const pair = useAppUi(state => origin === undefined ? undefined : state.dismissedCombinedUpdates[origin]);
  if (origin === undefined || appVersion === undefined || daemonVersion === undefined) return false;
  return (pair ?? readPreference(dismissedCombinedUpdateKey(origin))) === JSON.stringify([appVersion, daemonVersion]);
}

export function dismissCombinedUpdate(origin: string, appVersion: string, daemonVersion: string) {
  const pair = JSON.stringify([appVersion, daemonVersion]);
  writePreference(dismissedCombinedUpdateKey(origin), pair);
  appUiStore.setState(state => ({ ...state, dismissedCombinedUpdates: { ...state.dismissedCombinedUpdates, [origin]: pair } }));
}

export function restoreCurrentSpace(baseUrl: string) {
  if (Object.hasOwn(appUiStore.get().currentSpaces, baseUrl)) return;
  const space = readPreference(currentSpaceKey(baseUrl)) || undefined;
  appUiStore.setState(state => ({ ...state, currentSpaces: { ...state.currentSpaces, [baseUrl]: space } }));
}

export function switchSpace(baseUrl: string, space: string | undefined) {
  if (appUiStore.get().currentSpaces[baseUrl] === space) return;
  writePreference(currentSpaceKey(baseUrl), space ?? "");
  appUiStore.setState(state => ({ ...state, currentSpaces: { ...state.currentSpaces, [baseUrl]: space } }));
}

export function restoreSelectedBot(baseUrl: string) {
  if (Object.hasOwn(appUiStore.get().selectedBots, baseUrl)) return;
  const botId = readPreference(selectedBotKey(baseUrl)) ?? "";
  appUiStore.setState(state => ({ ...state, selectedBots: { ...state.selectedBots, [baseUrl]: botId } }));
}

export function selectBot(baseUrl: string, botId: string, destination: "conversation" | "overview" | "preserve" = "conversation") {
  writePreference(selectedBotKey(baseUrl), botId);
  appUiStore.setState(state => ({
    ...state,
    selectedBots: { ...state.selectedBots, [baseUrl]: botId },
    botDetails: destination === "preserve" ? state.botDetails : destination === "overview"
      ? openedDetails(botId) : closedDetails(state.botDetails),
  }));
}

function readPreference(key: string) {
  try { return localStorage.getItem(key); } catch { return null; }
}

function writePreference(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* Keep the preference for this session. */ }
}

export function openSettings(destination: SettingsSectionId | { connectorId: string } = "general", returnFocus?: ReturnFocus | null) {
  const section = typeof destination === "string" ? destination : "connect-apps";
  const connectorId = typeof destination === "string" ? undefined : destination.connectorId;
  const active = typeof document !== "undefined" ? document.activeElement : null;
  const restore = returnFocus === undefined && active instanceof HTMLElement && active !== document.body
    ? () => active.isConnected ? active : null
    : returnFocus ?? undefined;
  appUiStore.setState(state => ({
    ...state,
    settings: { open: true, section, connectorId, returnFocus: state.settings.open ? state.settings.returnFocus : restore },
  }));
}

export function selectSettingsSection(section: SettingsSectionId) {
  appUiStore.setState(state => ({ ...state, settings: { ...state.settings, section, connectorId: undefined } }));
}

export function closeSettings() {
  appUiStore.setState(state => ({ ...state, settings: { ...state.settings, open: false } }));
}
