import type { VaultCredential, VaultCredentialKind } from "./agentDaemon.ts";

export type CredentialRequest = {
  id: string;
  bot: string;
  status: "pending" | "fulfilled" | "declined" | "stale";
  kind: VaultCredentialKind;
  persistence: "vault" | "ephemeral";
  fulfillment?: { persistence: "vault"; name: string } | { persistence: "ephemeral" };
  vaultOnly?: boolean;
  label: string;
  reason: string;
  url?: string;
  suggestedName?: string;
  allowedHosts: string[];
  fields: { name: string; label: string; placeholder?: string; secret: boolean }[];
};

export type CredentialResolution =
  | { decision: "save"; persistence: CredentialRequest["persistence"]; name: string; allowedHosts: string[]; fields: Record<string, string> }
  | { decision: "select"; handle: string; revision: number }
  | { decision: "decline" };

export function upsertCredentialRequest(cache: Map<string, CredentialRequest>, request: CredentialRequest): boolean {
  const current = cache.get(request.id);
  if (current && (current.status !== "pending" || request.status === "pending")) return false;
  cache.set(request.id, request);
  return true;
}

export function compatibleVaultCredentials(credentials: readonly VaultCredential[], request: CredentialRequest) {
  return credentials.filter(credential => credential.kind === request.kind
    && (credential.kind === "custom" || credential.allowedHosts.length > 0)
    && request.fields.every(requested => credential.fields.some(field => field.name === requested.name
      && (field.secret ? field.hasValue : !!field.value))));
}

export function takeCredentialFields(inputs: Iterable<Pick<HTMLInputElement, "name" | "value">>): Record<string, string> {
  const fields: Record<string, string> = Object.create(null);
  for (const input of inputs) {
    fields[input.name] = input.value;
    input.value = "";
  }
  return fields;
}
