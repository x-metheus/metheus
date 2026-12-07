import type { ProblemKind } from "../../generated/problems.ts";
import type { PlaceholderNames } from "../catalogs.ts";

// Desktop-local variants can join this union without changing the renderer.
export type DesktopProblem =
  | ProblemKind
  | CredentialAndIdentityProblem;

// credentials and identity (#175)
type CredentialAndIdentityProblem = { code:
  | "vault_load_failed"
  | "vault_save_failed"
  | "vault_delete_failed"
  | "credential_request_decision_unconfirmed"
  | "credential_request_bindings_unavailable"
  | "credential_request_link_unavailable"
  | "permission_load_failed"
  | "permission_save_failed"
  | "bot_name_save_failed"
};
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
