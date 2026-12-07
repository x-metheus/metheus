import type { VaultCredential, VaultCredentialKind, VaultCredentialUpdate, VaultField } from "./agentDaemon.ts";
import { translate } from "./i18n/catalogs.ts";
import { en } from "./i18n/en.ts";
import type { Locale } from "./i18n/locale.ts";

export const vaultKindLabelKeys = {
  api_token: "settings.vault.kind.apiToken",
  login: "settings.vault.kind.login",
  custom: "settings.vault.kind.custom",
} as const satisfies Record<VaultCredentialKind, keyof typeof en>;

export const vaultKindLabels = Object.fromEntries(
  Object.entries(vaultKindLabelKeys).map(([kind, key]) => [kind, translate("en", key)]),
) as Record<VaultCredentialKind, string>;

export function filterVaultCredentials(credentials: VaultCredential[], query: string, locale: Locale = "en") {
  const term = query.trim().toLowerCase();
  return term ? credentials.filter(({ name, description, kind, allowedHosts }) =>
    [name, description ?? "", vaultKindLabels[kind], translate(locale, vaultKindLabelKeys[kind]), ...allowedHosts]
      .some(value => value.toLowerCase().includes(term)),
  ) : credentials;
}

export function vaultCredentialUpdate(
  form: FormData, kind: VaultCredentialKind, fields: readonly VaultField[], credential?: VaultCredential,
  requiredReplacements?: ReadonlySet<string>,
): { update: VaultCredentialUpdate; replacements: Set<string> } | undefined {
  const value = (name: string) => String(form.get(name) ?? "");
  const changes: VaultCredentialUpdate["fields"] = [];
  const replacements = new Set<string>();
  for (const field of fields) {
    const { name, label } = field;
    const entered = value(`field:${name}`);
    if (field.secret) {
      if (form.has(`clear:${name}`)) changes.push({ name, label, value: null });
      else if (entered) {
        changes.push({ name, label, value: entered });
        replacements.add(name);
      }
    } else if (entered !== (field.value ?? "")) {
      changes.push({ name, label, value: entered || null });
    }
  }
  if (requiredReplacements) {
    for (const name of requiredReplacements) {
      if (!replacements.has(name)) return;
    }
  }
  return {
    replacements,
    update: {
      name: value("name").trim(),
      description: value("description").trim() || null,
      allowedHosts: value("allowedHosts").split(/[\s,]+/).filter(Boolean),
      requireApprovalOnUse: form.has("requireApprovalOnUse"),
      allowInQuery: form.has("allowInQuery"),
      fields: changes,
      ...(credential ? { revision: credential.revision } : { kind }),
    },
  };
}
