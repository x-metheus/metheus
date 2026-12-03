import { expect, spyOn, test } from "bun:test";
import { agentDaemon, type VaultCredential } from "../src/lib/agentDaemon.ts";
import { filterVaultCredentials, vaultCredentialUpdate } from "../src/lib/vaultCredentials.ts";
import type { Shell } from "../src/lib/shell.ts";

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

test("the vault editor preserves omitted secrets, rotates only entered values, and sends explicit clears", async () => {
  const form = loginForm();
  expect(vaultCredentialUpdate(form, saved.kind, saved.fields, saved)).toEqual({
    name: "Work account", description: "Team documents", allowedHosts: ["docs.example", "*.internal.corp"],
    requireApprovalOnUse: false, allowInQuery: false, revision: 1, fields: [],
  });
  form.set("field:password", " replacement with spaces ");
  form.set("clear:totp_secret", "on");
  form.set("requireApprovalOnUse", "on");
  form.set("allowInQuery", "on");
  const update = vaultCredentialUpdate(form, saved.kind, saved.fields, saved);
  const daemon = "https://daemon.example";
  let selectedDaemon = daemon;
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    service: { baseUrl: () => selectedDaemon, deviceToken: () => "fixture-pairing" },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json({ ...saved, revision: 2 }));
  try {
    expect((await agentDaemon.saveVaultCredential(daemon, update, saved.handle)).revision).toBe(2);
    selectedDaemon = "https://different-daemon.example";
    await expect(agentDaemon.saveVaultCredential(daemon, update, saved.handle)).rejects.toThrow("The daemon connection changed");
    expect(fetcher).toHaveBeenCalledTimes(1);
    const [url, request] = fetcher.mock.calls[0]!;
    expect(url).toBe(`${daemon}/settings/credential-vault/vault%3Alogin`);
    expect(request?.method).toBe("PATCH");
    expect(new Headers(request?.headers).get("authorization")).toBe("Bearer fixture-pairing");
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
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});
