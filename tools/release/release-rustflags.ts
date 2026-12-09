import path from "node:path";

const separator = "\x1f";

export function releaseRustflags(): string {
  const root = path.resolve(import.meta.dirname, "../..");
  const inherited = process.env.CARGO_ENCODED_RUSTFLAGS
    ?? process.env.RUSTFLAGS?.trim().split(/\s+/).join(separator);
  return [inherited, `--remap-path-prefix=${root}=.`].filter(Boolean).join(separator);
}

if (import.meta.main) {
  const command = process.argv.slice(2);
  const child = Bun.spawn(command, {
    env: { ...process.env, CARGO_ENCODED_RUSTFLAGS: releaseRustflags() },
    stdin: "inherit",
    stdout: "inherit",
    stderr: "inherit",
  });
  process.exit(await child.exited);
}
