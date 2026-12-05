import { expect, test } from "bun:test";
import { Window } from "happy-dom";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { BotQuestionCard } from "../src/components/AgentConversation.tsx";
import type { AgentMessage, BotQuestion, CardResponseRequest } from "../src/lib/agentDaemon.ts";
import { applyConversationFrame, createConversationFeed, selectConversationTimeline, submitCardResponse } from "../src/lib/conversationSession.ts";

const card = {
  kind: "question", id: "question-form", questions: [
    { id: "draft", prompt: "Which draft?", kind: "single", required: true, other: true,
      options: [{ id: "first", label: "First draft" }, { id: "second", label: "Second draft" }] },
    { id: "copies", prompt: "Which copies?", kind: "multiple", required: true, other: true,
      options: ["Digital", "Print", "Microfilm", "Audio", "Archive", "Braille", "HTML", "Markdown", "PDF"]
        .map(label => ({ id: label.toLowerCase(), label })) },
    { id: "formats", prompt: "What formats?", kind: "multiple", required: false,
      options: Array.from({ length: 8 }, (_, index) => ({ id: `format-${index}`, label: `Format ${index + 1}` })) },
    { id: "title", prompt: "What title?", kind: "text", required: true },
    { id: "notes", prompt: "Any notes?", kind: "text", required: false },
  ],
} satisfies BotQuestion;

const question: AgentMessage = { id: 10, role: "assistant", text: "", cards: [card] };
const response: AgentMessage = {
  id: 11, role: "user", text: "Internal Card Response representation", cardResponse: {
    card: { messageId: question.id, cardId: card.id },
    selection: [
      { questionId: "draft", optionIds: [] },
      { questionId: "copies", optionIds: ["digital", "print"] },
      { questionId: "title", optionIds: [] },
    ],
    enteredValues: { draft: { other: "My draft" }, copies: { other: "USB" }, title: { text: "Release notes" } },
    botAuthored: [
      { questionId: "draft", prompt: "Which draft?", optionLabels: [] },
      { questionId: "copies", prompt: "Which copies?", optionLabels: ["Digital", "Print"] },
      { questionId: "formats", prompt: "What formats?", optionLabels: [] },
      { questionId: "title", prompt: "What title?", optionLabels: [] },
      { questionId: "notes", prompt: "Any notes?", optionLabels: [] },
    ],
  },
};

test("a lone single-choice question gets search above eight options and still submits on tap", () => {
  const options = Array.from({ length: 9 }, (_, index) => ({ id: `option-${index}`, label: `Option ${index + 1}` }));
  const render = (length: number) => renderToStaticMarkup(<BotQuestionCard question={{
    card: { kind: "question", id: "single-question", question: {
      id: "choice", prompt: "Which option?", kind: "single", required: true, options: options.slice(0, length),
    } }, messageId: 10, outcome: "pending",
  }} disabled={false} attempt={undefined} respond={async () => {}} />);
  expect(render(8)).not.toContain('type="search"');
  const nine = render(9);
  expect(nine).toContain('type="search"');
  expect(nine).toContain(">Option 9</button>");
  expect(nine).not.toContain('type="submit"');
});

