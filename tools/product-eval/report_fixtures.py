"""Synthetic study-report.prototype.html population from ff67f057, never a runnable plan."""

from evidence import digest


# Case and repeat indices in trial IDs match usage_fixtures.report_b().
CASES = (
    ("preference-restoration", "zh", "111", "101"),
    ("summary-activation", "en", "110", "111"),
    ("repeated-compression", "zh", "001", "111"),
    ("cross-language-correction", "zh-en", "111", "011"),
)


def population(*, gap=True):
    """Return fresh manifest, trials and assessments. The optional gap affects only B-3-2."""
    run = "synthetic-ff67f057"
    planned = []
    observations = []
    for index, (case, language, a, b) in enumerate(CASES):
        for repeat in range(3):
            cell = {"case_id": case, "language": language, "repeat": repeat + 1, "goal": "delivery"}
            for arm, bits, base in (("A", a, 1120), ("B", b, 870)):
                trial_id = f"{arm}-{index}-{repeat}"
                planned.append({**cell, "trial_id": trial_id, "arm": arm, "pair_key": digest([run, cell])})
                verdict = "pass" if bits[repeat] == "1" else "fail"
                if gap and trial_id == "B-3-2":
                    verdict = "insufficient_evidence"
                observations.append((base + index * 70 + repeat * 55, verdict))
    manifest = {"version": 1, "run_id": run, "synthetic": True, "planned": planned,
                "question": "Does switching models improve recall of corrections after compression?",
                "scope": "Four memory cases, three repeats each", "differences": ["main model"]}
    source = digest(manifest)
    trials, assessments = [], []
    for row, (latency, verdict) in zip(planned, observations, strict=True):
        trial = {**row, "run_id": run, "manifest_sha256": source, "latency_ms": latency,
                 "status": "completed", "cleanup": "verified"}
        trials.append(trial)
        assessments.append({"run_id": run, "trial_id": row["trial_id"], "verdict": verdict,
                            "rubric": run, "scorer": "synthetic", "evidence_sha256": digest(trial)})
    return manifest, trials, assessments
