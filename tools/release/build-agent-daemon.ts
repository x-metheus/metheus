import assert from "node:assert/strict";
import { copyFile, mkdir, rename, rm } from "node:fs/promises";
import path from "node:path";

import { releaseRustflags } from "./release-rustflags";
import { verifyNotices } from "./verify-notices";

const root = path.resolve(import.meta.dirname, "../..");
const version = process.env.APP_VERSION || "0.1.0";
assert.match(version, /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/);
const target = path.resolve(root, process.env.CARGO_TARGET_DIR || ".lane/agent-daemon/target");
const dist = path.join(root, ".lane/dist");
const binaries = path.join(root, "apps/metheus/src-tauri/binaries");
const name = `metheus-agent-daemon${process.platform === "win32" ? ".exe" : ""}`;
const executable = path.join(target, "release", name);
const notices = path.join(binaries, "rust-notices.txt");
const args = process.argv.slice(2);
const [mode, signedDaemon] = args;
assert.ok(
  args.length === 0 ||
    (mode === "--stage" && args.length === 1) ||
    (mode === "--archive-from" && args.length === 2 && process.platform === "darwin"),
  "Expected --stage or --archive-from <macOS bundle daemon>",
);
const archiveExecutable = signedDaemon ? path.resolve(root, signedDaemon) : executable;
assert.equal(path.basename(archiveExecutable), name);
const env = {
  ...process.env,
  CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS || "3",
  CARGO_ENCODED_RUSTFLAGS: releaseRustflags(),
  CARGO_TARGET_DIR: target,
  METHEUS_DAEMON_BUILD_VERSION: version,
  METHEUS_DAEMON_NOTICES: notices,
};

async function run(command: string[]) {
  const child = Bun.spawn(command, { cwd: root, env, stdin: "ignore", stdout: "inherit", stderr: "inherit" });
  assert.equal(await child.exited, 0, `${command[0]} failed (${command[1]})`);
}

const rustc = Bun.spawnSync(["rustc", "--print", "host-tuple"], { cwd: root, env });
assert.equal(rustc.exitCode, 0, rustc.stderr.toString());
const triple = rustc.stdout.toString().trim();
assert.ok(["x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"].includes(triple), `Unsupported native release target ${triple}`);

if (mode !== "--archive-from") {
  await mkdir(binaries, { recursive: true });
  const tools = path.join(target, "tools");
  await run(["cargo", "install", "--locked", "--version", "0.9.3", "--features", "cli", "--root", tools, "cargo-about"]);
  await run(["cargo", "fetch", "--locked"]);
  await rm(notices, { force: true });
  await run([
    path.join(tools, "bin", process.platform === "win32" ? "cargo-about.exe" : "cargo-about"),
    "generate", "--frozen", "--fail", "--workspace", "--features", "metheus/custom-protocol", "--target", triple,
    "--config", "tools/release/about.toml", "--output-file", notices, "tools/release/about.hbs",
  ]);
  verifyNotices(await Bun.file(notices).text());
  await run(["cargo", "build", "--release", "--locked", "-p", "metheus-agent-daemon"]);
  await run([executable, "--prepare-recall-model", path.join(binaries, "recall-model")]);
  await copyFile(path.join(root, "apps/agent-daemon/recall-model.LICENSE"), path.join(binaries, "recall-model", "LICENSE"));
  await copyFile(executable, path.join(binaries, name.replace(/^metheus-agent-daemon/, `metheus-agent-daemon-${triple}`)));
}
if (mode !== "--stage") await archiveDaemon();

async function archiveDaemon() {
  await mkdir(dist, { recursive: true });
  const archive = `metheus-agent-daemon_${version}_${triple}.tar.gz`;
  const output = path.join(dist, archive);
  await run(["tar", "-czf", `${output}.partial`, "-C", path.dirname(archiveExecutable), name, "-C", binaries, "recall-model"]);
  const sha256 = new Bun.CryptoHasher("sha256");
  for await (const chunk of Bun.file(`${output}.partial`).stream()) sha256.update(chunk);
  await rm(`${output}.sig`, { force: true });
  await rename(`${output}.partial`, output);
  if (process.env.TAURI_SIGNING_PRIVATE_KEY) {
    await run(["bun", "--cwd=apps/metheus", "run", "tauri", "signer", "sign", "--app-version", version, output]);
  }
  await Bun.write(`${output}.sha256`, `${sha256.digest("hex")}  ${archive}\n`);
  console.log(`Verified and packaged ${archive}`);
}
