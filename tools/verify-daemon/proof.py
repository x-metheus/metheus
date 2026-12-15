"""Retain and recheck private PR evidence without its original target directory."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import verify


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def create(root):
    if root.resolve().is_relative_to(verify.ROOT):
        raise ValueError('Choose a new private evidence directory outside the checkout')
    root.mkdir(mode=0o700)


def inventory(root):
    files = {}
    for path in root.rglob('*'):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise ValueError(f'Unexpected link or special file: {path}')
        if path.is_file() and path != root / 'evidence.json':
            files[path.relative_to(root).as_posix()] = digest(path)
    return files


def identities(folder, summary, runs, trials):
    controls = {f'cross.delegation.{key}': value for key, value in summary['delegation'].items()}
    for name, case in {**summary['cases'], **summary['historical'], **controls}.items():
        trial, = read(folder / name / 'manifest.json')['planned']
        for key, seen in ((case['run_id'], runs), (trial['trial_id'], trials)):
            if not key or key in seen:
                raise ValueError(f'Missing or duplicate identity in {name}')
            seen.add(key)


def verify_stages(directory, revision, *, loopback):
    report = read(directory / 'summary.json')
    if (report['plan'] != 'pr' or report['status'] != 'passed' or report['dirty'] is not False
            or report['end_dirty'] is not False or report['revision'] != revision or report['end_revision'] != revision):
        raise ValueError(f'Expected a clean passing PR report for {revision}')
    stages = report['checks']
    required = {'build-eval-daemon', 'eval-offline'} if loopback else verify.required_stages('pr')
    if not required <= stages.keys():
        raise ValueError(f'Missing verification stages: {sorted(required - stages.keys())}')
    for name, result in stages.items():
        if (name not in required | {'release-install', 'desktop-install'} or result.get('reused')
                or result['status'] != 'passed' or result['exit_code'] != 0 or result['log'] != f'{name}.log'):
            raise ValueError(f'Invalid or incomplete stage: {name}')
        log = directory / result['log']
        if not log.is_file() or ('log_sha256' in result and digest(log) != result['log_sha256']):
            raise ValueError(f'Missing or altered log: {name}')
        if name in ('test-workspace', 'test-daemon-recovery', 'eval-check') or name.endswith('-tests'):
            counts = verify.log_counts(log, name)
            if (not counts['passed'] or counts['failed'] or counts.get('reason')
                    or any(result[key] != value for key, value in counts.items())):
                raise ValueError(f'Invalid test counts: {name}')
    offline = stages['eval-offline']
    if offline['artifact'] != stages['build-eval-daemon']['artifact']:
        raise ValueError('Offline replay used another build')
    if not loopback and 'preflight' in report and stages['eval-check'].get('artifact') != offline['artifact']:
        raise ValueError('Evaluation tools used another build')
    return offline


def audit(root, studies):
    sys.path.insert(0, str(verify.ROOT / 'tools/product-eval'))
    try:
        return replay(root, studies)
    finally:
        sys.path.pop(0)


def replay(root, studies):
    import suite
    revision, dirty = verify.checkout()
    if dirty:
        raise ValueError('Recheck from the clean verified commit')
    runs, trials = set(), set()
    populations = []
    for name in ('pr', 'loopback'):
        directory = root / name
        stage = verify_stages(directory, revision, loopback=name == 'loopback')
        folder, = (root if name == 'pr' else directory).glob('metheus-offline-*')
        report = folder / 'summary.json'
        summary = read(report)
        daemon = stage['artifact']['sha256']
        if (digest(report) != stage['sha256'] or stage['revision'] != revision
                or stage['baseline'] != summary['baseline'] or stage['issue'] != summary['issue']
                or not suite.verified(folder, summary, daemon=daemon, baseline=stage['baseline'], issue=stage['issue'])):
            raise ValueError(f'Invalid {name} evidence')
        identities(folder, summary, runs, trials)
        populations.append(dict(daemon=daemon, **{k: summary[k] for k in (
            'baseline', 'issue', 'covered', 'checks', 'criteria', 'excluded', 'live')}))
    if populations[0] != populations[1]:
        raise ValueError('The two offline populations have different inputs or coverage')
    result = dict(revision=revision, runs=len(runs), trials=len(trials), per_run=populations[0])
    if studies:
        import acceptance_audit
        result['synthetic'] = acceptance_audit.reconcile(root / 'studies', revision, populations[0]['daemon'])
    if verify.checkout() != (revision, False):
        raise ValueError('Checkout changed while auditing evidence')
    return result


def seal(root, studies):
    index = root / 'evidence.json'
    files = inventory(root)
    summary = audit(root, studies)
    if files != inventory(root):
        raise ValueError('Evidence changed during replay')
    with index.open('x', encoding='utf-8') as output:
        json.dump(dict(version=1, files=files, summary=summary), output, indent=2, sort_keys=True)
    for path in root.rglob('*'):
        path.chmod(0o500 if path.is_dir() else 0o400)
    root.chmod(0o500)
    return digest(index)


def check(root, expected=None):
    path = root / 'evidence.json'
    if path.is_symlink() or (expected is not None and digest(path) != expected):
        raise ValueError('Evidence index digest mismatch')
    index = read(path)
    if index['version'] != 1 or inventory(root) != index['files']:
        raise ValueError('Evidence inventory or digest mismatch')
    if audit(root, 'synthetic' in index['summary']) != index['summary']:
        raise ValueError('Replayed results differ from the index')
    return index['summary']


def finish(root, directory, code, studies):
    import loopback
    shutil.copytree(directory, root / 'pr')
    if code:
        return code
    loopback.run(root / 'loopback')
    if studies:
        artifact = read(directory / 'summary.json')['checks']['build-eval-daemon']['artifact']
        binary = Path(artifact['path'])
        if digest(binary) != artifact['sha256']:
            raise ValueError('Daemon changed before synthetic acceptance')
        with (root / 'studies.log').open('x') as log:
            subprocess.run([sys.executable, '-BS', 'tools/product-eval/test_study_acceptance.py',
                            '--out', str(root / 'studies')], check=True, cwd=verify.ROOT,
                           env=dict(os.environ, METHEUS_EVAL_DAEMON=str(binary)), stdout=log, stderr=subprocess.STDOUT)
    print('Evidence SHA-256:', seal(root, studies))
    return 0


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    parser.add_argument('--sha256', help='Trusted digest recorded separately when the archive was sealed')
    args = parser.parse_args()
    try:
        print(json.dumps(check(args.directory.resolve(), args.sha256), indent=2))
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
