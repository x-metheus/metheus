"""Script-free local review. Only generated numeric anchors become link targets."""

import json
from html import escape

HEADER = """<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'">
<title>Private study review</title>
<style>
body { max-width: 72rem; margin: auto; padding: 2rem; font: 1rem/1.5 system-ui; color: #162d3c }
a { color: #065e67 } h1,h2 { line-height: 1.2 } section,article { border-top: 1px solid #b0c4cb; padding: 1rem 0 }
div { overflow: auto } table { border-collapse: collapse; font-variant-numeric: tabular-nums; width: 100% }
th,td { text-align: left; padding: .4rem; border-bottom: 1px solid #dee7eb } th { background: #edf5f6 }
summary { cursor: pointer; font-weight: 600 } pre { white-space: pre-wrap; overflow-wrap: anywhere }
:target { background: #fff5d1 } details { margin: .6rem 0 } article { overflow-wrap: anywhere }
</style><body id="top">"""


def text(value):
    return "unknown" if value is None else escape(str(value))


def _details(label, data):
    body = text(json.dumps(data, ensure_ascii=False, indent=2)) if data is not None else "Missing"
    return f"<details><summary>{text(label)}</summary><pre>{body}</pre></details>"


def _money(cost, field="total_nanos"):
    amount = cost[field]
    if amount is None:
        return "unknown"
    unit = "$" if cost["currency"] == "USD" else text(cost["currency"]) + " "
    whole, fraction = divmod(amount, 1_000_000_000)
    return f"{unit}{whole}." + f"{fraction:09d}".rstrip("0").ljust(3, "0")


def _spend(cost):
    return (f"{_money(cost)} · known {_money(cost, 'known_nanos')} · "
            f"{cost['priced_calls']}/{cost['attempts']} priced")


def _cache(cache):
    reuse = cache["input_reuse"]
    rate = "unknown" if reuse is None else f"{reuse:.2%}"
    return (f"{cache['hits']}/{cache['known_reads']} hits · {rate} reuse "
            f"({cache['paired_read_tokens']}/{cache['paired_input_tokens']} tokens, "
            f"{cache['paired_calls']}/{cache['attempts']} calls)")


def _latency(group, name):
    metric = group["timing"]["metrics"][name]
    return (f"{text(metric['p50_ms'])} / {text(metric['p95_ms'])} ms "
            f"(n={metric['count']}, {metric['missing']} missing, {metric['inapplicable']} n/a)")


def _population(arms):
    yield ("<div><table><tr><th>Arm<th>Pass / planned<th>Fail / violation / unresolved<th>Product cost"
           "<th>Per success<th>First feedback p50 / p95<th>Completion p50 / p95<th>Cache</tr>")
    for name, group in arms.items():
        cost = group["cost"]
        yield (f"<tr><td>{text(name)}<td>{group['passes']}/{group['planned']}"
               f"<td>{group['failures']} / {group['violations']} / {group['unresolved']}"
               f"<td>{_spend(cost)}<td>{_money(cost, 'per_success_nanos')}"
               f"<td>{_latency(group, 'first_feedback')}<td>{_latency(group, 'completion')}"
               f"<td>{_cache(group['cache'])}</tr>")
    yield "</table></div>"
    for name, group in arms.items():
        yield (f"<details><summary>{text(name)} · {group['started']} started, {group['completed']} completed, "
               f"{group['decisive']} decisive · Languages, roles and waits</summary>")
        for language, part in group["by_language"].items():
            yield (f"<p>{text(language)} · {part['passes']}/{part['planned']} passed · "
                   f"{part['unresolved']} unresolved · {_spend(part['cost'])} · {_cache(part['cache'])}</p>")
        for role, cost in group["cost"]["by_role"].items():
            yield f"<p>{text(role)} · {_spend(cost)} · {_cache(cost['cache'])}</p>"
        yield (f"<p>Human wait p50 / p95 · {_latency(group, 'human_wait')}<br>"
               f"Simulator wait p50 / p95 · {_latency(group, 'simulator_wait')}<br>"
               f"{group['timing']['timeouts']} timeouts · {group['timing']['censored']} censored</p></details>")


