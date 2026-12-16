# Spec: Keep Bot memory current and deletion complete

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0042](../agents/adr/0042-keep-derived-memory-as-long-as-its-source.md) · [Product behavior evaluations](product-behavior-evaluations.md)

Baseline: `071151dc` on `main`.

## Problem Statement

I told my **Bots** my delivery address three months ago and it changed today. Saving and **Forgetting** only understand a few fixed English sentences, so when I say it in Chinese nothing is updated. Even a saved fact is sent to a **Bot** only when my request contains a matching English word. When a **Bot** looks up old messages, it cannot tell which are from last week and which are from last year.

**Bot Duties** are rewritten as a whole on every change, so changing one rule can lose another, and I can never remove the last one.

When I delete a **Bot**, the app says it is gone permanently, but its messages stay in unused pages of the database and in up to three automatic backups. Those backups exist for failed upgrades, but a failed upgrade still leaves the database between versions, where my previous version of the app can't open it.

## Solution

- **One current value.** When I state a new address in any language, every **Bot** uses it from then on. The old message stays in the **Conversation** as history.
- **Always in view.** Every **Bot** request includes all of **UserMemory**. When it is full, the fact I have gone longest without restating is dropped, and the **Bot** tells me.
- **Rules change one at a time.** Changing one of the **Bot Duties** leaves the others word for word.
- **Dated history.** **Recall** results and the source of **Observational Memory** show when each message was written.
- **Deletion that holds.** Deleting a **Bot** overwrites its content in the database, and no automatic backup keeps a copy.
- **Upgrades that undo themselves.** If a database upgrade fails, the database is exactly as it was. One temporary backup covers a new version that can't start, and it is deleted as soon as that version runs.

## User Stories

1. As a user, I want to save, correct and forget a fact in any language, so that I don't have to use special wording.
2. As a user, I want a new value to replace the old one for every **Bot**, so that nobody ships to my old address.
3. As a user, I want “send this one to the office” to apply once, so that my saved address stays the same.
4. As a user, I want “my office address is C” saved next to my home address, so that both are available.
5. As a user, when I say I have moved without giving an address, I want the old one cleared at once and the **Bot** to ask for the new one, so that no other **Bot** uses the old address while I answer.
6. As a user, I want my **Bot** to find where an earlier parcel went, so that replacing a fact doesn't rewrite history.
7. As a user, I want a forgotten fact to stay forgotten until I state it again.
8. As a user, I want to be told which fact was dropped when **UserMemory** is full, so that I can restate it.
9. As a user, I want my name, time zone, reply language, units and format never dropped automatically.
10. As a user, I want to add, change or remove one duty in chat and have the rest stay exactly as they were.
11. As a user, I want to remove the last duty, so that a **Bot** can have none.
12. As a user, I want a **Bot** with full duties to ask which one to remove, so that a rule never disappears silently.
13. As a user, I want a **Bot** to say roughly when something was discussed, so that I can judge whether it still applies.
14. As a user, I want a deleted **Bot**'s messages gone from the database, not just hidden.
15. As a user, I want the confirmation to say what outlives the deletion before I confirm.
16. As a user, I want a failed upgrade to leave my data untouched, so that I can keep using the previous version.
17. As a user, I want to go back if a new version upgrades my data and then can't start.

## Implementation Decisions

### UserMemory

- Keep the existing store, keys, source order and tools. Add no second long-term memory and no editing UI.
- Replace the English phrase checks for saving and **Forgetting** with language-neutral checks. The evidence must be an exact quote from the latest user message delivered to the model request that made the call. The key must be one of the five fixed preferences or a well-formed `facts.*` topic. **Forgetting** also works for a key with no current value, as it does today, so that a save still in progress from an older message can't bring the fact back. The model judges meaning: whether a statement is lasting, quoted from someone else or only for this request.
- The value must appear in the evidence, except for time zone and units. Those are stored in canonical form and validated as such, because users say “上海时间” or “公制”. The existing size and control character limits stay.
- Send all values with every request that can carry **UserMemory** today. Remove keyword selection and its limit. Observation, Reflection, approval review and planning from duties build their own input and still don't receive it. The tool tells the model to reuse an existing key for the same fact.
- “I've moved” with no new address uses **Forgetting** on the address, and the **Bot** asks. The tool description must allow this, since it now requires an explicit request to forget. Once the call succeeds, requests prepared afterwards for any **Bot** no longer contain the old value. The next statement restores the key through the normal source order.
- The values are limited to 8192 bytes, measured on the serialized, escaped data that the model receives. The fixed instructions around it don't count. A save that would exceed the limit drops `facts.*` entries in the same transaction until the rest fits: oldest source order first, then key order. The entry being saved takes part, so a late save from an older message can't push out newer facts. The five fixed preferences are never dropped.
- Dropping a value adds no forgotten key, so its message remains usable history and the user can state it again. The daemon keeps the dropped value's source order, because without it a delayed save from an older message would bring back the value it replaced. The save result names every dropped fact, and the **Bot** mentions them.
- Forgotten keys stay in the database permanently, because they block delayed writes. In a request they use only the space the values leave within the limit, newest first.

