import { expect, spyOn, test } from "bun:test";
import { agentDaemon, type VaultCredential } from "../src/lib/agentDaemon.ts";
import { credentialFieldLabel, filterVaultCredentials, vaultCredentialUpdate } from "../src/lib/vaultCredentials.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";

const saved: VaultCredential = {
  handle: "vault:login", revision: 1, kind: "login", name: "Work account", description: "Team documents",
  allowedHosts: ["docs.example"], requireApprovalOnUse: false, allowInQuery: false,
  fields: [
    { name: "username", label: "Username", secret: false, value: "lumen" },
    { name: "password", label: "Password", secret: true, hasValue: true },
    { name: "totp_secret", label: "TOTP secret", secret: true, hasValue: true },
  ],
  createdAt: "2026-12-01T00:00:00Z", updatedAt: "2026-12-01T00:00:00Z", lastUsedAt: null,
};

function loginForm() {
  const form = new FormData();
  form.set("name", " Work account ");
  form.set("description", "Team documents");
  form.set("allowedHosts", "docs.example,\n*.internal.corp");
  form.set("field:username", "lumen");
  form.set("field:password", "");
  form.set("field:totp_secret", "");
  return form;
}

test("the Credential Vault searches names, descriptions, kinds, and bound hosts", () => {
  for (const query of [" work ", "TEAM DOCUMENTS", "login", "docs.example"]) {
    expect(filterVaultCredentials([saved], query)).toEqual([saved]);
  }
  expect(filterVaultCredentials([saved], "lumen")).toEqual([]);
});

test("the vault editor keeps template labels local when updating captured credentials", () => {
  const credential: VaultCredential = { ...saved, fields: [
    { name: "username", label: "Username", secret: false, value: "old" },
    { name: "password", secret: true, hasValue: true },
  ] };
  expect(credential.fields.map(field => credentialFieldLabel("ja", credential.kind, field)))
    .toEqual(["Username", "パスワード"]);
  const form = loginForm();
  form.set("field:password", "new");
  const { update } = vaultCredentialUpdate(form, credential.kind, credential.fields, credential)!;
  expect(update.fields).toStrictEqual([
    { name: "username", label: "Username", value: "lumen" },
    { name: "password", value: "new" },
  ]);
});

test("the vault editor preserves omitted secrets, rotates only entered values, and sends explicit clears", async () => {
  const form = loginForm();
  expect(vaultCredentialUpdate(form, saved.kind, saved.fields, saved)?.update).toEqual({
    name: "Work account", description: "Team documents", allowedHosts: ["docs.example", "*.internal.corp"],
    requireApprovalOnUse: false, allowInQuery: false, revision: 1, fields: [],
  });
  form.set("field:password", " replacement with spaces ");
  form.set("clear:totp_secret", "on");
  form.set("requireApprovalOnUse", "on");
  form.set("allowInQuery", "on");
  const { update } = vaultCredentialUpdate(form, saved.kind, saved.fields, saved)!;
  const daemon = "https://daemon.example";
  const scope = { expectedOrigin: daemon, connectionGeneration: "0" };
  let selectedDaemon = daemon;
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: () => selectedDaemon,
  });
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({ ...saved, revision: 2 }));
  try {
    expect((await agentDaemon.saveVaultCredential(update, saved.handle, scope)).revision).toBe(2);
    selectedDaemon = "https://different-daemon.example";
    await expect(agentDaemon.saveVaultCredential(update, saved.handle, scope)).rejects.toMatchObject({ problem: { code: "desktop_connection_changed" } });
    expect(fetcher).toHaveBeenCalledTimes(1);
    const [url, request] = fetcher.mock.calls[0]!;
    expect(url).toBe(`${daemon}/settings/credential-vault/vault%3Alogin`);
    expect(request?.method).toBe("PATCH");
    expect(new Headers(request?.headers).get("authorization")).toBe("Bearer fixture-pairing");
    expect(new Headers(request?.headers).get("x-metheus-protocol-version")).toBe("9");
    expect(JSON.parse(String(request?.body))).toEqual({
      name: "Work account", description: "Team documents", allowedHosts: ["docs.example", "*.internal.corp"],
      requireApprovalOnUse: true, allowInQuery: true, revision: 1,
      fields: [
        { name: "password", label: "Password", value: " replacement with spaces " },
        { name: "totp_secret", label: "TOTP secret", value: null },
      ],
    });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("retrying a vault edit requires every submitted replacement until explicitly discarded", () => {
  const form = loginForm();
  form.set("field:password", "fixture-password");
  form.set("field:totp_secret", "fixture-totp");
  const submitted = vaultCredentialUpdate(form, saved.kind, saved.fields, saved)!;
  expect([...submitted.replacements]).toEqual(["password", "totp_secret"]);

  const retry = loginForm();
  const prepare = () => vaultCredentialUpdate(retry, saved.kind, saved.fields, saved, submitted.replacements);
  expect(prepare()).toBeUndefined();
  retry.set("field:password", "fixture-reentered-password");
  expect(prepare()).toBeUndefined();
  retry.set("clear:totp_secret", "on");
  expect(prepare()).toBeUndefined();
  retry.delete("clear:totp_secret");
  retry.set("field:totp_secret", "fixture-reentered-totp");
  expect(prepare()?.update.fields).toEqual([
    { name: "password", label: "Password", value: "fixture-reentered-password" },
    { name: "totp_secret", label: "TOTP secret", value: "fixture-reentered-totp" },
  ]);

  retry.delete("field:totp_secret");
  submitted.replacements.delete("totp_secret");
  expect(prepare()?.update.fields).toEqual([
    { name: "password", label: "Password", value: "fixture-reentered-password" },
  ]);
});

test("retrying vault creation also requires any optional secret that was submitted", () => {
  const fields = [{ name: "verification_code", label: "Verification code", secret: true, hasValue: false }] as const;
  const form = new FormData();
  form.set("name", "New credential");
  form.set("field:verification_code", "fixture-code");
  const { replacements } = vaultCredentialUpdate(form, "custom", fields)!;
  form.delete("field:verification_code");
  expect(vaultCredentialUpdate(form, "custom", fields, undefined, replacements)).toBeUndefined();
  replacements.delete("verification_code");
  const retried = vaultCredentialUpdate(form, "custom", fields, undefined, replacements)?.update;
  expect(retried).toMatchObject({ kind: "custom", fields: [] });
  expect(retried).not.toHaveProperty("revision");
});
