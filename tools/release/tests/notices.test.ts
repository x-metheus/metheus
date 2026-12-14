import { expect, test } from "bun:test";
import { desktopNotices } from "../notices";
import { verifyNotices } from "../verify-notices";

test("desktop notices retain the native inventory, dependency versions and full frontend grants", () => {
  const text = desktopNotices("Native license text", [
    { name: "react", version: "19.0.0", identifier: "MIT", text: "Permission is hereby granted..." },
    { name: "a-font", version: "1.0.0", identifier: "OFL-1.1", text: "Open Font License..." },
  ]);
  expect(text).toContain("Native license text");
  expect(text).toContain("react 19.0.0 (MIT)\nPermission is hereby granted...");
  expect(text).toContain("a-font 1.0.0 (OFL-1.1)\nOpen Font License...");
});

test("a missing inventory or an incomplete dependency fails notice generation", () => {
  const entry = { name: "react", version: "19.0.0", identifier: "MIT", text: "MIT grant" };
  expect(() => desktopNotices("", [entry])).toThrow(/Rust/);
  expect(() => desktopNotices("Native grant", [])).toThrow(/frontend/);
  expect(() => desktopNotices("Native grant", [entry, { ...entry, name: "missing", text: " " }])).toThrow(/missing/);
});

test("bundle inspection rejects development daemons, mismatched inventories and missing frontend notices", () => {
  const rust = "Metheus third-party notices\n  axum 0.8.9\n  tauri 2.12.5\nApache License 2.0";
  const frontend = `${rust}\n\nFrontend dependencies\n\nreact 19.0.0 (MIT)\nPermission is hereby granted...`;
  const desktop = `${frontend}\n\n@novnc/novnc 1.7.0 (MPL-2.0)\nMozilla Public License Version 2.0\nExhibit B - "Incompatible With Secondary Licenses" Notice\nvendor/pako/LICENSE\nCopyright (C) 2014-2016 by Vitaly Puzrin\nPermission is hereby granted`;
  verifyNotices(rust, desktop);
  expect(() => verifyNotices(rust, frontend)).toThrow(/noVNC/);
  expect(() => verifyNotices(rust, desktop.replace("Exhibit B", ""))).toThrow(/noVNC/);
  expect(() => verifyNotices(rust, desktop.replace("Vitaly Puzrin", ""))).toThrow(/pako/);
  expect(() => verifyNotices("development build")).toThrow();
  expect(() => verifyNotices(rust, desktop.replace("0.8.9", "0.8.8"))).toThrow();
  expect(() => verifyNotices(rust, rust)).toThrow();
});
