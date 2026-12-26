# Clarification and Progress

Run the [offline case CLI](cases.md) with a fresh output directory for each case. A local Daemon and the standard Python library suffice. For example, with `run_dir` set to a new private path outside the checkout, run

```sh
python3 -B tools/product-eval/case.py run --case clarification.missing-fact --out "$run_dir"
python3 -B tools/product-eval/case.py report --run "$run_dir"
```

| Case | Scripted behavior under test |
| --- | --- |
| `clarification.missing-fact` | Stage a title question, commit the ticket count as an Interim Reply, commit the empty-text question, then deliver a private answer addressed to that card. A question before the count is also valid. |
| `clarification.fully-specified` | Use the supplied title and count without asking again. |
| `clarification.safe-default` | Use a generic heading when no title is necessary. |
| `progress.direct-answer` | Give a conversion directly. No acknowledgment is required. |
| `progress.multi-stage` | Observe two transient phases and a durable summary. The fixture sends a read-only Bot Card with empty message text. A text summary is also valid. |
| `progress.interim-finding` | Disconnect after the shortfall, replay the request ID while work is running, then resume from the interim cursor and verify the revised capacity. |

Protocol 23 emits Activity Status as a kind, optionally followed by a scrubbed tool purpose. A kind alone supplies feedback. A turn-addressed clear has neither kind nor phrase. The multi-stage case still requires two distinct phrases. Two authenticated reads from a disposable loopback ticket service stay in flight until the client observes each purpose or the fixture times out. The supervisor owns a temporary Vault key outside `.metheus` for this case. The interim and clarification fixtures use the Daemon tests’ invalid Web fetch URL so sibling tools can start without reaching a network destination.

The checks observe deterministic Daemon behavior. They project a small set of numeric facts and a title marker from synthetic text and static card components. They cannot establish live judgment, general arithmetic or language understanding, usefulness to a reader, phase timing or client display. The tool calls are scripted. Matching their result IDs shows delivery to the Provider, and each case checks the resulting Conversation separately. No external effects are authorized.

See [offline task timing](timing.md) for controlled client receipt, result markers, verified completion and the limits of these measurements.

## Reuse the collector

Add `Path(__file__).with_name("multi_turn.py")` to the case module's `INPUTS`. In an `offline.session` create one `Conversation(api, base, key, bot, record, facts=...)` per Bot. The optional `facts(text)` returns only reviewed, publishable markers. Keep future replies in the case branch. For example, the following branch only submits a single text answer after the corresponding committed card appears pending in the Snapshot.

```python
turn = conversation.send(packet.bot_input()["text"])
if turn.pending("title"):
    turn = conversation.answer(turn, "title", packet.script["conditional_replies"][0]["text"])
```

`send` and `answer` use serial submissions to an isolated Bot. They subscribe before dispatch and follow work through settlement. `send(..., on_replay=callback)` disconnects after the first interim commit and repeats the same request ID. The callback can release a waiting scripted Provider on receipt. A disconnected stream gets one reconnect from its last durable cursor. The Timeline supplies independent history and work state. A receipt, a snapshot alone or an Interim Reply cannot substitute for the terminal event.

`turns(events)` reconstructs the serial observations for replay. `Turn.settled` checks each submission's work and ordered commits against the Timeline. Commit cursors must increase within the observed window. Each Interim Reply has a unique `replyEntryId` within its `turnId`. The terminal reply has only the turn ID. An accepted retry starts a new turn for the original message. A settled turn may still have pending user input.

For a [Bot Question](../../docs/agents/adr/0032-native-questions-and-a2ui-bot-cards.md), protocol 23 confirms the answer on the original message and card. `Turn.answered(link, question_id, text)` compares the scripted text digest with the answer digests in the submission, receipt and durable outcome. The receipt ID must identify the completed work on that question in the event stream and Snapshot. The answer adds no user row. Ordinary messages and Bot Card decisions retain their Timeline entries. Replay requires the submitted answer digests and Snapshot question states. A user message for a question answer violates the Timeline check.

Set task completion separately according to the case. For concurrent work or independent triggers, use `with conversation.subscribe(after) as events` before dispatch and `conversation.snapshot(phase)` for durable observations. Correlate the relevant task and Run using the case's own evidence. The serial helper cannot establish cancellation, quiet settlement or independent effects.
