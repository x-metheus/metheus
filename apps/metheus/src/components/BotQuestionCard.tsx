import { useId, useState, type ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { Field, FieldDescription, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { BotQuestionPrompt, CardResponse, CardResponseInput, QuestionAnswer } from "../lib/agentDaemon.ts";
import type { ConversationQuestion } from "../lib/conversationSession.ts";

const answerNotice = "Answers are sent to the Bot and kept in the Conversation. Do not share passwords or one-time codes.";
const maxAnswerLength = 1024;
const optionLayout = "h-auto min-h-7 justify-start whitespace-normal wrap-anywhere text-left";
type ChoiceQuestion = Extract<BotQuestionPrompt, { options: unknown }>;

export function BotQuestionCard({ question: { card, messageId, outcome }, disabled, attempt, respond }: {
  question: ConversationQuestion;
  disabled: boolean;
  attempt: CardResponseInput | undefined;
  respond: (input: CardResponseInput) => Promise<void>;
}) {
  if (typeof outcome !== "string") return <AnsweredQuestions response={outcome} />;

  const link = { messageId, cardId: card.id };
  const retry = attempt?.card.cardId === card.id && attempt.card.messageId === messageId ? attempt : undefined;
  const skipped = outcome === "skipped";
  const noticeId = `question-${card.id}-notice`;
  const locked = disabled || skipped || (Boolean(attempt) && !retry);
  if ("questions" in card) return <QuestionForm questions={card.questions} disabled={locked} skipped={skipped}
    noticeId={noticeId} retry={retry?.answers} respond={answers => respond({ card: link, answers })} />;

  const { question } = card;
  const promptId = `question-${card.id}`;
  const renderOptions = (options: ChoiceQuestion["options"]) => <div className="flex min-w-0 flex-wrap gap-2">
    {options.map(option => {
      const retryOption = retry?.selection?.optionId === option.id;
      return <Button key={option.id} type="button" variant="outline" size="sm" className={optionLayout}
        disabled={locked || (Boolean(retry) && !retryOption)}
        onClick={() => respond({ card: link, selection: { questionId: question.id, optionId: option.id } })}>
        {retryOption ? `Retry ${option.label}` : option.label}
      </Button>;
    })}
  </div>;
  return <Card size="sm" role="group" aria-labelledby={promptId} aria-describedby={skipped ? undefined : noticeId}
    data-skipped={skipped ? "" : undefined} className="w-fit max-w-full data-[skipped]:opacity-60">
    <CardHeader>
      <CardTitle id={promptId} className="wrap-anywhere">{question.prompt}</CardTitle>
      {skipped && <Badge variant="secondary">Skipped</Badge>}
    </CardHeader>
    <CardContent className="flex min-w-0 flex-col gap-2">
      {question.options.length > 8
        ? <SearchableOptions question={question} disabled={locked}>{renderOptions}</SearchableOptions>
        : renderOptions(question.options)}
    </CardContent>
    {!skipped && <CardFooter><CardDescription id={noticeId}>{answerNotice}</CardDescription></CardFooter>}
  </Card>;
}

function AnsweredQuestions({ response }: { response: CardResponse }) {
  const rows = Array.isArray(response.botAuthored) ? response.botAuthored.map(context => {
    const entered = Object.hasOwn(response.enteredValues, context.questionId) ? response.enteredValues[context.questionId] : undefined;
    const values = [...context.optionLabels];
    if (entered) values.push("other" in entered ? `Other — ${entered.other}` : entered.text);
    return { id: context.questionId, prompt: context.prompt, values };
  }) : [{ id: "single", prompt: response.botAuthored.prompt, values: [response.botAuthored.optionLabel] }];
  return <Card size="sm" role="group" aria-label="Answered Bot Question" className="w-fit max-w-full">
    <CardContent className="flex min-w-0 flex-col gap-3">
      {rows.map(({ id, prompt, values }) => <div key={id} className="flex min-w-0 flex-col items-start gap-1">
        <CardTitle className="wrap-anywhere">{prompt}</CardTitle>
        {values.length > 0 && <div className="flex flex-wrap gap-2">
          {values.map((value, index) => <Badge key={index} className="h-auto max-w-full whitespace-normal wrap-anywhere">{value}</Badge>)}
        </div>}
      </div>)}
    </CardContent>
  </Card>;
}

type DraftAnswer = Omit<QuestionAnswer, "questionId">;

function trimAnswer(value: string | undefined): string | undefined {
  return value?.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "") || undefined;
}

function isTooLong(value: string | undefined): boolean {
  return value !== undefined && [...value].length > maxAnswerLength;
}

function QuestionForm({ questions, disabled, skipped, noticeId, retry, respond }: {
  questions: readonly BotQuestionPrompt[];
  disabled: boolean;
  skipped: boolean;
  noticeId: string;
  retry: QuestionAnswer[] | undefined;
  respond: (answers: QuestionAnswer[]) => Promise<void>;
}) {
  const [draft, setDraft] = useState(new Map<string, DraftAnswer>());
  const prompts = questions.map(question => {
    const value = (retry ? retry.find(answer => answer.questionId === question.id) : draft.get(question.id)) ?? {};
    const { optionIds } = value;
    const other = trimAnswer(value.other);
    const text = trimAnswer(value.text);
    const answered = Boolean(optionIds?.length || other || text);
    const answer: QuestionAnswer | undefined = answered ? {
      questionId: question.id, ...(optionIds?.length && { optionIds }), ...(other && { other }), ...(text && { text }),
    } : undefined;
    const valid = (!question.required || answered) && !isTooLong(other) && !isTooLong(text);
    return { question, value, answer, valid };
  });
  const canSubmit = !disabled && prompts.every(prompt => prompt.valid);

  return <Card size="sm" className="w-full max-w-lg data-[skipped]:opacity-60" data-skipped={skipped ? "" : undefined}>
    {skipped && <CardHeader><Badge variant="secondary">Skipped</Badge></CardHeader>}
    <form aria-label="Bot Question" aria-describedby={skipped ? undefined : noticeId} className="flex flex-col gap-4"
      onSubmit={event => {
        event.preventDefault();
        if (canSubmit) void respond(retry ?? prompts.flatMap(({ answer }) => answer ? [answer] : []));
      }}>
      <CardContent>
        <FieldGroup className="gap-5">
          {prompts.map(({ question, value }) => <QuestionField key={question.id} question={question} value={value}
            disabled={disabled || retry !== undefined}
            onChange={answer => setDraft(current => new Map(current).set(question.id, answer))} />)}
        </FieldGroup>
      </CardContent>
      {!skipped && <CardFooter className="flex-wrap justify-between gap-3">
        <CardDescription id={noticeId} className="flex-1 basis-60">{answerNotice}</CardDescription>
        <Button type="submit" size="sm" disabled={!canSubmit}>{retry ? "Retry answer" : "Submit"}</Button>
      </CardFooter>}
    </form>
  </Card>;
}

function QuestionField({ question, value, disabled, onChange }: {
  question: BotQuestionPrompt;
  value: DraftAnswer;
  disabled: boolean;
  onChange: (value: DraftAnswer) => void;
}) {
  const id = useId();
  const inputValue = question.kind === "text" ? value.text : value.other;
  const tooLong = isTooLong(trimAnswer(inputValue));
  const textInput = <Field data-invalid={tooLong || undefined} data-disabled={disabled || undefined}>
    <FieldLabel htmlFor={`${id}-answer`} className={question.kind === "text" ? "sr-only" : undefined}>
      {question.kind === "text" ? question.prompt : "Other"}
    </FieldLabel>
    <Input id={`${id}-answer`} value={inputValue ?? ""} disabled={disabled}
      autoComplete="off" aria-invalid={tooLong || undefined}
      aria-describedby={tooLong ? `${id}-limit` : undefined}
      onKeyDown={event => {
        if (event.key === "Enter" && !event.nativeEvent.isComposing) event.preventDefault();
      }}
      onInput={event => {
        const entered = event.currentTarget.value;
        if (question.kind === "text") onChange({ text: entered });
        else onChange({
          ...value, other: entered,
          ...(question.kind === "single" && trimAnswer(entered) && { optionIds: [] }),
        });
      }} />
    {tooLong && <FieldDescription id={`${id}-limit`}>Use up to {maxAnswerLength} characters.</FieldDescription>}
  </Field>;

  return <FieldSet disabled={disabled} className="gap-2">
    <FieldLegend id={id} className="wrap-anywhere">{question.prompt}{!question.required && " (optional)"}</FieldLegend>
    {question.kind === "text" ? textInput : <>
      <SearchableOptions question={question} disabled={disabled}>{options =>
        <ToggleGroup variant="outline" size="sm" className="max-w-full flex-wrap" aria-labelledby={id}
          multiple={question.kind === "multiple"} value={value.optionIds ?? []} disabled={disabled}
          onValueChange={optionIds => onChange(question.kind === "single" && optionIds.length ? { optionIds } : { ...value, optionIds })}>
          {options.map(option => <ToggleGroupItem key={option.id} value={option.id} className={`max-w-full ${optionLayout}`}>
            {option.label}
          </ToggleGroupItem>)}
        </ToggleGroup>
      }</SearchableOptions>
      {question.other && textInput}
    </>}
  </FieldSet>;
}

function SearchableOptions({ question, disabled, children }: {
  question: ChoiceQuestion;
  disabled: boolean;
  children: (options: ChoiceQuestion["options"]) => ReactNode;
}) {
  const [filter, setFilter] = useState("");
  const search = filter.trim().toLowerCase();
  const options = question.options.filter(option => option.label.toLowerCase().includes(search));
  return <>
    {question.options.length > 8 && <Field>
      <Input type="search" aria-label={`Search options for ${question.prompt}`} placeholder="Search options"
        value={filter} disabled={disabled} onInput={event => setFilter(event.currentTarget.value)}
        onKeyDown={event => { if (event.key === "Enter") event.preventDefault(); }} />
    </Field>}
    {options.length ? children(options) : <FieldDescription role="status">No matching options.</FieldDescription>}
  </>;
}
