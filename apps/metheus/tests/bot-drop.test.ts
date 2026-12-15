import { expect, test } from "bun:test";
import { botDrop } from "../src/lib/botDrop.ts";

const bots = [
  { id: "a" }, { id: "p", pinned: true, space: "work" }, { id: "b" },
  { id: "q", pinned: true }, { id: "c" }, { id: "d", space: "work" },
] as const;

test("reordering pins names the following pin and leaves the Space alone", () => {
  expect(botDrop(bots, "q", { kind: "pins", before: "p" })).toEqual({ pin: { kind: "pin", before: "p" } });
  expect(botDrop(bots, "p", { kind: "pins", before: "q" })).toBeUndefined();
  expect(botDrop(bots, "q", { kind: "pins" })).toBeUndefined();
});

test("reordering a Space names the visible neighbor, skipping hidden pins", () => {
  expect(botDrop(bots, "a", { kind: "space", before: "c" })).toEqual({ space: { kind: "home", before: "c" } });
  expect(botDrop(bots, "b", { kind: "space", before: "c" })).toBeUndefined();
  expect(botDrop(bots, "b", { kind: "space", before: "b" })).toBeUndefined();
});

test("dots append rows, unpin pins even in their own Space, and skip a row already last", () => {
  expect(botDrop(bots, "a", { kind: "dot", space: "work" })).toStrictEqual({ space: { kind: "space", id: "work" } });
  expect(botDrop(bots, "q", { kind: "dot" })).toStrictEqual({ pin: { kind: "unpin" }, space: { kind: "home" } });
  expect(botDrop(bots, "a", { kind: "dot" })).toStrictEqual({ space: { kind: "home" } });
  expect(botDrop(bots, "c", { kind: "dot" })).toBeUndefined();
});

test("crossing between lists pins in place or unpins and places in the displayed Space in one edit", () => {
  expect(botDrop(bots, "a", { kind: "pins", before: "q" })).toEqual({ pin: { kind: "pin", before: "q" } });
  expect(botDrop([], "a", { kind: "pins" })).toBeUndefined();
  expect(botDrop([{ id: "a" }], "a", { kind: "pins" })).toStrictEqual({ pin: { kind: "pin" } });
  expect(botDrop(bots, "q", { kind: "space", space: "work", before: "d" })).toEqual({
    pin: { kind: "unpin" }, space: { kind: "space", id: "work", before: "d" },
  });
  expect(botDrop(bots, "p", { kind: "space", space: "empty" })).toStrictEqual({
    pin: { kind: "unpin" }, space: { kind: "space", id: "empty" },
  });
});
