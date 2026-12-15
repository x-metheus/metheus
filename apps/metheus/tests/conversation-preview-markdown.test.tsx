import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { ConversationPreviewMarkdown } from "../src/components/ConversationPreviewMarkdown.tsx";

function preview(text: string) {
  return renderToStaticMarkup(<ConversationPreviewMarkdown text={text} />).replace(/\s+/gu, " ").trim();
}

test("sidebar previews keep inline formatting without Markdown delimiters", () => {
  expect(preview("你选了 **珊瑚粉**（coral）")).toBe("你选了 <strong>珊瑚粉</strong>（coral）");
  expect(preview("# 标题\n- ~~旧~~ *新* `a_b`\n- 下一项")).toBe("标题 <del>旧</del> <em>新</em> <code>a_b</code> 下一项");
});

test("links and images contribute only their labels inside the sidebar button", () => {
  expect(preview("[说明](https://example.org) ![图片](https://example.org/a.png)")).toBe("说明 图片");
});

test("the 48-character preview limit can split formatting after Unicode text", () => {
  const prefix = "🌸".repeat(43);
  expect(preview(`${prefix}**珊瑚粉`)).toBe(`${prefix}<strong>珊瑚粉</strong>`);
  expect(preview(`${prefix}[说明](`)).toBe(`${prefix}说明`);
});
