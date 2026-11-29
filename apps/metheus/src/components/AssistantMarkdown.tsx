import { Children, isValidElement, useEffect, useRef, useState, type ReactNode } from "react";
import { CircleAlertIcon } from "@/components/icons";
import Markdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { CodeBlock, CodeBlockActions, CodeBlockContent, CodeBlockCopyButton, CodeBlockHeader, CodeBlockLine, CodeBlockTitle } from "@/components/ui/code-block";
import { useHighlightedCode } from "@/hooks/use-highlighted-code";
import { getShell } from "../lib/shell.ts";

function FencedCode({ code, language }: { code: string; language: string }) {
  const lines = useHighlightedCode(code, language);
  return <div className="typeset-code-block">
    <CodeBlock data-not-typeset>
      <CodeBlockHeader>
        <CodeBlockTitle>{language || "Code"}</CodeBlockTitle>
        <CodeBlockActions><CodeBlockCopyButton value={code} /></CodeBlockActions>
      </CodeBlockHeader>
      <CodeBlockContent className="max-h-96">{lines.map((line, index) => <CodeBlockLine key={index}>{line}</CodeBlockLine>)}</CodeBlockContent>
    </CodeBlock>
  </div>;
}

function ExternalLink({ href, children }: { href?: string | undefined; children?: ReactNode }) {
  const [failed, setFailed] = useState(false);
  // Only absolute web links leave the app. Relative URLs never navigate the WebView.
  if (!href || !/^https?:\/\//i.test(href)) return <>{children}</>;
  return <>
    <a href={href} onAuxClick={event => event.preventDefault()} onClick={event => {
      event.preventDefault();
      setFailed(false);
      void getShell().browser.open(href).catch(() => setFailed(true));
    }}>{children}</a>
    {failed && <span role="alert" className="ml-2 inline-flex items-center gap-1 text-destructive">
      <CircleAlertIcon className="size-3" aria-hidden="true" /> Could not open link.
    </span>}
  </>;
}

function MarkdownTable({ children }: { children?: ReactNode }) {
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
    role={overflows ? "region" : undefined} aria-label={overflows ? "Scrollable table" : undefined} tabIndex={overflows ? 0 : undefined}>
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

export function AssistantMarkdown({ text }: { text: string }) {
  return <div className="typeset typeset-chat min-w-0"><Markdown skipHtml remarkPlugins={[remarkGfm]} components={components}>{text}</Markdown></div>;
}
