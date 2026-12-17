import type { Element, Root, RootContent } from "hast";
import { decodeString } from "micromark-util-decode-string";
import type { LibraryCitation } from "../lib/generated/daemonApi.ts";
import type { MessageAttachmentContext } from "./AgentMessageAttachments.tsx";

export type CitationNode = Element & { data: { citation: LibraryCitation; context: MessageAttachmentContext } };

// Use Markdown source offsets, keeping links and code intact. Only nodes we
// insert carry citation data. Text and URLs never select a Library target.
export function insertCitations(tree: Root, context: MessageAttachmentContext) {
  const { text, citations = [] } = context.message;
  const pending = citations.filter(({ afterUtf16: end }) => Number.isSafeInteger(end) && end >= 0 && end <= text.length
    && !(end > 0 && /[\uD800-\uDBFF]/.test(text[end - 1]!)))
    .sort((a, b) => a.afterUtf16 - b.afterUtf16);
  let next = 0;
  const offset = () => pending[next]?.afterUtf16 ?? Infinity;
  function marker(): CitationNode {
    return { type: "element", tagName: "sup", properties: {}, children: [], data: { citation: pending[next++]!, context } };
  }
  function visit(children: RootContent[]) {
    for (let i = 0; i < children.length && next < pending.length; i++) {
      const node = children[i]!;
      const start = node.position?.start.offset;
      const end = node.position?.end.offset;
      if (start === undefined || end === undefined || offset() > end) continue;
      if (node.type === "text") {
        const parts: RootContent[] = [];
        let consumed = 0;
        while (offset() <= end) {
          // Escapes and character references occupy more source units than
          // rendered text. Decode only the unsplit prefix of this text node.
          const split = offset() === end ? node.value.length : decodeString(text.slice(start, offset())).length;
          if (split > consumed) parts.push({ type: "text", value: node.value.slice(consumed, split) });
          parts.push(marker());
          consumed = split;
        }
        if (consumed < node.value.length) parts.push({ type: "text", value: node.value.slice(consumed) });
        children.splice(i, 1, ...parts);
        i += parts.length - 1;
      } else if (node.type === "element") {
        const atomic = ["a", "code", "pre", "img", "br", "hr", "input"].includes(node.tagName);
        const inline = ["strong", "em", "del"].includes(node.tagName);
        if (!atomic && (!inline || offset() < end)) visit(node.children);
        while (offset() <= end) {
          if (atomic || inline) children.splice(++i, 0, marker());
          else node.children.push(marker());
        }
      }
    }
  }
  visit(tree.children);
  while (next < pending.length) tree.children.push(marker());
}
