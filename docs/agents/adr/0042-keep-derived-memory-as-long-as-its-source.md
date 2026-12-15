# Keep derived memory as long as its source

## Status

Accepted for design.

## Decision

**Recall** vectors and **Observational Memory** are derived from original messages. They cover those messages for as long as the messages exist. Age, idleness, similarity and row counts never remove that coverage. Replacing derived data is still fine: Reflection merges observations, a corrected report discards the observations that covered it, and a new index version rebuilds vectors.

Wrong answers from old facts are handled where the facts live. **UserMemory** keeps one current value per fact, and recalled messages show when they were written. Message times are for display only. They don't affect ranking or expiry.

**UserMemory** and **Bot Duties** are sent with every **Bot** request, so their size is limited. When **UserMemory** is full, the fact the user has gone longest without restating is dropped, except for the fixed preferences such as name and reply language. The **Bot** says what was dropped. **Bot Duties** are never dropped automatically, because silently losing a rule makes the **Bot** act wrongly. The **Bot** asks which one to remove.

**Permanent Deletion** overwrites the **Bot**'s own records and what is derived from them. Shared facts in **UserMemory** stay. It doesn't reach automatic backups. The confirmation says both.

## Considered Options

- **Merge memories by cosine similarity.** Rejected. With the embedding model we ship, contradictory sentences score 0.906–0.981 and duplicates 0.882–0.965, so a threshold would merge opposite facts.
- **Decay old results or delete cold vectors.** Rejected. We found no reliable accuracy gain. The index also treats a missing vector as work to do and would rebuild it.
- **Cap the vectors per Bot.** Rejected. A busy **Bot** would lose access to its history within days. If search becomes slow, make the search faster.
- **Erase all backups on every deletion.** Rejected because the other **Bots** would lose their recovery point too.
- **Expire backups after 30 days.** Dropped by the owner to keep the change small.

## Consequences

- Storage and search time grow with the number of messages. Search needs optimizing near 100,000 messages in one **Bot**, or when a lookup takes more than a second.
- A fact that never changes can be dropped from a full **UserMemory**. Its original message is still available through **Recall**.
- Deleted content can stay in an automatic backup until later migrations push that backup out.
- Restoring an old backup by hand brings deleted content back.
