import type { ProblemKind } from "../../generated/problems.ts";
import type { PlaceholderNames } from "../catalogs.ts";

export type McpLocalProblemCode =
  | "mcp_read_apps_failed"
  | "mcp_read_app_failed"
  | "mcp_save_failed"
  | "mcp_remove_failed"
  | "mcp_authorization_request_failed"
  | "mcp_browser_open_failed"
  | "mcp_desktop_callback_unavailable"
  | "mcp_desktop_callback_failed"
  | "mcp_bearer_token_required";

export type DesktopProblem = ProblemKind | { code: McpLocalProblemCode };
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
