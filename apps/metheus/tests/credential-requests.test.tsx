import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderToStaticMarkup } from "react-dom/server";
import { CredentialRequestCard } from "../src/components/CredentialRequestCard.tsx";
import { agentDaemon } from "../src/lib/agentDaemon.ts";
import { applyConversationFrame, createConversationFeed } from "../src/lib/conversationSession.ts";
import { takeCredentialFields, type CredentialRequest } from "../src/lib/credentialRequests.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { installNativeFixture } from "./helpers/native-daemon.ts";

const pending: CredentialRequest = {
  id: "request-1", bot: "fixture-bot", status: "pending", kind: "login", persistence: "vault",
  label: "**Log in**", reason: "<img src=x> [click](https://ignored.example)",
  url: "https://accounts.example.test:8443/setup", allowedHosts: [],
  fields: [{ name: "username", label: "Username", secret: false }, { name: "password", label: "Password", secret: true }],
};

test.each([
  ["en", "Username", "Password", "API token"],
  ["ja", "ユーザー名", "パスワード", "API トークン"],
  ["zh-Hans", "用户名", "密码", "API 令牌"],
  ["zh-Hant", "使用者名稱", "密碼", "API 權杖"],
] as const)("%s localizes only daemon-supplied Credential Request fields", (locale, username, password, token) => {
  const render = (request: CredentialRequest) => renderToStaticMarkup(
    <DisplayLanguageProvider preferredLanguages={[locale]}>
      <QueryClientProvider client={new QueryClient()}>
        <CredentialRequestCard request={request} scope={{ expectedOrigin: "https://daemon.example", connectionGeneration: "0" }} disabled={false} />
      </QueryClientProvider>
    </DisplayLanguageProvider>,
  );
  const login = render({ ...pending, fields: [{ name: "username", secret: false }, { name: "password", secret: true }] });
  expect(login).toContain(`>${username}<`);
  expect(login).toContain(`>${password}<`);
  expect(render({ ...pending, kind: "api_token", fields: [{ name: "token", secret: true }] })).toContain(`>${token}<`);
  expect(render(pending)).toContain(">Username<");
  expect(render(pending)).toContain(">Password<");
});

test("a terminal credential event closes the native card and later pending replay cannot revive it", () => {
  const feed = createConversationFeed();
  const query = new QueryClient();
  const baseUrl = "https://daemon.example";
  const render = (request: CredentialRequest) => renderToStaticMarkup(
    <DisplayLanguageProvider preferredLanguages={["ja"]}>
      <QueryClientProvider client={query}><CredentialRequestCard request={request} scope={{ expectedOrigin: baseUrl, connectionGeneration: "0" }} disabled={false} /></QueryClientProvider>
    </DisplayLanguageProvider>,
  );
  const position = new Map<string, string>();
  const frame = (id: string, request: CredentialRequest) => {
    if (!position.has(request.id)) position.set(request.id, id);
    return applyConversationFrame(feed, { id, event: "item", data: {
      kind: "credential_request", credentialRequest: request,
      position: position.get(request.id)!, settled: request.status !== "pending",
    } });
  };
  frame("10", pending);
  const html = render(feed.credentialRequests.get(pending.id)!);
  expect(html).toContain("**Log in**");
  expect(html).toContain(">Username<");
  expect(html).toContain("&lt;img src=x&gt; [click](https://ignored.example)");
  expect(html).not.toContain('href="https://ignored.example"');
  expect(html).toContain('rel="noopener noreferrer nofollow"');
  expect(html).toContain("accounts.example.test:8443");
  expect(html).toContain('type="password"');
  expect(html).toContain("Visible to Bot");
  expect(html).toContain("Will save to Credential Vault");
  for (const [index, status] of (["fulfilled", "declined", "stale"] as const).entries()) {
    const request = { ...pending, id: `request-${index + 2}` };
    frame(String(11 + index * 3), request);
    frame(String(12 + index * 3), { ...request, status });
    frame(String(13 + index * 3), request);
    const terminal = feed.credentialRequests.get(request.id)!;
    expect(terminal.status).toBe(status);
    expect(render(terminal)).not.toContain('type="password"');
  }
  frame("21", { ...pending, status: "fulfilled", fulfillment: { persistence: "ephemeral" } });
  expect(render(feed.credentialRequests.get(pending.id)!)).toContain("Used once");
  const saved = { ...pending, id: "saved", persistence: "ephemeral" } as const;
  frame("22", saved);
  frame("23", { ...saved, status: "fulfilled", fulfillment: { persistence: "vault", name: "Operations" } });
  expect(render(feed.credentialRequests.get(saved.id)!)).toContain("Saved · Operations");
  const oneTime = render({ ...pending, persistence: "ephemeral" });
  expect(oneTime).toContain('type="password"');
  expect(oneTime).toContain("One-time use only — expires after this task or 10 minutes");
  expect(oneTime).toContain("Bound hosts: None");
  expect(oneTime).toContain('role="switch"');
  expect(oneTime).toContain('aria-checked="true"');
  expect(html).toContain('aria-checked="false"');
  const submitButton = /<button[^>]*type="submit"[^>]*>Submit<\/button>/;
  expect(html.match(submitButton)?.[0]).toContain(' disabled=""');
  expect(oneTime.match(submitButton)?.[0]).toBeDefined();
  expect(oneTime.match(submitButton)?.[0]).not.toContain(' disabled=""');
});

test.each(["vault", "ephemeral"] as const)("%s capture clears fields before sending them only to the paired daemon", async (persistence) => {
  const daemon = "https://daemon.example";
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: daemon,
  });
  const inputs = [{ name: "username", value: "analyst" }, { name: "password", value: "fixture-password" }];
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(new Response(null, { status: 202 }));
  try {
    const fields = takeCredentialFields(inputs);
    expect(inputs.map(input => input.value)).toEqual(["", ""]);
    await agentDaemon.resolveCredentialRequest(pending, {
      decision: "save", persistence, name: "Reports", allowedHosts: ["api.example.test"], fields,
    }, { expectedOrigin: daemon, connectionGeneration: "0" });
    const [url, options] = fetcher.mock.calls[0]!;
    expect(url).toBe(`${daemon}/bots/fixture-bot/credential-requests/request-1`);
    expect(options).toMatchObject({ method: "POST", redirect: "error", cache: "no-store" });
    expect(new Headers(options?.headers).get("Authorization")).toBe("Bearer fixture-pairing");
    expect(new Headers(options?.headers).get("x-metheus-protocol-version")).toBe("9");
    expect(JSON.parse(String(options?.body))).toEqual({
      decision: "save", persistence, name: "Reports", allowedHosts: ["api.example.test"],
      fields: { username: "analyst", password: "fixture-password" },
    });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});
