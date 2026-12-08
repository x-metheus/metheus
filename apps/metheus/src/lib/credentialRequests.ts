import type { VaultCredential } from "./agentDaemon.ts";
import type { CredentialRequest } from "./generated/daemonApi.ts";

export type { CredentialRequest } from "./generated/daemonApi.ts";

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
