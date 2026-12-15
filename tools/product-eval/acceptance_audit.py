"""Reconcile the explicit synthetic acceptance run against its independent peer arrivals."""

from contextlib import closing
import json
import sqlite3

import plan
import study_report

ACTIVATIONS = {'core', 'memory', 'actor', 'tools', 'grader', 'language', 'missing_usage', 'stall', 'exhausted'}


def read(path):
    return json.loads(path.read_bytes())


def verify_sessions(sessions, saved):
    if sessions != saved or len({row['home'] for row in sessions}) != len(sessions):
        raise ValueError('Session inventory differs from the saved ledger or contains duplicates')


def peer_price(arrival):
    # The independent peer tariff bills per started four bytes in billionths of a dollar.
    return 1000 * ((arrival['input_bytes'] + 3) // 4) + 4000 * ((arrival['output_bytes'] + 3) // 4)


def charges(name, summary, peer, attempts, seen):
    ledger = {row['attempt_id']: row for row in attempts}
    if (summary['missing_attempt_evidence'] or set(summary['received']) != ledger.keys()
            or not len(peer) == len(ledger) == len(attempts) == len(summary['received']) == summary['resources']['requests']):
        raise ValueError(f'{name}: incomplete attempt accounting')
    paid = held = 0
    for arrival in peer:
        key = arrival['attempt_id']
        attempt = ledger.get(key)
        if (key in seen or not attempt or 'received_ns' not in attempt or attempt['evidence'] != 'saved'
                or any(attempt[k] != arrival[k] for k in ('role', 'trial_id'))):
            raise ValueError(f'{name}: conflicting or duplicate arrival {key}')
        seen.add(key)
        if name in ('missing_usage', 'stall'):
            if attempt['status'] != 'unresolved' or len(peer) != 1:
                raise ValueError(f'{name}: expected one retained reservation')
            held += attempt['spend_nanos']
        else:
            price = peer_price(arrival)
            if attempt['status'] != 'settled' or attempt['charge_nanos'] != price:
                raise ValueError(f'{name}: settlement mismatch for {key}')
            paid += price
    if (paid, held) != (summary['settled_nanos'], summary['unresolved_nanos']):
        raise ValueError(f'{name}: totals differ from peer accounting')
    return paid, held


def reconcile(root, revision, daemon):
    acceptance = read(root / 'acceptance.json')
    if acceptance != dict(issue=526, revision=revision, synthetic=True, tests=7, successful=True):
        raise ValueError('Expected seven successful synthetic acceptance tests at the verified commit')
    if {path.parent.name for path in root.glob('*/study.db')} != ACTIVATIONS:
        raise ValueError('Unexpected synthetic activation inventory')
    seen = set()
    paid = held = reclaimed = 0
    for name in sorted(ACTIVATIONS):
        folder = root / name
        activation = read(folder / 'activation.json')
        manifest = read(folder / 'plan.json')
        sha = plan.frozen_digest(manifest, expected_sha256=activation['study_sha256'])
        if activation['daemon_sha256'] != (None if name == 'grader' else daemon):
            raise ValueError(f'{name}: wrong Daemon')
        uri = (folder / 'study.db').as_uri() + '?mode=ro&immutable=1'
        with closing(sqlite3.connect(uri, uri=True)) as db:
            if (db.execute('PRAGMA integrity_check').fetchall() != [('ok',)]
                    or db.execute('SELECT manifest_sha256 FROM study').fetchall() != [(sha,)]):
                raise ValueError(f'{name}: invalid study ledger')
            attempts = [json.loads(row) for row, in db.execute('SELECT record FROM attempts ORDER BY rowid')]
            sessions = [json.loads(row) for row, in db.execute('SELECT record FROM sessions ORDER BY rowid')]
        for session in sessions:
            if session['cleanup'] != 'reclaimed' or (folder / session['home']).exists():
                raise ValueError(f'{name}: incomplete session cleanup')
            reclaimed += 1
        summary = read(folder / 'summary.json')
        if name == 'grader':
            ledger = read(folder / 'acceptance-ledger.json')
        else:
            inputs = study_report.load_inputs(folder / 'study.json')
            ledger = inputs['ledger']
            if inputs['manifest'] != manifest or inputs['summary'] != summary:
                raise ValueError(f'{name}: saved report differs from summary or plan')
        verify_sessions(sessions, ledger['sessions'])
        if ledger['attempts'] != attempts or ledger['manifest_sha256'] != sha:
            raise ValueError(f'{name}: saved ledger differs from database')
        settled, reserved = charges(name, summary, read(root / f'{name}-peer.json'), attempts, seen)
        paid += settled
        held += reserved
    return dict(activations=len(ACTIVATIONS), requests=len(seen), settled_nanos=paid,
                unresolved_nanos=held, reclaimed_sessions=reclaimed)
