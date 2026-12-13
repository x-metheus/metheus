import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, readlinkSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { verifyNotices } from "./verify-notices";

const nativeScript = path.join(import.meta.dirname, "windows-app/native.ps1");
const archive = process.env.METHEUS_SMOKE_AGENT_ARCHIVE;
assert.ok(archive, "Set METHEUS_SMOKE_AGENT_ARCHIVE to the native daemon archive");
const app = process.env.METHEUS_SMOKE_APP;
const evidence = process.env.METHEUS_SMOKE_EVIDENCE;
const profile = process.env.METHEUS_SMOKE_DIR;
const desktopPreferences = process.env.METHEUS_SMOKE_AGENT_PROFILE;
const root = mkdtempSync(path.resolve(os.tmpdir(), "agent-release-"));
const home = path.join(app && profile ? profile : root, "home");
const daemonHome = path.join(home, ".metheus");
const configPath = path.join(daemonHome, "config.toml");
const tokenPath = path.join(daemonHome, "settings-token");
const instanceIdPath = path.join(daemonHome, "instance-id");
const settings = { provider: "openai", model: "gpt-4.1-mini", apiKey: "release-smoke-key" };
const marker = "The fixture swatch is cobalt. Reference QN-731.";
const readMarker = "Fixture file contains cobalt.";
const looseFile = path.join(root, "sample.txt");
writeFileSync(looseFile, readMarker);
const checks: string[] = [];
const failures: string[] = [];
const provider = Bun.serve({ hostname: "127.0.0.1", port: app ? 18443 : 0, async fetch(request) {
  try {
    assert.equal(new URL(request.url).pathname, "/v1/chat/completions");
    assert.equal(request.headers.get("authorization"), `Bearer ${settings.apiKey}`);
    const { messages, model } = await request.json();
    assert.equal(model, settings.model);
    const user = [...messages].reverse().find(message => message.role === "user");
    const input = JSON.stringify(user.content);
    const last = messages.at(-1);
    function chunk(delta: object, finish_reason: string | null = null) {
      return `data: ${JSON.stringify({ id: "release-smoke", object: "chat.completion.chunk", created: 1, model,
        choices: [{ index: 0, delta, finish_reason }] })}\n\n`;
    }
    let reply = "The swatch is cobalt.";
    let tool: { name: string; arguments: string } | undefined;
    if (input.includes("Recall QN-731")) {
      if (last.role === "tool") {
        assert.match(last.content, /The fixture swatch is cobalt/);
        reply = "Recalled cobalt from QN-731.";
      } else tool = { name: "recall", arguments: JSON.stringify({ query: "QN-731" }) };
    } else if (input.includes("Read the fixture on this computer")) {
      if (last.role === "tool") {
        assert.match(last.content, /Executed on .+\./);
        assert.match(last.content, /Fixture file contains cobalt/);
        reply = "The desktop file contains cobalt.";
      } else tool = { name: "desktop_read", arguments: JSON.stringify({ device: "this computer", path: looseFile }) };
    } else if (input.includes("Read the host fixture")) {
      if (last.role === "tool") {
        assert.match(last.content, /Fixture file contains cobalt/);
        reply = "The host file contains cobalt.";
      } else tool = { name: "read", arguments: JSON.stringify({ path: "sample.txt" }) };
    } else if (input.includes("Read the attachment")) assert.ok(input.includes(readMarker), "provider received the attached text");
    const delta = tool ? { role: "assistant", tool_calls: [{ index: 0, id: `smoke_${tool.name}`, type: "function", function: tool }] }
      : { role: "assistant", content: reply };
    const end = chunk({}, tool ? "tool_calls" : "stop") + "data: [DONE]\n\n";
    const headers = { "content-type": "text/event-stream" };
    if (input.includes(marker) && !tool) {
      const bytes = new TextEncoder();
      const midpoint = Math.floor(reply.length / 2);
      return new Response(new ReadableStream({
        async start(stream) {
          stream.enqueue(bytes.encode(chunk({ role: "assistant", content: reply.slice(0, midpoint) })));
          await Bun.sleep(300);
          stream.enqueue(bytes.encode(chunk({ content: reply.slice(midpoint) }) + end));
          stream.close();
        },
      }), { headers });
    }
    return new Response(chunk(delta) + end, { headers });
  } catch (error) {
    failures.push(String(error));
    return new Response("fixture rejected request", { status: 500 });
  }
} });

