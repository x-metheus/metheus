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
