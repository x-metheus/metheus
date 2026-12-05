import { expect, test } from "bun:test";
import { DaemonError, isRetryableMessageSendError } from "../src/lib/agentDaemon.ts";

test("message sends retry only network errors and HTTP 408, 502, or 504", () => {
  expect(isRetryableMessageSendError(new TypeError("Failed to fetch"))).toBe(true);
  expect(isRetryableMessageSendError(new Error("The daemon connection changed."))).toBe(false);
  for (const status of [408, 502, 504]) {
    expect(isRetryableMessageSendError(new DaemonError(status, "Request failed"))).toBe(true);
  }
  for (const status of [400, 401, 409, 422, 429, 500, 503]) {
    expect(isRetryableMessageSendError(new DaemonError(status, "Request failed"))).toBe(false);
  }
});
