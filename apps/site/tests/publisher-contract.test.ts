import { createHash } from "node:crypto";
import { expect, test } from "bun:test";
import { handlePluginCloudRequest } from "../server/plugins.ts";

test("the publisher serves the raw and normalised catalog through its existing routes", async () => {
  const publisher = "https://publisher-contract.invalid";
  const originalFetch = globalThis.fetch;
  const previous = {
    url: process.env.PLUGIN_CLOUD_URL, secret: process.env.OAUTH_STATE_SECRET,
    oidc: process.env.VERCEL_OIDC_TOKEN,
  };
  process.env.PLUGIN_CLOUD_URL = publisher;
  process.env.OAUTH_STATE_SECRET = "publisher-contract-secret-at-least-32b";
  process.env.VERCEL_OIDC_TOKEN = "fixture-oidc";
  const seen: string[] = [];
  globalThis.fetch = Object.assign(async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(input instanceof Request ? input.url : String(input));
    seen.push(url.href);
    if (url.hostname === "skills.sh" && url.pathname === "/api/v1/skills") {
      return Response.json({
        data: [{ id: "owner/repo/fixture-skill", name: "Fixture", source: "owner/repo", installs: 3, undocumented: true }],
        pagination: { page: 2, perPage: 12, total: 30, hasMore: false },
      });
    }
    return new Response(null, { status: 404 });
  }, { preconnect: originalFetch.preconnect });
  try {
    const raw = await handlePluginCloudRequest(new Request(`${publisher}/api/plugins/catalog?cursor=2&view=hot`));
    expect(raw.status).toBe(200);
    expect(await raw.json()).toMatchObject({ data: [{ undocumented: true }] });
    delete process.env.VERCEL_OIDC_TOKEN;
    const unavailable = await handlePluginCloudRequest(new Request(`${publisher}/api/plugins/catalog?cursor=2&view=hot`));
    expect(unavailable.status).toBe(503);
    process.env.VERCEL_OIDC_TOKEN = "fixture-oidc";
    const normalised = await handlePluginCloudRequest(new Request(`${publisher}/api/plugins/catalog/normalised?cursor=2&view=hot`));
    expect(normalised.status).toBe(200);
    expect(await normalised.json()).toEqual({
      skills: [{ id: "owner/repo/fixture-skill", name: "Fixture", source: "owner/repo",
        sourceType: "github", installUrl: "https://github.com/owner/repo", installs: 3 }],
      pagination: { page: 2, perPage: 12, total: 30, hasMore: false },
    });
    expect(seen.some((href) => href.startsWith("https://skills.sh/api/v1/skills?"))).toBe(true);
    expect(seen.some((href) => href.includes("/api/plugins/catalog"))).toBe(false);
  } finally {
    globalThis.fetch = originalFetch;
    for (const [key, value] of Object.entries({ PLUGIN_CLOUD_URL: previous.url, OAUTH_STATE_SECRET: previous.secret, VERCEL_OIDC_TOKEN: previous.oidc })) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
});

test("the publisher starts, exchanges and refreshes a Linear OAuth grant", async () => {
  const publisher = "https://publisher-contract.invalid";
  const redirect = `${publisher}/api/plugins/oauth/callback`;
  const daemon = "http://127.0.0.1:8765/api/plugins/oauth/callback";
  const localState = "fixture-daemon-state".repeat(2);
  const verifier = "fixture-daemon-verifier".repeat(3);
  const challenge = createHash("sha256").update(verifier).digest("base64url");
  const env = {
    PLUGIN_CLOUD_URL: publisher, OAUTH_STATE_SECRET: "publisher-contract-secret-at-least-32b",
    OAUTH_LINEAR_CLIENT_ID: "fixture-client", OAUTH_LINEAR_CLIENT_SECRET: "fixture-client-secret",
  };
  const previous = Object.fromEntries(Object.keys(env).map(key => [key, process.env[key]]));
  Object.assign(process.env, env);
  const originalFetch = globalThis.fetch;
  const grants: URLSearchParams[] = [];
  globalThis.fetch = Object.assign(async (input: string | URL | Request, init?: RequestInit) => {
    expect(String(input)).toBe("https://api.linear.app/oauth/token");
    expect(init?.redirect).toBe("error");
    expect(init?.body).toBeInstanceOf(URLSearchParams);
    grants.push(init?.body as URLSearchParams);
    const count = grants.length;
    return Response.json({ access_token: `access-${count}`, refresh_token: `refresh-${count}`, expires_in: 3600, token_type: "Bearer" });
  }, { preconnect: originalFetch.preconnect });
  const post = (path: string, body: unknown) => handlePluginCloudRequest(new Request(`${publisher}/api/plugins/oauth/${path}`, {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body),
  }));
  try {
    const result = await post("start", { providerId: "linear", callbackUrl: daemon, localState, challenge });
    expect(result.status).toBe(200);
    const authorization = new URL((await result.json()).url);
    expect(authorization.origin + authorization.pathname).toBe("https://linear.app/oauth/authorize");
    expect(Object.fromEntries(authorization.searchParams)).toMatchObject({
      client_id: env.OAUTH_LINEAR_CLIENT_ID, redirect_uri: redirect,
      scope: "read,write", prompt: "consent", code_challenge: challenge, code_challenge_method: "S256",
    });
    const state = authorization.searchParams.get("state")!;
    const callback = await handlePluginCloudRequest(new Request(`${redirect}?${new URLSearchParams({ state, code: "fixture-code" })}`));
    expect(callback.status).toBe(303);
    const destination = new URL(callback.headers.get("location")!);
    expect(destination.origin + destination.pathname).toBe(daemon);
    expect(Object.fromEntries(destination.searchParams)).toEqual({ state: localState, code: "fixture-code", brokerState: state });
    const invalid = await post("token", { grantType: "authorization_code", code: "fixture-code", state, verifier: "a".repeat(43) });
    expect(invalid.status).toBe(400);
    expect(grants).toHaveLength(0);
    const exchange = await post("token", { grantType: "authorization_code", code: "fixture-code", state, verifier });
    expect(exchange.status).toBe(200);
    expect(await exchange.json()).toMatchObject({ access_token: "access-1", refresh_token: "refresh-1" });
    const refresh = await post("token", { grantType: "refresh_token", providerId: "linear", refreshToken: "refresh-1" });
    expect(refresh.status).toBe(200);
    expect(await refresh.json()).toMatchObject({ access_token: "access-2", refresh_token: "refresh-2" });
    expect(grants.map(form => Object.fromEntries(form))).toEqual([
      { grant_type: "authorization_code", code: "fixture-code", redirect_uri: redirect, code_verifier: verifier,
        client_id: env.OAUTH_LINEAR_CLIENT_ID, client_secret: env.OAUTH_LINEAR_CLIENT_SECRET },
      { grant_type: "refresh_token", refresh_token: "refresh-1",
        client_id: env.OAUTH_LINEAR_CLIENT_ID, client_secret: env.OAUTH_LINEAR_CLIENT_SECRET },
    ]);
  } finally {
    globalThis.fetch = originalFetch;
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
});
