"""Synthetic CLI fixture for the image upgrade test."""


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
