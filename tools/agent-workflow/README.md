# Private task handoff and incremental review

Use one task per integration effort. Run from the checkout whose committed `HEAD` you want to inspect. The tool indexes facts and report locations. The [project workflow](../../docs/agents/workflow.md) governs independent review, verification and merge decisions.

## Start and resume

Choose a lowercase task slug. Pin the merge base and supply the complete requirement ID to title map once, including all child tickets. Use a new task if the scope or base changes.

```sh
handoff() { python3 -B tools/agent-workflow/workflow.py delivery-42 "$@"; }
handoff init "$(git merge-base origin/main HEAD)" <<'JSON'
{"42":"Retry interrupted transfers","43":"Preserve completed transfers"}
JSON
handoff update <<'JSON'
{"owned_resources":["transfer test checkout"],"pending_tasks":["#43 worker"],"owner_decisions":["Keep v1 records"]}
JSON
handoff status
```

`update` replaces only the supplied lists. Send `[]` to clear one after completion or reclamation. `status` shows the pinned base, live head and current evidence per axis and check. A different commit makes an entry `stale` even if its tree matches. `history` returns every event, including previous failures, complete rows and Git object IDs.

Capture each check's full revision when it starts. Record the actual outcome and report path or URL, including failed runs. CI permits an omitted report. A late result for another revision stays in history without hiding a current result.

```sh
verified=$(git rev-parse HEAD)
# Run the chosen checks and inspect their own revision, dirty flags and outcome.
handoff record verification "$verified" passed /private/run-1/summary.json
handoff record ci "$verified" pending
```

## Review and reconcile

Give each independent reviewer the same immutable base, head, requirements and decisions. Keep reports separate. Run `handoff impact standards` and `handoff impact spec` for their respective plans. For each axis, compare the previous review to the new commit and inspect the full base-to-head diff.

- Retrace production callers for `needs_review`. `direct` lists implementation and test changes. `shared` lists affected consumers of changed dependencies. Index a shared path on every row that depends on it.
- A first review, previous findings or any `unclassified` delta requires fresh rows across that axis. Classify every final diff path, including both sides of a rename. List callers, tests and dependencies even outside the diff.
- `reuse_candidates` have unchanged Git entries, including modes. Check the old conclusion and cross-cutting effects before carrying it forward. The tool cannot infer missing dependencies, check reviewer identity or approve the change.

Submit one JSON object per axis on stdin after reconciliation. Use distinct reviewer IDs across axes and a fresh report reference for each run. Replace placeholders with full commit IDs and exact repository-relative paths. An absent role uses `[]`. Each row needs evidence and a conclusion. Set `status` to `clear` or `findings` according to the report.

```sh
handoff review standards <<'JSON'
{
  "base":"<base SHA>", "revision":"<head SHA>",
  "reviewer":"reviewer-a", "report":"/private/standards-1.md", "status":"clear",
  "reconciliation":"Checked the final diff and both transfer entry points.",
  "rows":{
    "42":{"implementation":["retry.py"],"tests":["test_retry.py"],"shared":["store.py"],"conclusion":"Retries retain the transfer ID."},
    "43":{"implementation":["finish.py"],"tests":["test_finish.py"],"shared":["store.py"],"conclusion":"Completion persists before acknowledgement."}
  }
}
JSON
```

On a later review, if only `test_retry.py` changed and the reviewer confirms #43 still holds, submit a **new** report, revision and reconciliation with only #42 in `rows`. Add `"reuse_from":"/private/standards-1.md", "reuse":["43"]` at the top level. Each ID must appear exactly once across `rows` and `reuse`. Repeat independently with `handoff review spec`. Inspect both reports and `handoff status` at the final head. A successful command only records or reads evidence.

## Storage and tests

Events are private JSON files under `$(git rev-parse --git-common-dir)/agent-workflow/<task>/`, shared by linked worktrees and outside tracked content. Use a trusted local Git directory with hard-link support. POSIX requires owner-only directories and files. On Windows use a private user ACL. Keep command output private and detailed evidence in the original reports. Never put secrets in the index. Concurrent writers cannot replace an event. On collision, reread status and retry with the latest facts. Retain the task until handoff and [resource cleanup](../../docs/agents/workspace-lifecycle.md) are complete.

Run `python3 -B -m unittest discover -s tools/agent-workflow` from the repository root.
