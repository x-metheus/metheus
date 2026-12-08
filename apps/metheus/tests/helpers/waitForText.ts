import { expect } from "bun:test";
import { act } from "react";

export async function waitForText(readText: () => string, text: string) {
  for (let attempt = 0; attempt < 100 && !readText().includes(text); attempt++) {
    await act(async () => { await Bun.sleep(5); });
  }
  expect(readText()).toContain(text);
}
