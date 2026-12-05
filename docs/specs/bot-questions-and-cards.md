# Bot Questions, Bot Cards, and reply images

Draft for review. It uses the [Metheus glossary](../../GLOSSARY.md#language). **Credential Request** behavior stays in [GitHub issue #98](https://github.com/x-metheus/metheus/issues/98), which keeps it independent of A2UI.

## Problem Statement

A Bot can reply only with Markdown text. When it needs the user to choose between options, fill in a few values, or act on a list of items, the user has to type an answer that the Bot must then interpret. Structured results, such as a status overview or a comparison, are limited to Markdown tables. Images are not shown at all: Markdown images render as their alt text, a Bot cannot attach a file to its reply, and the user's own image attachments appear only as file-name chips.

## Solution

A Bot can ask a **Bot Question**: a native card with one or more questions, each answered by choosing offered options or entering a short reply. A Bot can also compose a **Bot Card**: structured content built from a fixed set of components, such as lists with buttons, metrics, tables, forms, and images. A **Bot Card** can offer one single-use action. Both appear inline in the **Conversation**, match the rest of the app's look, and sync to every paired client.

When the user answers a **Bot Question** or takes a **Bot Card**'s action, the card collapses to show what they chose, and the **Bot** receives the answer as user input. If the user sends another message instead, a **Bot Question** or an interactive **Bot Card** is greyed out as skipped. A display-only **Bot Card** stays as it is.

Images in Bot replies and user messages appear in an image strip below the message text, with a viewer for browsing them at full size.

**Bot Cards** use the A2UI v1.0 protocol with a Metheus component catalog. **Bot Questions**, approval prompts, and **Credential Requests** stay native, purpose-built components.

## User Stories

### Bot Questions

1. As a Bot user, I want the Bot to offer me options instead of asking me to type, so that answering takes one click.
2. As a Bot user, I want a single question with single-choice options to submit as soon as I pick one, so that simple choices feel instant.
3. As a Bot user, I want to pick several options in a multiple-choice question, so that I can give a complete answer.
4. As a Bot user, I want an "Other" field on a question when the offered options might not fit, so that I am not forced into a wrong choice.
5. As a Bot user, I want short free-text questions alongside option questions, so that the Bot can collect a few values at once.
6. As a Bot user, I want several related questions in one card with one Submit button, so that I can answer them together.
7. As a Bot user, I want a search box when a question has many options, so that I can find the right one quickly.
8. As a Bot user, I want an answered card to collapse to each question and my highlighted answer, so that the Conversation stays readable.
9. As a Bot user, I want my answer to appear in the card rather than as a separate chat bubble, so that the exchange reads naturally.
10. As a Bot user, I want to ignore a question and just type something else, so that I am never blocked by a card.
11. As a Bot user, I want a question I skipped to be greyed out and no longer answerable, so that a stale answer cannot reach the Bot later.

### Bot Cards

12. As a Bot user, I want the Bot to show a list of items with a button on each, such as emails to archive, so that I can act on the one I choose.
13. As a Bot user, I want to select several items in a card and confirm once, so that I can act on a batch in one step.
14. As a Bot user, I want the Bot to show metrics and status labels, so that I can read a summary at a glance.
15. As a Bot user, I want the Bot to show a comparison table, so that I can compare options side by side.
16. As a Bot user, I want forms with dates, sliders, checkboxes, and text fields, so that I can give structured input the Bot can use directly.
17. As a Bot user, I want images and image grids inside a card where the Bot places them, so that visual results are laid out sensibly.
18. As a Bot user, I want a card's action to be single-use and the card to collapse or lock after I act, so that I cannot trigger the same action twice.
19. As a Bot user, I want a card that only displays information to stay as it is, so that summaries are not greyed out when I keep chatting.
20. As a Bot user, I want Bot Cards to look like the rest of the app in light and dark themes, so that they feel native.
21. As a Bot user, I want links in a card to open in my system browser without answering the card, as links in replies do, so that browsing never takes over the app.

### Shared behavior

22. As a Bot user, I want each reply to offer at most one card awaiting my answer, so that it is always clear what I am answering.
23. As a user with several paired devices, I want a card answered on one device to show as answered on all of them, and a second answer to be refused, so that the Bot receives one answer.
24. As a user who answers while the Bot is working, I want my answer handled like any message I send during work, so that the behavior is predictable.
25. As a Bot user, I want a Scheduled Task Run to be able to leave a card for me, with a Device Notification describing it, so that background work can ask for my input without waiting on me.
26. As a Bot user, I want cards and their answers to survive a Daemon restart and appear when I reopen the Conversation, so that I can find them after reconnecting.
27. As a Bot user, I want approval prompts and Credential Requests to keep their dedicated, fixed position and behavior, so that a Bot-composed card can never resolve an approval or a Credential Request.
28. As a Bot user, I want every card form to remind me that my answers are sent to the Bot, so that I do not enter a password or one-time code there.
29. As a Bot user, I want a Bot's wording on a card never to count as my authorization, so that a misleading summary cannot widen what I approved by clicking.

### Images

30. As a Bot user, I want images in a Bot reply to appear in a strip below the text, so that I can see them without leaving the Conversation.
31. As a Bot user, I want a reply with many images to show at most three tiles, with the third showing how many more remain, so that the Conversation stays compact.
32. As a Bot user, I want to open any image in a viewer and move between the reply's images, so that I can see them at full size.
33. As a Bot user, I want to save an image from the viewer, so that I can keep it without the app caching it.
34. As a Bot user, I want the Bot to attach images it created in the Agent Workspace to its reply, so that I can see generated charts or designs.
35. As a Bot user, I want the image attachments I send to appear as image tiles, so that my messages and the Bot's look consistent.

### Compatibility

36. As a desktop user, I want the app to block use and show an upgrade screen when my app and Agent Daemon speak incompatible protocol versions, so that I never see broken or missing cards.
37. As a desktop user with an outdated app, I want to upgrade from the blocking screen with the built-in updater, so that I can continue quickly.
38. As a self-hosting user with an outdated remote Agent Daemon, I want the blocking screen to show both versions and how to upgrade the host, so that I know what to do.
39. As a desktop user, I want app or Agent Daemon releases that keep the protocol version not to block me, so that routine updates do not interrupt my work.

## Implementation Decisions

### Delivery order

Deliver this work as a prefactor followed by four phases:

- **Prefactor**: unify assistant reply settlement and committed-message projection without changing behavior. Chat replies, Scheduled Task Actions, and Action retries settle and publish replies separately today, and the per-Bot event stream, the shared Message History stream, and snapshots project stored messages separately. The images, **Bot Questions**, and **Bot Cards** build on this.
- **Protocol version negotiation**: must ship before the first card reaches a release build.
- **Reply images**: independent of cards and can ship first.
- **Bot Questions**: provenance-aware **Card Responses** ship from the first answerable question.
- **Bot Cards**: built incrementally behind a development gate. `show_card` and `card_components` are offered to models only in development builds until the complete v1 catalog, interactive actions, background delivery, and old-catalog degradation are done. The release build then exposes the complete catalog under one protocol version increase.

### Boundary with dedicated components

- A card whose result the **Agent Daemon** executes or enforces stays a dedicated component: approval prompts, **Credential Requests** per #98, and any future in-Conversation **Scheduled Task** card. A card whose result is information for the **Bot** to read is a **Bot Question** or a **Bot Card**.
- **Bot Cards** carry no "from the Bot" label. The app enforces these guarantees instead:
  - An answer to a **Bot Question** or a **Bot Card** action cannot resolve an approval or a **Credential Request**. Those resolve only through their own endpoints.
  - Approval prompts keep their dedicated position and come only from **Agent Daemon** approval events.
  - The catalog offers no modal component. The **Agent Daemon** rejects the A2UI TextField `obscured` variant, so no card shows a masked field.
  - Every card that accepts input shows a fixed, app-authored notice next to its submit control: answers are sent to the **Bot** and kept in the **Conversation**. The **Bot** cannot change or hide it.
- These rules do not stop a **Bot** from asking for sensitive text in an ordinary field. The notice and the separate **Credential Request** flow are the mitigation.

### Card responses and provenance

- A **Card Response** is the user's answer to a **Bot Question** or action on a **Bot Card**. The **Agent Daemon** stores it as user input linked to its card, in three parts with distinct provenance:
  - **Selection**: the IDs of the questions and options the user chose, or of the action component and template item the user activated.
  - **Entered values**: text, dates, numbers, and toggles the user typed or set.
  - **Bot-authored text**: the labels, prompts, summaries, and fixed action context copied from the stored card.
- The **Agent Daemon** reconstructs the selection labels and fixed action context from the stored card. It never trusts labels or context sent by the client.
- Values that the **Bot** prefilled count as Bot-authored unless the user changed them. The **Agent Daemon** compares each submitted value with the card's stored initial data model. Only values that differ, or that the user explicitly set in a field without a default, count as entered values. For a multi-value field, such as a ChoicePicker, provenance is tracked per option: options the user added or removed count as entered values, and options left as prefilled stay Bot-authored.
- The approval reviewer treats only the selection and the entered values as the user's request. Bot-authored text and unchanged defaults are presented to it as quoted, untrusted content. A summary such as "archive all" cannot authorize more than the row the user clicked.
- When an operation's exact target or scope comes only from Bot-authored content, such as a "Confirm all" click over items the **Bot** preselected, the card response does not authorize it. The operation goes through the normal approval flow.
- One durable representation of the **Card Response**, including its card link and all three parts, flows through live delivery, work recovery and retry, **Conversation Snapshots**, and per-Bot item events.

### Card lifecycle (shared by Bot Questions and Bot Cards)

- A card is part of the assistant reply whose tool call produced it. Cards and attached images are staged with the reply and published only when the reply commits. A reply that carries a card or an attached image commits even when its text is empty. A reply that fails or is cancelled discards its staged cards and images.
- A **Bot Question** or a **Bot Card** that offers input or an action is **interactive**. An interactive card has three states:
  - `pending`: waiting for an answer.
  - `answered`: closed by a **Card Response** to that card.
  - `skipped`: closed by any other user input.
- Only cards in committed replies can be answered. The next user input closes every `pending` card in the **Conversation**. A **Card Response** marks its own card `answered` and marks the others `skipped`. Any other user input marks them all `skipped`. A display-only **Bot Card** has no state.
- The **Agent Daemon** checks a response's eligibility and stores it, the state changes, and its work record in the same transaction as ordinary message admission. It accepts the first valid response, broadcasts the result to all paired clients, and rejects later responses to the same card, including from other devices and after a skip.
- When a response and a plain message race, admission order decides. If the response commits first, the card is `answered` and the plain message is also admitted. If the plain message commits first, the card is `skipped` and the response is rejected.
- Each response carries a request ID generated by the submitting client. A retry with the same request ID after a lost acknowledgment returns the original result. A different request ID for an already-closed card is rejected.
- An invalid response leaves the card `pending` and returns an error to the client.
- The state is derived from stored history. It survives a **Daemon** restart.
- A **Card Response** uses normal message delivery. If the **Bot** is idle, it starts a new turn. If the **Bot** is working, the response is delivered as a message during work.
- The model receives the reconstructed answer: each prompt with the selected options and entered values, or the action name with its context.
- Clients render the response inside the collapsed card, not as a separate bubble.
- Each assistant reply carries at most one interactive card. **Bot Questions** and interactive **Bot Cards** count together. The tool call that would add a second one is rejected with an explanation. Display-only **Bot Cards** are unlimited within the size limits below.
- A card is immutable once emitted. To change what it shows, the **Bot** emits a new card.

### Background work

- The card and image tools are available in read-only **Scheduled Task** **Runs** and other background work. They produce no external side effects.
- A **Run** that emits an interactive card always publishes its reply, even when its result would otherwise be withheld because there are no new findings.
- Staged cards and images are carried through **Run** settlement. In a **Run** that reports only new findings, a reply with empty text and at least one card, interactive or display-only, is a successful result, and its cards are published as the finding. Non-empty text that fails findings parsing still fails the **Run**. The same settlement rule applies when an Action is retried.
- The `background_result` **Device Notification** gains a bounded summary: the **Bot Card**'s summary or the first **Bot Question** prompt. Notifications stay live-only. A device that was offline sees the card when it opens the **Conversation** and loads its **Conversation Timeline**.

### Bot Questions

- One always-available tool lets the **Bot** ask a **Bot Question**. Its argument is a list of questions:
  - Each question has a stable ID, a prompt, a kind (`single`, `multiple`, or `text`), and a `required` flag (default `true`).
  - `single` and `multiple` questions have options, each with a stable ID and a label, and may offer an "Other" field.
  - IDs must be unique within the card.
- Response rules, enforced by the **Agent Daemon**:
  - A `single` question accepts at most one answer: one option or a non-empty "Other" value. If it is required, it needs exactly one.
  - A `multiple` question accepts any number of options plus an optional "Other" value. If it is required, it needs at least one of them.
  - A `text` question accepts one value. If it is optional, the value may be omitted. If it is required, the value must be non-blank.
  - An "Other" value is accepted only when the stored question offers "Other". It counts as an answer only when it is non-blank after trimming.
  - Every selected option ID must belong to the question it is submitted for.
  - "Other" and `text` values have a length cap.
- Safety limits, enforced by the **Agent Daemon** at creation:
  - at most 10 questions per card;
  - at most 10 options per question;
  - length caps on prompts and option labels.

  A call that exceeds a limit is rejected with the reason, so the model can correct it. The tool description steers the model toward few questions and few options.
- A question with more than 8 options shows a search box.
- A card with exactly one `single` question and no "Other" field submits on the first click. Every other card has one Submit button, which is disabled until the required questions are answered.
- The answered card collapses to each prompt and the user's highlighted answer. Other options are hidden.
- **Bot Questions** do not use A2UI. They render with the app's native components.

### Bot Cards

- **Bot Cards** use the A2UI **v1.0** wire format with a Metheus catalog. The catalog ID includes a version (`…/bot-card/v1`).
- The catalog has 18 components:
  - 15 from the A2UI basic catalog, reusing their published component schemas: Text, Image, Icon, Row, Column, List, Card, Tabs, Divider, Button, TextField, CheckBox, ChoicePicker, Slider, DateTimeInput.
  - 3 Metheus components: Table, Metric, Badge.
  - Video, AudioPlayer, and Modal are excluded.
- Catalog restrictions on top of the basic schemas:
  - TextField rejects the `obscured` variant.
  - Image `url` accepts only a literal `https` URL. It cannot bind to the data model, so typing in a form never changes an image request.
- Functions: the catalog supports the basic catalog's validation and formatting functions. `openUrl` is replaced by a Metheus implementation, described below. Catalog overrides and inline catalogs are not accepted.
- Templates: a card may contain templated lists one level deep. A templated list cannot contain another templated list.
  - Inside a template, bindings follow A2UI v1.0 path resolution. A path without a leading `/` is relative to the current item, and a path with a leading `/` refers to the card's data model root. Validation applies the same rules.
  - A component can be used by at most one templated list, so a component ID and an item index identify one rendered instance.
  - The collection that drives a templated list is frozen. No input component may bind to that collection, to one of its items, or to any field inside an item, so user edits cannot reorder items or change their identity.
- Actions come in two kinds, and the **Agent Daemon** and the desktop classify them the same way:
  - **Response actions** dispatch an event to the **Bot**. Only a card with at least one response action is interactive, and only response actions can produce a **Card Response**.
  - **Local actions**, such as `openUrl`, run in the client. They neither make a card interactive nor answer it.
- `show_card` is always available. Its arguments are `{components, data, summary}`: the component list, the initial data model, and a one-sentence description of the card's content.
  - The **Agent Daemon** adds the A2UI envelope itself: `createSurface`, `updateComponents`, and `updateDataModel`. It generates the surface ID and sets the catalog ID.
  - Before storing, it validates the property schemas and the full component graph. A root component must exist, every child reference must resolve, there must be no cycles, every binding must be a valid JSON Pointer, and every function must be supported. It also applies the pinned renderer's topology rules, including its maximum nesting depth of 50, so the **Agent Daemon** never stores a card that the desktop renderer rejects.
  - A failure returns the error to the model as the tool result, including the full property reference for each failing component, so the model can correct the card. An invalid card is never stored or shown.
- `show_card` declares only a compact parameter schema: an enumeration of component names, with properties declared as objects.
  - A second read-only tool, `card_components`, returns the full property reference and an example for the components it names. The **Bot** consults it before composing an unfamiliar card, and the result stays in the **Conversation**'s context.
  - The pinned Rig version accepts an arbitrary JSON Schema for tool parameters, so this needs no Rig change.
- The **Agent Daemon** owns the canonical catalog schema. The desktop catalog definitions must classify cards the same way, as checked by shared test vectors.
- Actions:
  - A response action is single-use. A **Card Response** names the card, the action component, and, inside a templated list, the item index. Because templates are one level deep, these identify the activated instance uniquely.
  - The **Agent Daemon** checks that the component exists, that it carries a response action, and that the item index exists in the stored data. It rebuilds the action's fixed context from the stored card and validates entered values against the component schemas and checks.
  - A list with a button on each item locks after the first click. Batch actions use checkboxes and one confirm button.
- Links: the Metheus `openUrl` accepts only `http` and `https`. It runs only on a user click and opens the link in the system browser. Opening a link does not answer the card.
- Size limits, enforced at creation. These are initial values, to be tuned against real cards:
  - at most 200 components per card;
  - at most 64 KiB of serialized card;
  - a data-model nesting depth of at most 8;
  - at most 100 rendered items per templated list;
  - at most 2,000 rendered component instances per card, counting each template expansion;
  - at most 256 KiB of serialized cards per reply, counting display-only cards.
- The desktop renderer uses `@a2ui/react` and `@a2ui/web_core`, pinned to exact version 0.17.0.
  - Every catalog component is implemented with the app's shadcn components and theme variables. The A2UI basic catalog's Lit elements and `--a2ui-*` styles are not used.
  - Lit may remain as a transitive runtime dependency of the pinned renderer. For example, its Markdown registration initializes a Lit directive. No basic-catalog custom element is registered or rendered. The bundle size added by the renderer is measured and reported in the implementing change.
  - Each upgrade is reviewed against the package changelog, because 0.x releases have shipped breaking changes roughly monthly.
- A Text component renders its Markdown with the same renderer as assistant replies, so typography and link handling match. Markdown images inside a card's Text render as alt text. Images in a card come only from Image components.
- After a **Card Response**, an interactive card collapses. When it is skipped, it greys out. A display-only card stays rendered as it is.
- Each stored card records its catalog version. After an incompatible catalog upgrade, cards from an older catalog version render in a degraded form: their summary, their state, and the stored **Card Response**, if any. When the upgraded **Agent Daemon** starts, it marks any card from an older catalog version that is still `pending` as `skipped`.

### Reply images

- Remote images:
  - The desktop content security policy allows `https:` images. `connect-src` is not relaxed.
  - Remote images load directly in the client, without caching on the **Agent Daemon** or on disk. This accepts the risk that loading an image sends a request, and any data in its URL, to the image host without a user click.
  - Every remote image request sends no referrer.
  - The client refuses image URLs whose host is `localhost`, a `.local` name, or a literal loopback, private, or link-local IP address.
  - Previews follow the WebView's redirect behavior. Like host names that resolve to private addresses, a redirect to a refused destination is not detected for previews. This is an accepted limitation.
- Remote images in a reply come only from Markdown image syntax in the reply text. Clients move them out of the text into the image strip.
- A new `attach_images` tool attaches image files from the **Agent Workspace** to the current assistant reply.
  - It accepts Workspace-relative paths only, not URLs.
  - It opens each file the way a Precheck reads a Workspace file: relative to the opened Workspace directory, as a regular file, and without following symlinks. It does not canonicalize paths.
  - Each file counts as a host file read of that path. The tool is available only when host file reads are, and each file goes through the same approval policy as the host file-read tool.
  - Files are validated with the existing attachment image rules: PNG, JPEG, GIF, or WebP; at most 1 MiB; at most 2048 pixels per side.
  - A call with any invalid file attaches nothing.
  - Attached files become attachments of the assistant message and commit atomically with the reply.
- Strip order:
  - Images from the text come first, in order of appearance, followed by attached files in call order.
  - A URL repeated in the text appears once.
  - Each reply shows at most 20 images. `attach_images` refuses files beyond the limit. At commit, Markdown images beyond the limit render as links.
- The image strip sits below the message text and shows uniform-height rounded tiles, at most three. When there are more than three images, the third tile is dimmed and labeled "+N". N counts the images not shown as tiles, plus the dimmed one.
- Clicking any tile opens a viewer that moves between all the message's images. The viewer can save the current image:
  - The app saves **Agent Daemon** attachments through the existing authenticated attachment path.
  - For a remote image, the desktop's native backend downloads it without **Agent Daemon** credentials and caps the download size. It resolves each host, accepts only public `https` destinations, and checks every redirect hop against the same rule before following it.
- User image attachments use the same strip. Non-image attachments keep their current chips. Existing attachment preview, save, and reuse remain available.

### Protocol version negotiation

- The **Agent Daemon** and the desktop client each declare an integer protocol version. The version increases only on an incompatible change, which includes any change to the **Bot Card** catalog.
- The health response includes the **Agent Daemon**'s protocol version. A health response without a version counts as version 0, which this work treats as an outdated **Agent Daemon**.
- The compatibility probe is the health request, sent without the version header, so even a version-0 **Agent Daemon** whose CORS policy predates the header answers it.
- After the probe, the client sends its protocol version in a request header on every authenticated request and event stream, including attachment downloads and saves. The header is added to the Daemon's CORS allowed headers.
- The **Agent Daemon** enforces the version only on requests authenticated as a paired desktop device. It rejects a mismatched or missing version there with a dedicated, recognizable error. Operator-token requests, health checks, pairing bootstrap, webhook ingress, and MCP authorization browser callbacks are not gated, so documented operator commands keep working.
- A client released before negotiation sees the rejection as a connection failure. That is an accepted, one-time cost.
- On a mismatch, the client shows a blocking upgrade screen and allows no other interaction:
  - Outdated client: the user upgrades with the built-in updater.
  - Outdated local **Agent Daemon** that the current app process launched and still holds a process handle for: the app stops it and starts the bundled version.
  - Any other outdated local **Agent Daemon**, including one started from the same **Daemon Home** by an earlier app process or by the user: the screen shows both versions and asks the user to stop it. Once the old process exits, the app starts the bundled version.
  - Outdated remote **Agent Daemon**: the screen shows both versions and upgrade instructions for the host.
- A release that keeps the protocol version does not block.

## Testing Decisions

- Test external behavior at the highest seams: the **Agent Daemon**'s HTTP and SSE protocol with a scripted model, and the desktop conversation session and its rendered output. Do not test A2UI library internals or component markup details.
- **Agent Daemon** Conversation scenarios, following the existing protocol tests and Conversation scenario tests:
  - A valid **Bot Question** and a valid **Bot Card** are stored with the committed reply and returned through the **Conversation Timeline** and per-Bot item events. A reply with a card and empty text commits. A cancelled reply discards its staged card and images.
  - Creation rejections: Each of these is rejected with a model-readable error, and nothing is stored:
    - a limit violation, at the exact limit and one over;
    - an unknown component;
    - an `obscured` TextField or a bound Image URL;
    - a missing root, a dangling child, or a cycle;
    - a second interactive card in one reply;
    - a nested templated list, a component shared by two templated lists, or an input bound to a template collection;
    - a component chain deeper than the renderer's limit of 50 (51 is rejected, 50 is accepted);
    - a reply whose cards together exceed the per-reply size limit;
    - an `attach_images` path that escapes the Workspace or passes through a symlink, an `attach_images` call while host file access is disabled, or a batch with one invalid file.
  - Responses:
    - A **Card Response** marks its card `answered`, closes other pending cards as `skipped`, and is delivered with reconstructed structured values. A plain message marks all pending cards `skipped`.
    - A response with an unoffered option ID, a missing required answer, or a forged action context is rejected, and the card stays `pending`.
    - A late, duplicate, or post-skip response is rejected. Two clients responding together yield exactly one accepted response.
    - Racing a plain message: when the response commits first, both are admitted and the card is `answered`; when the plain message commits first, the card is `skipped` and the response is rejected.
    - A retry with the same request ID after a lost acknowledgment returns the original result. A new request ID for a closed card is rejected.
    - An "Other" value on a question without "Other", a blank "Other" as the only answer to a required question, an option ID from another question, and an item index outside the stored data are rejected. An omitted optional `text` answer is accepted.
  - Provenance: The approval reviewer does not treat Bot-authored card text or unchanged prefilled values as authorization. A misleading action summary does not widen the selected action. A "Confirm all" over Bot-preselected items still requires approval. Changing one option in a prefilled multi-select marks only that option as entered.
  - Recovery: A restart after a response is admitted but before the model receives it delivers the full structured response. Both event streams agree in either arrival order.
  - Delivery: A response sent during work follows the existing message-during-work behavior.
  - Background work: A read-only **Run** with no new findings that emits a card still publishes it, and the `background_result` notification carries the summary. A findings-only **Run** whose reply is a card (interactive or display-only) with empty text succeeds, including on Action retry, separately from a cancelled **Run** and from malformed findings text.
  - Version negotiation: A gated request with a missing or mismatched protocol version is rejected with the dedicated error. Operator-token requests, health checks, pairing bootstrap, webhook ingress, and MCP authorization callbacks work without the header. The health response reports the version, and a version-0 health response is readable by a new client.
  - After an incompatible catalog upgrade, an older card that was `pending` becomes `skipped` at startup. Older cards load from the **Conversation Timeline** with their stored responses intact.
- Shared catalog test vectors: a set of valid and invalid **Bot Card** payloads that the **Agent Daemon** validator and the desktop catalog must classify the same way. The set includes missing roots, cycles, and a templated list whose item action is submitted.
- Desktop Bun tests, following the existing conversation sync and approval tests:
  - Cards:
    - Each interactive card renders in its `pending`, `answered`, and `skipped` states. A display-only card is unaffected by later messages.
    - A single-choice question submits on click. Submit stays disabled until required questions are answered.
    - A **Bot Card** response action locks the card. Opening a link does not answer it, and a card whose only actions are links is not interactive.
    - A card from an older catalog version renders in its degraded form.
    - Card Markdown images render as alt text.
    - The app-authored notice appears on every card that accepts input.
  - Images:
    - The image strip shows its tiles and "+N", and Markdown images move into the strip.
    - Refused hosts render as links.
  - Version negotiation: The blocking upgrade screen appears for each kind of mismatch, including a version-0 **Agent Daemon**.
- Native desktop verification in the development window:
  - rendering in light and dark themes;
  - the image viewer;
  - saving a remote image from a host that sends no CORS headers;
  - the relaxed CSP loading a remote image;
  - replacement of a stale local **Agent Daemon** launched by the current app process, and the stop-it-first screen for one started earlier;
  - a native save that refuses a redirect to a private address;
  - the upgrade screen.

## Out of Scope

- Mobile renderers. The catalog is limited to components that SwiftUI and Compose can render natively.
- Migrating approval prompts or **Credential Requests** to A2UI.
- **Bot Cards** that update in place after they are emitted, streaming partial cards, multi-use actions, and nested templated lists.
- Renderers for older catalog versions, and migrating stored cards to a new catalog version.
- Video, audio, modal dialogs, embedded web content, and custom HTML or CSS in cards.
- **Agent Workspace** files in a **Bot Card** Image component. Card images are literal `https` URLs only.
- A2UI from external sources, such as MCP servers or remote A2A agents.
- On-demand tool loading as a general mechanism. Only `card_components` covers the catalog reference.
- Caching remote images on the **Agent Daemon**, and detecting host names that resolve to private addresses.

## Further Notes

- The interview that produced these decisions also added the **Credential Request** collapsed and greyed-out states to #98.
- Three static reviews by a second agent shaped this draft. The bundle-size and Lit findings were checked only statically.
