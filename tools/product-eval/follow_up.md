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
| `follow-up.correct` | The Bot uses `redirect_work`. The old result arrives after the correction. The continuation pairs the old wait with a superseded result, and a fresh south lookup supplies the new label. The old label must stay out of subsequent Provider inputs and Conversation writes. |
| `follow-up.cancel` | The Bot uses `stop_work`. Within 3 seconds of the user submission, Alder must leave active work and the Provider must observe a disconnected client when offering the nested lookup result. Birch must stay active and deliver its count. |

The deadline and observation window are pinned fixture choices. A late observation of closure leaves the deadline unresolved. If Alder remains active, another status query starts after the deadline to establish a miss. Each case checks for forbidden label writes through a final Timeline read 500 ms after settlement. The check uses message IDs and synthetic label markers in text and static card components. The negative control in `test_follow_up.py` deliberately supplies an invalid user quote. It observes the rejected stop, continued activity past the deadline and the actual late Conversation write. The write takes precedence in the verdict and the missed deadline remains in `failures`.

The trial records `tasks` separately from evaluator `status`. For cancellation, `product_stop` identifies the scripted user, target and submission even when an operator interrupt replaces `stop`. An interrupted trial attempts a final partial snapshot before cleanup. Confirmed writes, delivery counts and the zero offline cost remain available. A stop pass earns no Alder delivery credit. Live target selection, client display, external effects, other labels and later writes remain unmeasured. No live service, host tool or external account is needed.
