import { expect, test } from "bun:test";
import { resolve } from "node:path";

function uiViolations(source: string, file: string): string[] {
  // Recognize JSX tags while skipping quoted text and comments. Track braces
  // in opening tags so prop expressions cannot close the tag early.
  const tokens = /\/\/[^\r\n]*|\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\\r\n])*'|`(?:\\.|[^`\\])*`|<(\/?)([a-zA-Z][\w.:-]*|)(?=[\s/>])|\/>|[{}>]/g;
  const violations: string[] = [];
  const parents: string[] = [];
  let opening: string | undefined;
  let propDepth = 0;

  for (const { 0: token, 1: closing, 2: name, index } of source.matchAll(tokens)) {
    if (opening !== undefined) {
      if (token === "{") propDepth++;
      if (token === "}") propDepth--;
      if (propDepth === 0 && (token === ">" || token === "/>")) {
        if (token === ">") parents.push(opening);
        opening = undefined;
      }
      continue;
    }
    if (name === undefined) continue;
    if (closing) {
      const parent = parents.lastIndexOf(name);
      if (parent >= 0) parents.length = parent;
      continue;
    }

    opening = name;
    const report = (message: string) => {
      const line = source.slice(0, index).split("\n").length;
      violations.push(`${file}:${line} ${message}`);
    };
    if (name === "hr") report("Use <Separator /> in place of <hr>.");
    if (name === "Checkbox" && parents.includes("label")) {
      report('Use <Field orientation="horizontal"> and <FieldLabel> for a checkbox label.');
    }
    if (name === "Button" && parents.at(-1) === "AlertDialogFooter") {
      report("Use <AlertDialogAction> or <AlertDialogCancel> inside <AlertDialogFooter>.");
    }
  }
  return violations;
}

test("desktop components follow mechanical shadcn composition rules", async () => {
  const components = resolve(import.meta.dir, "../src/components");
  const files = [...new Bun.Glob("**/*.tsx").scanSync({ cwd: components })].sort();
  const violations: string[] = [];
  for (const file of files) {
    const path = file.replaceAll("\\", "/");
    if (path.startsWith("ui/")) continue;
    violations.push(...uiViolations(await Bun.file(resolve(components, file)).text(), `src/components/${path}`));
  }
  if (violations.length > 0) throw new Error(violations.join("\n"));
});

test("shadcn checks report JSX locations and respect nesting", () => {
  const source = `const example = "<hr />";
const component = <>
  {/* <hr /> */}
  <hr />
  <label><span><Checkbox /></span></label>
  <label>Other field</label><Checkbox />
  <AlertDialogFooter data-ready={count > 0}>
    <div><Button /></div>
    {ready && <Button onClick={() => run()} />}
    <AlertDialogAction />
  </AlertDialogFooter>
  <Button />
</>;`;
  expect(uiViolations(source, "Example.tsx")).toEqual([
    "Example.tsx:4 Use <Separator /> in place of <hr>.",
    'Example.tsx:5 Use <Field orientation="horizontal"> and <FieldLabel> for a checkbox label.',
    "Example.tsx:9 Use <AlertDialogAction> or <AlertDialogCancel> inside <AlertDialogFooter>.",
  ]);
});

function stripCommentsAndStrings(source: string): string {
  return source.replace(/\/\/[^\r\n]*|\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\\r\n])*'|`(?:\\.|[^`\\])*`/g, match =>
    match.replace(/[^\r\n]/g, " "),
  );
}

function boundaryViolations(source: string, file: string): string[] {
  const code = stripCommentsAndStrings(source);
  const violations: string[] = [];
  const report = (index: number, message: string) => {
    const line = source.slice(0, index).split("\n").length;
    violations.push(`${file}:${line} ${message}`);
  };
  for (const match of code.matchAll(/(?:^|[^\w.$])(?:(?:window|globalThis)\.)?fetch\s*\(/g)) {
    report(match.index, "Route network traffic through generated Tauri IPC commands instead of WebView fetch().");
  }
  if (file !== "src/lib/generated/bindings.ts") {
    for (const match of code.matchAll(/\b__TAURI_INTERNALS__\b/g)) {
      report(match.index, "Use generated Tauri bindings instead of __TAURI_INTERNALS__.");
    }
    for (const match of source.matchAll(/import\s*\{[^}]*\binvoke\b[^}]*\}\s*from\s*["']@tauri-apps\/api\/core["']/g)) {
      report(match.index, "Use generated Tauri bindings instead of raw @tauri-apps/api/core invoke().");
    }
  }
  for (const match of source.matchAll(/(?:localStorage|sessionStorage)\.(?:setItem|getItem)\(\s*["'`]([^"'`]*)["'`]/g)) {
    const key = match[1] ?? "";
    if (/(?:token|secret|credential|password|api[_-]?key)/i.test(key)) {
      report(match.index, `Do not store credentials or tokens in WebView storage (${key}).`);
    }
  }
  if (file !== "src/lib/daemonProtocol.ts") {
    for (const match of code.matchAll(/\bprotocolMismatch\(\s*([^,()]+)\s*\)/g)) {
      report(match.index, "Pass an explicit connectionGeneration to protocolMismatch(origin, generation) in production code.");
    }
  }
  return violations;
}

test("desktop frontend routes daemon traffic through generated Tauri IPC without WebView fetch or stored secrets", async () => {
  const srcRoot = resolve(import.meta.dir, "../src");
  const files = [...new Bun.Glob("**/*.{ts,tsx}").scanSync({ cwd: srcRoot })].sort();
  const violations: string[] = [];
  for (const file of files) {
    const path = file.replaceAll("\\", "/");
    violations.push(...boundaryViolations(await Bun.file(resolve(srcRoot, file)).text(), `src/${path}`));
  }
  if (violations.length > 0) throw new Error(violations.join("\n"));
});

test("IPC boundary checks catch direct fetch, raw invoke, credential web storage, and unscoped protocolMismatch", () => {
  const sample = [
    'import { invoke } from "@tauri-apps/api/core";',
    'const ok = "fetch() in a string";',
    "void window.fetch('/bots');",
    "void globalThis.__TAURI_INTERNALS__;",
    'localStorage.setItem("device_token", "abc");',
    "void protocolMismatch(baseUrl);",
  ].join("\n");
  expect(boundaryViolations(sample, "src/lib/example.ts")).toEqual([
    "src/lib/example.ts:3 Route network traffic through generated Tauri IPC commands instead of WebView fetch().",
    "src/lib/example.ts:4 Use generated Tauri bindings instead of __TAURI_INTERNALS__.",
    "src/lib/example.ts:1 Use generated Tauri bindings instead of raw @tauri-apps/api/core invoke().",
    "src/lib/example.ts:5 Do not store credentials or tokens in WebView storage (device_token).",
    "src/lib/example.ts:6 Pass an explicit connectionGeneration to protocolMismatch(origin, generation) in production code.",
  ]);
});
