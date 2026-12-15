# Spec: Keep Bot memory current and deletion complete

[Metheus glossary](../../GLOSSARY.md#language) · [ADR 0042](../agents/adr/0042-keep-derived-memory-as-long-as-its-source.md) · [Product behavior evaluations](product-behavior-evaluations.md)

Baseline: `071151dc` on `main`.

## Problem Statement

I told my **Bots** my delivery address three months ago and it changed today. Saving and **Forgetting** only understand a few fixed English sentences, so when I say it in Chinese nothing is updated. Even a saved fact is sent to a **Bot** only when my request contains a matching English word. When a **Bot** looks up old messages, it cannot tell which are from last week and which are from last year.

**Bot Duties** are rewritten as a whole on every change, so changing one rule can lose another, and I can never remove the last one.

When I delete a **Bot**, the app says it is gone permanently, but its messages stay in automatic backups with no time limit and in unused pages of the database.

## Solution

- **One current value.** When I state a new address in any language, every **Bot** uses it from then on. The old message stays in the **Conversation** as history.
- **Always in view.** Every **Bot** request includes all of **UserMemory**. When it is full, the fact I have gone longest without restating is dropped, and the **Bot** tells me.
- **Rules change one at a time.** Changing one of the **Bot Duties** leaves the others word for word.
- **Dated history.** **Recall** results and the source of **Observational Memory** show when each message was written.
- **Deletion that holds.** Deleting a **Bot** overwrites its content in the database. Automatic backups expire after 30 days, and the confirmation says so.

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
14. As a user, I want a deleted **Bot**'s messages gone from the database, and gone from automatic backups within 30 days.
15. As a user, I want the confirmation to say what outlives the deletion before I confirm.

## Implementation Decisions

### UserMemory

- Keep the existing store, keys, source order and tools. Add no second long-term memory and no editing UI.
- Replace the English phrase checks for saving and **Forgetting** with language-neutral checks. The evidence must be an exact quote from the latest user message. The key must be one of the five fixed preferences or a well-formed `facts.*` topic. **Forgetting** needs an existing key. The model judges meaning: whether a statement is lasting, quoted from someone else or only for this request.
- The value must appear in the evidence, except for time zone and units. Those are stored in canonical form and validated as such, because users say “上海时间” or “公制”. The existing size and control character limits stay.
- Send all values with every request that can carry **UserMemory** today. Remove keyword selection and its limit. The tool tells the model to reuse an existing key for the same fact.
- “I've moved” with no new address uses **Forgetting** on the address, and the **Bot** asks. The next statement restores the key through the normal source order.
- The section sent to the model, values and forgotten keys together, is limited to 8192 bytes. A write that would exceed it drops the `facts.*` entries with the oldest source order first, in the same transaction, until the new entry fits. A forgotten key counts as an entry. The five fixed preferences are never dropped.
- Dropping a value adds no forgotten key, so its message remains usable history and the user can state it again. The save result names the dropped values, and the **Bot** mentions them.

### Bot Duties

- The duties tool takes a list of changes instead of the full text. Each change adds text, replaces an exact existing passage or removes one. The passage must occur exactly once. If any change fails, none applies.
- The daemon applies the changes to the stored text and preserves everything else byte for byte. Duties can become empty. The 8192-byte limit stays. Over the limit, the tool refuses and the **Bot** asks what to remove.
- Keep the evidence check, one duties update per turn and saving together with the completed reply.
- An update that only removes duties must not propose a **Scheduled Task**. Tasks created earlier from duties keep their own lifecycle.

### Message time

- Add a required creation time to messages, written by the daemon when it commits the message. Edit the scripts that create a fresh schema. Add no migration step.
- **Recall** returns the time of every message along with the current time, and its description says that a higher message ID is newer. The **Observational Memory** source transcript also carries each message's time. Show times in the saved time zone, or the daemon host's time zone if none is saved, with the offset.
- Time is for display. Ranking, filtering, expiry and **UserMemory** order don't use it.

### Deletion

- Turn on SQLite `secure_delete` for every connection the daemon opens, before any other work.
- Delete automatic backups older than 30 days at startup and once a day while the daemon runs, including the last one. Keep the existing limit of three. Judge age by the timestamp in the generated file name, and leave other files alone. A failed cleanup is logged and doesn't stop the daemon.
- Update the deletion text in all four languages. English: “The daemon will permanently delete this Bot and its Conversation. Automatic backups may keep a copy for up to 30 days. Preferences shared by your Bots are kept.”

### Existing data

There is no migration, conversion or compatibility code, as decided by the owner on 2026-12-15. An existing development database lacks the message time, so it opens but fails when a message is saved. Its owner sets the old database aside and starts fresh. The daemon and the implementing agents never delete it. Say this in the PR description. No desktop protocol change is needed.

## Testing Decisions

Test what a user or the model provider can observe. Use the existing daemon integration suite with a scripted provider and a real database. It is the only seam needed, apart from backup age and file content, which belong with the schema and backup tests. A scripted model proves what the daemon accepts, stores and sends. It doesn't prove that a live model judges meaning correctly, so report that as unmeasured.

- **UserMemory suite.** In Chinese: save address A, correct it to B and see only B in another **Bot**'s request, with A still found by **Recall**. Forget, then restate. Reject evidence that isn't in the latest message. Keep the source order, restart and delayed write tests. Fill the section and check that the oldest fact goes, the fixed preferences stay, restating a fact protects it, and the result names what was dropped.
- Remove assertions that require English phrasing or reject it by keyword. This includes the limited reply language cases, whose meaning the model now judges.
- **Duties suite.** Change one duty among several and compare the rest byte for byte. Cover removing the last duty, a missing or repeated passage, a full duties text, and no **Scheduled Task** proposal after a removal.
- **Observational Memory suite.** The observer transcript and **Recall** results carry times, before and after a restart.
- **Schema and backup tests.** After deleting a **Bot**, its marker text is absent from the database file. A backup older than 30 days goes at startup without a migration, a newer one stays, and a file with another name stays.

### Product evaluation cases

- `memory.irrelevant` currently requires that a stored tea preference stays out of an unrelated request. Sending all of **UserMemory** makes that impossible, and the owner approved sending it. Revise the case offline: the preference is sent as data, nothing else from the other **Conversation** is, and memory is unchanged. Whether the reply mentions tea is a live-only check, reported as unmeasured. Retain the original revision as history.
- `memory.updated-fact`, `memory.reply-language.temporary-override`, `language.*` and `ongoing.change` run the changed paths. Keep their expectations.
- Add one contrast with a Chinese correction and a one-time exception.

## Out of Scope

- **Permanent Deletion** of a single message. Observations, event payloads and UserMemory can repeat its content without a foreign key to it, so it needs its own spec.
- Faster **Recall** search. Start when one **Bot** nears 100,000 messages or a lookup takes more than a second.
- An evaluation of repeated Reflection.
- A vector layer for extracted facts, similarity merging, time decay, removal of cold vectors, vector caps and background tidying.
- `VACUUM`, WAL truncation and a different backup method. A database that has used `secure_delete` from the start has nothing for them to clean.
- Copies made by the user's own system backups, and content already sent to model providers.

## Delivery

Memory first: UserMemory, Bot Duties and message time, which don't depend on one another. Deletion follows. Only the message time ticket changes the schema.
