import type { DisplayProblem } from "./i18n/problems/types.ts";
import { ProblemError } from "./problems.ts";
import { getShell } from "./shell.ts";

type HttpProblem = DisplayProblem & { message?: string };

export class DaemonError extends ProblemError {
  constructor(readonly status: number | undefined, problem: HttpProblem, options?: ErrorOptions) {
    super(problem, problem.message, options);
  }

  get code() { return this.problem.code; }
}

/** Diagnose WebView connection failures through the shell's certificate probe. */
export async function serviceFetch(url: string, options: RequestInit): Promise<Response> {
  try {
    return await fetch(url, options);
  } catch (cause) {
    if (options.signal?.aborted) throw cause;
    const { protocol, origin } = new URL(url);
    const untrusted = protocol === "https:"
      && await getShell().service.certificateUntrusted?.(origin).catch(() => false);
    if (options.signal?.aborted) throw cause;
    throw new DaemonError(undefined, {
      code: untrusted ? "shell_daemon_certificate_untrusted" : "shell_daemon_unreachable",
    }, { cause });
  }
}

export function invalidDaemonResponse(response: Response, cause?: unknown): DaemonError {
  return new DaemonError(response.status, { code: "shell_daemon_response_invalid" }, { cause });
}

export async function readDaemonBody<T>(read: () => Promise<T>, signal?: AbortSignal | null): Promise<T> {
  try {
    return await read();
  } catch (cause) {
    if (signal?.aborted) throw cause;
    throw new DaemonError(undefined, { code: "shell_daemon_unreachable" }, { cause });
  }
}

export async function readDaemonJson<T>(response: Response, signal?: AbortSignal | null): Promise<T> {
  const body = await readDaemonBody(() => response.text(), signal);
  try {
    return JSON.parse(body);
  } catch (cause) {
    throw invalidDaemonResponse(response, cause);
  }
}
