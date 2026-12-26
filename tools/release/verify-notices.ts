import assert from "node:assert/strict";

export function verifyNotices(rust: string, desktop?: string) {
  // Check representative dependencies from both native applications.
  assert.ok(rust.startsWith("Metheus third-party notices\n") && /^  axum \d/m.test(rust)
    && /^  tauri \d/m.test(rust) && rust.includes("Apache License 2.0"), "Missing native release notices");
  if (desktop !== undefined) {
    assert.ok(desktop.startsWith(rust), "Desktop and daemon Rust notices differ");
    const frontend = desktop.slice(rust.length);
    assert.ok(/^react \d.* \(MIT\)\n/m.test(frontend), "Missing frontend notices");
  }
}

if (import.meta.main) {
  const [daemon, resource] = process.argv.slice(2);
  assert.ok(daemon && resource, "Expected a bundled daemon and desktop notices file");
  const result = Bun.spawnSync([daemon, "--notices"], { stdin: "ignore" });
  assert.equal(result.exitCode, 0, result.stderr.toString());
  verifyNotices(result.stdout.toString(), await Bun.file(resource).text());
}
