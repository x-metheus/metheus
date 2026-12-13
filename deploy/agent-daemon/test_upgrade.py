"""Cold backup, image upgrade and rollback with disposable storage and no network."""

import json
from pathlib import Path
import secrets
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import uuid

from test_cli import CLI
from test_takeover import BASE, Client, Fixture, ThreadingHTTPServer, model, received


VAULT = '/settings/credential-vault'
VOLUMES = {'home': '/home/daemon/.metheus', 'vault': '/home/daemon/.config/metheus', 'desktop': '/home/desktop'}


class Paired(Client):
    """Use the existing HTTPS client without opening a viewer."""

    def __init__(self, cert, state, code):
        self.tls = ssl.create_default_context(cadata=cert)
        self.token = None
        health = self.request('/health')
        self.protocol = health['protocolVersion']
        if code:
            state['identity'] = health['instanceId']
            state['token'] = self.request('/api/pairing/exchange', dict(code=code))['token']
        assert health['instanceId'] == state['identity']
        self.token = state['token']
        if code:
            self.request('/settings', dict(provider='openai', model='gpt-4.1-mini', apiKey='fixture-provider-key'), method='PUT')
            state['bot'] = '/bots/' + self.request('/bots', dict(name='Restore'), status=201)['id']
            state['entry'] = self.request(VAULT, dict(kind='api_token', name='Offline fixture', allowedHosts=[BASE],
                fields=[dict(name='token', value=state['secret']), dict(name='header_name', value='X-Private-Token')]), status=201)
        active = self.request('/settings')['active']
        assert active['provider'] == 'openai' and active['model'] == 'gpt-4.1-mini'
        self.bot = state['bot']
        assert self.request(self.bot)['bot']['name'] == 'Restore'