test("a Bot Question form validates answers, filters options, and collapses when answered", async () => {
  const browser = new Window();
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const container = element as unknown as HTMLElement;
  const environment = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const originalWindow = environment.window;
  const originalAct = environment.IS_REACT_ACT_ENVIRONMENT;
  environment.window = browser as unknown as typeof window;
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(container);
  const feed = createConversationFeed();
  const requests: CardResponseRequest[] = [];
  applyConversationFrame(feed, { id: "20", event: "item", data: {
    kind: "message", position: "1", message: question, settled: false,
  } });

  const button = (label: string) => [...container.querySelectorAll("button")].find(button => button.textContent === label);
  const submit = () => container.querySelector<HTMLButtonElement>('button[type="submit"]');
  const search = () => container.querySelector<HTMLInputElement>('input[type="search"]')!;
  const input = (field: string, label: string) => {
    const group = [...container.querySelectorAll("fieldset")].find(group => group.querySelector("legend")?.textContent === field)!;
    const id = [...group.querySelectorAll("label")].find(element => element.textContent === label)?.getAttribute("for");
    return [...group.querySelectorAll<HTMLInputElement>("input")].find(element => element.id === id)!;
  };
  const setInput = (element: HTMLInputElement, value: string) => act(async () => {
    element.value = value;
    element.dispatchEvent(new browser.Event("input", { bubbles: true }) as unknown as Event);
  });
  const click = (label: string) => act(async () => { button(label)!.click(); });

  async function render() {
    const item = selectConversationTimeline(feed).find(item => item.kind === "message" && item.message === question);
    if (item?.kind !== "message" || !item.questions?.[0]) throw new Error("Expected a Bot Question in the Timeline");
    await act(async () => root.render(<BotQuestionCard question={item.questions![0]!}
      disabled={Boolean(feed.cardSubmission?.submitting)} attempt={feed.cardSubmission?.request}
      respond={input => submitCardResponse(feed, input, async request => {
        requests.push(request);
        if (requests.length === 1) throw new TypeError("Connection lost");
        return response;
      })} />));
  }

  try {
    await render();
    expect(submit()?.disabled).toBe(true);
    expect(container.textContent).toContain("Answers are sent to the Bot and kept in the Conversation.");
    expect(container.querySelectorAll('input[type="search"]')).toHaveLength(1);
    await click("First draft");
    expect(requests).toHaveLength(0);
    await setInput(input("Which draft?", "Other"), "  My draft  ");
    expect(button("First draft")?.getAttribute("aria-pressed")).toBe("false");
    await click("Second draft");
    expect(input("Which draft?", "Other").value).toBe("");
    await setInput(input("Which draft?", "Other"), "  My draft  ");
    await click("Digital");
    await setInput(search(), "pRi");
    expect(button("Digital")).toBeUndefined();
    await click("Print");
    await setInput(search(), "");
    expect(button("Digital")?.getAttribute("aria-pressed")).toBe("true");
    expect(button("Print")?.getAttribute("aria-pressed")).toBe("true");
    await setInput(input("Which copies?", "Other"), "USB");
    await setInput(input("What title?", "What title?"), "  ");
    expect(submit()?.disabled).toBe(true);
    await setInput(input("What title?", "What title?"), "📝".repeat(1025));
    expect(submit()?.disabled).toBe(true);
    await setInput(input("What title?", "What title?"), "Release notes");
    expect(submit()?.disabled).toBe(false);
    await click("Submit");
    expect(requests[0]).toEqual({ card: { messageId: question.id, cardId: card.id }, requestId: expect.any(String), answers: [
      { questionId: "draft", other: "My draft" },
      { questionId: "copies", optionIds: ["digital", "print"], other: "USB" },
      { questionId: "title", text: "Release notes" },
    ] });
    await render();
    expect(input("Which draft?", "Other").disabled).toBe(true);
    await click("Retry answer");
    expect(requests[1]).toEqual(requests[0]);
    await render();
    expect(container.querySelector("form")).toBeNull();
    expect(container.textContent).toContain("Any notes?");
    expect(container.textContent).toContain("My draft");
    expect(container.textContent).toContain("USB");
    expect(container.textContent).toContain("Release notes");
    expect(container.textContent).toContain("Digital");
    expect(container.textContent).toContain("Print");
    expect(container.textContent).not.toContain("First draft");
    expect(container.textContent).not.toContain("PDF");
    expect(selectConversationTimeline(feed).filter(item => item.kind === "message")).toHaveLength(1);
  } finally {
    await act(async () => root.unmount());
    environment.window = originalWindow;
    if (originalAct === undefined) delete environment.IS_REACT_ACT_ENVIRONMENT;
    else environment.IS_REACT_ACT_ENVIRONMENT = originalAct;
    await browser.happyDOM.abort();
  }
});