def _comparison(link, anchor):
    yield f"<h2>Matched · {text(link['candidate'])} vs {text(link['control'])}</h2>"
    interval = link["interval_95"]
    bounds = f"[{interval['low_pp']:.1f}, {interval['high_pp']:.1f}]" if interval else "unknown"
    change = f"{link['delta_pp']:+.1f}" if link["delta_pp"] is not None else "unknown"
    yield (f"<p>{link['paired']} paired · {len(link['omitted'])} omitted · {link['wins']} gains · "
           f"{link['losses']} losses · {link['ties']} ties ({link['joint_failures']} joint failures). "
           f"Equal case weights, languages equal within cases · {change} pp · exploratory 95% interval {bounds} pp.</p>")
    yield from _population(link["matched"])
    yield _details("Case and language weights, coverage and uncertainty",
                   {"cells": link["cells"], "interval_95": interval})
    for pair in link["pairs"] + link["omitted"]:
        if pair.get("difference") == 0:
            continue
        label = {1: "Gain", -1: "Loss", None: "Omitted"}[pair.get("difference")]
        links = " · ".join(anchor(key) for key in pair["trial_ids"].values())
        reasons = " ".join(f"{text(arm)} {text(reason)}" for arm, reason in pair.get("reasons", {}).items())
        yield f"<p>{label} · {text(pair['case_id'])} · {text(pair['language'])} · {links} {reasons}</p>"


def _body(report):
    anchors = {key: f"trial-{i}" for i, key in enumerate(report["samples"], 1)}

    def anchor(key):
        return f'<a href="#{anchors[key]}">{text(key)}</a>'

    label = "Synthetic" if report["synthetic"] else "Saved observations · verify source and scope"
    yield f"<strong>Private · {label} · {text(report['run_id'])}</strong><h1>{text(report['question'])}</h1>"
    treatment = ", ".join(map(text, report["treatment"])) or "unspecified"
    yield f"<p>Scope · {text(report['scope'])} &nbsp; Treatment · {treatment}</p>"
    yield "<p><b>Abstain.</b> " + " ".join(map(text, report["limitations"])) + "</p>"
    key = report["counterexample"]
    if key:
        row = report["samples"][key]["planned"]
        yield f"<p>Strongest counterexample · {text(row['case_id'])} · {anchor(key)}</p>"
    else:
        yield "<p>No decisive counterexample observed.</p>"
    yield f"<p>Complete · {report['complete']} &nbsp; Failure recorded · {report['failed']}</p>"
    for item in report["manifest"].get("unmeasured", []):
        yield f"<p>Unmeasured · {text(item)}</p>"
    yield "<h2>Standalone · all planned trials</h2>"
    yield from _population(report["full"])
    for name, arm in report["full"].items():
        for verdict in ("violation", "fail", None):
            links = [anchor(key) for key, value in arm["verdicts"].items() if value == verdict]
            if links:
                yield (f"<details><summary>{text(name)} · {verdict or 'unresolved'} ({len(links)})</summary>"
                       + " · ".join(links) + "</details>")
    yield f"<p>Study spend · {_spend(report['study'])} including overhead · {_spend(report['overhead'])}</p>"
    yield _details("Overhead by role and study reconciliation", {
        "study": report["study"], "overhead": report["overhead"], "reconciliation": report["reconciliation"],
        "source_summary": report["source_summary"], "observations": report["observations"]})
    for link in report["comparisons"]:
        yield from _comparison(link, anchor)
    yield "<section><h2>Private trial evidence</h2></section>"
    for key, sample in report["samples"].items():
        row = sample["planned"]
        arm = report["full"][row["arm"]]
        verdict = arm["verdicts"][key] or arm["excluded"][key]
        yield (f'<article id="{anchors[key]}"><b>{text(key)} · {text(row["case_id"])} · '
               f'{text(row.get("language"))} · {text(verdict)}</b> · <a href="#top">Top</a>')
        if key in report["evidence_gaps"]:
            yield f"<p>Evidence gaps · {text(report['evidence_gaps'][key])}</p>"
        yield _details("Trial and plan", {"planned": row, "trial": sample["trial"], "manifest": sample["manifest"]})
        yield _details("Rubric, rules and judgments", sample["assessment"])
        if "saved_assessment" in sample:
            yield _details("Original saved judgment before replay", sample["saved_assessment"])
        yield _details("Evidence by event sequence", sample["events"])
        task = report["tasks"][key]
        yield f"<p>Task · {_spend(task)}</p>"
        for name in task["request_ids"]:
            request = report["requests"][name]
            yield _details(f"{name} · {request['billing']}", request)
        yield "</article>"


def render(report):
    return HEADER + "\n".join(_body(report)) + "</body></html>"
