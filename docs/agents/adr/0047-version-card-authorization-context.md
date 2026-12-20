# Version Card authorization scopes and persist immutable authorization contexts

Bot Card answers are user input, but they cannot become unrestricted authorization. Cards that authorize follow-up operations must declare a versioned `authorization_scope`, and submitting a response creates an immutable, source-bound `AuthorizationContext` containing the Card and response provenance, conversation or Scheduled Task Run, Bot, target, allowed operations and resources, credential scope, authorization revision, expiry or revocation, explicit confirmation source, and executed or pending operations. The Daemon validates this structured context and returns `needs_user_intent` for a scope violation without invoking the Bot Approval Rule reviewer. Card authorization state uses a new clean-break schema, rejects old `card_responses` without the versioned scope and immutable context, and preserves rejected database and WAL state without migration or compatibility fields.

## Considered Options

- Treat every Card answer as ordinary authorization. Rejected because a response such as selecting a preview cannot authorize an unrelated write, publication, external communication, purchase, production change, or high-risk credential use.
- Add a Card-specific approval blacklist in the Daemon. Rejected because it would create a second approval model and would require the Daemon to interpret natural language.
- Add temporary fields or in-memory state to the existing Card response flow. Rejected because recovery, restart, and retry require durable provenance and scope, and compatibility state would make the clean-break boundary ambiguous.

## Consequences

Card definitions that need to authorize follow-up operations must declare the versioned scope. Older Card response records are not usable after the clean break and remain on disk for inspection. The Bot remains responsible for interpreting natural language and asking for a new user intent. The Daemon owns deterministic validation of the structured source, target, scope, revision, expiry, and revocation state.
