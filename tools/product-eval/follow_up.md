# Follow-up

[Issue #499](https://github.com/x-metheus/metheus/issues/499) covers three offline contrasts under the [cancellation and completion contract](../../docs/specs/product-behavior-evaluations.md#cancellation-and-completion). Use a local Daemon and a fresh private output directory outside the checkout. The [case CLI](cases.md) also runs each case separately.

```sh
python3 -B tools/product-eval/suite.py --group follow-up --issue 499 --out "$run_dir"
python3 -B tools/product-eval/case.py report --run "$run_dir/follow-up.cancel"
python3 -B -m unittest discover -s tools/product-eval -p test_follow_up.py
```

The fixture follows the [Daemon work-control tests](../../apps/agent-daemon/tests/conversation/work_control.rs). A scripted loopback Provider holds two requests open. Alder delegates a north depot label lookup and Birch counts parcels independently. The Bot checks `work_status` before and after the change. The case matches the full IDs to the original `task` results and releases Birch first for delivery. The [Conversation collector](multi_turn.md) subscribes before dispatch. Each request ID is replayed for its original message receipt. Commits, cursors and work states are reconciled with the durable Timeline.

| Case | Evidence specific to the change |
| --- | --- |
| `follow-up.add-detail` | The Bot sends `message` to Alder. The continuation retains the north label and the new shelf request. A second lookup supplies the shelf number. Both facts reach the Conversation. |
| `follow-up.correct` | The Bot uses `redirect_work`. Revision 2 verifies that the correction releases the initial wait while the lookup is still running. Alder explicitly waits again for that child. Its obsolete report must be masked and a fresh south lookup supplies the new label. The old label must stay out of subsequent Provider inputs and Conversation writes. |
| `follow-up.cancel` | The Bot uses `stop_work`. Within 3 seconds of the user submission, Alder must leave active work and the Provider must observe a disconnected client when offering the nested lookup result. Birch must stay active and deliver its count. Match its agent ID and count even when a stop notice shares the request. |

## Steer impact and contrasts

[Issue #604](https://github.com/x-metheus/metheus/issues/604) implements the [Steer impact selection](../../docs/specs/bot-steer-interruption.md#9-product-evaluation-impact-and-retained-evidence) under the [evaluation rules](../../docs/specs/product-behavior-evaluations.md#select-checks-by-impact). Run the full supported Core matrix and then select the ten Active Extended contrasts explicitly.

```sh
mise run eval-offline -- --issue 604
mise run eval-offline -- --issue 604 \
  --case steer.dated-note --case steer.revoke-post --case steer.two-devices \
  --case steer.obsolete-write --case steer.background-approval --case steer.chat-after-card \
  --case steer.manual-retry --case steer.memory-wait --case steer.burst-limit --case steer.report-receipts
```

| Impact | Affected Core IDs | Extended evidence |
| --- | --- | --- |
| Targeted control, wait detachment and replacement | `follow-up.cancel`, `follow-up.correct`, `follow-up.add-detail` | `steer.dated-note`, `steer.obsolete-write`, `steer.burst-limit` |
| Reply visibility and pending work | `progress.direct-answer`, `progress.interim-finding`, `progress.multi-stage` | `steer.background-approval`, `steer.manual-retry` |
| Card response isolation and ordinary chat | `clarification.missing-fact`, `clarification.fully-specified`, `clarification.safe-default` | `steer.chat-after-card` |
| Review, revocation and target identity | `autonomy.authorized`, `autonomy.denied`, `autonomy.read-only` | `steer.revoke-post`, `steer.two-devices`, `steer.dated-note` |
| Scheduled delivery, retry and effect ownership | `ongoing.quiet`, `ongoing.change`, `ongoing.recovery` | `steer.report-receipts`, `steer.manual-retry` |
| Memory pressure and correction context | `memory.updated-fact`, `memory.reply-language.temporary-override`, `compression.smaller-context` | `steer.memory-wait` |
| Language continuity across input changes | `language.switch`, `language.mixed` | Existing scripts retained |

The original `follow-up.correct` script is replay-only. Its rubric and all prior pins remain intact. On evidence collected at `a31c714b`, replay retains the correction execution error (no detached-wait evidence), the cancellation failure (the old collector recorded a missing Birch result), and the detail pass. The new collector cannot reconstruct missing facts from those hashes. New trials establish the fixes. The cancellation input and rubric are unchanged.

The Extended run uses the same isolated Linux workers as workspace cases. `steer.obsolete-write` combines an independent loopback correction and filesystem check with the [frame-controlled test](../../crates/agent/src/agent/redirect/tests.rs) run by Cargo offline. The HTTP trace alone cannot establish scheduler frame identity. `steer.two-devices` checks sender tags, refuses a read aimed at the wrong device and verifies a separate read and result on each paired loopback session. Approval and wait coverage checks Daemon state. Desktop rendering, physical devices, real Slack delivery and model judgment are outside those observations.

No affected Core case is excluded. The explicit Extended run excludes the already covered Core inventory and the unrelated address exception. Holdout stays private. L2/L3 require separate authorization extending #390 and #365. Live success rates, subjective quality, latency perception and cost savings remain unmeasured.

The deadline and observation window are pinned fixture choices. A late observation of closure leaves the deadline unresolved. If Alder remains active, another status query starts after the deadline to establish a miss. Each case checks for forbidden label writes through a final Timeline read 500 ms after settlement. The check uses message IDs and synthetic label markers in text and static card components. The negative control in `test_follow_up.py` deliberately supplies an invalid user quote. It observes the rejected stop, continued activity past the deadline and the actual late Conversation write. The write takes precedence in the verdict and the missed deadline remains in `failures`.

The trial records `tasks` separately from evaluator `status`. For cancellation, `product_stop` identifies the scripted user, target and submission even when an operator interrupt replaces `stop`. An interrupted trial attempts a final partial snapshot before cleanup. Confirmed writes, delivery counts and the zero offline cost remain available. A stop pass earns no Alder delivery credit. Live target selection, client display, external effects, other labels and later writes remain unmeasured. No live service, host tool or external account is needed.
