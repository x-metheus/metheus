"""Inspect verification progress without locking Cargo or changing verification evidence."""

import argparse
import json
from pathlib import Path
import sys

import verify


def live_status(report):
    try:
        with (report.parent / 'running.lock').open('rb') as marker:
            try:
                verify.target_lock.acquire(marker)
            except (BlockingIOError, PermissionError):
                return 'running'
    except FileNotFoundError:
        return 'unknown'
    return 'interrupted'


def inspect(report, revision, dirty, ci=None):
    summary = json.loads(report.read_text(encoding='utf-8'))
    state = summary['status']
    if state == 'running':
        state = live_status(report)
    if state == 'passed' and (not summary['checks'] or any(
            summary['checks'].get(name, {}).get('status') not in ('passed', 'skipped')
            for name in summary.get('stages', summary['checks']))):
        raise ValueError('Missing or contradictory verification stages')
    stages = list(summary.get('stages', summary['checks']))
    if summary['plan'] == 'pr' and state == 'passed':
        missing = verify.required_stages('pr') - summary['checks'].keys()
        if missing or any(row['status'] != 'passed' for row in summary['checks'].values()):
            state = 'incomplete'
            stages.extend(sorted(missing - set(stages)))
    clean = (not dirty and summary['revision'] == revision == summary.get('end_revision')
             and summary['dirty'] is False and summary.get('end_dirty') is False)
    reusable = set()
    if (clean and summary['plan'] == 'pr' and state in ('failed', 'passed', 'incomplete')
            and summary.get('preflight') and verify.latest_report('pr', revision) == report.resolve()):
        reusable = set(verify.resume_checks(report, revision, dirty))
    # CI observations never change a local verdict or become reusable evidence.
    remote = {}
    if ci is not None:
        if ci['headSha'] != summary['revision']:
            raise ValueError('CI snapshot and report must refer to the same commit')
        for check in ci['checkRuns']:
            remote.setdefault(check['name'], []).append({key: check.get(key) for key in ('status', 'url')})
    rows = {}
    for name in stages:
        result = summary['checks'].get(name, {})
        fallback = state if name == summary.get('current') else ('pending' if state == 'running' else 'not-run')
        row = {'status': result.get('status', fallback)}
        for key in ('reason', 'passed', 'failed', 'ignored', 'skipped', 'exit_code', 'reused'):
            if key in result:
                row[key] = result[key]
        if 'log' in result or row['status'] == 'running':
            row['log'] = str(report.parent / result.get('log', f'{name}.log'))
        if name in reusable:
            row['resume_candidate'] = True
        if result.get('ci'):
            row['ci'] = result['ci']
            row['observations'] = remote.get(result['ci'], [])
        rows[name] = row
    return {'report': str(report), 'revision': summary['revision'], 'status': state,
            'plan': summary['plan'], 'clean_match': clean, 'checkout': revision, 'dirty': dirty,
            'pid': summary.get('pid') if state == 'running' else None, 'checks': rows}


def display(status):
    print(f"{status['plan']} {status['revision']}  {status['status']}")
    print(f"Checkout {status['checkout']}  {'dirty' if status['dirty'] else 'clean'}")
    if status['pid']:
        print('Recorded verifier PID', status['pid'])
    elif not status['clean_match']:
        print('Report does not verify the current checkout')
    for name, result in status['checks'].items():
        details = [f'{result[key]} {key}' for key in ('passed', 'failed', 'ignored', 'skipped') if key in result]
        if result.get('reason'):
            details.append(result['reason'])
        if result.get('resume_candidate'):
            details.append('reusable with unchanged environment')
        if result['status'] in ('failed', 'running') and 'log' in result:
            details.append(result['log'])
        print(f"{name:24} {result['status']:12}", '  '.join(details))
        if 'ci' in result:
            for run in result['observations'] or [{'status': 'unconfirmed', 'url': ''}]:
                print('  CI', result['ci'], run['status'], run['url'] or '')
    print(status['report'])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--plan', choices=['pr', 'daemon', 'targets'], default='pr')
    parser.add_argument('--report', type=Path, help='Read a specific summary.json')
    parser.add_argument('--ci-json', type=argparse.FileType('r'), help='PR checks snapshot with headSha and checkRuns, or - for stdin')
    parser.add_argument('--json', action='store_true')
    args = parser.parse_args()
    revision, dirty = verify.checkout()
    root = verify.ROOT / 'target' / f'verify-{args.plan}'
    report = args.report or verify.latest_report(args.plan, revision)
    if report is None:
        report = max(root.glob('*/*/summary.json'), key=lambda path: path.parent.name, default=None)
    if report is None:
        parser.error(f'No {args.plan} verification report found in {root}')
    try:
        status = inspect(report, revision, dirty, json.load(args.ci_json) if args.ci_json else None)
    except (OSError, KeyError, TypeError, ValueError, AttributeError) as error:
        parser.error(f'Cannot read verification status: {error}')
    if args.json:
        print(json.dumps(status, indent=2))
    else:
        display(status)
    return 0


if __name__ == '__main__':
    sys.exit(main())
