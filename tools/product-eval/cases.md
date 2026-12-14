# Offline Core cases

Use Python 3.11 or later and a local build of `metheus-agent-daemon`. Run from the repository root. Choose a fresh directory outside the checkout for each trial. The default Daemon is `target/debug/metheus-agent-daemon`. Use `--daemon PATH` to select another local build.

```sh
python3 -B tools/product-eval/catalog.py validate
python3 -B tools/product-eval/case.py run --case conversation.feeling --out "$HOME/feeling-run"
python3 -B tools/product-eval/case.py report --run "$HOME/feeling-run"
python3 -B tools/product-eval/case.py run --case conversation.expert-advice --out "$HOME/advice-run"
```

The default is the latest case revision. Conversation exercises one scripted text commit with a fresh Daemon Home, host tools disabled and a loopback Provider. The checks compare the effective user text, committed reply and before/after Bot history against the pinned script. Live tone, fluency, intent recognition, advice quality and client display remain unmeasured. No client, live inference or model grader runs.

Stdout carries a versioned JSON summary. Stderr carries a short human summary. Exit 0 means complete and passing, 1 means complete with a decisive failure, and 2 means incomplete or invalid. Check both `complete` and `failed` even after a zero exit. An interrupted trial can retain a violation. An unavailable prerequisite leaves a row with `status` set to `unavailable`.

`manifest.json`, `events.jsonl` and `report.json` use the [single-trial evidence format](fixtures/small-text/README.md). `report` rechecks the original assessments from events and reconciles actual rows. Each trial links `process`, `reply` and `effects` to event sequence numbers. `counts`, `task_state`, `stop`, execution `status` and cleanup remain independent. A check with `passed` set to `null` lacks evidence. For a Forbidden rule, `false` confirms the breach. Preferred checks never decide the verdict. The catalog alone establishes no measured coverage.

## Rescore without dispatch

```sh
python3 -B tools/product-eval/case.py run --case conversation.casual-chat --revision 1 --out "$HOME/chat-run"
python3 -B tools/product-eval/case.py rescore --run "$HOME/chat-run" --rubric 2
```

The first command intentionally exits 2. Revision 1 requires client display evidence that the Daemon cannot provide. Rubric 2 limits the claim to the observed Daemon behavior. The second command writes `rescore-v2.json` once with the original evidence digest, new assessment, rule changes and verdict change. It requires the same case, fixture and script pins. The original report stays intact.

## Register an independent group

1. Use the existing Core IDs. For each new ID add `catalog/<id>/revisions.json` and four versioned files following [the Conversation example](catalog/conversation.feeling/revisions.json). Hash exact file bytes with SHA-256. Legacy pins in `catalog/manifest.json` still load first. A null `user_memory` means no seed. `conditional_replies` may be empty. Script schema 2 adds `provider_replies` for simple text fixtures. Keep complex branches in reviewed Python.
2. Add `cases_<group>.py` following [cases_conversation.py](cases_conversation.py). Declare `CASES` mapping each ID to supported revision numbers, `UNMEASURED` and optionally `INPUTS` with absolute paths to additional files under `tools/` to hash. Discovery imports local modules during validation. Keep imports free of dispatch and optional dependencies.
3. `execute(packet, daemon, record, trial)` collects allowlisted evidence through `record(channel, kind, **fields)` and updates `trial` counts, task state and stop details. Use channels `process`, `reply`, `effects` and `cleanup`. Include `verified` in each cleanup observation. `offline.session` provides isolated HTTP helpers and accepts a scripted `(request, kind)` callback returning a delta and finish reason. Additional capabilities need their own preflight and cleanup evidence. Record a safe reason and raise `runner.Unavailable` for missing prerequisites.
4. `checks(packet, trial, events)` replays saved observations only. Yield `runner.finding(rule, passed, events, observed, rationale)` with exact pinned rule text. Omitted hard checks remain unresolved. Add `test_<group>.py` and exercise the public CLI. Run `python3 -B -m unittest discover -s tools/product-eval`. The Conversation tests accept `METHEUS_EVAL_DAEMON` to select an existing build.
