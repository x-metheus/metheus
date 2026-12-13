"""Offline Bot Computer smoke test. Run with python3 test_work.py IMAGE."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import select
import socketserver
import subprocess
import sys
import tempfile
from threading import Lock, Thread
import uuid

import test_cli
from test_screens import EXCHANGE, TERMINALS


def docker(*args, data=None):
    return subprocess.check_output(['docker', *args], text=True, input=data).strip()


def conversation(name, test='bot_computer::official::work::linux_executor_artifact',
                 socket_variable='METHEUS_TEST_WORK_SOCKET'):
    # Let the paired daemon test use the real peer on Linux, including from a
    # macOS development checkout. No container port or host profile is exposed.
    # Start Docker once. Launching docker exec for every discovery probe can
    # exhaust the one-second deadline before the real worker sees the request.
    relay = '''
import json, os, select, socket, sys
print('ready', flush=True)
for line in sys.stdin.buffer:
    with socket.socket(socket.AF_UNIX) as peer:
        peer.settimeout(35)
        peer.connect(os.environ['METHEUS_BOT_COMPUTER_SOCKET'])
        peer.sendall(line)
        sys.stdout.buffer.write(peer.makefile('rb').readline() or b'\\n')
        sys.stdout.buffer.flush()
        if json.loads(line).get('kind') == 'help':
            select.select([peer, sys.stdin], [], [])
            break
'''
    exchange = Lock()

    class Bridge(socketserver.StreamRequestHandler):
        def handle(self):
            line = self.rfile.readline()
            if not line:
                return
            if json.loads(line).get('kind') == 'help':
                # A help lease is silent until either peer disconnects. Keep it
                # separate so the same test can still take over the desktop.
                with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as lease:
                    assert lease.stdout.readline() == b'ready\n'
                    lease.stdin.write(line)
                    lease.stdin.flush()
                    self.wfile.write(lease.stdout.readline())
                    select.select([self.connection, lease.stdout], [], [])
                return
            with exchange:
                process.stdin.write(line)
                process.stdin.flush()
                self.wfile.write(process.stdout.readline())

    command = ['docker', 'exec', '-i', '-u', 'metheus', name, 'python3', '-I', '-u', '-c', relay]
    with tempfile.TemporaryDirectory() as directory, subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        assert process.stdout.readline() == b'ready\n'
        path = str(Path(directory) / 'work.sock')
        with socketserver.ThreadingUnixStreamServer(path, Bridge) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                subprocess.run(['cargo', 'test', '--locked', '-p', 'metheus-agent-daemon',
                                '--no-default-features', '--test', 'conversation', '--', '--ignored',
                                '--exact', test],
                               cwd=Path(__file__).resolve().parents[2],
                               env={**os.environ, socket_variable: path}, check=True)
            finally:
                server.shutdown()
                thread.join()


def exercise(image, directory):
    cert, key = directory / 'cert.pem', directory / 'key.pem'
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                    '-subj', '/CN=localhost', '-keyout', key, '-out', cert],
                   check=True, stderr=subprocess.DEVNULL)
    pem = directory / 'server.pem'
    pem.write_bytes(cert.read_bytes() + key.read_bytes())
    pem.chmod(0o444)
    name = 'metheus399-' + uuid.uuid4().hex
    bot = str(uuid.uuid4())

    def request(op, bot=bot, **fields):
        message = dict(version=1, bot=bot, op=op, **fields)
        response = json.loads(docker('exec', '-i', '-u', 'metheus', name, 'python3', '-I',
                                     '-c', EXCHANGE, data=json.dumps(message)))
        assert response['bot'] == bot and response['version'] == 1
        return response

    def ready():
        docker('exec', '-u', 'metheus', name, 'timeout', '45', 'python3', '-I', '-c', '''
import http.client, json, os, socket, time
while True:
    try:
        with socket.socket(socket.AF_UNIX) as peer:
            peer.connect(os.environ['METHEUS_BOT_COMPUTER_SOCKET'])
        client = http.client.HTTPConnection('127.0.0.1', 8765, timeout=2)
        client.request('GET', '/health')
        assert json.load(client.getresponse())['service'] == 'metheus-agent-daemon'
        break
    except (OSError, http.client.RemoteDisconnected):
        time.sleep(.05)
''')
        return request('probe')['revision']

    def desktop(*args):
        return docker('exec', '-u', 'desktop', '-w', '/home/desktop', name, 'env', '-i',
                      'HOME=/home/desktop', 'PATH=/usr/local/bin:/usr/bin:/bin', *args)

    try:
        docker('run', '--name', name, '-d', '--network', 'none', '--user', '0:0',
               '--cap-drop', 'ALL', '--cap-add', 'SETUID', '--cap-add', 'SETGID',
               '--security-opt', 'no-new-privileges', '-v', name + ':/home/desktop',
               '-v', f'{pem}:/home/daemon/tls/server.pem:ro', image)
        revision = ready()

        def shell(command):
            result = request('shell', revision=revision, command=command, cwd='.')
            assert result.get('screen') == 'idle' and result['status'] == 'available', result
            return result['result']

        if '--conversation' in sys.argv:
            desktop('sh', '-ec', 'printf "Invoice 14" > statement.txt; mkdir -p projects/public; '
                    'printf "Friday report" > projects/public/index.html')
            desktop('sh', '-ec', 'cat > projects/public/wsgi.py <<\'PY\'\n' + '''
visits = 0
def application(environ, start_response):
    global visits
    visits += 1
    start_response('200 OK', [('Content-Type', 'text/plain')])
    return [f'visit {visits}'.encode()]
PY''')
            conversation(name)
            conversation(name, 'bot_computer::official::work::linux_executor_loopback')
            assert desktop('cat', 'result.txt') == 'Friday'
            desktop('rm', 'result.txt', 'job.py')

        def restart_with_login():
            docker('restart', name)
            ready()
            if '--conversation' in sys.argv:
                conversation(name, 'bot_computer::official::work::'
                                   'linux_shared_login_keeps_project_work_in_its_own_conversation')

        test_cli.exercise(request, desktop, restart_with_login)
        logs = subprocess.check_output(['docker', 'logs', name], stderr=subprocess.STDOUT)
        assert b'deskcheck-secret-' not in logs
        revision = ready()
        assert shell('id -u; pwd') == dict(kind='shell', exit_code=0, output='12001\n/home/desktop\n')
        assert shell('command -v sudo node npm')['output'] == ''
        assert shell('env | grep -E "METHEUS_|DISPLAY|TOKEN|KEY"')['output'] == ''
        denied = shell('cat /home/daemon/.metheus/config.toml')
        assert denied['exit_code'] != 0 and 'self_update' not in denied['output']

        def file(op, path, **args):
            result = request(op, revision=revision, path=path, **args)
            assert result.get('screen') == 'idle' and result['status'] == 'available', result
            return result['result']

        script = "from pathlib import Path\nPath('result.txt').write_text('Monday')\n"
        assert file('write', 'job.py', content=script) == dict(kind='write', bytes=len(script))
        assert file('edit', 'job.py', old_text='Monday', new_text='Friday')['kind'] == 'edit'
        assert file('read', 'job.py')['content'] == script.replace('Monday', 'Friday')
        assert shell('ln -s /home/daemon linked')['exit_code'] == 0
        for protected in ('../daemon/.metheus/config.toml', '/home/daemon/.metheus/config.toml',
                          'linked/.config/metheus/key', '/proc/1/environ'):
            assert request('read', revision=revision, path=protected)['status'] == 'temporarily_unavailable'
        assert shell('python job.py')['exit_code'] == 0
        assert file('attach', 'result.txt') == dict(kind='attach', data='RnJpZGF5')
        assert shell('mkdir -p .local/bin; printf "#!/bin/sh\\necho installed\\n" > .local/bin/greet; '
                     'chmod +x .local/bin/greet')['exit_code'] == 0
        old = revision
        docker('restart', name)
        revision = ready()
        assert request('shell', revision=old, command='rm result.txt')['status'] == 'temporarily_unavailable'
        assert file('read', 'result.txt')['content'] == 'Friday'
        assert shell('greet')['output'] == 'installed\n'
        assert shell('uv python find --managed-python --offline')['exit_code'] == 0
        interpreter = shell("python -c 'import sys; print(sys.executable)'")['output'].strip()
        desktop('/opt/desktop/bin/mise', '--version')
        opened = request('open', revision=revision)
        assert opened.get('screen') == 'active', opened
        terminal, = json.loads(desktop('python3', '-I', '-c', TERMINALS))
        command = ('mise exec -- uv run --offline --no-project python -c '
                   "'import sys; print(sys.executable)' > interpreter")
        desktop(*(f'{key}={value}' for key, value in terminal.items()), 'xdotool',
                'type', '--delay', '1', command + '\n')
        desktop('timeout', '5', 'sh', '-c', 'until test -s interpreter; do sleep .05; done')
        assert 'cpython-3.13.12' in desktop('readlink', '-f', interpreter)
        assert desktop('readlink', '-f', interpreter) == desktop('readlink', '-f', desktop('cat', 'interpreter'))

        # Give a detached test job real access to this disposable terminal.
        # Its service name must not exempt it from the Takeover fence.
        lease = str(uuid.uuid4())
        assert request('retain', revision=revision, kind='work', lease=lease)['screen'] == 'active'
        other = str(uuid.uuid4())
        other_revision = request('probe', bot=other)['revision']
        # Only the terminal can use X. Keep a separate command descendant
        # running too, so both supervisors have to confirm cleanup.
        graphical = ("setsid bash -ec 'xdotool getactivewindow set_window --name Serving; "
                     "echo $$ > graphical; sleep 20; xdotool type late' http.server &\n")
        desktop(*(f'{key}={value}' for key, value in terminal.items()), 'xdotool',
                'type', '--delay', '1', graphical)
        with ThreadPoolExecutor(1) as jobs:
            command = "echo hidden; setsid sh -c 'echo $$ > child; exec sleep 20' http.server & wait"
            pending = jobs.submit(request, 'shell', revision=revision, command=command)
            desktop('timeout', '5', 'sh', '-c', 'until test -s child && test -s graphical; do sleep .05; done')
            assert desktop(*(f'{key}={value}' for key, value in terminal.items()), 'xdotool',
                           'getactivewindow', 'getwindowname') == 'Serving'
            assert request('close', revision=revision)['status'] == 'temporarily_unavailable'
            paused = str(uuid.uuid4())
            assert request('stop', revision=revision, next_revision=paused)['status'] == 'temporarily_unavailable'
            assert 'result' not in pending.result()
            desktop('sh', '-c', 'test ! -e /proc/$(cat child) && test ! -e /proc/$(cat graphical)')
            request('release', revision=paused, lease=lease)
            control = str(uuid.uuid4())
            stopped = request('stop', revision=paused, next_revision=control)
            assert stopped['status'] == 'stopped' and stopped['cleanup_complete'], stopped
            assert 'result' not in request('read', revision=control, path='result.txt')
            assert 'result' not in request('shell', revision=revision, command='rm result.txt')
            assert request('read', bot=other, revision=other_revision,
                           path='result.txt')['result']['content'] == 'Friday'
    finally:
        subprocess.run(['docker', 'rm', '-f', name], check=False)
        subprocess.run(['docker', 'volume', 'rm', name], check=False)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as scratch:
        exercise(sys.argv[1], Path(scratch))
