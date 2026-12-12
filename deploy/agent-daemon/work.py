"""One bounded operation as the desktop user. No display or daemon environment."""

import base64
import ctypes
import json
import os
from pathlib import Path
import re
import secrets
import selectors
import stat
import signal
import subprocess
import sys
import tempfile
import time


stopping = False


def stop(*_):
    global stopping
    stopping = True


def reap():
    # Linux reparents orphaned grandchildren to this dedicated subreaper, even
    # if they started a new session. Do not acknowledge cleanup until ECHILD.
    pid = os.getpid()
    # Some Linux kernels omit /proc/.../children. Read the parent field of
    # stat after the final ')' because a process name can contain spaces and
    # parentheses. A direct child cannot reuse its pid until we reap it.
    while True:
        try:
            if os.waitpid(-1, os.WNOHANG)[0]:
                continue
        except ChildProcessError:
            return
        for process in Path('/proc').glob('[0-9]*'):
            try:
                fields = (process / 'stat').read_bytes().rpartition(b') ')[2].split()
                if int(fields[1]) == pid:
                    os.kill(int(process.name), signal.SIGKILL)
            except (FileNotFoundError, ProcessLookupError):
                pass
        # A fork concurrent with a kill can add another adopted child.
        time.sleep(0.005)


def run(argv, cwd, env=None):
    # PR_SET_CHILD_SUBREAPER is per process. Never sweep by uid or kill another
    # Bot's jobs. If adoption fails, refuse to start even a short command.
    if ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) != 0:
        raise OSError('subreaper unavailable')
    deadline = time.monotonic() + 30
    output = bytearray()
    process = subprocess.Popen(argv, env=env, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, start_new_session=True)
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ)
            while not stopping and time.monotonic() < deadline:
                if selector.select(0.05):
                    chunk = os.read(process.stdout.fileno(), 8192)
                    if chunk:
                        output.extend(chunk)
                        if len(output) > 32768:
                            return None
                        continue
                    selector.unregister(process.stdout)
                if process.poll() is not None and not selector.get_map():
                    return dict(kind='shell', exit_code=process.returncode, output=output.decode())
    finally:
        process.stdout.close()
        if process.poll() is None:
            process.kill()
        process.wait()
        try:
            reap()
        except OSError as error:
            raise RuntimeError('unable to confirm child cleanup') from error


def read_file(name, limit):
    fd = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    with os.fdopen(fd, 'rb') as file:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise ValueError('not a regular file')
        data = file.read(limit + 1)
    if len(data) > limit:
        raise ValueError('file too large')
    return data


def enter(parts):
    # This helper owns its cwd. Pin each directory before opening the next
    # component so a concurrent symlink replacement cannot redirect the work.
    for directory in parts:
        fd = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fchdir(fd)
        finally:
            os.close(fd)


def install(message):
    parts = message['cwd'].split('/')
    package = message['package']
    if (len(parts) < 2 or parts[0] != 'projects' or any(not p or p.startswith('.') for p in parts)
            or not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9._-]*(?:==[a-zA-Z0-9][a-zA-Z0-9._-]*)?', package)):
        return None
    enter(parts)
    if os.path.lexists('.packages'):
        return None
    # Do not load a user shim, project configuration, build backend or existing
    # environment. Publish a complete new directory only on successful install.
    with tempfile.TemporaryDirectory(dir='.') as stage:
        env = dict(HOME=os.path.abspath(stage), PATH='/usr/bin:/bin', LANG='C.UTF-8')
        argv = ['/opt/desktop/bin/uv', '--no-config', '--no-cache', '--no-python-downloads',
                'pip', 'install', '--python', '/opt/desktop/bin/python', '--only-binary', ':all:',
                '--target', '.packages']
        if package.endswith('.whl'):
            (Path(stage) / package).write_bytes(read_file(package, 64 * 1024 * 1024))
            argv.append('--no-index')
        result = run([*argv, package], stage, env)
        if result and result['exit_code'] == 0 and not stopping:
            os.rename(Path(stage) / '.packages', '.packages')
        return result


def files(message):
    path = Path(message['path'])
    if path.is_absolute() or '..' in path.parts or not path.name:
        return None
    enter(path.parts[:-1])
    name, op = path.name, message['op']
    limit = 64 * 1024
    if op == 'attach':
        return dict(kind=op, data=base64.b64encode(read_file(name, 1024 * 1024)).decode())
    if op == 'read':
        return dict(kind=op, content=read_file(name, limit).decode())
    if op == 'write':
        data = message['content'].encode()
    elif op == 'edit':
        original = read_file(name, limit).decode()
        old = message['old_text']
        if not old or original.count(old) != 1:
            return None
        data = original.replace(old, message['new_text']).encode()
    else:
        return None
    if len(data) > limit:
        return None
    try:
        mode = os.lstat(name).st_mode
        if not stat.S_ISREG(mode):
            return None
    except FileNotFoundError:
        mode = 0o600
    temporary = '.metheus-' + secrets.token_hex(16)
    with open(temporary, 'xb') as file:
        try:
            file.write(data)
            file.flush()
            os.fchmod(file.fileno(), mode & 0o700)
            if stopping:
                return None
            os.replace(temporary, name)
        finally:
            Path(temporary).unlink(missing_ok=True)
    if read_file(name, limit) != data:
        return None
    return dict(kind=op, bytes=len(data))


if __name__ == '__main__':
    signal.signal(signal.SIGTERM, stop)
    message = json.load(sys.stdin)
    result = None
    try:
        if not stopping:
            if message['op'] == 'shell':
                cwd = Path(message.get('cwd') or '.')
                if cwd.is_absolute() or '..' in cwd.parts or not cwd.resolve().is_relative_to(Path.home()):
                    raise ValueError('invalid directory')
                result = run(['/bin/bash', '--noprofile', '--norc', '-c', message['command']], cwd)
            elif message['op'] == 'install':
                result = install(message)
            else:
                result = files(message)
    except (ValueError, OSError):
        pass
    print(json.dumps(None if stopping else result))
