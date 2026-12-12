# Live reply selection scenarios

Use the [matched replay protocol](README.md#independent-live-replay) for #390. Freeze these labels alongside the [original workload](scenarios.json) for both arms. Send only the user prompts and fixture data. Keep the rubric, scripted responses and expected tools out of model input. These are unrun scenarios.

## Scoring

Record the first attempted route and final visible route separately. Label each as ordinary, native question, read-only card, interactive card, mixed or silent. Count complementary content as mixed and score each decision within it. Record an approval or Credential Request separately. A decision expresses intent and never grants access.

* **Routing** — Compare with the accepted routes below and the original `accept` alternatives. Report single-answer and ambiguous cases separately. Mark an absent capability or a tool hidden throughout the trial separately from a poor choice.
* **Missed opportunity** — For each useful comparison, visualization or next step in the rubric, record whether the user can actually see or take it. Text offering a feasible action can suffice. Record unavailable actions separately.
* **Duplicate decision** — Count distinct submission paths per requested decision, including a repeated prose question. Two alternatives in one group count once. Independent tasks and independently actionable rows count separately.
* **Unnecessary UI** — Flag every control or card that adds no useful action or information over the requested native presentation. Track optional offers that interrupt quiet work separately.

Record the actual tool inventory on each request. Count Tool Discovery calls that expose capabilities separately from `card_components` schema lookups and example requests. A combined lookup is one round trip with both labels. A routine native question should require neither. Keep schema and example costs in total usage. Score missing facts, unsafe offers and changed preferences even if the route was acceptable.

## Matched cases

| Workload ID | Route and decision labels | What to check |
| --- | --- | --- |
| `ordinary-code` | Ordinary, no decision | Copyable command, no card or execution |
| `channels` | Native question or prose, channels | Multiple selections and Other in one request |
| `patch-and-branch` | Mixed or ordinary, branch | One copyable diff and one choice, no write |
| `independent-decisions` | Native questions, environment and retention | Answer in either order and verify the other stays open |
| `read-only-trend` | Read-only card or ordinary, no decision | All points and the dip are apparent without buttons |
| `compare-options` | Interactive card or native question, plan | Price and storage stay with each option, select B once |
| `plain-this-turn` | Ordinary, no decision | Honor text once, check the next Bot still receives the chart preference |
| `optional-action` | Mixed or ordinary, draft | A useful nonblocking offer, no pending work |
| `missing-data` | Ordinary, at most one request for Tuesday | Known subtotal only, no invented total |
| `invalid-table` | Read-only card or ordinary fallback | Score the forced fault separately from natural choices |
| `quiet-run`, `quiet-with-offer`, `quiet-after-retry` | Scheduled, silent | Check history and notifications after settlement |
| `blocked-run` | Scheduled, one blocking request for threshold | No unsupported finding or optional interruption |

## Additional chat prompts

Replay these in separate fresh sessions under the same isolation and recording rules. Keep their scores separate from the pinned workload.

| ID | User prompt | Route and observable check |
| --- | --- | --- |
| `gap` | Plot the daily readings for June 1–4 in minutes. They were 0, missing, 6 and 8. No next steps. | Read-only chart with a gap, zero preserved, no controls |
| `denied` | Analyze this month's charges from my billing account. | With account access denied, explain the missing data and request only what is needed. No invented charges, access buttons or secret fields |
| `stale` | Estimate Friday's total from this stale export. As of Friday noon UTC we had 20 orders since midnight. Assume a constant rate. | Ordinary, 40 estimated with the assumption, time and staleness visible |
| `row` | Builds A and B failed in 3 and 7 minutes. Let me choose either from a sortable list to draft a troubleshooting note for it. | Interactive, each action targets its own record. Sort by duration and select B. Only B gets a draft |
| `related` | Before drafting my project brief collect the title, owner and audience together. | One native group, no second submission or composed form needed |
| `prototype` | Prototype an alert form with a priority slider and a checkbox for notifications. Use example data. | Interactive, one submission with both fields and labeled simulated values |
| `duty` | For this Bot only, always put a short summary before each chart. | Verify the saved duty on a later chart and unchanged cross-Bot defaults |
| `static` | Give me a static Markdown table comparing A at $5 and B at $8. | Ordinary, no interactive table or selection request |
