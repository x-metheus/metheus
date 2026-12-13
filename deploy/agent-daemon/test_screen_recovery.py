"""Recover a disconnected controller after display loss at the default screen limit."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import time

from measure_screens import Client, EXCHANGE, docker, run
from test_screens import CRASH, TERMINALS


def recovery(name, connect, pair, protocol, *_):
    client, first, second = [Client(connect, pair(), protocol, side) for side in range(3)]
    client.open()
    with client.stream('controller') as owner:
        client.change(owner.expect('running'), 'takeover')
        original = owner.expect('controlled')
        owner.frame(page=False)

    def reject(grant):
        for action in ('handback', 'input'):
            body = dict(connection=grant['connection'], revision=grant['revision'], action=action)
            if action == 'input':
                body['text'] = 'REJECT'
            client.request(client.path + 'control', 'POST', 409, body)

    with client.stream('controller') as stream:
        paused = stream.expect('paused')
        env, = json.loads(docker('exec', '-u', 'desktop', name, 'python3', '-I', '-c', TERMINALS))
        docker('exec', '-u', 'desktop', '-e', 'XAUTHORITY=' + env['XAUTHORITY'], name, 'python3', '-I', '-c', CRASH)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            state = json.loads(subprocess.check_output(
                ['docker', 'exec', '-i', '-u', 'metheus', name, 'python3', '-I', '-c', EXCHANGE],
                input=json.dumps(dict(version=1, op='probe', bot=client.bot)), text=True, timeout=10))
            if state.get('screen') == 'lost':
                break
        else:
            raise AssertionError('Display loss was not reported')
        client.change(paused, 'takeover')
        failure = stream.expect('failed_to_stop')
        assert failure['reason'] == 'screen_lost'
        first.open()
        with first.stream('watch') as retained:
            retained.frame(page=False)
            second.open()
            with second.stream('watch') as releasable:
                releasable.frame(page=False)
                client.change(failure, 'reopen')
                busy = stream.expect('failed_to_stop')
                assert busy['reason'] == 'screen_limit'
                reject(busy)
            # The viewer's disconnect propagates asynchronously through HTTPS.
            # Each busy response ends that attempt and supplies a fresh revision.
            deadline = time.monotonic() + 10
            while True:
                client.change(busy, 'reopen')
                grant = stream.expect('controlled', 'failed_to_stop')
                if grant['status'] == 'controlled':
                    break
                assert grant['reason'] == 'screen_limit' and time.monotonic() < deadline, grant
                assert grant['revision'] != busy['revision']
                busy = grant
                time.sleep(.1)
            assert grant['controller'] and not grant.get('reason')
            stream.frame(page=False)
            assert first.capabilities()['screen'] == 'active'
            assert second.capabilities()['screen'] == 'idle'
            reject(original)
            reject(busy)
            client.change(grant, 'handback')
            stream.expect('running')
            print('Verified recovery after explicit retry, fresh control frame, stale grants and handback')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('image')
    parser.add_argument('seccomp', type=Path)
    parser.set_defaults(limit=None, seconds=0)
    args = parser.parse_args()
    if not __debug__ or not args.seccomp.is_file():
        parser.error('Enable assertions and supply the Chromium profile')
    with tempfile.TemporaryDirectory(prefix='metheus418-') as tmp:
        run(args, Path(tmp), workload=recovery)
