# Typeset for Bot Replies

The published specification is tracked in [GitHub issue #50](https://github.com/x-metheus/metheus/issues/50).

## Problem Statement

Short Bot replies often include steps, nested lists, or small comparison tables. The desktop App renders this Markdown with a shared gap between top-level blocks and a single weight for all heading levels. The user should be able to tell which substeps belong to each step and scan which values belong to each table column, even in a reply that fits on one screen.

## Solution

Use shadcn Typeset for Markdown in Bot replies in the Tauri desktop App. Start with a compact preset that follows the existing chat text size and theme. Use the same presentation for replies as they arrive and when they appear in Message History. [Typeset documentation](https://ui.shadcn.com/docs/typeset)

## User Stories

1. As a desktop user, I want an ordinary one-paragraph reply to stay compact, so that brief exchanges stay easy to scan.
2. As a desktop user, I want nested steps and bullets to look like they belong to their parent item, so that I can follow short instructions in order.
3. As a desktop user, I want headings, quotes, and inline code to be visually distinct, so that I can recognize the structure of a mixed reply at a glance.
4. As a desktop user, I want to see the headings and values in a small comparison table together, so that I can compare options quickly.
5. As a desktop user, I want to scroll a wide table within the reply, so that I can reach the last column in a narrow window.
6. As a desktop user, I want a reply to keep its reading rhythm as new blocks stream in, so that I can read the earlier blocks while the Bot continues.
7. As a desktop user, I want the same formatting when a reply finishes or I reopen its Conversation, so that I can follow the same structure later.
8. As a desktop user, I want links and fenced code to keep working in formatted replies, so that I can open references and copy commands.

## Implementation Decisions

- Export the stylesheet from the official Typeset builder and include it in the Vite frontend bundle. Import it after Tailwind from the desktop App's global stylesheet. Use the App's existing Geist font and theme tokens for colors and radii. The stylesheet ships locally with the App and requires no package or remote font load. [Typeset builder](https://ui.shadcn.com/typeset)
- Apply `typeset` and a single `typeset-chat` preset on the existing `AssistantMarkdown` wrapper. Keep its ability to shrink inside the Bubble. Use the inherited chat size (`1em`), `1.6` line height, and `1em` block spacing as starting values. Confirm short-message density in the Tauri window, including any narrow-screen size adjustment from the exported stylesheet.
- Replace the overlapping `.assistant-markdown` rules, including the uniform `gap-3`, with Typeset's spacing. Give a table wrapper and a fenced code block the same external spacing as other Markdown blocks when the generated selectors do not handle the wrapper. Use one spacing rule per boundary so an adjacent paragraph, list, table, or code block does not receive both a layout gap and a Typeset margin.
- Keep Bot bubbles content-sized and capped at 80% of the Conversation message row, using the shared Bubble limit for both live and saved replies.
- Keep native table markup and GitHub Flavored Markdown alignment. Keep wide tables within the Bot bubble using the existing renderer-owned horizontal scroll wrapper, with Typeset's table styles applied within it. Ensure the scroll region can be focused and scrolled with the keyboard when it overflows.
- Apply `not-typeset` or `data-not-typeset` at the existing fenced `CodeBlock` boundary to preserve its highlighting, copy action, and internal scrolling. Let Typeset style inline code in the surrounding Markdown.
- Keep `react-markdown` and `remark-gfm`, the raw HTML skip behavior, image alt-text fallback, and the native shell path for absolute HTTP(S) links with its existing failure feedback. Both streaming replies and saved Bot messages use `AssistantMarkdown` through the same Conversation message component.

## Testing Decisions

Verify the rendered Bot reply at the Conversation boundary in the Tauri development window. Run `mise run dev` from the repository root. Use the same Markdown fixture for the saved and streaming cases, with controlled chunks when checking append behavior. The desktop checks are `bun --cwd=apps/metheus run typecheck` and `bun --cwd=apps/metheus run test`. [Desktop development guide](../development.md#stack-and-verification)

### Acceptance cases

1. Render a single short paragraph, then a short reply with an ordered list, a nested bullet list, and a paragraph after the list. The single paragraph has no extra blank padding from Typeset, nested markers and indentation show parent-child relationships, ordered markers continue correctly, and the following paragraph is visually separate.
2. Render a compact table with left- and right-aligned columns, then a wide table at a narrow window width. The compact table shows its headers and column alignment. The Bot bubble occupies at most 80% of the message row. The wide table scrolls to the last column with the pointer and keyboard inside the bubble, with no horizontal overflow of the Conversation viewport. Verify both light and dark themes.
3. Append a new paragraph or list after a complete block, then append a delimited row to an existing table. Earlier complete blocks retain their CSS spacing and style when the Markdown structure stays the same. Text still arriving and table columns may reflow as their content grows. Compare the finished reply with the same message reopened from Message History.
4. In one reply, exercise inline code, a fenced block with a long line and enough lines to scroll, and an absolute web link. The copy button copies the code, syntax highlighting and internal scrolling still work, and the link opens in the system browser. Verify that raw HTML is skipped and Markdown images still display their alt text. Enter the same Markdown as a user message and verify that it appears as plain text.

## Out of Scope

- App-wide typography, Settings, composer, Trace rows, and attachments.
- Reading-mode preferences and changes to chat scroll management.
- Agent Daemon, Conversation protocol, and Message History storage.