async function until<T>(label: string, attempt: () => T | Promise<T>, timeout = 35_000): Promise<NonNullable<T>> {
  const deadline = Date.now() + timeout;
  let last: unknown;
  while (Date.now() < deadline) {
    try {
      const result = await attempt();
      if (result) return result as NonNullable<T>;
    } catch (error) { last = error; }
    await Bun.sleep(150);
  }
  throw new Error(`${label}: ${last ?? failures.at(-1) ?? "timed out"}`);
}
function pass(label: string) { checks.push(label); console.log(`PASS ${label}`); }
function command(args: string[], env = process.env) {
  const child = Bun.spawnSync(args, { stdin: "ignore", env });
  assert.equal(child.exitCode, 0, child.stderr.toString());
  return child.stdout.toString();
}
// Only the wire fields used by this standalone smoke script.
type Health = { service: string; instanceId: string; protocolVersion: number };
type PairingCode = { code: string };
type PairingExchange = { token: string };
type PairedDevices = { devices: unknown[] };
type RecallAvailability = { status: "loading" | "ready" | "unavailable" };
type ConversationSnapshot = {
  items: (
    | { kind: "message"; message: { text: string } }
    | { kind: "approval" | "credential_request" }
  )[];
};
type DeviceAuthorization = { token: string; protocolVersion: number };

