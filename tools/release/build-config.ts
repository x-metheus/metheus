import assert from "node:assert/strict";

const mode = process.argv[2];
assert.ok(mode === undefined || mode === "--windows-preview" || mode === "--windows-release", "Usage: bun tools/release/build-config.ts [--windows-preview|--windows-release]");
const windowsPreview = mode === "--windows-preview";
const windowsRelease = mode === "--windows-release";
const thumbprint = process.env.WINDOWS_CERTIFICATE_THUMBPRINT;
const signed = !windowsPreview && Boolean(process.env.TAURI_SIGNING_PRIVATE_KEY);

function updaterConfig() {
  const version = process.env.APP_VERSION ?? (windowsRelease ? "" : "0.1.0");
  assert.match(version, /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/, "APP_VERSION must be stable X.Y.Z");
  assert.ok(!windowsRelease || signed, "Windows releases require TAURI_SIGNING_PRIVATE_KEY");
  const pubkey = process.env.TAURI_UPDATER_PUBKEY;
  assert.ok(!signed || pubkey, "Signed builds require TAURI_UPDATER_PUBKEY");
  const endpointValue = process.env.TAURI_UPDATER_ENDPOINT;
  assert.ok(!windowsRelease || endpointValue, "Windows releases require TAURI_UPDATER_ENDPOINT");
  const endpoint = new URL(endpointValue ?? "https://github.com/x-metheus/metheus/releases/download/app-latest/latest.json");
  const smoke = !windowsRelease && process.env.METHEUS_UPDATER_SMOKE === "1";
  assert.ok(endpoint.protocol === "https:" || (smoke && endpoint.protocol === "http:" && endpoint.hostname === "127.0.0.1"), "Updater endpoint must use HTTPS (private smoke permits loopback HTTP)");
  return {
    version,
    plugins: { updater: {
      ...(pubkey ? { pubkey } : {}),
      endpoints: [endpoint.href],
      requireSignedVersion: true,
      dangerousInsecureTransportProtocol: smoke,
    } },
  };
}

console.log(JSON.stringify({
  ...(windowsPreview ? {} : updaterConfig()),
  build: { beforeBuildCommand: "bun run build:frontend && bun ../../tools/release/notices.ts" },
  bundle: {
    createUpdaterArtifacts: signed,
    externalBin: ["binaries/metheus-agent-daemon"],
    resources: {
      "binaries/recall-model/": "recall-model/",
      "binaries/THIRD-PARTY-NOTICES.txt": "THIRD-PARTY-NOTICES.txt",
    },
    ...(mode && {
      shortDescription: thumbprint ? "Metheus Windows signed build" : "Metheus Windows unsigned preview",
      // Authenticode is independent of the updater signature.
      ...(thumbprint && { windows: { certificateThumbprint: thumbprint, digestAlgorithm: "sha256", timestampUrl: "http://timestamp.digicert.com" } }),
    }),
  },
}));