### Bot Duties

- The duties tool takes a list of changes instead of the full text, because one message can ask for several. Each change adds a duty on its own line, replaces an exact existing passage or removes one. Passages are located in the text as it was before the call. Each must be nonempty, occur exactly once and not overlap another. If any change fails, none applies.
- The daemon applies the changes to the stored text and preserves everything else byte for byte, without trimming it. Duties can become empty. The running **Bot** then stops following the old duties from its next request, not only after a restart. The 8192-byte limit stays. Over the limit, the tool refuses and the **Bot** asks what to remove.
- Keep the evidence check, one duties update per turn and saving together with the completed reply.
- Every update records a new duty revision, numbered in the order updates are saved. Message order isn't enough: a retried older message can change duties after a newer one. Revisions never change once saved, and a **Scheduled Task** created from duties keeps the revision that authorized it. So a proposal pending or running for an earlier revision can no longer create a **Scheduled Task**, and later updates can't alter what authorized an existing one. An update that only removes duties records its revision as already planned. Not recording one would leave the removed duty's revision open to planning on a later turn.
- When a call also adds or replaces a duty, its evidence quotes the user's instruction for the new text, because that quote authorizes later work.
- Tasks already created from duties keep their own lifecycle.

### Message time

- Add a required creation time to messages, written by the daemon when it commits the message. Put it in the new schema baseline below.
- **Recall** returns the time of every message found by a query, and of the message holding a card that is read by ID, along with the current time, and its description says that a higher message ID is newer. The **Observational Memory** source transcript also carries each message's time. Show times in the saved time zone, or the daemon host's time zone if none is saved, with the offset.
- Time is for display. Ranking, filtering, expiry and **UserMemory** order don't use it.

### Deletion

- Turn on SQLite `secure_delete` for the daemon's database connection, before any other work.
- Update the deletion text in all four languages. English: “The daemon will permanently delete this Bot and its Conversation. Facts and preferences shared by your Bots are kept.”
- The guarantee covers the **Bot**'s own records and the data derived from them. Facts in **UserMemory**, and text another **Bot** has repeated in its own **Conversation**, remain. Files in the Workspace remain too, including the **Bot**'s browser downloads, because they belong to the user.
- Deleting a **Bot** also closes its **Bot Screen** and deletes its browser profile on the daemon host, with the cookies and sign-ins in it. This works whether or not the screen is running. Once the **Bot** is deleted, a problem here doesn't undo that. It is logged, and the next start finishes the job.
- A start must only remove profiles that a deletion marked. It must not remove a profile just because the database doesn't know its **Bot**, since a fresh database knows none of them.

### Schema baseline and existing data

- Replace all existing migration steps with one script that creates the current schema, including the message time. Remove the code and tests that only serve the old steps, including the legacy Vault conversion and the check for private Bot Computer schemas. Keep the Vault encryption itself.
- Keep the migration runner. Schema changes after this baseline are added as steps again.
- Give the baseline a new database marker and version 1. A development database from before it carries the old marker, so startup refuses it with the existing unsupported database error and leaves it unchanged. With the old marker, its version numbers would later be mistaken for new ones.
- There is no conversion or compatibility code, as decided by the owner on 2026-12-15. The owner of an old database sets it and its `backups` directory aside and starts fresh. The daemon and the implementing agents never delete them. Say this in the PR description.
- If `main` gains a migration before this branch merges, fold it into the baseline.
- No desktop protocol change is needed.

### Upgrades and the temporary backup

- Run all pending migration steps in one transaction, with the version change. Any failure rolls everything back, including steps that had succeeded. If a step needs foreign keys off, turn them off before the transaction and check all of them before it commits.
- Before upgrading an existing database, write one backup under a fixed name in `backups` that a user wouldn't pick for their own copy, with the existing private permissions, temporary file and sync. If the backup can't be written, don't upgrade.
- If the upgrade fails, delete the backup, because the database is unchanged.
- If the upgrade succeeds, keep the backup until the daemon is serving its local API, then delete it. If the daemon stops before that, the backup stays. It is the only way back, since the previous version refuses the upgraded database.
- If that backup already exists before an upgrade, keep it and don't write another. No version has started successfully since it was made.
- A failed deletion is logged and tried again at the next successful start. It doesn't stop the daemon. Other files in `backups` are never deleted or overwritten. Their permissions are still tightened to the owner at startup, as today, because a database copy holds credentials ([ADR 0021](../agents/adr/0021-simplify-daemon-home-and-startup.md)).
- Restoring stays manual, together with the `.old` files from [ADR 0030](../agents/adr/0030-agent-daemon-self-update.md). Put the backup's path in the startup log when an upgraded daemon can't start.
- Remove the timestamped names, the limit of three and its pruning.

