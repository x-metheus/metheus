import type { ProblemBody } from "./generated/problems.ts";
import { fillPlaceholders } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";
import { enProblemControls, enProblems } from "./i18n/problems/en.ts";
import { jaProblemControls, jaProblems } from "./i18n/problems/ja.ts";
import type { DesktopProblem, DisplayProblem } from "./i18n/problems/types.ts";
import { zhHansProblemControls, zhHansProblems } from "./i18n/problems/zh-Hans.ts";
import { zhHantProblemControls, zhHantProblems } from "./i18n/problems/zh-Hant.ts";

const messages = { en: enProblems, "zh-Hans": zhHansProblems, "zh-Hant": zhHantProblems, ja: jaProblems };
export const problemControls = {
  en: enProblemControls, "zh-Hans": zhHansProblemControls, "zh-Hant": zhHantProblemControls, ja: jaProblemControls,
} satisfies Record<Locale, typeof enProblemControls>;

export function decodeProblem(body: Record<string, unknown> | undefined): ProblemBody | undefined {
  if (!body) return;
  const { code, message, field, output } = body;
  if (typeof code !== "string" || !Object.hasOwn(enProblems, code) || typeof message !== "string") return;
  if ((field !== undefined && typeof field !== "string") || (output !== undefined && typeof output !== "string")) return;
  // The protocol version was matched before decoding. The code identifies its wire params.
  return body as ProblemBody;
}

export type NextAction = "openProviders" | "openCredentialVault" | "retry" | "reload" | "pairAgain";

const nextAction: Partial<Record<DesktopProblem["code"], NextAction>> = {
  provider_unconfigured: "openProviders",
  settings_storage_failed: "retry",
  settings_request_invalid: "retry",
  provider_configuration_changed: "reload",
  provider_configuration_not_found: "reload",
  provider_revision_invalid: "reload",
  provider_model_not_listed: "reload",
  provider_discovery_failed: "retry",
};

export type ProblemFallback = Exclude<keyof typeof enProblemControls, NextAction | "details">;
export type ProblemNotice = DisplayProblem | { fallback: ProblemFallback };

export function renderProblem(locale: Locale, problem: ProblemNotice) {
  if ("fallback" in problem) {
    return { text: problemControls[locale][problem.fallback], action: "retry" as const, output: undefined };
  }
  const template = messages[locale][problem.code];
  const text = "params" in problem
    ? fillPlaceholders(template, problem.params as Readonly<Record<string, string | number>>)
    : template;
  return { text, action: nextAction[problem.code], output: problem.output };
}
