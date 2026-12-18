import { Children, isValidElement, useEffect, useRef, useState, type ReactNode } from "react";
import type { Element, Root, RootContent } from "hast";
import Markdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { Bubble, BubbleContent } from "@/components/ui/bubble";
import { CodeBlock, CodeBlockActions, CodeBlockContent, CodeBlockCopyButton, CodeBlockHeader, CodeBlockLine, CodeBlockTitle } from "@/components/ui/code-block";
import { useHighlightedCode } from "@/hooks/use-highlighted-code";
import { isAttachmentImage } from "../lib/agentAttachments.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { remoteImageUrl } from "../lib/remoteImageUrl.ts";
import { shellNotice, type ShellNotice } from "../lib/problems.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { commands } from "../lib/generated/bindings.ts";
import { AgentMessageAttachments, type MessageAttachmentContext } from "./AgentMessageAttachments.tsx";
import { LibraryPreviews, LibraryPreviewTrigger } from "./LibraryPreview.tsx";
import { insertCitations, type CitationNode } from "./replyCitations.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import type { RemoteImage } from "./AgentAttachmentPreview.tsx";

function FencedCode({ code, language }: { code: string; language: string }) {
  const { locale } = useDisplayLanguage();
  const lines = useHighlightedCode(code, language);
  return <div className="typeset-code-block">
    <CodeBlock data-not-typeset>
      <CodeBlockHeader>
        <CodeBlockTitle>{language || translate(locale, "conversation.markdown.code")}</CodeBlockTitle>
        <CodeBlockActions><CodeBlockCopyButton value={code} copyLabel={translate(locale, "conversation.markdown.copy")}
          copiedLabel={translate(locale, "conversation.markdown.copied")} /></CodeBlockActions>
      </CodeBlockHeader>
      <CodeBlockContent className="max-h-96">{lines.map((line, index) => <CodeBlockLine key={index}>{line}</CodeBlockLine>)}</CodeBlockContent>
    </CodeBlock>
  </div>;
}