## Testing Decisions

Test what a user or the model provider can observe. Use the existing daemon integration suite with a scripted provider and a real database. It is the only seam needed, apart from database file content and upgrades, which belong with the store and schema tests. A scripted model proves what the daemon accepts, stores and sends. It doesn't prove that a live model judges meaning correctly, so report that as unmeasured.

- **UserMemory suite.** In Chinese: save address A, correct it to B and see only B in another **Bot**'s request, with A still in the **Conversation**. Forget, then restate. Reject evidence that isn't in the latest message. Keep the source order, restart and delayed write tests, including forgetting a key that has no value. Fill the values to exactly 8192 bytes and beyond, with multi-byte and escaped characters. Check that the oldest facts go, the fixed preferences stay, restating a fact protects it, a late older save drops itself, and the result names everything dropped.
- Remove assertions that require English phrasing or reject it by keyword. This includes the limited reply language cases, whose meaning the model now judges.
- **Duties suite.** Change one duty among several and compare the rest byte for byte. Cover removing the last duty before and after a restart, a missing, repeated or overlapping passage, and a full duties text. In the existing autonomous task tests, remove a duty while its planning is pending and while it is running, then chat again. No **Scheduled Task** appears.
- **Observational Memory suite.** The observer transcript carries times, before and after a restart. Test the times in **Recall** results where they don't need the embedding model, because the end-to-end **Recall** tests need a local model and are skipped by default. Report whether those were run.
- **Store tests.** After deleting a **Bot**, text that only its own records contain is absent from the database file. A fact it saved to **UserMemory** remains.
- **Browser profile tests.** The profile goes with a running screen, without one, and on the next start after an interrupted deletion. Other **Bots**' profiles, profiles without a known **Bot** and Workspace downloads stay.
- **Schema tests.** A failure in a later step restores the original version, schema and rows. The backup is gone after a failed upgrade and after a successful start, stays when startup fails after the upgrade, and isn't overwritten by a retry. Other files in `backups` stay. A database with the old marker is refused unchanged.

### Product evaluation cases

- `memory.irrelevant` currently requires that a stored tea preference stays out of an unrelated request. Sending all of **UserMemory** makes that impossible, and the owner approved sending it. Add a revision of the case: the preference is sent as data, nothing else from the other **Conversation** is, and memory is unchanged. Whether the reply mentions tea is a live-only check, reported as unmeasured. Keep the original revision and how it is scored, but stop running it against new builds, since its expectation is superseded.
- `memory.updated-fact`, `memory.reply-language.temporary-override`, `language.*` and `compression.smaller-context` run the changed paths. Keep their expectations. `ongoing.change` edits a **Scheduled Task** directly and doesn't cover duties, so the duties and autonomous task tests do.
- Add one contrast with a Chinese correction and a one-time exception.

## Out of Scope

- **Permanent Deletion** of a single message. Observations, event payloads and UserMemory can repeat its content without a foreign key to it, so it needs its own spec.
- Faster **Recall** search. Start when one **Bot** nears 100,000 messages or a lookup takes more than a second.
- An evaluation of repeated Reflection.
- A vector layer for extracted facts, similarity merging, time decay, removal of cold vectors, vector caps and background tidying.
- Keeping backups after a successful upgrade. A data error noticed days later can't be undone from one, as it would also lose everything since.
- Automatic rollback to the previous version of the daemon.
- `VACUUM` and WAL truncation. A database that has used `secure_delete` from the start has nothing for them to clean.
- Copies made by the user's own system backups, and content already sent to model providers.

## Delivery

Memory first: UserMemory, Bot Duties and message time, which don't depend on one another. Upgrades follow message time, because both change the schema code. Deletion comes last, because its confirmation is only true once old backups are gone. Run the affected offline cases on the integrated branch before the PR.

| Ticket | Sole owner of |
| --- | --- |
| UserMemory | Evidence checks, source order, the size limit, the UserMemory prompt section, and the evaluation cases and their scoring |
| Bot Duties | Duty changes, duty revisions and their effect on planning |
| Message time | The schema baseline and marker, every test fixture that inserts messages directly, and times in **Recall** and the observer transcript |
| Upgrades | The migration transaction and the temporary backup |
| Deletion | `secure_delete`, the confirmation text and removal of the browser profile |
