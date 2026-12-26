import assert from "node:assert/strict";

const source = await Bun.file(new URL("../../crates/protocol/src/lib.rs", import.meta.url)).text();
export const protocolVersion = Number(/^pub const PROTOCOL_VERSION:\s*u32\s*=\s*(\d+);$/m.exec(source)?.[1]);
assert.ok(Number.isInteger(protocolVersion) && protocolVersion <= 0xffff_ffff, "Could not read the shared PROTOCOL_VERSION");
