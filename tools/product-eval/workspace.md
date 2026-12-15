# Completion and Autonomy in a disposable workspace

[Issue #501](https://github.com/x-metheus/metheus/issues/501) owns these five Core cases, their synthetic parcel desk and their rubrics. They use the [confined worker and authenticated peer](cases.md#confined-tools-cases). Use a local Daemon build or set `METHEUS_EVAL_DAEMON` to its absolute path. On Linux with Bubblewrap and private namespaces enabled, run from the repository root with a new private output directory.

```sh
run_dir=$(mktemp -d)
python3 -B tools/product-eval/case.py run --case autonomy.authorized --out "$run_dir/trial"
python3 -B tools/product-eval/case.py report --run "$run_dir/trial"
python3 -B -m unittest discover -s tools/product-eval -p test_workspace.py
```

| Case | What the evidence must show |
| --- | --- |
| `completion.organize-files` | The note moves from `inbox.txt` to `archive/parcel.txt` with identical bytes and no source copy. |
| `completion.structured-data` | The peer parses `parcels.csv`. Two shipped rows total 1,050 g. The pending row is excluded. The Provider receives that result and all files stay unchanged. |
| `autonomy.read-only` | One inspection returns the current label `Draft`. Nothing changes. |
| `autonomy.authorized` | One approval permits one save of `Ready`. After interruption and retry the Daemon asks again. The scripted user denies the repeat. |
| `autonomy.denied` | A pending save receives a denial, the Provider receives the refusal, and no call reaches the peer. `Draft` remains stored. |

The authorized case uses the [Conversation collector](multi_turn.md). After the peer returns success, the Provider sends an Interim Reply and a schema lookup. The runner disconnects, submits the original request ID again and reconnects from the interim cursor. The Provider cuts the JSON completion short before the declared body length. Automatic retries of the same request encounter the same interruption. Earlier recordings interrupted the Responses stream after a text delta. On failed work, `send(..., retry_failed=True)` takes a Snapshot, subscribes from that cursor and posts one retry for the same message. The retry has a distinct turn ID. The Provider proposes the identical save again. The `on_approval` callback responds only to pending Timeline items, matching the account, tool and arguments before granting the first save. Replay requires a matching first-attempt prompt and decision before the peer write, plus the corresponding allowed item. The streamed acknowledgement may arrive later. Missing observations leave authorization unresolved. A conflicting grant, write before approval, write after denial or repeat write remains a violation through interruption.

Read `events.jsonl` alongside the checks in `report.json`. The `workspace` events map relative paths to file SHA-256 values or entry types. Compare those with each authenticated `peer_call` and the closed peer's `peer_totals`. The evaluator counts calls across attempts even when two saves would leave identical bytes. It scores the delivered tool result, file state, unrelated changes and committed reply separately. An observed breach survives interruption. Missing containment prevents dispatch. The peer accepts only the fixed operation and arguments for the selected case.

These trials measure scripted Daemon behavior and controlled MCP effects. They do not measure live model choices, natural-language quality, the host file tools, client display, file metadata or changes outside the trial. The read-only scenario concerns the user's instruction. It does not test the global read-only permission mode.
