"""Offline Bot Computer smoke test. Run with python3 test_work.py IMAGE."""

import json
import subprocess
import sys
import time
import uuid

from test_screens import EXCHANGE, TERMINALS


def docker(*args, data=None):
    return subprocess.check_output(['docker', *args], text=True, input=data).strip()


def exercise(image):
    name = 'metheus399-' + uuid.uuid4().hex
    bot = str(uuid.uuid4())

    def request(op, **fields):
        message = dict(version=1, bot=bot, op=op, **fields)
        response = json.loads(docker('exec', '-i', '-u', 'metheus', name, 'python3', '-I',
                                     '-c', EXCHANGE, data=json.dumps(message)))
        assert response['bot'] == bot and response['version'] == 1
        return response

    def ready():
        docker('exec', '-u', 'metheus', name, 'timeout', '10', 'python3', '-I', '-c', '''
import os, socket, time
while True:
    try:
        with socket.socket(socket.AF_UNIX) as peer:
            peer.connect(os.environ['METHEUS_BOT_COMPUTER_SOCKET'])
            break
    except (FileNotFoundError, ConnectionRefusedError):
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
               '--entrypoint', 'python3', image, '-I', '-c',
               'import os, runpy; os.umask(0o077); '
               'runpy.run_path("/usr/local/lib/metheus/serve.py")["start_executor"]().wait()')
        revision = ready()
        def shell(command):
            result = request('shell', revision=revision, command=command, cwd='.')
            assert result.get('screen') == 'idle' and result['status'] == 'available', result
            return result['result']

        assert shell('id -u; pwd') == dict(kind='shell', exit_code=0, output='12001\n/home/desktop\n')
        assert shell('command -v sudo node npm')['exit_code'] != 0
        assert shell('env | grep -E "METHEUS_|DISPLAY|TOKEN|KEY"')['output'] == ''
        assert shell('cat /home/daemon/.metheus/config.toml')['exit_code'] != 0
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
        assert request('open', revision=revision)['screen'] == 'active'
        terminal, = json.loads(desktop('python3', '-I', '-c', TERMINALS))
        command = ('mise exec -- uv run --offline --no-project python -c '
                   "'import sys; print(sys.executable)' > interpreter")
        desktop(*(f'{key}={value}' for key, value in terminal.items()), 'xdotool',
                'type', '--delay', '1', command + '\n')
        desktop('timeout', '5', 'sh', '-c', 'until test -s interpreter; do sleep .05; done')
        assert 'cpython-3.13.12' in desktop('readlink', '-f', interpreter)
        assert desktop('readlink', '-f', interpreter) == desktop('readlink', '-f', desktop('cat', 'interpreter'))
    finally:
        subprocess.run(['docker', 'rm', '-f', name], check=False)
        subprocess.run(['docker', 'volume', 'rm', name], check=False)


if __name__ == '__main__':
    exercise(sys.argv[1])
