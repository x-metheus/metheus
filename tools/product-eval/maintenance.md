# Maintaining public regression cases offline

Follow the [approved maintenance decision](https://github.com/x-metheus/metheus/issues/463#issuecomment-7693730077). Run from the repository root with Python and a public catalog only.

```sh
python3 -B tools/product-eval/catalog.py list
python3 -B tools/product-eval/catalog.py validate
python3 -B -m unittest discover -s tools/product-eval -p test_regressions.py
```

## Reconstruct a problem

1. Start with feedback explicitly supplied for this purpose. Keep the original out of the repository, Issues, command arguments and test output. Never import logs or collect conversations. Omit anything that cannot be reconstructed safely.
2. Search `list` for related behavior, including previous revisions, and check ongoing work. Reuse adequate coverage. Write down the distinct failure a new contrast detects. Verify the applicable approved rule with the owner when its scope is unclear.
3. Author the shortest **synthetic** interaction that preserves decisive facts, ambiguity, tone, corrections, languages and turn order. In [the worked test](test_regressions.py), a speaker asks for an informal apology in English and then anxiously asks whether it sounds cold. The short follow-up tests a return to Chinese. Only the initial request enters `bot_input()`.
4. Review the entire example for secrets, personal details and identifying combinations, paths, attachments and tool payloads. Check authorization, redistribution terms and attribution. The validator rejects unknown fields and some recognizable private patterns. It cannot detect every secret, verify the meaning of a paraphrase or perform a license review.

## Append a public definition

Keep the schema 1 Core inventory and existing pins. For the first regression, change the **manifest** schema to `2` and add a `regressions` list. Each entry has `id`, `owner` (responsible for case, rubric, script and fixture), `capabilities`, `contrast` and an ordered `history`. The suite is Extended. A different behavioral goal gets a new linked ID. Preserve replaced IDs.

Use the same four versioned JSON files and `revisions` pins as [the Core example](catalog/manifest.json). Give each changed part a fresh version and SHA-256 of its exact bytes. Keep the old files and reuse unchanged pins. Set the case `source` to a safe attribution key and `expectation` to an approved issue reference (`#123` or a project issue URL) or a commit-pinned project specification URL. Keep enough information under authorized control to resolve the key. Check both duplicate interactions and semantic overlap, including translations. The automated check covers IDs, normalized contrast titles and repeated interactions.

Each history record includes `state` and a public `reason`. See [the synthetic fixture](test_regressions.py) for complete records. Its example review references are fictitious.

| State | Required review information |
| --- | --- |
| Candidate | Start every revision here. Include `revision`, `related` case ID, `privacy` set to `reviewed-synthetic`, `origin` and `rights`. Explain the distinct failure. Use `supplied-feedback` with `authorized-reconstruction`, `synthetic-contrast` with `original`, or `public-adaptation` with `redistribution-reviewed` and a `license` reference. |
| Active | Cite the matching expectation in `approval`. Name the `reviewer`, `verification` evidence and `change` from the table below. Check the reconstruction against the authorized report and verify mechanics offline. |
| Quarantined | Identify the case or environment defect, `repair_owner` and actionable `follow_up`. Coverage stays missing until repair. Preserve product findings separately. |
| Deprecated | Link a different `replacement` ID and explain the transition. A replacement may still be planned. |
| Retired | After deprecation, cite the explicit `owner_approval` and rationale. Retain history and prior measurements. |

| `change` when activating | Authority |
| --- | --- |
| `approved-coverage`, `repair` | Reuse approval within its scope. For a repair cite evidence of the defect and the unchanged standard, including both directions of any judgment changes and evidence gaps. |
| `new-behavior`, `weaker-criteria`, `accept-regression` | Also supply `owner_approval` citing the decision covering this change. A previously recorded explicit decision suffices. |

`list` shows pending changes, removed and added rules by category, replacements and gaps. A removed rule, including a demotion, or a change to the expectation, intent, alternatives, evidence, stopping conditions or impact tags flags the revision for owner review. Review indirect changes in scripts, fixtures, languages, tolerances and coverage by hand. The checker verifies reference syntax and consistency offline. The reviewer must verify who approved what. A failed evaluation grants no authority to waive a rule.

Append a new Candidate after Active or Quarantined for changed inputs. A quarantine repair with unchanged inputs can return directly to Active. Activation authorizes no execution. `validate` and `load_case` are authoring interfaces that include historical and inactive definitions. Filter `list` for Active before planning selection. Live behavior remains unmeasured.

Compare against a retained trusted public catalog directory to reject deletion, repinning or edits to prior history. Without a baseline the validator checks only the supplied snapshot.

```sh
python3 -B tools/product-eval/catalog.py validate --baseline "$PRIOR_PUBLIC_CATALOG"
python3 -B tools/product-eval/catalog.py validate --case memory.reply-language.temporary-override --revision 1
```

## Owner-only Holdout

Keep independent cases in an access-controlled directory outside the checkout and unavailable to developers and routine jobs. The public CLI never searches for it. Only the owner calls `catalog.holdout_summary(private_directory)` locally with a `Path`. Share only the aggregate counts.

Keep an append-only `holdout.json` with schema `1` and ordered `events` under owner control. Admission records contain the usual `pins` for a fresh ID at revision 1, an `independence_review` reference and `replaces` set to null. Check that situations and phrasing are independent. When revealed, append a record containing only `exposed` set to that private ID. It immediately leaves the unseen count. Replenish with another independently reviewed admission naming that ID in `replaces`. Keep the exposed files and record. A renamed copy of a known interaction cannot replenish coverage. Preserve prior snapshots privately to audit the history. No Holdout material belongs in a public contrast.
