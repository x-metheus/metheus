import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, readdirSync, readlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { z } from "zod";
import type { commands } from "../../../apps/metheus/src/lib/generated/bindings.ts";

// Exercise the shipped shell in real WebKit, including the native signature verifier.
const run = process.env.METHEUS_SMOKE_DIR;
const app = process.env.METHEUS_SMOKE_APP;
assert.ok(run && app, "Run through tools/release/linux-app/updater-smoke.sh");
const root = path.resolve(import.meta.dirname, "../../..");
const build = await Bun.build({
  entrypoints: [path.join(root, "apps/metheus/src/lib/generated/bindings.ts")],
  target: "browser", format: "cjs",
});
const bindings = await build.outputs[0]!.text();
const evidence = path.join(root, ".lane/linux-app/evidence");
mkdirSync(evidence, { recursive: true });
const checks: string[] = [];
let session = "";
const candidate = path.resolve(process.env.METHEUS_UPDATE_ARTIFACT ?? path.join(root, ".lane/dist/metheus_0.1.1_amd64.AppImage"));
assert.ok(existsSync(candidate), `Missing signed candidate: ${candidate}`);
const signature = readFileSync(`${candidate}.sig`, "utf8").trim();
let version = "0.1.1";
let tampered = false;
const genuine = await Bun.file(candidate).arrayBuffer();
const damaged = new Uint8Array(genuine.slice(0));
damaged[damaged.length - 1] = damaged[damaged.length - 1]! ^ 1;
const server = Bun.serve({ hostname: "127.0.0.1", port: 7436, fetch(request) {
  if (new URL(request.url).pathname === "/update.AppImage") return new Response(tampered ? damaged : genuine);
  return Response.json({ version, platforms: { "linux-x86_64": { url: "http://127.0.0.1:7436/update.AppImage", signature } } });
} });
async function wd(method: string, route: string, body?: unknown): Promise<unknown> {
  const response = await fetch(`http://127.0.0.1:4444${route}`, {
    method, headers: { "content-type": "application/json" },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }), signal: AbortSignal.timeout(120_000),
  });
  const result = z.object({ value: z.unknown() }).parse(await response.json());
  assert.ok(response.ok, JSON.stringify(result));
  return result.value;
}
async function invoke(method: keyof Pick<typeof commands, "bootstrap" | "checkUpdate" | "installUpdate">): Promise<unknown> {
  return wd("POST", `/session/${session}/execute/async`, {
    script: `
      const done = arguments[arguments.length - 1];
      const commands = (() => {
        const module = { exports: {} };
        ${bindings}
        return module.exports.commands;
      })();
      commands[arguments[0]]().then(done, error => done({ status: "error", error: String(error) }));
    `,
    args: [method],
  });
}
async function until<T>(label: string, action: () => Promise<T | undefined>, timeout = 30_000): Promise<T> {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const result = await action();
    if (result !== undefined) return result;
    await Bun.sleep(150);
  }
  throw new Error(`Timed out: ${label}`);
}
function pids(): number[] {
  return readdirSync("/proc").filter(name => /^\d+$/.test(name)).flatMap(name => {
    try {
      return path.basename(readlinkSync(`/proc/${name}/exe`)) === "metheus"
        && readFileSync(`/proc/${name}/environ`, "utf8").split("\0").includes(`METHEUS_SMOKE_DIR=${run}`) ? [Number(name)] : [];
    } catch { return []; }
  });
}
async function open(): Promise<void> {
  const opened = z.object({ sessionId: z.string() }).parse(await wd("POST", "/session", { capabilities: { alwaysMatch: { "tauri:options": { application: app } } } }));
  session = opened.sessionId;
  await wd("POST", `/session/${session}/timeouts`, { script: 120_000 });
  const pairing = await invoke("bootstrap");
  z.object({ status: z.literal("ok"), data: z.object({
    baseUrl: z.literal(daemonOrigin), paired: z.literal(true),
  }) }).parse(pairing);
  assert.ok(!JSON.stringify(pairing).includes(deviceToken), "bootstrap keeps the device token in Rust");
}
const installed = path.join(run, "installed.AppImage");
const hash = async (file: string) => new Bun.CryptoHasher("sha256").update(await Bun.file(file).arrayBuffer()).digest("hex");
const daemonOrigin = "https://127.0.0.1:7431";
const credentialAttributes = ["service", "com.metheus.desktop", "username", "agent-daemon-connection"];
const deviceToken = "updater-private-test-device-token";
const credential = JSON.stringify({ baseUrl: daemonOrigin, token: deviceToken });
const installError = z.object({ status: z.literal("error"), error: z.object({
  code: z.literal("shell_update_install_failed"), output: z.string(),
}) });
const store = Bun.spawn(["secret-tool", "store", "--label=Updater smoke", ...credentialAttributes], { stdin: "pipe", stdout: "ignore", stderr: "inherit" });
store.stdin.write(credential);
store.stdin.end();
assert.equal(await store.exited, 0);
const readCredential = () => Bun.spawnSync(["secret-tool", "lookup", ...credentialAttributes]).stdout.toString().trim();
try {
  await until("native driver ready", async () => (await fetch("http://127.0.0.1:4444/status")).ok ? true : undefined);
  await open();
  assert.deepEqual(await invoke("checkUpdate"), { status: "ok", data: "0.1.1" });
  checks.push("packaged app detects newer independently versioned app release");
  version = "0.1.0";
  assert.deepEqual(await invoke("checkUpdate"), { status: "ok", data: null });
  version = "0.0.9";
  assert.deepEqual(await invoke("checkUpdate"), { status: "ok", data: null });
  checks.push("same and older versions are unavailable");
  version = "0.1.1";
  tampered = true;
  await invoke("checkUpdate");
  const original = await hash(installed);
  const refused = installError.parse(await invoke("installUpdate"));
  assert.match(refused.error.output, /signature|verify|verification/i);
  assert.equal(await hash(installed), original);
  assert.equal(readCredential(), credential);
  assert.deepEqual(await invoke("checkUpdate"), { status: "ok", data: "0.1.1" });
  checks.push("tampered update refused; installed app and pairing unchanged; shell remains usable");
  tampered = false;
  version = "0.1.2";
  const relabeled = installError.parse(await invoke("installUpdate"));
  assert.match(relabeled.error.output, /version/i);
  assert.equal(await hash(installed), original);
  checks.push("authentic artifact relabeled as a different version is refused");
  version = "0.1.1";
  const before = pids();
  assert.equal(before.length, 1);
  const previousExecutable = await hash(`/proc/${before[0]}/exe`);
  // installUpdate requests native restart, which can close WebDriver or IPC before a response arrives.
  const installedUpdate = await invoke("installUpdate").catch(() => undefined);
  if (installedUpdate !== undefined && !z.object({ status: z.literal("error"), error: z.string() }).safeParse(installedUpdate).success) {
    assert.deepEqual(installedUpdate, { status: "ok", data: null });
  }
  const after = await until("restart into new native process", async () => {
    const current = pids();
    return current.length === 1 && current.every(pid => !before.includes(pid)) ? current : undefined;
  });
  assert.equal(await hash(installed), await hash(candidate));
  checks.push("authentic newer artifact downloads, verifies, and replaces installed AppImage");
  const replacementExecutable = await hash(`/proc/${after[0]}/exe`);
  assert.notEqual(replacementExecutable, previousExecutable, "restart runs the replacement executable");
  assert.equal(readCredential(), credential);
  // WebKitWebDriver owns the original process; relaunch the installed artifact to reattach.
  await wd("DELETE", `/session/${session}`).catch(() => {});
  session = "";
  for (const pid of after) { try { process.kill(pid, "SIGTERM"); } catch {} }
  await until("restarted app exits before reattachment", async () => pids().length === 0 ? true : undefined);
  await open();
  assert.deepEqual(await invoke("checkUpdate"), { status: "ok", data: null });
  assert.equal(readCredential(), credential);
  checks.push("restart launches new process; installed version is current and OS keychain pairing survives");
} finally {
  if (session) await wd("DELETE", `/session/${session}`).catch(() => {});
  for (const pid of pids()) { try { process.kill(pid, "SIGTERM"); } catch {} }
  server.stop(true);
  writeFileSync(path.join(evidence, "updater-results.json"), JSON.stringify({ candidate: path.basename(candidate), checks }, null, 2));
  for (const check of checks) console.log(`PASS ${check}`);
}