async function request(origin: string, route: string, authorization?: string | DeviceAuthorization, body?: object, method = body ? "POST" : "GET") {
  const headers = new Headers();
  if (authorization) {
    headers.set("Authorization", `Bearer ${typeof authorization === "string" ? authorization : authorization.token}`);
    if (typeof authorization !== "string") headers.set("x-metheus-protocol-version", String(authorization.protocolVersion));
  }
  if (body) headers.set("Content-Type", "application/json");
  const response = await fetch(`${origin}${route}`, { method, headers, ...(body && { body: JSON.stringify(body) }), signal: AbortSignal.timeout(30_000) });
  assert.ok(response.ok, `${method} ${route}: ${response.status}`);
  return response;
}
async function ready(origin: string) {
  return until("Agent Daemon listener", async () => {
    const health: Health = await (await request(origin, "/health")).json();
    return health.service === "metheus-agent-daemon" ? health : undefined;
  });
}
async function recallReady(origin: string, token: string) {
  await until("offline bundled Recall", async () => {
    const status: RecallAvailability = await (await request(origin, "/recall/status", token)).json();
    if (status.status === "unavailable") throw new Error(JSON.stringify(status));
    return status.status === "ready";
  });
}
let standalone: Bun.Subprocess<"ignore", "pipe", "inherit"> | undefined;
async function listeningAddress(stdout: ReadableStream<Uint8Array>) {
  const decoder = new TextDecoder();
  let output = "";
  for await (const chunk of stdout) {
    output += decoder.decode(chunk, { stream: true });
    const origin = output.match(/^LISTENING (http:\/\/127\.0\.0\.1:\d+)\r?\n/m)?.[1];
    if (origin) return origin;
  }
  throw new Error("Standalone Agent Daemon exited without announcing a loopback address");
}
async function stopStandalone() {
  if (!standalone) return;
  const child = standalone;
  child.kill();
  if (await Promise.race([child.exited, delay(5000, null, { ref: false })]) === null) {
    child.kill("SIGKILL");
    if (await Promise.race([child.exited, delay(5000, null, { ref: false })]) === null) {
      throw new Error(`Standalone Agent Daemon (PID ${child.pid}) did not exit after SIGKILL`);
    }
    standalone = undefined;
    throw new Error(`Standalone Agent Daemon (PID ${child.pid}) did not stop within five seconds`);
  }
  standalone = undefined;
}
let session = "";
const driver = "http://127.0.0.1:4444";
const elementKey = "element-6066-11e4-a52e-4f735466cecf";
async function wd(method: string, route: string, body?: object) {
  const response = await fetch(`${driver}${route}`, { method, headers: { "content-type": "application/json" },
    ...(body && { body: JSON.stringify(body) }), signal: AbortSignal.timeout(20_000) });
  const { value } = await response.json();
  assert.ok(response.ok && !value?.error, `WebDriver ${route}: ${value?.message ?? response.status}`);
  return value;
}
const browser = (method: string, route: string, body?: object) => wd(method, `/session/${session}${route}`, body);
const script = (source: string, args: unknown[] = []) => browser("POST", "/execute/sync", { script: source, args });
const visible = (text: string) => until(text, async () => (await script("return document.body.innerText")).includes(text));
const input = async (selector: string, text: string) => {
  const found = await until(selector, () => browser("POST", "/element", { using: "css selector", value: selector }));
  await browser("POST", `/element/${found[elementKey]}/value`, { text });
};
const field = async (label: string, text: string) => {
  const id = await until(label, () => script("return [...document.querySelectorAll('label')].find(el => el.textContent.includes(arguments[0]))?.htmlFor", [label]));
  await input(`[id=${JSON.stringify(id)}]`, text);
};
const control = (label: string) => until(label, () => script(`
  return [...document.querySelectorAll('button, [role="menuitem"]')].find(el =>
    el.getClientRects().length && !el.disabled && el.getAttribute('aria-disabled') !== 'true' &&
    (el.textContent.trim() === arguments[0] || el.getAttribute('aria-label') === arguments[0]));
`, [label]));
async function click(label: string) {
  const button = await control(label);
  await browser("POST", `/element/${button[elementKey]}/click`, {});
}
async function closeSettings() {
  await click("Close Settings");
  await until("Settings dialog dismissed", () => script(`
    return !document.querySelector('button[aria-label="Close Settings"]');
  `));
}
async function stopDesktopProcess(executable: string) {
  assert.ok(profile);
  await until(`${executable} exits`, () => {
    const pids = process.platform === "win32"
      ? JSON.parse(command(["pwsh", "-NoProfile", "-File", nativeScript, "processes", executable])) as number[]
      : readdirSync("/proc").filter(entry => /^\d+$/.test(entry)).flatMap(entry => {
        try {
          return path.basename(readlinkSync(`/proc/${entry}/exe`)) === executable &&
            readFileSync(`/proc/${entry}/environ`, "utf8").split("\0").includes(`METHEUS_SMOKE_DIR=${profile}`) ? [Number(entry)] : [];
        } catch { return []; }
      });
    for (const pid of pids) { try { process.kill(pid, "SIGTERM"); } catch {} }
    return pids.length === 0;
  });
}
async function closeDesktop() {
  if (!session) return;
  assert.ok(app);
  await browser("DELETE", "").catch(() => {});
  session = "";
  await stopDesktopProcess(process.platform === "win32" ? app : "metheus");
}
async function openDesktop() {
  session = (await wd("POST", "/session", { capabilities: { alwaysMatch: { "tauri:options": { application: app } } } })).sessionId;
  await browser("POST", "/window/rect", { width: 1320, height: 900 });
  const engine = await script("return { origin: location.origin, agent: navigator.userAgent }");
  assert.match(engine.origin, /^(tauri:\/\/localhost|https?:\/\/tauri\.localhost)$/);
  console.log(`Native WebView ${engine.agent}`);
}
async function nativeWindow(title: string) {
  assert.ok(existsSync("/etc/metheus-linux-app") && process.env.DISPLAY === ":99" &&
    process.env.METHEUS_SMOKE_DIR?.startsWith("/tmp/metheus-webkit-"), "requires the private native smoke display");
  return until(title, () => command(["xdotool", "search", "--onlyvisible", "--name", `^${title}$`]).trim().split("\n").at(-1));
}

