import { expect, test } from "bun:test";
import { buildDiagnosticsReport, type DiagnosticsReportInput } from "../src/lib/diagnosticsReport.ts";

const error = { errorCode: "shell_daemon_unreachable", target: "metheus::daemon_proxy", timestamp: "2026-06-01T12:00:00Z" };
const panic = { version: "1.2.3", timestamp: error.timestamp, location: "apps/metheus/src-tauri/src/main.rs:42" };
const input = {
  desktop: { appVersion: "1.2.3", protocolVersion: 9, os: "macos", osVersion: "15.3", arch: "aarch64", recentErrors: [error], lastPanic: panic },
  daemon: { kind: "available", diagnostics: { buildVersion: "2.3.4", protocolVersion: 9, os: "linux", osVersion: "6.12.1", arch: "x86_64", uptimeSeconds: 120, recentErrors: [], lastPanic: null } },
  locale: "ja", connectionKind: "local", lifecycleMode: "manual", automaticUpdateChecks: false,
} satisfies DiagnosticsReportInput;

test("the report distinguishes the default lifecycle mode from an unreadable preference", () => {
  expect(buildDiagnosticsReport({ ...input, lifecycleMode: "background" })).toContain("Local lifecycle mode: background");
  expect(buildDiagnosticsReport({ ...input, lifecycleMode: null })).toContain("Local lifecycle mode: unavailable");
});

test("the English report includes only allowlisted fields and validates wire values", () => {
  const secret = "sk-private_fixture";
  const path = "/Users/private-name/.metheus/logs";
  const host = "private-host.example.com";
  const url = `https://${host}/api`;
  const instance = "e2ccbf18-8c49-434e-b05a-a291ac517253";
  const conversation = "private Conversation text";
  const bot = "private Bot name";
  const task = "private Scheduled Task name";
  const diagnostics = {
    ...input.daemon.diagnostics, token: secret, baseUrl: url, instanceId: instance, conversation, bot, task,
    buildVersion: `2.3.4+${host}`, os: host, osVersion: "192.168.101.55", arch: instance,
    recentErrors: [
      { errorCode: `${secret}\nInjected: true`, target: `metheus::${url}`, timestamp: conversation },
      { errorCode: "provider_unconfigured", target: "metheus_agent_daemon::api", timestamp: error.timestamp, message: task },
    ],
    lastPanic: { version: url, timestamp: bot, location: `${path}/main.rs:7`, message: conversation },
  };
  const report = buildDiagnosticsReport({
    ...input, daemon: { kind: "available", diagnostics },
    desktop: { ...input.desktop, recentErrors: [{ ...error, message: secret } as typeof error] },
  });
  for (const forbidden of [secret, path, host, url, instance, conversation, bot, task, "192.168.101.55", "Injected"]) {
    expect(report).not.toContain(forbidden);
  }
  for (const expected of [
    "App version: 1.2.3", "Protocol version: 9", "OS: macos 15.3", "Architecture: aarch64",
    "Display Language: ja", "Connection: local", "Local lifecycle mode: manual", "Automatic update checks: off",
    "Build version: 2.3.4", "Uptime: 120 seconds", "invalid invalid (invalid)",
    "provider_unconfigured metheus_agent_daemon::api (2026-06-01T12:00:00Z)",
    "shell_daemon_unreachable metheus::daemon_proxy", "apps/metheus/src-tauri/src/main.rs:42", "Location: redacted",
  ]) expect(report).toContain(expected);
  expect(buildDiagnosticsReport({ ...input, daemon: { kind: "unavailable", code: url } })).toContain("unavailable: invalid");
  const forgedPath = `crates/${instance}/src/main.rs:7`;
  const forgedPanic = buildDiagnosticsReport({ ...input, desktop: { ...input.desktop, lastPanic: { ...panic, location: forgedPath } } });
  expect(forgedPanic).toContain("Location: redacted");
  expect(forgedPanic).not.toContain(instance);
  const earlierBuildPath = "crates/credential-files/src/lib.rs:159";
  const earlierBuildPanic = buildDiagnosticsReport({ ...input, desktop: { ...input.desktop, lastPanic: { ...panic, location: earlierBuildPath } } });
  expect(earlierBuildPanic).toContain(`Location: ${earlierBuildPath}`);
});
