# Prepared Observation activation

Run with a local Daemon and a fresh output path outside the checkout. This case uses only synthetic text, disposable Daemon Homes and a loopback Provider.

```sh
python3 -B tools/product-eval/case.py run --case compression.activation --out "$HOME/activation-run"
python3 -B tools/product-eval/case.py report --run "$HOME/activation-run"
```

The case groups 21 single-commit turns into 11 isolated scenarios. `events.jsonl` gives each event a scenario and sequence number. `report.json` links the mechanical checks to those sequences. Replay requires no Daemon. The existing `workload.py` small-text run remains independent.

## Policy boundary

The seven single-turn scenarios advertise a 200,000-token window and a 4,096-token output limit. `boundary` records the output reserve requested on the wire, advertised limits, explicit overrides, safety margin, derived input and logged runtime policy. The pinned formula subtracts `min(floor(L / 8), 8192)` from the lesser of advertised input L and window minus reserve, with a floor of zero. Direct observation of this policy input remains unavailable. The runtime `history_budget` is remaining capacity after overhead.

| Advertised input | Derived input | Defaults, raw / batch / tail | Fixed, raw / batch / tail | Only raw set to 60,000 |
| --- | --- | --- | --- | --- |
| 158,191 | 149,999 | 16,000 / 3,200 / 3,200 | 60,000 / 16,000 / 12,000 | — |
| 158,192 | 150,000 | 60,000 / 16,000 / 12,000 | 60,000 / 16,000 / 12,000 | 60,000 / 12,000 / 12,000 |
| 158,193 | 150,001 | 60,000 / 16,000 / 12,000 | 60,000 / 16,000 / 12,000 | — |

All seven expect a Reflection threshold of 12,000. Fixed scenarios explicitly set all four thresholds.

## Ledger scenarios

- `normal` stages the first prefix, checks that turn 003 still sees raw history, then checks inclusion and retained tail on turn 004.
- `slow` and `failed` hold an Observer across submission of turn 003 above the 120% raw backstop. Both require a logged wait. Only `slow` expects an injected summary. `failed` injects a Provider error and requires the full raw history on dispatch.
- `pressure` reduces the scripted input limit and adds request overhead. On turn 004 the estimated raw history exceeds remaining capacity while below the raw threshold. The staged prefix must appear and the recent entries must remain raw.

These markers test projection mechanics. They establish no live quality, billing or latency improvement.

## Reusing the observations

`memory_observations.py` provides `boundary_configurations`, `model_budget`, `measurements`, `committed_history`, `observation_snapshot`, `wait_prepared` and `MemoryRequests`. Pin the module in the case's `INPUTS`. Pass a scenario-scoped recorder to `MemoryRequests`, pass that instance as `observe_request` to `offline.session`, then call `finish()` after session shutdown. Supply the scripted model names when switching. `metadata` maps model IDs to limits and `policy` maps only the explicit overrides. The default session selects `scripted-model`.

- `memory_request` records the actual request at the loopback peer. `request_id` is local to the scenario. `raw` and `observations` count synthetic source markers. `ranges` are exclusive after ID and inclusive through ID. Compare these against `ledger.sources` and `prepared` before claiming activation. `observation_snapshot` uses a read-only connection to the disposable fixture database for the selected Bot. It retains ranges, state, marker counts and text digests.
- `ledger.runtime` follows the serial turns in order. `raw_tokens` estimates each plain-text message before projection. `raw_history_bytes` and `log_bytes` measure the projected request. The wire estimate includes serialized JSON framing. Provider usage remains unknown.
- Each delayed Observer or Reflector history binds a fresh UDP receiver on `127.0.0.1`. The fixture passes its port as `METHEUS_AGENT_MEMORY_WAIT_PORT` only to that Daemon. When memory preparation waits, the Daemon sends a nonblocking JSON notification with the Bot ID, one-based turn number and worker flags. The scripted worker waits for its own Bot, turn and role. Each pressure turn contains one main call. A missing signal is a runner error after the worker drains. The `memory_wait` observation synchronizes the fixture. Scoring still checks actual timing, logged wait and dispatch contents independently.
- `submit`, `memory_request` and `provider_finish` carry monotonic seconds from the same scenario origin. Finish events are collected after shutdown. Compare their timestamps for overlap. A missing finish is unknown. Internal worker start and end, exact wait interval and trigger attribution are unavailable. The reported pressure comparison uses estimated occupancy and the logged history budget.
