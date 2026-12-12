import { useId, useState, type ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { Field, FieldDescription, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { BotQuestionPrompt, CardResponse, QuestionAnswer } from "../lib/agentDaemon.ts";
import type { CardControls, CardResponseFeedback, ConversationQuestion } from "../lib/conversationSession.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import type { NextAction } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

const maxAnswerLength = 1024;
const optionLayout = "h-auto min-h-7 justify-start whitespace-normal wrap-anywhere text-left";
type QuestionOptions = NonNullable<BotQuestionPrompt["options"]>;

export function BotQuestionCard({ question: { card, messageId, outcome }, disabled, attempt, feedback, reload, respond }: {
  question: ConversationQuestion;
} & CardControls) {
  const { locale } = useDisplayLanguage();
  if (typeof outcome !== "string") return <AnsweredQuestions response={outcome} />;

  const link = { messageId, cardId: card.id };
  const retry = attempt?.card.cardId === card.id && attempt.card.messageId === messageId ? attempt : undefined;
  const skipped = outcome === "skipped";
  const noticeId = `question-${card.id}-notice`;
  const problem = skipped ? undefined : feedback?.problem;
  const actions = { ...(reload && { reload }), ...(feedback && { retry: () => void respond(feedback.input) }) };
  const locked = disabled || skipped || (Boolean(attempt) && !retry);
  if ("questions" in card) return <QuestionForm questions={card.questions} disabled={locked} skipped={skipped}
    noticeId={noticeId} retry={retry?.answers} feedback={skipped ? undefined : feedback} actions={actions}
    respond={answers => respond({ card: link, answers })} />;

  const { question } = card;
  const options = question.options ?? [];
  const promptId = `question-${card.id}`;
  const optionErrorId = problem && "code" in problem && problem.field === "selection.optionId" ? `${promptId}-error` : undefined;
  const renderOptions = (options: QuestionOptions) => <Field data-invalid={optionErrorId ? true : undefined}>
    <div role="group" aria-labelledby={promptId} aria-describedby={optionErrorId}
      aria-invalid={optionErrorId ? true : undefined} className="flex min-w-0 flex-wrap gap-2">
    {options.map(option => {
      const retryOption = retry?.selection?.optionId === option.id;
      return <Button key={option.id} type="button" variant="outline" size="sm" className={optionLayout}
        disabled={locked || (Boolean(retry) && !retryOption)}
        onClick={() => respond({ card: link, selection: { questionId: question.id, optionId: option.id } })}>
        {retryOption ? translate(locale, "conversation.retryAction", { label: option.label }) : option.label}
      </Button>;
    })}
    </div>
  </Field>;
  return <Card size="sm" role="group" aria-labelledby={promptId} aria-describedby={skipped ? undefined : noticeId}
    data-skipped={skipped ? "" : undefined} className="w-fit max-w-full data-[skipped]:opacity-60">
    <CardHeader>
      <CardTitle id={promptId} className="wrap-anywhere">{question.prompt}</CardTitle>
      {skipped && <Badge variant="secondary">{translate(locale, "conversation.card.skipped")}</Badge>}
    </CardHeader>
    <CardContent className="flex min-w-0 flex-col gap-2">
      {options.length > 8
        ? <SearchableOptions question={question} disabled={locked}>{renderOptions}</SearchableOptions>
        : renderOptions(options)}
      {problem && <ProblemDisplay problem={problem} {...(optionErrorId ? { id: optionErrorId, variant: "field" } : {})}
        actions={actions} busy={locked} />}
    </CardContent>
    {!skipped && <CardFooter><CardDescription id={noticeId}>{translate(locale, "conversation.card.answerNotice")}</CardDescription></CardFooter>}
  </Card>;
}

export function AnsweredQuestions({ response }: { response: CardResponse }) {
  const { locale } = useDisplayLanguage();
  const { botAuthored } = response;
  if ("actionName" in botAuthored) return null;
  const rows = Array.isArray(botAuthored) ? botAuthored.map(context => {
    const entered = Object.hasOwn(response.enteredValues, context.questionId) ? response.enteredValues[context.questionId] : undefined;
    const values = [...context.optionLabels];
    if (entered && typeof entered === "object") {
      if ("other" in entered && typeof entered.other === "string") {
        values.push(translate(locale, "conversation.question.otherAnswer", { answer: entered.other }));
      }
      if ("text" in entered && typeof entered.text === "string") values.push(entered.text);
    }
    return { id: context.questionId, prompt: context.prompt, values };
  }) : [{ id: "single", prompt: botAuthored.prompt, values: [botAuthored.optionLabel] }];
  return <Card size="sm" role="group" aria-label={translate(locale, "conversation.question.answered")} className="w-fit max-w-full">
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

type QuestionProblemActions = Partial<Record<NextAction, () => void>>;

function QuestionForm({ questions, disabled, skipped, noticeId, retry, feedback, actions, respond }: {
  questions: readonly BotQuestionPrompt[];
  disabled: boolean;
  skipped: boolean;
  noticeId: string;
  retry: QuestionAnswer[] | undefined;
  feedback: CardResponseFeedback | undefined;
  actions: QuestionProblemActions;
  respond: (answers: QuestionAnswer[]) => Promise<void>;
}) {
  const { locale } = useDisplayLanguage();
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
    const missing = question.required && !answered && draft.has(question.id);
    return { question, value, answer, valid, missing };
  });
  const canSubmit = !disabled && prompts.every(prompt => prompt.valid);
  const problem = feedback?.problem;
  const fieldProblem = problem && "code" in problem ? problem : undefined;
  const fieldMatch = fieldProblem?.field?.match(/^answers\.(\d+)(?:\.(\w+))?$/);
  const questionId = fieldMatch && feedback?.input.answers?.[Number(fieldMatch[1])]?.questionId;
  const hasField = questionId && prompts.some(({ question }) => question.id === questionId);

  return <Card size="sm" className="w-full max-w-lg data-[skipped]:opacity-60" data-skipped={skipped ? "" : undefined}>
    {skipped && <CardHeader><Badge variant="secondary">{translate(locale, "conversation.card.skipped")}</Badge></CardHeader>}
    <form aria-label={translate(locale, "conversation.question.title")} aria-describedby={skipped ? undefined : noticeId} className="flex flex-col gap-4"
      onSubmit={event => {
        event.preventDefault();
        if (canSubmit) void respond(retry ?? prompts.flatMap(({ answer }) => answer ? [answer] : []));
      }}>
      <CardContent>
        <FieldGroup className="gap-5">
          {prompts.map(({ question, value, missing }) => <QuestionField key={question.id} question={question} value={value}
            disabled={disabled || retry !== undefined}
            problem={question.id === questionId ? fieldProblem : missing && !skipped
              ? { code: "question_answer_required", params: { prompt: question.prompt } } : undefined}
            problemField={fieldMatch?.[2]} actions={actions}
            onChange={answer => setDraft(current => new Map(current).set(question.id, answer))} />)}
          {problem && !hasField && <ProblemDisplay problem={problem} actions={actions} busy={disabled} />}
        </FieldGroup>
      </CardContent>
      {!skipped && <CardFooter className="flex-wrap justify-between gap-3">
        <CardDescription id={noticeId} className="flex-1 basis-60">{translate(locale, "conversation.card.answerNotice")}</CardDescription>
        <Button type="submit" size="sm" disabled={!canSubmit}>{translate(locale, retry ? "conversation.question.retryAnswer" : "conversation.question.submit")}</Button>
      </CardFooter>}
    </form>
  </Card>;
}

function QuestionField({ question, value, disabled, problem, problemField, actions, onChange }: {
  question: BotQuestionPrompt;
  value: DraftAnswer;
  disabled: boolean;
  problem: DisplayProblem | undefined;
  problemField: string | undefined;
  actions: QuestionProblemActions;
  onChange: (value: DraftAnswer) => void;
}) {
  const { locale } = useDisplayLanguage();
  const id = useId();
  const inputValue = question.kind === "text" ? value.text : value.other;
  const tooLong = isTooLong(trimAnswer(inputValue));
  const textProblem = question.kind === "text" || (question.other && problemField === "other") ? problem : undefined;
  const inputProblem = tooLong ? { code: "card_text_too_long", params: { limit: maxAnswerLength } } as const : textProblem;
  const groupProblem = textProblem ? undefined : problem;
  const inputErrorId = `${id}-input-error`;
  const groupErrorId = `${id}-group-error`;
  const textInput = <Field data-invalid={Boolean(inputProblem) || undefined} data-disabled={disabled || undefined}>
    <FieldLabel htmlFor={`${id}-answer`} className={question.kind === "text" ? "sr-only" : undefined}>
      {question.kind === "text" ? question.prompt : translate(locale, "conversation.question.other")}
    </FieldLabel>
    <Input id={`${id}-answer`} value={inputValue ?? ""} disabled={disabled}
      autoComplete="off" aria-invalid={Boolean(inputProblem) || undefined}
      aria-describedby={inputProblem ? inputErrorId : undefined}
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
    {inputProblem && <ProblemDisplay problem={inputProblem} variant="field" id={inputErrorId} actions={actions} busy={disabled} />}
  </Field>;

  return <FieldSet disabled={disabled} className="gap-2" aria-describedby={groupProblem ? groupErrorId : undefined}>
    <FieldLegend id={id} className="wrap-anywhere">{question.required ? question.prompt : translate(locale, "conversation.question.optional", { prompt: question.prompt })}</FieldLegend>
    {question.kind === "text" ? textInput : <>
      <SearchableOptions question={question} disabled={disabled}>{options =>
        <Field data-invalid={groupProblem ? true : undefined}>
          <ToggleGroup variant="outline" size="sm" className="max-w-full flex-wrap" aria-labelledby={id}
            aria-invalid={groupProblem ? true : undefined} aria-describedby={groupProblem ? groupErrorId : undefined}
            multiple={question.kind === "multiple"} value={value.optionIds ?? []} disabled={disabled}
            onValueChange={optionIds => onChange(question.kind === "single" && optionIds.length ? { optionIds } : { ...value, optionIds })}>
            {options.map(option => <ToggleGroupItem key={option.id} value={option.id} className={`max-w-full ${optionLayout}`}>
              {option.label}
            </ToggleGroupItem>)}
          </ToggleGroup>
        </Field>
      }</SearchableOptions>
      {question.other && textInput}
    </>}
    {groupProblem && <ProblemDisplay problem={groupProblem} variant="field" id={groupErrorId} actions={actions} busy={disabled} />}
  </FieldSet>;
}

function SearchableOptions({ question, disabled, children }: {
  question: BotQuestionPrompt;
  disabled: boolean;
  children: (options: QuestionOptions) => ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  const [filter, setFilter] = useState("");
  const search = filter.trim().toLowerCase();
  const options = question.options ?? [];
  const matches = options.filter(option => option.label.toLowerCase().includes(search));
  return <>
    {options.length > 8 && <Field>
      <Input type="search" aria-label={translate(locale, "conversation.question.searchFor", { prompt: question.prompt })}
        placeholder={translate(locale, "conversation.question.searchOptions")}
        value={filter} disabled={disabled} onInput={event => setFilter(event.currentTarget.value)}
        onKeyDown={event => { if (event.key === "Enter") event.preventDefault(); }} />
    </Field>}
    {matches.length ? children(matches) : <FieldDescription role="status">{translate(locale, "conversation.question.noMatchingOptions")}</FieldDescription>}
  </>;
}
