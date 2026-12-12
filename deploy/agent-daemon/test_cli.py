"""Shared account checks for the disposable, offline test_work.py image."""

from concurrent.futures import ThreadPoolExecutor
import uuid


# Only installed by this test, and only in a new desktop volume. Generate the
# synthetic credential inside the tool. Never pass it in a command or result.
CLI = '''#!/usr/bin/env python3
import fcntl
import json
import os
from pathlib import Path
import secrets
import sys

def token():
    return 'deskcheck-secret-' + secrets.token_hex()

profile = Path.home() / '.config' / 'deskcheck'
profile.mkdir(parents=True, exist_ok=True)
login = profile / 'login'
setting = profile / 'format'
action = sys.argv[1]
if action == 'login':
    login.write_text(json.dumps(dict(account=sys.argv[2], token=token(), revision=0)))
elif action == 'logout':
    login.unlink()
elif action == 'expire':
    state = json.loads(login.read_text())
    state['expired'] = True
    login.write_text(json.dumps(state))
elif action == 'configure':
    setting.write_text(sys.argv[2])
elif action == 'refresh':
    observed = json.loads(login.read_text())
    with (Path.home() / 'rendezvous').open(sys.argv[2][0]):
        pass
    # Refresh coordination belongs to the CLI. The environment must let both
    # invocations run concurrently and publish the new login to both projects.
    with (profile / 'lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        current = json.loads(login.read_text())
        if current['token'] == observed['token']:
            current.update(token=token(), revision=current['revision'] + 1)
            updated = profile / 'new'
            updated.write_text(json.dumps(current))
            updated.replace(login)
        print(current['account'], 'revision', current['revision'])
elif action in ('status', 'task'):
    if not login.exists():
        sys.exit('Sign in required')
    state = json.loads(login.read_text())
    if state.get('expired'):
        sys.exit('Expired. Sign in required')
    account = state['account']
    if action == 'task':
        print(account, setting.read_text(), Path.cwd().name, os.getenv('TASK', 'fresh'))
    else:
        print(account)
else:
    sys.exit('Unknown command')
'''


def exercise(request, desktop, restart):
    a, b = str(uuid.uuid4()), str(uuid.uuid4())

    def call(bot, op, **fields):
        revision = request('probe', bot)['revision']
        return request(op, bot, revision=revision, **fields)

    def terminal(bot, line):
        # Drive the actual shell through Takeover. Wait for completion in the
        # terminal before handing back, even if the command produces no output.
        assert call(bot, 'open')['screen'] == 'active'
        assert call(bot, 'stop', next_revision=str(uuid.uuid4()))['status'] == 'stopped'
        done = uuid.uuid4().hex
        command = f'{line}; echo $? > ~/{done}\n'
        assert call(bot, 'input', text=command)['status'] == 'delivered'
        status = desktop('timeout', '10', 'sh', '-c',
                         f'until test -s {done}; do sleep .05; done; cat {done}')
        assert status == '0', line
        assert call(bot, 'resume', next_revision=str(uuid.uuid4()))['status'] == 'available'

    def shell(bot, command, expected='', cwd='.', code=0):
        result = call(bot, 'shell', command=command, cwd=cwd)['result']
        assert result == dict(kind='shell', exit_code=code, output=expected)

    assert call(a, 'write', path='deskcheck.py', content=CLI)['result']['kind'] == 'write'
    shell(a, 'install -Dm700 deskcheck.py .local/bin/deskcheck && mkdir -p projects/A projects/B')
    terminal(a, 'cd projects/A && export TASK=invoice && history -a')
    terminal(b, 'cd projects/B && history > history.txt')
    history = call(b, 'read', path='projects/B/history.txt')['result']['content']
    assert 'cd projects/B' in history
    assert 'TASK=invoice' not in history

    shell(a, 'deskcheck status', 'Sign in required\n', code=1)
    terminal(a, 'deskcheck login alex')
    shell(b, 'deskcheck status', 'alex\n', cwd='projects/B')
    terminal(a, 'deskcheck configure compact && deskcheck task > draft')
    terminal(b, 'export TASK=receipt && deskcheck task > report && cat ../A/draft >> report')
    report = call(a, 'read', path='projects/B/report')['result']['content']
    assert report == 'alex compact B receipt\nalex compact A invoice\n'
    shell(b, 'deskcheck task', 'alex compact B fresh\n', cwd='projects/B')
    shell(a, 'deskcheck task', 'alex compact A fresh\n', cwd='projects/A')

    wheel = 'project_only-1.0-py3-none-any.whl'
    shell(a, f"""python - <<'PY'
import zipfile
with zipfile.ZipFile('{wheel}', 'w') as package:
    package.writestr('project_only.py', 'answer = 42')
    info = 'project_only-1.0.dist-info/'
    package.writestr(info + 'METADATA', 'Metadata-Version: 2.1\\nName: project-only\\nVersion: 1.0\\n')
    package.writestr(info + 'WHEEL', 'Wheel-Version: 1.0\\nRoot-Is-Purelib: true\\nTag: py3-none-any\\n')
    package.writestr(info + 'RECORD', 'project_only.py,,\\n')
PY""", cwd='projects/A')
    assert call(a, 'install', cwd='projects/A', package=wheel)['result']['exit_code'] == 0
    lookup = ("PYTHONPATH=.packages python -c 'from importlib.util import find_spec; "
              "print(bool(find_spec(\"project_only\")))'")
    shell(a, lookup, 'True\n', cwd='projects/A')
    shell(b, lookup, 'False\n', cwd='projects/B')

    # Both calls must have read the old login before either can refresh it.
    shell(a, 'mkfifo rendezvous')
    with ThreadPoolExecutor(2) as jobs:
        first = jobs.submit(shell, a, 'deskcheck refresh read', 'alex revision 1\n', 'projects/A')
        shell(b, 'deskcheck refresh write', 'alex revision 1\n', 'projects/B')
        first.result()
    restart()
    shell(b, 'deskcheck task', 'alex compact B fresh\n', cwd='projects/B')
    assert call(a, 'read', path='projects/B/report')['result']['content'] == report

    terminal(b, 'deskcheck login sam')
    shell(a, 'deskcheck status', 'sam\n', cwd='projects/A')
    shell(a, 'deskcheck expire')
    shell(b, 'deskcheck task', 'Expired. Sign in required\n', cwd='projects/B', code=1)
    terminal(a, 'deskcheck login alex')
    shell(b, 'deskcheck logout', cwd='projects/B')
    shell(a, 'deskcheck status', 'Sign in required\n', cwd='projects/A', code=1)
