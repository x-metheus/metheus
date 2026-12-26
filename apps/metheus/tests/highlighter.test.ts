import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { loadHighlighter } from "../src/lib/highlighter.tsx";

test("concurrent code blocks resolve aliases and keep independent grammar state", async () => {
  expect(await loadHighlighter("constructor")).toBeNull();
  const [ts, json] = await Promise.all([loadHighlighter("TS"), loadHighlighter("json")]);
  if (!ts || !json) throw new Error("Expected both grammars to load");
  const { state } = ts.highlight("/* start");
  const plain = (lines: ReturnType<typeof ts.highlight>["lines"]) =>
    lines.map(line => renderToStaticMarkup(line).replace(/<[^>]+>/g, ""));
  expect(plain(json.highlight("[1,\n2]").lines)).toEqual(["[1,", "2]"]);
  const continuation = ts.highlight("end */", state).lines[0];
  expect(renderToStaticMarkup(continuation)).toBe(renderToStaticMarkup(ts.highlight("/* start\nend */").lines[1]));
});