function ExternalLink({ href, children }: { href?: string | undefined; children?: ReactNode }) {
  const [problem, setProblem] = useState<ShellNotice>();
  // Only absolute web links leave the app. Relative URLs never navigate the WebView.
  if (!href || !/^https?:\/\//i.test(href)) return <>{children}</>;
  return <>
    <a href={href} onAuxClick={event => event.preventDefault()} onClick={event => {
      event.preventDefault();
      setProblem(undefined);
      void resultOf(commands.openBrowser(href)).catch(error => setProblem(shellNotice(error, { code: "shell_browser_open_failed" })));
    }}>{children}</a>
    {problem && <ProblemDisplay problem={problem} variant="inline" className="ml-2 text-destructive" />}
  </>;
}

function MarkdownTable({ children }: { children?: ReactNode }) {
  const { locale } = useDisplayLanguage();
  const scrollRef = useRef<HTMLDivElement>(null);
  const tableRef = useRef<HTMLTableElement>(null);
  const [overflows, setOverflows] = useState(false);

  useEffect(() => {
    const scroll = scrollRef.current;
    const table = tableRef.current;
    if (!scroll || !table) return;

    const observer = new ResizeObserver(() => setOverflows(scroll.scrollWidth > scroll.clientWidth));
    observer.observe(scroll);
    observer.observe(table);
    return () => observer.disconnect();
  }, []);

  return <div ref={scrollRef} className="typeset-scroll max-w-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
    role={overflows ? "region" : undefined} aria-label={overflows ? translate(locale, "conversation.markdown.scrollableTable") : undefined} tabIndex={overflows ? 0 : undefined}>
    <table ref={tableRef}>{children}</table>
  </div>;
}

const components: Components = {
  a: ({ href, children }) => <ExternalLink href={href}>{children}</ExternalLink>,
  img: ({ alt }) => <>{alt}</>,
  li: ({ node, ...props }) => {
    // Tight lists can start with text that has no paragraph element.
    const firstContent = node?.children.find(child =>
      child.type === "element" || (child.type === "text" && child.value.trim()));
    return <li {...props} data-leading-text={firstContent?.type === "text" || undefined} />;
  },
  pre: ({ children }) => {
    const code = Children.toArray(children)[0];
    if (!isValidElement<{ children: ReactNode; className?: string }>(code) || typeof code.props.children !== "string") return null;
    const language = code.props.className?.match(/^language-([^\s]+)/)?.[1] ?? "";
    return <FencedCode code={code.props.children.replace(/\n$/, "")} language={language} />;
  },
  table: MarkdownTable,
};

const maxReplyImages = 20;

type ImageLink = { fallbacks: Element["children"]; imageAlt?: string };

function moveReplyImages(
  children: RootContent[], images: RemoteImage[], seen: Set<string>, limit: number,
  link?: ImageLink,
): boolean {
  let next = 0;
  for (const node of children) {
    if (node.type === "element") {
      if (node.tagName === "img") {
        // Markdown escapes IPv6 brackets. Restore them in the authority only.
        const src = String(node.properties.src ?? "").replace(
          /^(https?:\/\/(?:[^/?#]*@)?)%5b([\da-f:.]+)%5d(?=[:/?#]|$)/i, "$1[$2]",
        );
        const alt = String(node.properties.alt ?? "").trim();
        const url = remoteImageUrl(src);
        if (url && (seen.has(url) || images.length < limit)) {
          if (!seen.has(url)) {
            images.push({ url, name: alt });
            seen.add(url);
          }
          if (link) link.imageAlt ??= alt;
          continue;
        }
        node.tagName = "a";
        node.properties = { href: src };
        node.children = [{ type: "text", value: alt || src }];
        if (link) {
          if (link.fallbacks.length) link.fallbacks.push({ type: "text", value: " " });
          link.fallbacks.push(node);
          continue;
        }
      } else {
        const wrapped: ImageLink | undefined = node.tagName === "a" ? { fallbacks: [] } : undefined;
        const removed = moveReplyImages(node.children, images, seen, limit, wrapped ?? link);
        let empty = removed && node.children.every(child => child.type === "text" && !child.value.trim());
        if (empty && wrapped?.imageAlt !== undefined) {
          node.children = [{ type: "text", value: wrapped.imageAlt || String(node.properties.href ?? "") }];
          empty = false;
        }
        const afterLink = wrapped?.fallbacks;
        if (afterLink?.length) {
          // Place fallback links beside the Markdown link to avoid nested anchors.
          if (!empty) afterLink.unshift(node, { type: "text", value: " " });
          children[next++] = { type: "element", tagName: "span", properties: {}, children: afterLink };
          continue;
        }
        if (empty && ["p", "a", "em", "strong", "del", "li", "ul", "ol", "blockquote", "h1", "h2", "h3", "h4", "h5", "h6"].includes(node.tagName)) continue;
      }
    }
    children[next++] = node;
  }
  const removed = next < children.length;
  children.length = next;
  return removed;
}

type ReplyContent = Element & { data: { replyImages: RemoteImage[]; attachments: MessageAttachmentContext | undefined } };

function rehypeReplyImages(attachments?: MessageAttachmentContext) {
  return (tree: Root) => {
    const images: RemoteImage[] = [];
    const attachedCount = attachments?.message.attachments?.filter(attachment => isAttachmentImage(attachment.mediaType)).length ?? 0;
    moveReplyImages(tree.children, images, new Set(), maxReplyImages - attachedCount);
    if (attachments?.message.citations?.length) insertCitations(tree, attachments);
    // Keep the strip outside the text bubble without reparsing the Markdown.
    const content: ReplyContent = {
      type: "element", tagName: "div", properties: {},
      children: tree.children.filter(node => node.type !== "doctype"),
      data: { replyImages: images, attachments },
    };
    if (content.children.every(node => node.type === "text" && !node.value.trim())) content.children = [];
    tree.children = [content];
  };
}

const replyComponents: Components = {
  ...components,
  sup: ({ node, children }) => {
    const data = (node as CitationNode | undefined)?.data;
    if (!data?.citation) return <sup>{children}</sup>;
    const { context: { scope, botId }, citation } = data;
    return <LibraryPreviews key={JSON.stringify([scope, botId, citation])} scope={scope} botId={botId}>
      <LibraryPreviewTrigger source={citation} />
    </LibraryPreviews>;
  },
  div: ({ node, children, ...props }) => {
    const content = (node as ReplyContent | undefined)?.data;
    if (!content?.replyImages) return <div {...props}>{children}</div>;
    const { replyImages, attachments } = content;
    return <>
      {Children.count(children) > 0 && <Bubble variant="muted"><BubbleContent>
        <div className="typeset typeset-chat min-w-0">{children}</div>
      </BubbleContent></Bubble>}
      {attachments ? <AgentMessageAttachments {...attachments} remoteImages={replyImages} /> :
        replyImages.length > 0 && <AgentMessageAttachments remoteImages={replyImages} />}
    </>;
  },
};

export function AssistantMarkdown({ text, reply = false, attachments }: {
  text: string;
  reply?: boolean;
  attachments?: MessageAttachmentContext | undefined;
}) {
  if (reply) {
    return <Markdown skipHtml remarkPlugins={[remarkGfm]} rehypePlugins={[[rehypeReplyImages, attachments]]}
      components={replyComponents}>{text}</Markdown>;
  }
  return <div className="typeset typeset-chat min-w-0"><Markdown skipHtml remarkPlugins={[remarkGfm]} components={components}>{text}</Markdown></div>;
}
