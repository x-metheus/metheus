"""Supervise one bounded operation or one screen's interactive terminal."""

import base64
import ctypes
import errno
import json
import os
from pathlib import Path
import re
import secrets
import select
import selectors
import stat
import signal
import socket
import subprocess
import sys
import tempfile
import time


stopping = False


def stop(*_):
    global stopping
    stopping = True


def cancelled():
    # The executor writes one request line and closes the pipe to cancel.
    return stopping or bool(select.select([sys.stdin], [], [], 0)[0])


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


def supervise():
    # PR_SET_CHILD_SUBREAPER is per process. Never sweep by uid or kill another
    # Bot's jobs. If adoption fails, refuse to start even a short command.
    if ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) != 0:
        raise OSError('subreaper unavailable')


def terminal(fd):
    """Own one interactive shell tree for the lifetime of a single xterm."""
    import fcntl
    import termios

    supervise()
    signal.signal(signal.SIGHUP, stop)
    fcntl.ioctl(fd, termios.TIOCSCTTY, 0)
    settings = termios.tcgetattr(fd)
    # xterm -S writes its window id to the slave on startup.
    window = int(os.read(fd, 128), 16)
    token = f'ready {window}\n'.encode()
    with selectors.DefaultSelector() as selector:
        selector.register(sys.stdin, selectors.EVENT_READ)
        while not stopping:
            # Do not echo old input or run user startup hooks on takeover.
            termios.tcsetattr(fd, termios.TCSAFLUSH, settings)
            shell = subprocess.Popen(['/bin/bash', '--noprofile', '--norc', '-i'],
                                     stdin=fd, stdout=fd, stderr=fd)
            try:
                os.write(1, token)
                while not stopping and shell.poll() is None:
                    if selector.select(.05):
                        # A retry may arrive before the preceding reset has
                        # completed. Read exactly one fixed-size challenge.
                        token = os.read(0, 34)
                        if not token:
                            return
                        if len(token) != 34 or token[:1] not in (b'R', b'?'):
                            raise OSError('Invalid terminal challenge')
                        if token.startswith(b'?'):
                            # On handback prove supervision is still live
                            # without destroying the user's current line.
                            os.write(1, token)
                            continue
                        break
                else:
                    return
            finally:
                shell.kill()
                shell.wait()
                reap()
            # Only a reset starts another shell. On EOF or shell exit the
            # terminal may already be gone, even before SIGHUP is delivered.
            if not stopping:
                signal.signal(signal.SIGTTOU, signal.SIG_IGN)
                os.tcsetpgrp(fd, os.getpgrp())
                signal.signal(signal.SIGTTOU, signal.SIG_DFL)


def restrict_command():
    # X11 (including abstract sockets), D-Bus and the private executor all use
    # AF_UNIX. The worker inherits no connected channels. Keep socketpair and
    # TCP available to CLI tools. Filters follow forks, setsid and exec.
    class Comparison(ctypes.Structure):
        _fields_ = [('arg', ctypes.c_uint), ('op', ctypes.c_int),
                    ('mask', ctypes.c_uint64), ('value', ctypes.c_uint64)]

    lib = ctypes.CDLL('libseccomp.so.2')
    lib.seccomp_init.restype = ctypes.c_void_p
    policy = ctypes.c_void_p(lib.seccomp_init(0x7fff0000))  # SCMP_ACT_ALLOW
    if not policy:
        raise OSError('Cannot create command filter')
    try:
        # Linux truncates the domain to an int. Match its low 32 bits only.
        domain = Comparison(0, 7, 0xffffffff, socket.AF_UNIX)  # SCMP_CMP_MASKED_EQ
        for name in (b'socket', b'io_uring_setup', b'pidfd_getfd', b'ptrace',
                     b'process_vm_readv', b'process_vm_writev'):
            number = lib.seccomp_syscall_resolve_name(name)
            count = int(name == b'socket')
            if number < 0 or lib.seccomp_rule_add_array(
                    policy, 0x50000 | errno.EPERM, number, count, ctypes.byref(domain)):
                raise OSError('Cannot restrict command channels')
        if lib.seccomp_load(policy):
            raise OSError('Cannot install command filter')
    finally:
        lib.seccomp_release(policy)


def run(argv, cwd, env=None):
    supervise()
    restrict_command()
    deadline = time.monotonic() + 30
    output = bytearray()
    if cancelled():
        return None
    process = subprocess.Popen(argv, env=env, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, start_new_session=True)
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ)
            selector.register(sys.stdin, selectors.EVENT_READ)
            while not stopping and time.monotonic() < deadline:
                events = selector.select(0.05)
                if any(key.fileobj is sys.stdin for key, _ in events):
                    return None
                if events:
                    chunk = os.read(process.stdout.fileno(), 8192)
                    if chunk:
                        output.extend(chunk)
                        if len(output) > 32768:
                            return None
                        continue
                    selector.unregister(process.stdout)
                if process.poll() is not None and len(selector.get_map()) == 1:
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
        if result and result['exit_code'] == 0 and not cancelled():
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
            if cancelled():
                return None
            os.replace(temporary, name)
        finally:
            Path(temporary).unlink(missing_ok=True)
    if read_file(name, limit) != data:
        return None
    return dict(kind=op, bytes=len(data))


if __name__ == '__main__':
    # Protect control and completion pipes from same-UID /proc/fd opens.
    if ctypes.CDLL(None).prctl(4, 0, 0, 0, 0) != 0:  # PR_SET_DUMPABLE
        sys.exit(1)
    signal.signal(signal.SIGTERM, stop)
    if len(sys.argv) == 2:
        terminal(int(sys.argv[1]))
        # All descendants have been reaped. A concurrent xterm exit must not
        # turn successful cleanup into signal death during Python shutdown.
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        sys.exit()
    message = json.loads(sys.stdin.readline())
    result = None
    try:
        if not cancelled():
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
    print(json.dumps(None if cancelled() else result))
