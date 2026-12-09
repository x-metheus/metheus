import assert from "node:assert/strict";
import { createPublicKey, verify } from "node:crypto";
import { readdir } from "node:fs/promises";
import path from "node:path";

const decodeEnvelope = (text: string) => Buffer.from(text.trim(), "base64").toString("utf8").split(/\r?\n/);
const trustedCommentPrefix = "trusted comment: ";

const directory = process.argv[2];
assert.ok(directory, "Usage: bun tools/release/app-release.ts asset-directory");
const version = process.env.APP_VERSION;
const repository = process.env.GITHUB_REPOSITORY;
assert.match(version ?? "", /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/);
assert.match(repository ?? "", /^[\w.-]+\/[\w.-]+$/);
const files = await readdir(directory);
const windows = files.filter((name) => /^metheus_[\d.]+_x64-(?:signed|unsigned-preview)-setup\.exe$/.test(name));
assert.equal(windows.length, 1, "Expected exactly one Windows NSIS installer");
assert.ok(windows[0]!.startsWith(`metheus_${version}_`), "Windows installer must match APP_VERSION");
const payloads: Record<string, string> = {
  "linux-x86_64": `metheus_${version}_amd64.AppImage`,
  "darwin-aarch64": `metheus_${version}_aarch64.app.tar.gz`,
  "darwin-x86_64": `metheus_${version}_x64.app.tar.gz`,
  "windows-x86_64": windows[0]!,
};
const daemonArchives = ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"]
  .map(target => `metheus-agent-daemon_${version}_${target}.tar.gz`);
const assets = [
  ...Object.values(payloads), `metheus_${version}_aarch64.dmg`, `metheus_${version}_x64.dmg`,
  ...daemonArchives,
];
for (const name of assets) {
  const file: Bun.BunFile = Bun.file(path.join(directory, name));
  assert.ok(await file.size > 0, `Missing or empty release asset: ${name}`);
  const sha256 = new Bun.CryptoHasher("sha256");
  for await (const chunk of file.stream()) sha256.update(chunk);
  const hash = sha256.digest("hex");
  const checksum: string = (await Bun.file(path.join(directory, `${name}.sha256`)).text()).trim().replace(/^\uFEFF/, "");
  assert.equal(checksum, `${hash}  ${name}`, `Checksum mismatch: ${name}`);
}
const platforms: Record<string, { url: string; signature: string }> = {};
const signatureCheck = path.join(import.meta.dirname, "linux-app/check-signature.ts");
for (const [platform, name] of Object.entries(payloads)) {
  const signatureFile = path.join(directory, `${name}.sig`);
  const check = Bun.spawn([process.execPath, signatureCheck, signatureFile, version!], { stdout: "inherit", stderr: "inherit" });
  assert.equal(await check.exited, 0, `Invalid updater key or signed version: ${name}`);
  const signature = await Bun.file(signatureFile).text();
  platforms[platform] = { url: `https://github.com/${repository}/releases/download/app-v${version}/${name}`, signature };
}
const publicPacket = Buffer.from(decodeEnvelope(process.env.TAURI_UPDATER_PUBKEY ?? "")[1] ?? "", "base64");
assert.ok(publicPacket.length === 42 && publicPacket.toString("latin1", 0, 2) === "Ed", "Invalid updater public key");
const publicKey = createPublicKey({
  key: { kty: "OKP", crv: "Ed25519", x: publicPacket.subarray(10).toString("base64url") },
  format: "jwk",
});
for (const name of daemonArchives) {
  const archivePath = path.join(directory, name);
  const signatureFile = Bun.file(`${archivePath}.sig`);
  assert.ok(signatureFile.size > 0, `Missing or empty daemon signature: ${name}.sig`);
  const [, packet = "", comment = "", globalSignature = ""] = decodeEnvelope(await signatureFile.text());
  const signedPacket = Buffer.from(packet, "base64");
  assert.ok(signedPacket.length === 74 && signedPacket.toString("latin1", 0, 2) === "ED", `Invalid Minisign packet: ${name}`);
  assert.ok(signedPacket.subarray(2, 10).equals(publicPacket.subarray(2, 10)), `Daemon signature key mismatch: ${name}`);
  assert.ok(comment.startsWith(trustedCommentPrefix), `Missing trusted signature comment: ${name}`);

  // Tauri's prehashed Minisign format signs the BLAKE2b-512 digest and authenticates the trusted comment separately.
  const digest = new Bun.CryptoHasher("blake2b512");
  for await (const chunk of Bun.file(archivePath).stream()) digest.update(chunk);
  const signature = signedPacket.subarray(10);
  assert.ok(verify(null, digest.digest(), publicKey, signature), `Invalid archive signature: ${name}`);
  const trustedComment = comment.slice(trustedCommentPrefix.length);
  const signedComment = Buffer.concat([signature, Buffer.from(trustedComment)]);
  assert.ok(verify(null, signedComment, publicKey, Buffer.from(globalSignature, "base64")), `Invalid trusted signature comment: ${name}`);
  assert.ok(trustedComment.endsWith(`\tfile:${name}\tversion:${version}`), `Daemon signature does not bind the archive name and version: ${name}`);
}
const daemonSource = await Bun.file(new URL("../../crates/daemon-instance/src/lib.rs", import.meta.url)).text();
function readProtocolConstant(name: string): number {
  const declaration = new RegExp(`^pub const ${name}:\\s*u32\\s*=\\s*(\\d+);$`, "m").exec(daemonSource);
  const value = Number(declaration?.[1]);
  assert.ok(Number.isInteger(value) && value <= 0xffff_ffff, `Could not read the shared ${name}`);
  return value;
}
const protocolVersion = readProtocolConstant("PROTOCOL_VERSION");
const minDaemonProtocol = readProtocolConstant("MIN_DAEMON_PROTOCOL_VERSION");
// Only emit the manifest after every installer, payload, checksum and signature passes.
await Bun.write(path.join(directory, "latest.json"), `${JSON.stringify({ version, protocolVersion, minDaemonProtocol, pub_date: new Date().toISOString(), platforms }, null, 2)}\n`);
console.log(`Prepared complete app-v${version} manifest for ${Object.keys(platforms).join(", ")}`);
