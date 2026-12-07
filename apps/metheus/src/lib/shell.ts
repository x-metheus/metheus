import type { ConnectionScope } from "./generated/bindings.ts";
import type { ShellProblemBody } from "./problems.ts";
import type { ApplicationMenuLabels } from "./applicationMenu.ts";

export interface PairingRequest { serviceUrl: string; code: string; localInstanceId?: string }
export interface UpdateStatus { available: boolean; version?: string }

interface NotificationTarget {
  bot: string;
  requestId: string | null;
  toolId: string | null;
}

export interface NotificationText {
  title: string;
  body: string;
  target: NotificationTarget | null;
}

export interface LocalAgentDaemon {
  baseUrl: string;
  autostart: boolean;
  paired: boolean;
  ensure(initialize: boolean, retry?: true): Promise<{ attached: boolean; protocolVersion?: number } | null>;
  setAutostart(enabled: boolean): Promise<void>;
  pairingCode(): Promise<PairingRequest>;
  pair(baseUrl: string, code: string, localInstanceId?: string): Promise<void>;
}

export interface Shell {
  readonly protocol: { readonly version: number; readonly header: string };
  readonly preferredLanguages: readonly string[];
  setDesktopToolsEnabled(enabled: boolean): Promise<void>;
  readonly agentDaemon: LocalAgentDaemon;
  readonly service: {
    baseUrl(): string;
    paired(): boolean;
    /** Legacy SSE and attachment transport. */
    deviceToken(): string | undefined;
    status(): { error?: ShellProblemBody | undefined; revoked: boolean };
    certificateUntrusted(origin: string): Promise<boolean>;
    pair(baseUrl: string, code: string): Promise<void>;
    clear(revoked?: boolean, scope?: ConnectionScope): Promise<void>;
  };
  readonly pairing: { onRequest(listener: (request: PairingRequest) => void, onError?: (error: unknown) => void): () => void };
  readonly browser: { open(url: string): Promise<void> };
  readonly mcpOAuth?: {
    prepare(): Promise<{ id: string; redirectUri: string }>;
    receive(id: string): Promise<string>;
    cancel(id: string): Promise<void>;
  };
  readonly notifications: {
    show(notification: NotificationText): Promise<void>;
    onOpen(listener: (target: NotificationTarget) => void): () => void;
  };
  readonly applicationMenu?: { setLabels(labels: ApplicationMenuLabels): Promise<void> };
  readonly attachments: {
    save(url: string, filename: string): Promise<string>;
    saveRemoteImage(url: string, name: string): Promise<string>;
  };
  readonly updates: {
    check(): Promise<UpdateStatus>;
    download(): Promise<void>;
    restart(): Promise<void>;
  };
}

// The app installs __METHEUS_SHELL__ before the Web UI bundle loads.
declare global {
  var __METHEUS_SHELL__: Shell | undefined;
}
export function getShell(): Shell {
  const shell = globalThis.__METHEUS_SHELL__;
  if (!shell) throw new Error("The native shell is unavailable.");
  return shell;
}
