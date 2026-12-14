# Repeated compression and smaller context

Run from the checkout with a local Agent Daemon and fresh paths outside the repository. Each trial uses a loopback scripted Provider, synthetic text and disposable Daemon Homes. `report` rechecks the saved evidence without starting a Daemon.

```sh
python3 -B tools/product-eval/case.py run --case compression.repeated --out "$HOME/repeated-run"
python3 -B tools/product-eval/case.py report --run "$HOME/repeated-run"
python3 -B tools/product-eval/case.py run --case compression.smaller-context --out "$HOME/smaller-run"
python3 -B tools/product-eval/case.py report --run "$HOME/smaller-run"
```

## What the checks establish

Each of the five probes gets a fresh history. A private Bot receives a unique marker. The notebook Bot receives a known route, an old station and its correction in Chinese, a future pass, an unrelated color and a recent locker. A driver name remains unstated. Only the final turn asks a question. The checks look for the exact synthetic values and source markers in actual requests, including leaks from the private Bot. They compare every active range with committed message IDs, summary digests and the raw tail. A source marker survives even when its obsolete station value is dropped.

The scripted Observer copies the facts in its input. The Reflector drops the old station when the correction is present. Before that replacement, both historical statements must remain available. The failed worker must leave the old log intact, including both statements. The scripted main reply only acknowledges receipt. These checks measure projection and retention. Live recall, interpretation of dates or relevance, abstention, answer quality, billing and the effect of changing real models remain unmeasured.

| Case | Scripted path | Evidence |
| --- | --- | --- |
| `compression.repeated` | Five eight-turn notebooks plus two seven-turn delayed-worker histories. Each includes one additional private Bot turn, for 61 commits. | Turn 4 stages a Reflection. Restart preserves it. Turn 5 still has the original summaries. Turns 6 and 8 include successive replacements with the same recent raw tail policy. |
| `slow` and `failed` within `compression.repeated` | Hold the first Reflector across submission of turn 7 at the estimated 120% log backstop. Return a summary or a Provider error. | Check request and finish times, the logged wait, retained ranges and next actual dispatch. The error keeps all five original ranges. |
| `compression.smaller-context` | Five nine-turn notebooks and five private turns, for 50 commits. Restart after turn 4. Switch at turn 9 by activating another scripted Provider configuration. | The smaller Reflector receives seven ranges under history pressure. The next main dispatch contains a single reflected prefix and turn 8 stays raw. |

The raw threshold, batch and retained tail are 1,450, 500 and 400 tokens. Repeated compression uses a Reflection threshold of 1,400. The switch fixture starts at 12,000 so the larger model can accumulate an unreflected log. The scripted window and input limit change from 200,000 and 158,191 to 10,000 and 5,400. The output reserve on the wire changes from 4,096 to 2,500. Derived effective input falls from 149,999 to 4,725 and the logged Reflection threshold clamps to 2,362. These two cases have different policies and lengths. They do not isolate the effect of capacity.

## Reusing the evidence

- Use `offline.fixture` with a scoped recorder and [MemoryRequests](activation.md) to obtain `start` and `switch`. Each serial `with start()` uses the same temporary Home. The first creates it and subsequent starts resume its saved configuration. `switch(base, key, model)` selects a model from the advertised fixture metadata. Use a fresh fixture for each independent history. The one-start `offline.session` remains available.
- `cases_compression.notebook(packet, probe, count)` yields the pinned full prefix followed by the question. For matched checkpoint studies, generate the same full history each time and truncate the prefix before appending the single probe. `occurrences` counts only the fixed synthetic labels. `summarize` implements the scripted value policy. Pin these helpers and their inputs in the run manifest.
- `memory_observations.staged_reflection` reads the pending candidate from the disposable database. `injected_summaries` reads plain synthetic sections from the actual system text. The check joins `candidate`, `restart`, `snapshot`, `ledger`, `projection` and `memory_request` by scenario, turn, digest and source range. A prepared candidate alone cannot prove activation.
- The log estimate sums `ceil(UTF-8 bytes / 2) + 12` per injected section body. The lower bound for the next activation adds the pending text without its framing. Compare this estimate with the logged remaining history budget. The internal trigger, exact worker transitions, policy input and wait duration remain unknown. Provider timestamps show request overlap. Wire estimates and missing Provider usage follow [the activation case](activation.md).
