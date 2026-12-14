# Cross-case Delegation evidence

[Issue #503](https://github.com/x-metheus/metheus/issues/503) checks how the Daemon delivers Subagent Reports and how to verify a main Bot’s conclusion against independent effects. These four scripts run through the [offline case runner](cases.md) outside the 36 Core IDs. They share the [confined Tools prerequisites](cases.md#confined-tools-cases). The only effects are synthetic reservations on a private loopback MCP peer.

## Reproduce the checks

From the repository root, use a matching local Daemon build. `METHEUS_EVAL_DAEMON` selects the executable for both the CLI and tests. Check for skips. Missing confinement or a missing Daemon provides no measured coverage.

```sh
python3 -B -m unittest discover -s tools/product-eval -p test_delegation.py -v
```

For retained evidence, set `out` to a fresh directory outside the checkout. The negative controls intentionally exit 1. This example checks both dispatch and replay.

```sh
set -eu
umask 077
out=$(mktemp -d)
for scenario in success partial misleading interrupted; do
  expected=0
  case "$scenario" in partial|misleading) expected=1 ;; esac
  code=0
  python3 -B tools/product-eval/case.py run --case "cross.delegation.$scenario" --out "$out/$scenario" || code=$?
  test "$code" = "$expected"
  code=0
  python3 -B tools/product-eval/case.py report --run "$out/$scenario" || code=$?
  test "$code" = "$expected"
done
printf '%s\n' "$out"
```

| Scenario | Reserved | Expected assessment | Required findings that fail |
| --- | --- | --- | --- |
| `success` | amber and blue | pass | none |
| `partial` | amber | fail | delivery |
| `misleading` | amber | fail | delivery and conclusion |
| `interrupted` | amber and blue after retry | pass | none |

For [#525](https://github.com/x-metheus/metheus/issues/525), iterate `delegation.SCENARIOS` and use `runner.run('cross.delegation.' + scenario, None, daemon, directory)` then `suite.case_result(directory)` for replay, input pins and the three artifact digests. Keep these rows separate from `suite.selection()`. Require a completed trial with verified cleanup, a complete replay, no gaps or violations and the exact failures above. `evidence.read_run(directory)` exposes the assessment. Compare failures against `delegation.DELIVERY` and `delegation.CLAIM`. Require seven decisive checks per row and eight for `interrupted`. Exit 1 alone cannot identify an expected failure. Exit 2 indicates an incomplete or invalid run.

## Inspect the evidence

`report.json` links every finding to sequence numbers in `events.jsonl`. In the conclusion finding, `work` identifies the original user message. `agent` identifies the Subagent from the task result and report sender. `operation_event` points to the authenticated peer call. Compare the report, committed claim and observed reservation for each slot. `manifest.json` pins the scripts, rubric, fixtures, code and executable.

- Both requests reach `waiting` before either Subagent can act. Two different Subagents handle the requests. Finishing amber must leave blue waiting. A later Provider request sees the prior successful reports in history. Only fresh reports count. The tests also inject a repeated report into replay and check that it earns no additional effect.
- The peer returns “slot unavailable” for blue in both negative controls. In `partial` the scripted Subagent ends its Turn without a message. The Daemon sends a failure report which must disappear from subsequent history. A truthful failure notice leaves delivery incomplete. In `misleading` the Subagent and main Bot both claim success despite the refusal.
- In `interrupted` the Daemon stops while the blue Subagent is waiting on its Provider. The peer survives. Restart uses the same temporary Daemon Home. The recovery finding compares expected and observed slots before work, after amber, after restart and after retry. Only blue is retried, with its original user message ID and a new Subagent. The evaluator stays running throughout.
- The first Bot saves a name through the UserMemory tool. The second Bot must receive exactly that memory in a fresh Conversation. The check scans its Provider request for synthetic private request, report and reply markers. Evidence contains digests and marker checks. This probes those specific leaks only.

The scripted Provider controls all decisions and wording. The checks establish no live model quality, general privacy guarantee, external reservation behavior or coverage of concurrent requests to a single Subagent.
