import { expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";

// Tauri CLI 2.12.4 signed the standalone fixture bytes with a disposable test key.
const publicPacket = Buffer.from("RWThwkjG98uzvNqf1ecYDJ4Km+j4HNuVLOmD618gNjmYtt8WUHyQ1sZd", "base64");
const publicKey = Buffer.from(`untrusted comment: minisign public key: BCB3CBF7C648C2E1\n${publicPacket.toString("base64")}\n`).toString("base64");
// Keep the App signature fixtures structural so the existing App checks are exercised independently.
const signaturePacket = Buffer.alloc(74, 1);
publicPacket.copy(signaturePacket, 2, 2, 10);
const signature = (version = "1.2.3") => Buffer.from(`untrusted comment: fixture\n${signaturePacket.toString("base64")}\ntrusted comment: timestamp:0\tfile:fixture\tversion:${version}\nfixture\n`).toString("base64");
const payloads = [
  "metheus_1.2.3_amd64.AppImage",
  "metheus_1.2.3_aarch64.app.tar.gz",
  "metheus_1.2.3_x64.app.tar.gz",
  "metheus_1.2.3_x64-unsigned-preview-setup.exe",
];
const installers = ["metheus_1.2.3_aarch64.dmg", "metheus_1.2.3_x64.dmg"];
const signedDaemonFixtures = [
  ["x86_64-unknown-linux-gnu", 1796821951,
    "RUThwkjG98uzvMMA3XlpdCt30HsyeNzsjRddZbiUcaltbhnEqBLc+CYbo/5sKdd0Qb+cEkrC89FdR5E+v3l/vBHp6BsouOrNgQ0=",
    "fWE+J7jOl3OKBuxafsm+y4nM9ReUQ/MIyyZUOz20i1G9ZlgDOvPI+qtAr331HfvfFkafkUAZ4Y4P2Oh9T0RACg=="],
  ["aarch64-apple-darwin", 1796821951,
    "RUThwkjG98uzvMmmCCjyFrHhNONQtUJhUn/4SBYUF6+xJwofVDsEDR2LdKNx/6mRrW1EIF224K2LzDgtw0KmS7uEWMCCC0foVwo=",
    "Ks4tD8nnLZeceIyRVlK8KstlAs3SmDpSzoQx7iewK5JCsnF6IFqrjr8d0SYgtWH6pO8YuDOfkYeuoSTcsLs4Ag=="],
  ["x86_64-apple-darwin", 1796821952,
    "RUThwkjG98uzvPYVBRaFCvmH3Z+z6tTowh0LulpHqMrHLIavotzbRo2b/tORFiGyW344ZeCGneab6NJsbu/cxdSYvOXUcFisJwg=",
    "7KBmJecSKzsA1Z6Masc+E24q5nZOu2aR/BPC3OZN5PfnNpN3KAilaoZPU976glGKbwRVdGQP3WyF3bL5D5TVDw=="],
  ["x86_64-pc-windows-msvc", 1796821952,
    "RUThwkjG98uzvMUkAuZ/GHaNdona01W8TkLSXyrNtMvwlIZPJp/c//wVFuwTiwroWedP+Xx6Duf4f3FjEsu/CaIFY78lOgZUeAk=",
    "XcDZ/iLaTONy9TGUbmfeoXK7mnmSIRoLABtAT/FF1mL89L0kCLuEkJDQOC68oz6otao6VWFx0NQcJmb1P/rTAg=="],
] as const;
const daemonArchives = signedDaemonFixtures.map(([target, timestamp, packet, globalSignature]) => {
  const name = `metheus-agent-daemon_1.2.3_${target}.tar.gz`;
  const envelope = `untrusted comment: signature from tauri secret key\n${packet}\ntrusted comment: timestamp:${timestamp}\tfile:${name}\tversion:1.2.3\n${globalSignature}\n`;
  return { name, signature: Buffer.from(envelope).toString("base64") };
});

test("release CLI prepares one complete four-platform manifest and refuses incomplete or inconsistent assets", async () => {
  const directory = mkdtempSync(path.join(os.tmpdir(), "app-release-"));
  const manifestFile = path.join(directory, "latest.json");
  const run = async (env: Record<string, string> = {}) => {
    const child = Bun.spawn([process.execPath, path.resolve(import.meta.dirname, "../app-release.ts"), "."], {
      cwd: directory,
      env: { ...process.env, APP_VERSION: "1.2.3", GITHUB_REPOSITORY: "example/bot", TAURI_UPDATER_PUBKEY: publicKey, ...env },
      stdout: "pipe", stderr: "pipe",
    });
    const error = await new Response(child.stderr).text();
    return { code: await child.exited, error };
  };
  const writeAsset = async (name: string, contents = `fixture ${name}`) => {
    await Bun.write(path.join(directory, name), contents);
    const hash = new Bun.CryptoHasher("sha256").update(contents).digest("hex");
    await Bun.write(path.join(directory, `${name}.sha256`), `${hash}  ${name}\n`);
  };
  try {
    for (const name of [...payloads, ...installers, ...daemonArchives.map(archive => archive.name)]) await writeAsset(name);
    for (const name of payloads) await Bun.write(path.join(directory, `${name}.sig`), signature());
    for (const archive of daemonArchives) await Bun.write(path.join(directory, `${archive.name}.sig`), archive.signature);
    // A failed assembly must not leave a partial manifest for the publication step.
    rmSync(path.join(directory, payloads[3]!));
    const missing = await run();
    expect(missing.code).not.toBe(0);
    expect(await Bun.file(manifestFile).exists()).toBe(false);
    await Bun.write(path.join(directory, payloads[3]!), `fixture ${payloads[3]}`);
    const windowsArchive = daemonArchives[3]!;
    const windowsSignature = path.join(directory, `${windowsArchive.name}.sig`);
    rmSync(windowsSignature);
    const missingSignature = await run();
    expect(missingSignature.code).not.toBe(0);
    expect(missingSignature.error).toContain(`Missing or empty daemon signature: ${windowsArchive.name}.sig`);
    expect(await Bun.file(manifestFile).exists()).toBe(false);
    await Bun.write(windowsSignature, windowsArchive.signature);
    const complete = await run();
    expect(complete.code, complete.error).toBe(0);
    const manifest = await Bun.file(manifestFile).json();
    expect(manifest.version).toBe("1.2.3");
    const protocolSource = await Bun.file(new URL("../../../crates/protocol/src/lib.rs", import.meta.url)).text();
    const declaredVersion = Number(protocolSource.split("pub const PROTOCOL_VERSION: u32 = ")[1]?.split(";")[0]);
    expect(Number.isInteger(declaredVersion) && declaredVersion >= 20).toBe(true);
    expect(manifest.protocolVersion).toBe(declaredVersion);
    const declaredMinimum = Number(protocolSource.split("pub const MIN_DAEMON_PROTOCOL_VERSION: u32 = ")[1]?.split(";")[0]);
    expect(Number.isInteger(declaredMinimum) && declaredMinimum >= 20).toBe(true);
    expect(manifest.minDaemonProtocol).toBe(declaredMinimum);
    expect(Object.keys(manifest.platforms).sort()).toEqual(["darwin-aarch64", "darwin-x86_64", "linux-x86_64", "windows-x86_64"]);
    expect(manifest.platforms["darwin-aarch64"]).toEqual({ url: "https://github.com/example/bot/releases/download/app-v1.2.3/metheus_1.2.3_aarch64.app.tar.gz", signature: signature() });
    expect(manifest.platforms["windows-x86_64"].url).toBe("https://github.com/example/bot/releases/download/app-v1.2.3/metheus_1.2.3_x64-unsigned-preview-setup.exe");
    expect(manifest.platforms["linux-x86_64"].url).toEndWith("/metheus_1.2.3_amd64.AppImage");
    expect(manifest.platforms["darwin-x86_64"].url).toEndWith("/metheus_1.2.3_x64.app.tar.gz");
    expect(Number.isFinite(Date.parse(manifest.pub_date))).toBe(true);
    await Bun.write(path.join(directory, installers[0]!), "tampered dmg");
    expect((await run()).code).not.toBe(0);
    await Bun.write(path.join(directory, installers[0]!), `fixture ${installers[0]}`);
    const daemonArchive = daemonArchives[0]!.name;
    await writeAsset(daemonArchive, "tampered daemon archive");
    const tampered = await run();
    expect(tampered.code).not.toBe(0);
    expect(tampered.error).toContain(`Invalid archive signature: ${daemonArchive}`);
    await writeAsset(daemonArchive);
    const comment = Buffer.from(windowsArchive.signature, "base64").toString("utf8");
    await Bun.write(windowsSignature, Buffer.from(comment.replace(/timestamp:\d+/, "timestamp:0")).toString("base64"));
    const tamperedComment = await run();
    expect(tamperedComment.code).not.toBe(0);
    expect(tamperedComment.error).toContain(`Invalid trusted signature comment: ${windowsArchive.name}`);
    await Bun.write(windowsSignature, windowsArchive.signature);
    await Bun.write(path.join(directory, `${payloads[1]}.sig`), signature("1.2.2"));
    expect((await run()).code).not.toBe(0);
    await Bun.write(path.join(directory, `${payloads[1]}.sig`), signature());
    expect((await run({ TAURI_UPDATER_PUBKEY: Buffer.from(`fixture\n${Buffer.alloc(42, 2).toString("base64")}\n`).toString("base64") })).code).not.toBe(0);
    expect((await run({ APP_VERSION: "1.2.4" })).code).not.toBe(0);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
