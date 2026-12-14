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
  // Vite collects noVNC's LICENSE.txt summary. The full MPL, vendored
  // pako license and DES attribution ship separately in the npm tarball.
  const novnc = frontend.find(entry => entry.name === "@novnc/novnc");
  assert.ok(novnc && novnc.text?.trim() && novnc.identifier === "MPL-2.0", "Missing noVNC license");
  const dir = path.join(app, "node_modules", novnc.name);
  const { version } = await Bun.file(path.join(dir, "package.json")).json();
  assert.equal(version, novnc.version, "Mismatched noVNC source version");
  const des = await Bun.file(path.join(dir, "core/crypto/des.js")).text();
  const attribution = des.match(/^\/\*[\s\S]*?\*\//)?.[0];
  assert.ok(attribution?.includes("Widget Workshop") && attribution.includes("Jef Poskanzer"), "Missing DES attribution");
  novnc.text += `\nSource code for noVNC ${version} is available at https://registry.npmjs.org/@novnc/novnc/-/novnc-${version}.tgz\n\n${attribution}`;
  for (const file of ["AUTHORS", "docs/LICENSE.MPL-2.0", "vendor/pako/LICENSE"]) {
    const text = await Bun.file(path.join(dir, file)).text();
    assert.ok(text.trim(), `Missing noVNC ${file}`);
    novnc.text += `\n\n${file}\n${text}`;
  }
  const rust = await Bun.file(path.join(binaries, "rust-notices.txt")).text();
  const icons = await Bun.file(path.join(app, "src/components/icons/LICENSE")).text();
  assert.ok(icons.trim(), "Missing icon license");
  await Bun.write(path.join(binaries, "THIRD-PARTY-NOTICES.txt"), `${desktopNotices(rust, frontend)}\nIcons\n${icons}`);
  await rm(report);
}
