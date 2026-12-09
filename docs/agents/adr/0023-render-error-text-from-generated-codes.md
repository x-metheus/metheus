# Render error text on the desktop from generated error codes

## Status

Accepted.

## Decision

Every error that can reach a user has one shape, whether it comes from an **Agent Daemon** HTTP response, a **Conversation Timeline** item or live event, a Tauri command, or the desktop itself:

- `code`: a stable identifier. There is one code per distinct remedy, and codes are never reused.
- `params`: optional display values, such as a name or a limit. Text is never pre-formatted into them.
- `field`: optional, the request field that failed validation.
- `output`: optional, untranslated text from an external program or server, shown as quoted detail.
- `message`: English, for logs, operators, and webhook senders. The desktop never shows it as primary text.

The desktop renders every user-visible error in the **Display Language** from `code` and `params`, and maps codes to remedies such as opening Settings or retrying. Persisted failures store their code, so they re-render in the viewer's current language.

Rust enums are the source of truth. A shared protocol crate defines the daemon and desktop-shell error enums. A Rust snapshot test generates checked-in TypeScript definitions with specta and specta-typescript, and fails when they are stale. Translation catalogs are typed against the generated code union, so a missing code, an unknown key, or a mismatched placeholder fails type checking.

The server cannot choose the language: one **Agent Daemon** serves several desktops that can use different **Display Languages**, and a stored failure must render in the language its viewer uses later.

## Considered Options

- **Server-localized text** (`Accept-Language`, AIP-193 `LocalizedMessage`): rejected for the reasons above.
- **A hand-edited JSON manifest as the source**, following the shared Bot Card catalog file: rejected, because Rust builds errors at about 150 sites and would lose compile-time checks.
- **ts-rs 12**: the stable fallback. It emits `T | null` for optional fields that serde skips, and `bigint` for `u64` by default.
- **tauri-specta command wrappers**: rejected for now. They require `@tauri-apps/api` and would replace the injected shell bridge, which provides startup state, URL checks, and the desktop test seam.

## Consequences

- specta is a release candidate. Pin every specta crate to an exact version, upgrade them together, and do not enable its `collect` feature, which runs code before `main`.
- The desktop renders unknown codes with generic text, because [ADR 0029](0029-minimum-protocol-version.md) lets an older desktop connect to a newer **Agent Daemon**.
- Adding, splitting, or removing a code changes the protocol.
- Superseded codegen detail: [ADR 0027](0027-proxy-daemon-traffic-through-tauri-ipc.md) subsequently adopted `tauri-specta` as the single cross-language contract (`apps/metheus/src/lib/generated/bindings.ts`), superseding the interim standalone `problems.ts` snapshot.
