import { rm } from "node:fs/promises";
import { expect, test } from "bun:test";

const releaseEnv = {
  APP_VERSION: "1.2.3",
  TAURI_SIGNING_PRIVATE_KEY: "fixture-private-key",
  TAURI_UPDATER_PUBKEY: "fixture-public-key",
  TAURI_UPDATER_ENDPOINT: "https://example.com/latest.json",
};

function buildConfig(args: string[], env: Record<string, string | undefined>) {
  return Bun.spawnSync([process.execPath, "../build-config.ts", ...args], {
    cwd: import.meta.dir,
    env: {
      ...process.env,
      APP_VERSION: undefined,
      TAURI_SIGNING_PRIVATE_KEY: undefined,
      TAURI_UPDATER_PUBKEY: undefined,
      TAURI_UPDATER_ENDPOINT: undefined,
      METHEUS_UPDATER_SMOKE: undefined,
      WINDOWS_CERTIFICATE_THUMBPRINT: undefined,
      ...env,
    },
  });
}

function overlay(args: string[], env: Record<string, string | undefined>) {
  const result = buildConfig(args, env);
  expect(result.exitCode, result.stderr.toString()).toBe(0);
  return JSON.parse(result.stdout.toString());
}

const build = { beforeBuildCommand: "bun run build:frontend && bun ../../tools/release/notices.ts" };
const daemonBundle = {
  externalBin: ["binaries/metheus-agent-daemon"],
  resources: {
    "binaries/recall-model/": "recall-model/",
    "binaries/THIRD-PARTY-NOTICES.txt": "THIRD-PARTY-NOTICES.txt",
  },
};

test("Windows preview inherits the base Tauri version and updater config", () => {
  expect(overlay(["--windows-preview"], releaseEnv)).toEqual({
    build,
    bundle: {
      ...daemonBundle,
      createUpdaterArtifacts: false,
      shortDescription: "Metheus Windows unsigned preview",
    },
  });
});

test("Windows Authenticode is independent of updater artifact generation", () => {
  expect(overlay(["--windows-preview"], { WINDOWS_CERTIFICATE_THUMBPRINT: "fixture-thumbprint" })).toEqual({
    build,
    bundle: {
      ...daemonBundle,
      createUpdaterArtifacts: false,
      shortDescription: "Metheus Windows signed build",
      windows: {
        certificateThumbprint: "fixture-thumbprint",
        digestAlgorithm: "sha256",
        timestampUrl: "http://timestamp.digicert.com",
      },
    },
  });
});

test("Windows release generates signed updater artifacts without Authenticode", () => {
  expect(overlay(["--windows-release"], releaseEnv)).toEqual({
    build,
    version: "1.2.3",
    bundle: {
      ...daemonBundle,
      createUpdaterArtifacts: true,
      shortDescription: "Metheus Windows unsigned preview",
    },
    plugins: { updater: {
      pubkey: "fixture-public-key",
      endpoints: ["https://example.com/latest.json"],
      requireSignedVersion: true,
      dangerousInsecureTransportProtocol: false,
    } },
  });
});

test.each(Object.keys(releaseEnv))("Windows release requires %s", (name) => {
  const result = buildConfig(["--windows-release"], { ...releaseEnv, [name]: undefined });
  expect(result.exitCode).toBe(1);
  expect(result.stderr.toString()).toContain(name);
});

test("private Linux smoke allows a loopback HTTP updater endpoint", () => {
  const env = { ...releaseEnv, TAURI_UPDATER_ENDPOINT: "http://127.0.0.1:7436/latest.json", METHEUS_UPDATER_SMOKE: "1" };
  const config = overlay([], { ...env, WINDOWS_CERTIFICATE_THUMBPRINT: "ignored" });
  expect(config.build).toEqual(build);
  expect(config.bundle).toEqual({ ...daemonBundle, createUpdaterArtifacts: true });
  expect(config.plugins.updater).toEqual({
    pubkey: "fixture-public-key",
    endpoints: [env.TAURI_UPDATER_ENDPOINT],
    requireSignedVersion: true,
    dangerousInsecureTransportProtocol: true,
  });

  const windows = buildConfig(["--windows-release"], env);
  expect(windows.exitCode).toBe(1);
  expect(windows.stderr.toString()).toContain("Updater endpoint must use HTTPS");
});

test("platform scripts generate the overlay only from the shell's environment", async () => {
  // Bun auto-loads `.env`, which the calling shell cannot see. The scripts decide signing and
  // updater checks from their own environment, so the generator must not read `.env` either.
  for (const script of ["../linux-app/build-in-container.sh", "../macos-app/build.sh", "../windows-app/build.ps1"]) {
    const text = await Bun.file(`${import.meta.dir}/${script}`).text();
    expect(text, script).toContain("bun --no-env-file tools/release/build-config.ts");
  }
  const directory = `${Bun.env.TMPDIR ?? "/tmp"}/build-config-env-${process.pid}`;
  await Bun.write(`${directory}/.env`, "WINDOWS_CERTIFICATE_THUMBPRINT=stale-thumbprint\nTAURI_SIGNING_PRIVATE_KEY=stale-key\n");
  const result = Bun.spawnSync([process.execPath, "--no-env-file", `${import.meta.dir}/../build-config.ts`, "--windows-preview"], {
    cwd: directory,
    env: { ...process.env, WINDOWS_CERTIFICATE_THUMBPRINT: undefined, TAURI_SIGNING_PRIVATE_KEY: undefined },
  });
  await rm(directory, { recursive: true, force: true });
  expect(result.exitCode, result.stderr.toString()).toBe(0);
  expect(JSON.parse(result.stdout.toString()).bundle.shortDescription).toBe("Metheus Windows unsigned preview");
});