try {
  if (app) {
    // The platform entrypoint sets the home before starting WebDriver and this harness.
    const homeVariable = process.platform === "win32" ? "USERPROFILE" : "HOME";
    assert.ok(profile && path.isAbsolute(profile), "Desktop smoke requires an isolated native profile");
    assert.ok(desktopPreferences && path.isAbsolute(desktopPreferences), "Desktop smoke requires an isolated desktop preferences directory");
    assert.equal(process.env[homeVariable], home, `Start the native driver with ${homeVariable} set to the smoke home`);
  }
  mkdirSync(home, { recursive: true });
  mkdirSync(daemonHome, { mode: 0o700 });
  writeFileSync(configPath, "listen_port = 0\nhost_tools_enabled = true\n");
  const unpacked = path.join(root, "standalone");
  mkdirSync(unpacked);
  command(["tar", "-xzf", archive, "-C", unpacked]);
  const binary = path.join(unpacked, `metheus-agent-daemon${process.platform === "win32" ? ".exe" : ""}`);
  verifyNotices(command([binary, "--notices"]));
  pass("Standalone archive exposes generated third-party notices");
  standalone = Bun.spawn([binary], { cwd: root, stdin: "ignore", stdout: "pipe", stderr: "inherit", env: {
    ...process.env, HOME: home, USERPROFILE: home,
    METHEUS_AGENT_RECALL_MODEL_DIR: undefined, METHEUS_AGENT_RECALL_BUNDLE_DIR: undefined,
    METHEUS_AGENT_RECALL_MODEL_SOURCE: "http://127.0.0.1:1", METHEUS_AGENT_RECALL_DOWNLOAD: "1",
    OPENAI_BASE_URL: `http://127.0.0.1:${provider.port}/v1`, OPENAI_API_KEY: undefined,
  } });
  const origin = await Promise.race([
    listeningAddress(standalone.stdout),
    delay(35_000, undefined, { ref: false }).then(() => { throw new Error("Standalone Agent Daemon listener timed out"); }),
  ]);
  const health = await ready(origin);
  const instanceId = readFileSync(instanceIdPath, "utf8").trim();
  assert.equal(health.instanceId, instanceId);
  assert.ok(Number.isInteger(health.protocolVersion) && health.protocolVersion > 0, "Agent Daemon declares a protocol version");
  const operator = readFileSync(tokenPath, "utf8").trim();
  writeFileSync(path.join(daemonHome, "workspace/sample.txt"), readMarker);
  await recallReady(origin, operator);
  assert.deepEqual(await (await request(origin, "/bots", operator)).json(), []);
  pass("Standalone Agent Daemon starts with an empty Bot list");
  const status = await (await request(origin, "/settings", operator, settings, "PUT")).json();
  assert.deepEqual(status.active, { provider: "openai", model: settings.model, source: "saved" });
  assert.equal(status.storedCredentials.openai, true);
  const { code }: PairingCode = await (await request(origin, "/api/pairing/codes", operator, { name: "Release smoke" })).json();
  const { token }: PairingExchange = await (await request(origin, "/api/pairing/exchange", undefined, { code })).json();
  assert.ok(token);
  const device = { token, protocolVersion: health.protocolVersion };
  const { id } = await (await request(origin, "/bots", device, { name: "Standalone fixture" })).json();
  const turn = async (text: string, attachments?: object[]) => (await request(origin, `/bots/${id}/messages`, device, { text, attachments })).text();
  assert.match(await turn(marker), /event: committed/);
  assert.match(await turn("Read the attachment", [{ type: "inline", name: "sample.txt", mediaType: "text/plain", content: readMarker }]), /event: committed/);
  const rules = { alwaysAsk: [], allowWithoutAsking: [] };
  // The standalone fixture has no desktop to approve the host read.
  await request(origin, "/settings/bot-permissions", operator, { ...rules, mode: "run_all" }, "PUT");
  assert.match(await turn("Read the host fixture"), /The host file contains cobalt/);
  await request(origin, "/settings/bot-permissions", operator, { ...rules, mode: "automatic_review" }, "PUT");
  assert.match(await turn("Recall QN-731"), /Recalled cobalt from QN-731/);
  const history: ConversationSnapshot = await (await request(origin, `/bots/${id}`, device)).json();
  assert.equal(history.items.find(item => item.kind === "message")?.message.text, marker);
  pass("Standalone archive launches, pairs, configures a provider, persists Conversation and attachments, runs a host tool, and recalls offline");

  await stopStandalone();
  if (app) {
    const port = 18444;
    const local = `http://127.0.0.1:${port}`;
    assert.ok(desktopPreferences);
    mkdirSync(desktopPreferences, { recursive: true });
    const disabled = path.join(desktopPreferences, "disable-autostart");
    writeFileSync(configPath, `listen_port = ${port}\n`);
    writeFileSync(disabled, "", { flag: "wx" });
    try {
      await until("native driver", async () => (await fetch(`${driver}/status`)).ok);
      await openDesktop();
      await visible("Connect to an Agent Daemon");
      await click("Check local daemon");
      assert.equal(await fetch(`${local}/health`, { signal: AbortSignal.timeout(1000) }).then(() => true, () => false), false);
      await closeDesktop();
    } finally {
      rmSync(disabled);
    }
    await openDesktop();
    await click("Start or check local daemon");
    assert.equal((await ready(local)).instanceId, instanceId);
    assert.ok(readFileSync(tokenPath, "utf8").trim() === operator, "desktop launch preserves the settings token");
    await recallReady(local, operator);
    await click("Pair local daemon");
    await until("paired device stored by the native shell", () => {
      const credential = process.platform === "win32"
        ? command(["pwsh", "-NoProfile", "-File", nativeScript, "credential", "-CredentialTarget", "agent-daemon-connection.com.metheus.desktop"])
        : command(["secret-tool", "lookup", "service", "com.metheus.desktop", "username", "agent-daemon-connection"]);
      return JSON.parse(credential)?.baseUrl === local;
    });
    await closeDesktop();
    await openDesktop();
    await visible("Standalone fixture");
    const { devices }: PairedDevices = await (await request(local, "/api/devices/paired", operator)).json();
    assert.equal(devices.length, 2);
    pass("Packaged WebView honors disabled launch, starts the bundled daemon in the shared Daemon Home, and reopens the paired desktop with the standalone Bot");
    await click("Settings");
    await visible("Start the local daemon on launch");
    await until("Settings content scrolls from below the close button at the right edge", () => script(`
      const close = document.querySelector('button[aria-label="Close Settings"]');
      const dialog = close.closest('[role="dialog"]');
      const pane = dialog.querySelector('[role="region"][aria-label="General"]');
      const bounds = pane.getBoundingClientRect();
      return getComputedStyle(pane).overflowY === 'auto' &&
        Math.abs(dialog.getBoundingClientRect().right - bounds.right) < 1 &&
        bounds.top >= close.getBoundingClientRect().bottom;
    `));
    await input('input[aria-label="Search settings"]', "model");
    await until("the provider setting matches the search", () => script(`
      const results = document.querySelectorAll('nav[aria-label="Settings search results"] button');
      return results.length === 1 && results[0].getAttribute('aria-label') === 'Provider configurations, Providers';
    `));
    await click("Provider configurations, Providers");
    await until("Providers is highlighted", () => script(`
      return document.querySelector('nav[aria-label="Settings sections"] button[aria-current]')?.textContent.trim() === 'Providers';
    `));
    await visible(settings.model);
    await click("Add provider");
    await click("Anthropic");
    await field("Model ID", "claude-sonnet-4-6");
    await field("API key", "release-smoke-anthropic-key");
    await click("Save daemon Settings");
    await visible("Daemon Settings saved.");
    await click("Configure OpenAI");
    await field("Model ID", settings.model);
    await click("Save daemon Settings");
    await visible("Daemon Settings saved.");
    const restoredSettings = await (await request(local, "/settings", operator)).json();
    assert.equal(restoredSettings.active.provider, "openai");
    assert.equal(restoredSettings.storedCredentials.anthropic, true);
    await closeSettings();
    await click("New Bot");
    await field("Bot name", "Desktop fixture");
    await click("Create Bot");
    await visible("Desktop fixture");
    const composer = 'textarea[aria-label="Message"]';
    const send = async (text: string) => {
      await input(composer, text);
      await click("Send message");
    };
    await send(marker);
    await visible("The swatch is cobalt.");
    await until("Working indicator clears after the reply", () => script(`
      return ![...document.querySelectorAll('[role="log"] [data-slot="marker-content"]')]
        .some(status => status.textContent.trim() === 'Working');
    `), 3000);
    await input('input[type="file"]', looseFile);
    await control("Remove sample.txt");
    await input(composer, "Read the attachment");
    await click("Settings");
    await click("Providers");
    await visible(settings.model);
    await closeSettings();
    assert.equal(await script(`return document.querySelector('textarea[aria-label="Message"]')?.value`), "Read the attachment");
    await control("Remove sample.txt");
    await click("Send message");
    await visible("Read the attachment");
    await click("View sample.txt");
    await visible(readMarker);
    await click("Close");
    await send("Recall QN-731");
    await visible("Recalled cobalt from QN-731.");
    pass("Packaged WebView adds a provider in Settings, preserves a draft and attachment when returning to its Bot, and invokes offline Recall");
    if (process.platform === "linux") {
      assert.ok(await script(`
        const composer = document.querySelector('form[aria-label="Message composer"]');
        return !!composer?.querySelector('button[aria-label="Attach files"]') &&
          composer.querySelectorAll('button').length === 2 &&
          !composer.querySelector('input[webkitdirectory]');
      `), "the Chat composer has only attachment and send controls");
      await send(`Read the fixture on this computer at ${looseFile}`);
      const prompt = await nativeWindow("Approve desktop tool");
      const geometry = command(["xdotool", "getwindowgeometry", "--shell", prompt]);
      const width = Number(geometry.match(/^WIDTH=(\d+)$/m)?.[1]);
      const height = Number(geometry.match(/^HEIGHT=(\d+)$/m)?.[1]);
      assert.ok(width > 0 && height > 30);
      command(["xdotool", "mousemove", "--window", prompt, String(Math.floor(width / 4)), String(height - 15), "click", "1"]);
      await visible("The desktop file contains cobalt.");
      await until("completed read tool", () => script(`
        return [...document.querySelectorAll('[data-slot="trace-line"]')].some(row =>
          row.querySelector('[data-slot="trace-title"]')?.textContent === 'read' &&
          row.querySelector('[data-slot="trace-description"]')?.textContent?.startsWith('Completed · '));
      `));
      pass("Packaged WebKitGTK routes a Chat-described file to the paired desktop and obtains native approval");
    }
  }
  assert.deepEqual(failures, []);
} finally {
  try {
    if (evidence) {
      mkdirSync(evidence, { recursive: true });
      if (session) {
        const screenshot = await browser("GET", "/screenshot").catch(() => undefined);
        if (screenshot) writeFileSync(path.join(evidence, "agent-release.png"), Buffer.from(screenshot, "base64"));
      }
      writeFileSync(path.join(evidence, "agent-release-results.json"), JSON.stringify({ checks, providerFailures: failures }, null, 2));
    }
  } finally {
    try {
      await stopStandalone();
      await closeDesktop();
    } finally {
      try {
        if (app && profile && process.platform === "linux") await stopDesktopProcess("metheus-agent-daemon");
      } finally {
        provider.stop(true);
        rmSync(root, { recursive: true, force: true });
      }
    }
  }
}