def check_vault(cert, state, code, phase):
    client = Paired(cert, state, code)
    entry = state['entry']
    handle = entry['handle']
    cleared = phase == 'cleared'
    saved = client.request(VAULT)
    if cleared:
        assert saved == []
    else:
        current, = saved
        assert all(current[key] == entry[key] for key in ('handle', 'fields', 'name', 'allowedHosts', 'revision'))
    hits = []

    class Provider(Fixture):
        def do_GET(self):
            assert self.path == '/check'
            hits.append(self.headers.get('X-Private-Token') == state['secret'])
            self.reply('verified' if hits[-1] else 'rejected')

    with ThreadingHTTPServer(('127.0.0.1', 5800), Provider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        with client.request(client.bot + '/messages', dict(text='Check the fixture with http_request.'), stream=True) as reply:
            request, response = model()
            assert request['model'] == 'gpt-4.1-mini'
            if 'http_request' not in [t['function']['name'] for t in request['tools']]:
                response.put([('tool_search', dict(query='http_request', source='builtin'))])
                request, response = model()
                assert 'http_request' in [t['function']['name'] for t in request['tools']]
            response.put([('http_request', dict(method='GET', url=BASE + '/check', credentials=[handle],
                headers={'X-Private-Token': '{{secret:' + handle + '.token}}'}))])
            request, response = model()
            response.put([])
            timeline = reply.read()
            assert b'event: committed' in timeline and state['secret'].encode() not in timeline
            result = str(request['messages'][-1])
            if cleared:
                assert not hits and 'vault_credential_missing' in result
            else:
                assert hits == [True] and 'verified' in result
        server.shutdown()
    assert state['secret'] not in json.dumps([received, client.request(client.bot), entry])
    if phase == 'logout':
        client.request(VAULT + '/' + handle, method='DELETE', status=204)
        assert client.request(VAULT) == []
    return state


def docker(*args, data=None, **kwargs):
    return subprocess.check_output(['docker', *args], input=data, text=True, timeout=90, **kwargs).strip()


# Check live renderer privileges independently of the browser's own chrome://sandbox gate.
SANDBOX = '''
from pathlib import Path
from PIL import features
assert features.check('xcb')
renderers = 0
for proc in Path('/proc').glob('[0-9]*'):
    try:
        # Chromium rewrites its process title as one space-separated argument.
        args = (proc / 'cmdline').read_bytes().replace(b'\\0', b' ').split()
        if b'--type=renderer' not in args or Path(args[0].decode()).name != 'chromium':
            continue
        fields = dict(line.split(':', 1) for line in (proc / 'status').read_text().splitlines())
    except (FileNotFoundError, ProcessLookupError):
        continue
    assert b'--no-sandbox' not in args
    assert fields['Uid'].split() == ['12001'] * 4 and int(fields['CapEff'], 16) == 0
    assert int(fields['NoNewPrivs']) == 1 and int(fields['Seccomp']) == 2
    assert len(fields['NSpid'].split()) > 1 and int(fields['Seccomp_filters']) > 1
    renderers += 1
assert renderers > 0
'''


def exercise(old, new, profile, root):
    name = 'metheus418-' + uuid.uuid4().hex[:12]
    tls = root / 'tls'
    tls.mkdir()
    cert, key = root / 'cert', root / 'key'
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                    '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1',
                    '-keyout', key, '-out', cert], check=True, stderr=subprocess.DEVNULL)
    pem = tls / 'server.pem'
    pem.write_bytes(cert.read_bytes() + key.read_bytes())
    pem.chmod(0o444)
    volumes = {kind: name + '-' + kind for kind in VOLUMES}
    saved = {kind: name + '-saved-' + kind for kind in VOLUMES}
    state = dict(secret=secrets.token_hex(24))

    def stop():
        docker('stop', '-t', '30', name)
        docker('rm', name)

    def desktop(command, data=None):
        return docker('exec', '-i', '-u', 'desktop', '-w', '/home/desktop', name, 'env', '-i',
                      'HOME=/home/desktop', 'PATH=/home/desktop/.local/bin:/opt/desktop/bin:/usr/bin:/bin',
                      'sh', '-ec', command, data=data)

    def launch(image, storage):
        mounts = [arg for k, path in VOLUMES.items() for arg in ('-v', storage[k] + ':' + path)]
        docker('run', '--pull=never', '-d', '--network=none', '--name', name, '--user=0:0',
               '--cap-drop=ALL', '--cap-add=SETUID', '--cap-add=SETGID', '--security-opt=no-new-privileges',
               '--shm-size=256m', '--security-opt=seccomp=' + str(profile), *mounts,
               '-v', f'{tls}:/home/daemon/tls:ro', '-v', f'{Path(__file__).resolve().parent}:/tests:ro',
               '-e', 'OPENAI_BASE_URL=' + BASE + '/v1', image)

    def verify(phase):
        deadline = time.monotonic() + 45
        while True:
            try:
                docker('exec', '-u', 'metheus', name, 'python3', '-Ic',
                       'import socket; socket.create_connection(("127.0.0.1",8443),1)', stderr=subprocess.DEVNULL)
                break
            except subprocess.CalledProcessError:
                if time.monotonic() >= deadline or docker('inspect', '-f', '{{.State.Running}}', name) != 'true':
                    raise
        code = docker('exec', name, 'pair-device', 'Restore fixture') if 'token' not in state else None
        # Only the fixture on stdin and this captured pipe carry credentials.
        result = docker('exec', '-i', '-u', 'nobody', '-w', '/', name, 'env', '-i', 'PATH=/usr/bin:/bin',
                        'python3', '-B', '/tests/test_upgrade.py', '--client',
                        data=json.dumps([cert.read_text(), state, code, phase]))
        state.update(json.loads(result))
        print(phase, 'verified pairing, saved settings and Vault', flush=True)
        if phase == 'seed':
            desktop('umask 077; mkdir -p .local/bin; cat >.local/bin/deskcheck; chmod 700 .local/bin/deskcheck; '
                    'deskcheck login Demo; deskcheck configure plain; echo retained > fixture.txt', CLI)
        assert desktop('id -u; cat fixture.txt') == '12001\nretained'
        if phase == 'cleared':
            assert desktop('if deskcheck status 2>&1; then exit 1; fi') == 'Sign in required'
        else:
            assert desktop('deskcheck task') == 'Demo plain desktop fresh'
            if phase == 'logout':
                desktop('deskcheck logout')
        mode = phase if phase in ('seed', 'logout', 'cleared') else 'restored'
        subprocess.run([sys.executable, '-B', Path(__file__).with_name('test_browser.py'), name, mode],
                       check=True, timeout=120)
        desktop('/usr/bin/python3 -I -', SANDBOX)

    try:
        launch(old, volumes)
        verify('seed')
        docker('restart', '-t', '30', name)
        verify('restart')
        stop()
        for kind, path in VOLUMES.items():
            user = 'desktop' if kind == 'desktop' else 'metheus'
            docker('run', '--pull=never', '--rm', '--name', name, '--network=none', '--user', user,
                   '--cap-drop=ALL', '--security-opt=no-new-privileges', '-v', volumes[kind] + ':/source:ro',
                   '-v', saved[kind] + ':' + path, '--entrypoint=cp', old, '-a', '/source/.', path + '/')
        launch(new, volumes)
        verify('upgrade')
        stop()
        launch(old, volumes)
        assert docker('wait', name) != '0'
        assert 'database_schema_too_new' in docker('logs', name, stderr=subprocess.STDOUT)
        docker('rm', name)
        print('Verified old image refused the migrated home', flush=True)
        launch(new, volumes)
        verify('logout')
        stop()
        launch(new, volumes)
        verify('cleared')
        stop()
        launch(old, saved)
        verify('rollback')
        stop()
        print('Verified rollback from three matching cold copies')
    finally:
        subprocess.run(['docker', 'rm', '-fv', name], capture_output=True)
        subprocess.run(['docker', 'volume', 'rm', *volumes.values(), *saved.values()], capture_output=True)


if __name__ == '__main__':
    if not __debug__:
        sys.exit('Assertions must be enabled')
    if sys.argv[1:] == ['--client']:
        print(json.dumps(check_vault(*json.load(sys.stdin))))
    elif len(sys.argv) == 4:
        with tempfile.TemporaryDirectory(prefix='metheus418-') as tmp:
            exercise(sys.argv[1], sys.argv[2], Path(sys.argv[3]).resolve(), Path(tmp))
    else:
        sys.exit('Usage: python3 test_upgrade.py PREVIOUS CANDIDATE SECCOMP_PROFILE')
