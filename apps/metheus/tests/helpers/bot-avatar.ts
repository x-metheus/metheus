import assert from "node:assert/strict";
import type { Element } from "happy-dom";

/** Compare visible colors across compact and full artwork without assuming identical paths. */
export function avatarColors(container: Element, size: number) {
  const avatar = container.querySelector("[data-part]")?.closest("svg");
  assert.ok(avatar, `Expected a ${size}px Bot Avatar`);
  assert.equal(avatar.getAttribute("width"), String(size));
  assert.equal(avatar.getAttribute("height"), String(size));
  assert.equal(avatar.getAttribute("aria-hidden"), "true");
  const fills = [...avatar.querySelectorAll("path[fill]")].map(path => path.getAttribute("fill"));
  assert.ok(fills.length > 0);
  return fills;
}
