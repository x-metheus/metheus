# Keep native Bot Questions and use A2UI for composed Bot Cards

## Status

Accepted for design. Core implementation landed under [#367](https://github.com/x-metheus/metheus/issues/367); release verification remains open under [#385](https://github.com/x-metheus/metheus/issues/385) and [#390](https://github.com/x-metheus/metheus/issues/390). This decision preserves the distinction between Bot Questions and Bot Cards in [the original specification](https://github.com/x-metheus/metheus/issues/109) and [ADR 0028](0028-exclude-tool-activity-from-conversation-timeline.md). Amended by [ADR 0044](0044-detach-and-steer-mid-turn-messages.md) for independent **Card Response** turn scheduling.

## Decision

Respect the user's requested format and choose the least costly reply that fully serves the task. Keep native **Bot Questions** through `ask_question` and use `show_card` for **Bot Cards**. Both can collect choices. The deciding factor is whether the answer is fully described by questions and options or depends on a composed view of the data.

We considered generating every question with A2UI. Native questions keep stable behavior for search, validation, submission, and answer history. They also require fewer output tokens in the [measured examples](../../research/a2ui-question-card-boundaries.md). Keeping a second tool costs input tokens and requires explicit guidance about when to use each tool.

Target [A2UI 1.0](https://a2ui.org/specification/v1.0-a2ui/) conformance in both directions. Use a default catalog derived from the official Basic Catalog, with its own catalog ID reflecting the supported subset. Register a separate Metheus extension catalog through the [multi-catalog mechanism](https://a2ui.org/concepts/catalogs/#catalog-negotiation-and-multi-catalog-surfaces). Verify message handling, actions, updates, error handling, and accessibility alongside schema validation.

Initially accept only registered functions implemented on the client. Validate references before rendering. The **Agent Daemon** initiates no `callRendererFunction` requests and exposes no remote business functions. Answer any `callAgentFunction` fallback with the matching `agentFunctionResponse` error and original `functionCallId`. Unmatched function responses cannot trigger work. Function traffic creates no **Card Response**.

Keep `sendDataModel` false so unrelated drafts stay local. Route rendering failures detected before commit through the same bounded repair process as schema errors. After publication, report renderer errors to the **Agent Daemon** for diagnostics without draft values, disable unusable controls, and show a safe fallback. Recover transport failures through normal retry and sync.

## Choosing how to reply

- **Ordinary messages.** Use native text, Markdown, code blocks, static tables, and standalone attachments for reading. Ask a brief open-ended follow-up in prose when a free-form answer suffices.
- **Bot Questions.** Use `ask_question` for single choice, multiple choice, short text, optional “Other” answers, and sets of these questions. The model supplies prompts, options, and required flags. The client handles layout, search, one-click submission for a lone single-choice question without “Other”, and explicit submission for other forms. The **Agent Daemon** validates answers and preserves their association with the original questions.
- **Bot Cards.** Use `show_card` for visualization, controls tied to records, specialized inputs, or coordinated validation. A read-only chart can convey a trend. Keep `ChoicePicker`, `CheckBox`, and `TextField` available for composed forms. Selecting notification channels fits a **Bot Question**. Selecting failed services to retry beside their current status fits a **Bot Card**.
- **Trusted interactions.** Approvals and **Credential Requests** keep their dedicated client and daemon flows. Neither reply tool can resolve them.

A reply may combine complementary content. For example, show a patch in Markdown and ask a **Bot Question** about the next step. When the user chooses between pictures, place each picture next to its action in a **Bot Card**. Give each decision one submission path. Keep full applications and persistent dashboards outside the reply.

## Guiding the Bot

Honor the user's explicit format request for this turn. Reuse **UserMemory** for explicitly stated preferences across Bots and saved duties for instructions specific to one **Bot**. Follow the existing rules for changing either. A one-off request or clicking a Bot-authored option cannot establish a standing preference. Keep these preferences in the existing controls.

Offer only actions the **Bot** can carry out under the applicable permissions. When next steps are useful, usually offer one to three, with one primary action per group. This is guidance for optional suggestions. Question options and row actions follow the needs of the task. Omit buttons when they add no value.

Ground results in available data. Identify gaps, stale sources and timestamps when known, and the basis for estimates. If access fails, explain what is missing and request necessary input. Use simulated data only for an explicitly requested example or prototype and label it clearly.

## Catalog scope

The initial catalogs contain 20 components.

- The derived catalog keeps 15 official definitions for layout (`Row`, `Column`, `List`, `Card`, `Tabs`, `Divider`), content (`Text`, `Image`, `Icon`), and interaction (`Button`, `TextField`, `CheckBox`, `ChoicePicker`, `Slider`, `DateTimeInput`). Defer `Video` and `AudioPlayer`. Exclude `Modal` to keep Bot-authored content from imitating trusted approval dialogs. Standalone media playback belongs to the client's attachment features when supported.
- The Metheus extension catalog contains `Badge`, `Metric`, `Table`, `Chart`, and `Progress`. Markdown handles code and diffs, including syntax highlighting and copying.

Both ordinary messages and **Bot Cards** render through trusted client code. The model can compose registered components and supply data. It cannot supply executable code, raw HTML, arbitrary CSS, or SVG documents. Render code samples as inert text. Permit only validated icon paths and registered client functions. Preserve the [original safeguards](https://github.com/x-metheus/metheus/issues/109) when deriving the catalog. After schema validation, the **Agent Daemon** rejects `TextField` with `variant: "obscured"` and requires literal HTTPS URLs for `Image`. The client keeps a fixed notice that submitted answers go to the **Bot** and remain in the **Conversation**. Ship reviewed catalogs with Metheus. Third-party tools cannot register components at runtime.

Keep the initial extensions general purpose. Use `Chart` for data visualization and `Progress` for a known value and range, such as budget utilization. Keep live background work in the existing task and activity views. Use composition examples for domain-specific cases such as email and pull requests.

Use `Table` for data-bound tables with typed formatting, alignment, badges, and row actions. Support local sorting, filtering, and paging over available data. Keep actions attached to the same underlying record when the display order changes. Fetching additional data requires the **Bot**. Defer arbitrary nested cell layouts, cell editing, and formulas.

## Generating a Bot Card

The model supplies components, data, and a short summary through `show_card`. The **Agent Daemon** assigns surface and catalog identifiers, constructs the A2UI messages, and validates the result. This keeps protocol bookkeeping out of the model's output while preserving its freedom to compose layouts. The model chooses semantic variants and provides accessible descriptions. The client controls typography, colors, spacing, responsive layout, and platform accessibility.

Keep tool definitions concise and describe their boundaries in both tools. Give the model a component overview, common properties, and a few complete, validated examples derived from the catalogs. Use `card_components` for unfamiliar components. Return the requested schemas and their transitive references, and fetch unrelated function definitions only on demand. Reuse information already available in context. Ordinary questions require no catalog lookup.

Return precise validation feedback with the relevant schema. Allow at most two model corrections after an invalid initial attempt. If generation still fails, provide the useful result or ask the necessary question in plain text or Markdown. Repairs must never repeat external operations performed for the task.

## Questions and card interactions

Each `ask_question` call defines one **Bot Question** with one submission. Each action on a **Bot Card** has its own lifetime. Repeatable actions such as opening a reference link remain available across messages. A single-use submission closes on success. Sending new free text skips unanswered **Bot Questions** and pending questions within **Bot Cards**. Responding to one leaves the others available.

### Response rules

A reply may contain multiple independent blocking decisions across **Bot Questions** and **Bot Cards**. Group related questions that the user can submit together. Give each decision one submission path. Three deployment fields submitted together form one decision, as do alternative buttons for the same choice. Optional links and follow-up actions do not count.

Keep independent tasks separately answerable in either order. For example, choosing a deployment environment lets deployment continue while the email task still awaits an archive rule. Deliver only the submitted group's answer, its originating question or action, group identity, record key where applicable, and relevant context through the existing inbox. The root Agent uses this information to coordinate the corresponding work. A one-group limit would force unrelated work to wait. Guide the model to avoid asking for the same decision twice and measure duplicate requests in evaluations.

- For each response action, `show_card` declares whether work needs the answer (`blocking`) and whether the action is repeatable, single-use for a decision, or single-use per item. The **Agent Daemon** validates and persists these rules with the card. Local actions cannot block work. A native **Bot Question** also declares whether its answer is necessary. Required fields govern form validation separately.
- Alternative buttons share a decision and must agree on its rules. Reject blocking repeatable actions. A single-use decision settles once. A per-item decision settles once per stable record key. Each required item in a blocking group remains independently pending until answered, skipped, or no longer available. Refreshing the card preserves settled decisions. Only open blocking decisions count toward pending status and the exception to silent scheduled reports. Free text skips all remaining unanswered questions without disabling unrelated actions.
- Define the input fields for each response action and record. Only those inputs participate in submission validation, transmission, and draft cleanup. Exclude unrelated edits from event context, `userMessage`, metadata, and diagnostics. The **Agent Daemon** enforces the stored field scope and rejects cross-group references and unexpected fields.
- Each **Bot Card** submission identifies the revision the user saw, the action, and a unique request ID. For repeated rows, the model specifies a stable key field. The **Agent Daemon** checks that keys are unique and immutable for each record and that user edits cannot modify identity. Sorting and filtering preserve these keys. Unkeyed rows can be displayed but cannot offer row actions. The [A2UI action envelope](https://a2ui.org/specification/v1.0-a2ui/#action) can carry the revision, request ID, and item key in `action.metadata.extensions.metheus`.
- Resolve retries by request ID first. Reconstruct labels, defaults, and fixed action context from the stored revision. Verify current availability and stable identity. Compare the event, decision rules, field definitions and defaults, visible choice and action labels, `userMessage`, and resolved fixed context. Reordering and unrelated display changes preserve eligibility. If the original version is unavailable, the item disappeared, or the meaning changed or cannot be established, reject the stale submission and show the current state. Never substitute the row at the same position. Commit acceptance, scope settlement, and the work record atomically.

### Delivery and execution

Handle navigation, field edits, validation, and operations on already available data locally when trusted client components or functions can do so. Local interactions create no **Card Response**. Send requests for new data, reasoning, or external work to the **Bot**. Protect external operations against duplicate submissions.

Record each accepted **Card Response** once. Confirm a **Bot Question** in place. Return a receipt and publish the answer and its work status at the question's original position. Each answer has its own ID for delivery and retry, even when several questions share one reply. Do not create a user message or a second timeline position for the answer. For a **Bot Card**, update the originating card and show a readable user entry in the **Conversation Timeline** from that same record. Distinguish the user's choices and edits from labels, prefilled values, and messages supplied by the **Bot**. Preserve the response's origin when delivering it through the existing **Conversation** inbox.

Keep submission state independent across cards so that a pending submission on one card leaves other cards usable, and keep independent background **Subagents** concurrent. Under [ADR 0044](0044-detach-and-steer-mid-turn-messages.md), **Card Responses** run in dedicated turns rather than steering into an active chat turn; detailed scheduling rules live in [the Bot Steer specification](../../specs/bot-steer-interruption.md#bs-11-independent-card-response-turns-amends-adr-0032).

Before acting on external state, recheck the relevant object and conditions. If a material condition has changed, explain the change and ask for confirmation. If the object is gone, explain why the operation cannot proceed. Avoid a blanket expiration time for every card.

## What belongs in the Conversation

A **Bot Card** belongs to a particular reply. Keep long-running task management in dedicated views so users can find it without scrolling through old messages. Use **Activity Status** for transient progress during a turn. Show a **Bot Question** or **Bot Card** among outstanding requests only when the **Bot** needs the answer to continue. An optional link or follow-up action can remain usable without bringing an old card back to the end of the **Conversation Timeline**.

Let forms offer cancellation or reset where useful. The client has no general close-card command. Individual actions expire according to their own lifetimes.

Update the original card in place for interaction feedback, cross-device synchronization, corrections, or withdrawal. A refresh initiated on the card can update just that card. When the user asks in chat to refresh an earlier report, include the current result in a new reply even if the original card is also updated. Report new work and new findings in a new reply when publication is due. Running the tests again produces a new report and preserves the earlier result. The user should never have to revisit an earlier reply to discover a new result.

## Updates and consistency

Use `show_card` to create a **Bot Card**, update it, or withdraw it with a reason. Updates and withdrawals identify the card and base revision in the same **Conversation**. Extend **Recall** to read that card by ID at the current or an exact historical revision, including its content and action state. Report an unavailable version explicitly. Apply independent changes to components or data separately. Check revisions so that a stale write to the same content requires rereading the current state. Preserve the original content and the history of user actions so that later changes cannot alter the meaning of a **Card Response**.

The **Agent Daemon** is the sole authority for committed card state. For a single-use submission, the first successful acceptance settles the action across devices. Other clients show it as submitted on synchronization, including after reconnecting. A retry of the same request returns its original receipt. A competing submission cannot replace the accepted answer.

Persist unsubmitted form drafts on the current client only. Merge updates to untouched fields. Preserve edits and flag conflicts when the same field changes. If a field disappears, let the user recover their input. Keep drafts out of model context. Clear only the affected draft on successful submission, explicit abandonment, or invalidation. Preserve edits on failed submission. Credentials stay on the dedicated **Credential Request** path.

Commit staged updates and withdrawals at successful turn completion. An in-card refresh or withdrawal can commit without an empty **Bot** message. Discard staged changes if the turn fails or is interrupted. On withdrawal, disable the actions and use `deleteSurface` to remove the live UI and its renderer state. The client shows the reason. Retain original content, revisions, and accepted **Card Responses** for review.

Retain full card content for retrieval. Give the model a compact account of the content the user saw, including the order of choices so that references such as “the second option” are meaningful. Retrieve details on demand for large cards.

## Evaluating the design

Start with one generation policy, common tool contracts, and shared examples across providers. Introduce model-specific adaptations only for reproducible differences in task performance.

Keep deterministic tests in CI. Run real-model evaluations separately. Establish a baseline on the current implementation before choosing numerical thresholds. Replay the same tasks against the proposed policy. Measure correct reply selection, missed opportunities, unnecessary cards, first-attempt validity, recovery and fallback, action outcomes, factual accuracy, token usage, and time to a usable reply. Include native questions, plain text, mixed replies, preferences, and silent scheduled runs in the [evaluation cases](../../research/a2ui-question-card-boundaries.md#评估场景与验收方法).

## Consequences

- Metheus has not shipped. Switch directly to revised card and response formats without legacy readers or data conversion. Development databases may need to be reinitialized.
- The **Bot** proactively chooses a **Bot Card** when it helps the user understand a result or take action. A **Bot Card** may stand alone. Accompanying text should add context or a conclusion.
- Stage **Bot Questions** and **Bot Cards** during the turn and display them together when the final reply is committed. Keep partial cards out of **Interim Replies**. Accepting a **Card Response** settles only its own decision and leaves unrelated requests available.
- A **Bot** can offer relevant next steps. A **Card Response** expresses the user's choice. Approvals and [Credential Requests](0022-credential-vault-boundaries.md) keep their own trusted paths.
- Apply the same presentation policy to scheduled and autonomous work. When a **Run** should stay silent without new findings, a display or an optional action cannot trigger publication. A request for information needed to unblock the work can still be published.

See the [catalog experiments](../../research/a2ui-bot-cards.md) and [comparison of question and card tools](../../research/a2ui-question-card-boundaries.md).
