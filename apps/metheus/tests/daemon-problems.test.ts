import { expect, spyOn, test } from "bun:test";
import botNotFound from "../../../crates/protocol/tests/fixtures/bot-not-found.json";
import { agentDaemon, DaemonError } from "../src/lib/agentDaemon.ts";
import type { ProblemBody } from "../src/lib/generated/problems.ts";
import type { Shell } from "../src/lib/shell.ts";

test("the daemon's Bot-not-found response is exposed as a typed problem", async () => {
  const originalShell = globalThis.__METHEUS_SHELL__;
  globalThis.__METHEUS_SHELL__ = {
    protocol: { version: 6, header: "x-metheus-protocol-version" },
    service: { baseUrl: () => "https://daemon.example", deviceToken: () => "fixture-pairing" },
  } as Shell;
  const fetcher = spyOn(globalThis, "fetch").mockResolvedValueOnce(Response.json(botNotFound, { status: 404 }));
  try {
    const error = await agentDaemon.conversation("missing-bot").catch((error: unknown) => error);
    expect(error).toBeInstanceOf(DaemonError);
    if (!(error instanceof DaemonError)) throw new Error("Expected a DaemonError");
    const problem: ProblemBody | undefined = error.problem;
    expect(problem).toEqual({ code: "bot_not_found", message: botNotFound.message });
    expect(error).toMatchObject({ status: 404, code: "bot_not_found", message: "Bot not found" });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
  }
});
