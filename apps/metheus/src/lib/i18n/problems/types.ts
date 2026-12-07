import type { ProblemKind } from "../../generated/problems.ts";
import type { PlaceholderNames } from "../catalogs.ts";

export const desktopCardResponseCodes = { card_response_rejected: true, card_response_unconfirmed: true };
type CardResponseCode = keyof typeof desktopCardResponseCodes;
type CardResponseProblem = { [Code in CardResponseCode]: { code: Code } }[CardResponseCode];

export type DesktopProblem = ProblemKind | CardResponseProblem;
export type DisplayProblem = DesktopProblem & { field?: string; output?: string };

type ParamNames<Problem> = Problem extends { params: infer Params } ? keyof Params : never;
type Messages = Record<DesktopProblem["code"], string>;

type CheckedMessages<Text extends Messages> = {
  [Code in keyof Text]: Code extends DesktopProblem["code"]
    ? [PlaceholderNames<Text[Code]>] extends [ParamNames<Extract<DesktopProblem, { code: Code }>>]
      ? [ParamNames<Extract<DesktopProblem, { code: Code }>>] extends [PlaceholderNames<Text[Code]>]
        ? Text[Code]
        : never
      : never
    : never;
};

export function problemMessages<const Text extends Messages>(messages: Text & CheckedMessages<Text>): Text {
  return messages;
}
