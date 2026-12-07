import type { ProblemKind } from "../../generated/problems.ts";
import type { PlaceholderNames } from "../catalogs.ts";

type DesktopLocalProblem =
  | { code: "desktop_not_agent_daemon" }
  | { code: "desktop_pairing_protocol_mismatch" }
  | { code: "desktop_pairing_revoked" }
  | { code: "desktop_connection_changed" }
  | { code: "desktop_attachment_count_exceeded"; params: { max_count: number } }
  | { code: "desktop_attachment_filename_too_long"; params: { name: string } }
  | { code: "desktop_attachment_format_unsupported"; params: { name: string } }
  | { code: "desktop_attachment_empty"; params: { name: string } }
  | { code: "desktop_attachment_too_large"; params: { name: string; max_kib: number } }
  | { code: "desktop_attachment_unreadable"; params: { name: string } }
  | { code: "desktop_attachment_text_invalid"; params: { name: string } }
  | { code: "desktop_message_too_large"; params: { max_mib: number } }
  | { code: "desktop_message_send_unconfirmed" }
  | { code: "desktop_card_response_unconfirmed" }
  | { code: "desktop_mcp_authorization_incomplete" };

export type DesktopProblem = ProblemKind | DesktopLocalProblem;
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
