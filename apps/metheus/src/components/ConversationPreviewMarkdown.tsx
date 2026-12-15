import type { Root } from "hast";
import { memo } from "react";
import Markdown from "react-markdown";
import remend from "remend";
import remarkGfm from "remark-gfm";
import { visit } from "unist-util-visit";

// Preserve line breaks until Markdown has parsed headings, lists and fences.
function singleLine() {
  return (tree: Root) => {
    visit(tree, "text", node => { node.value = node.value.replace(/\s+/gu, " "); });
  };
}

// The preview lives inside a navigation button. Keep inline formatting, flatten
// blocks and links to their contents, and never load remote images here.
const inlineElements = ["strong", "em", "del", "code", "img", "br"];

export const ConversationPreviewMarkdown = memo(function ConversationPreviewMarkdown({ text }: { text: string }) {
  // Both the daemon and the local feed cap previews at 48 Unicode characters.
  const source = Array.from(text).length === 48 ? remend(text) : text;
  return <Markdown skipHtml remarkPlugins={[remarkGfm]} rehypePlugins={[singleLine]} allowedElements={inlineElements} unwrapDisallowed
    components={{ img: ({ alt }) => alt, br: () => " " }}>{source}</Markdown>;
});
