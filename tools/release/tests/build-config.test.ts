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

const daemonBundle = {
  externalBin: ["binaries/metheus-agent-daemon"],
  resources: { "binaries/recall-model/": "recall-model/" },
};

test("Windows preview inherits the base Tauri version and updater config", () => {
  expect(overlay(["--windows-preview"], releaseEnv)).toEqual({
    bundle: {
      ...daemonBundle,
      createUpdaterArtifacts: false,
      shortDescription: "Metheus Windows unsigned preview",
    },
  });
});

test("Windows Authenticode is independent of updater artifact generation", () => {
  expect(overlay(["--windows-preview"], { WINDOWS_CERTIFICATE_THUMBPRINT: "fixture-thumbprint" })).toEqual({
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
