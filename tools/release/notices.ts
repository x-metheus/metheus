import assert from "node:assert/strict";
import { readdir, rm } from "node:fs/promises";
import path from "node:path";

type License = { name: string; version: string; identifier?: string; text?: string };

export function desktopNotices(rust: string, frontend: License[]) {
  assert.ok(rust.trim(), "Missing Rust notices");
  assert.ok(frontend.length, "Missing frontend notices");
  const sections = frontend.map(({ name, version, identifier, text }) => {
    assert.ok(name && version && identifier?.trim() && text?.trim(), `Incomplete license for ${name} ${version}`);
    return `${name} ${version} (${identifier})\n${text}`;
  });
  return [rust, "Frontend dependencies", ...sections].join("\n\n") + "\n";
}

if (import.meta.main) {
  const app = path.resolve(import.meta.dirname, "../../apps/metheus");
  const binaries = path.join(app, "src-tauri/binaries");
  const report = path.join(app, "dist/frontend-licenses.json");
  const frontend: License[] = await Bun.file(report).json();
  assert.ok(frontend.length, "Vite returned an empty frontend inventory");

  // Vite inventories JavaScript chunks. CSS imports and fonts can be assets only.
  const { dependencies } = await Bun.file(path.join(app, "package.json")).json();
  for (const name of Object.keys(dependencies)) {
    if (frontend.some(entry => entry.name === name)) continue;
    const dir = path.join(app, "node_modules", name);
    const { version, license } = await Bun.file(path.join(dir, "package.json")).json();
    const file = (await readdir(dir)).find(file => /^licen[cs]e(\.md|\.txt)?$/i.test(file));
    assert.ok(file, `Missing license for ${name} ${version}`);
    frontend.push({ name, version, identifier: license, text: await Bun.file(path.join(dir, file)).text() });
  }
  const rust = await Bun.file(path.join(binaries, "rust-notices.txt")).text();
  const icons = await Bun.file(path.join(app, "src/components/icons/LICENSE")).text();
  assert.ok(icons.trim(), "Missing icon license");
  await Bun.write(path.join(binaries, "THIRD-PARTY-NOTICES.txt"), `${desktopNotices(rust, frontend)}\nIcons\n${icons}`);
  await rm(report);
}
