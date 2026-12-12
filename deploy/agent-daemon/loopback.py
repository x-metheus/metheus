"""Loopback HTTP on the shared computer. Run only with system Python -I -S."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import mimetypes
import os
import select
import shutil
import stat
import sys
from urllib.parse import unquote, urlsplit


@contextmanager
def directory(parts):
    # Pin each component. A project can change while the server is running.
    fd = os.open('.', os.O_DIRECTORY)
    try:
        for part in parts:
            if not part or part.startswith('.'):
                raise ValueError('invalid directory')
            child = os.open(part, os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


class StaticFiles(BaseHTTPRequestHandler):
    def do_GET(self):
        try:
            path = unquote(urlsplit(self.path).path).removeprefix('/')
            *parts, name = path.split('/')
            name = name or 'index.html'
            if name.startswith('.'):
                raise ValueError('hidden file')
            with directory(parts) as parent:
                fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        except (OSError, ValueError):
            self.send_error(404)
            return
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header('Content-Type', mimetypes.guess_type(name)[0] or 'application/octet-stream')
            self.send_header('Content-Length', str(info.st_size))
            self.end_headers()
            if self.command == 'GET':
                with os.fdopen(fd, 'rb', closefd=False) as file:
                    shutil.copyfileobj(file, self.wfile)
        finally:
            os.close(fd)

    do_HEAD = do_GET


def application_source():
    # Pin and check the inode before opening it for I/O, including for FIFOs
    # and devices. Never give the application a path or an open project fd.
    pin = os.open('wsgi.py', os.O_PATH | os.O_NOFOLLOW)
    try:
        info = os.fstat(pin)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError('Expected one regular wsgi.py')
        with open(f'/proc/self/fd/{pin}', 'rb') as source:
            data = source.read(1024 * 1024 + 1)
            if len(data) > 1024 * 1024:
                raise ValueError('Application too large')
            return data
    finally:
        os.close(pin)


def restrict_application(parent):
    import ctypes
    import errno
    import resource
    import signal

    libc = ctypes.CDLL(None)
    # The executor can always kill this single process, even in module init.
    # Check for parent loss during startup after arming PR_SET_PDEATHSIG.
    if (libc.prctl(1, signal.SIGKILL, 0, 0, 0) or os.getppid() != parent
            or libc.prctl(4, 0, 0, 0, 0)):  # PR_SET_DUMPABLE
        raise OSError('Cannot supervise application')
    resource.setrlimit(resource.RLIMIT_AS, (128 << 20, 128 << 20))
    resource.setrlimit(resource.RLIMIT_NOFILE, (32, 32))

    # Default deny, including filesystem lookup, socket/connect, descriptor
    # import, ioctl, signals, exec, clone and io_uring. The sole socket is an
    # already listening TCP socket. accept4 can only yield inbound streams.
    class Comparison(ctypes.Structure):
        _fields_ = [('arg', ctypes.c_uint), ('op', ctypes.c_int),
                    ('value', ctypes.c_uint64), ('unused', ctypes.c_uint64)]

    lib = ctypes.CDLL('libseccomp.so.2')
    lib.seccomp_init.restype = ctypes.c_void_p
    policy = ctypes.c_void_p(lib.seccomp_init(0x50000 | errno.EPERM))
    if not policy:
        raise OSError('Cannot create application filter')
    try:
        # Python's socket.sendall uses sendto with no destination. Permit
        # replies on connected streams only, never an explicit address.
        no_address = Comparison(4, 4, 0, 0)  # SCMP_CMP_EQ, dest_addr == NULL
        calls = ('read write close accept4 recvfrom sendto shutdown ppoll poll '
                 'brk mmap munmap mremap mprotect madvise futex clock_gettime '
                 'clock_nanosleep getrandom rt_sigreturn exit exit_group')
        for name in calls.split():
            number = lib.seccomp_syscall_resolve_name(name.encode())
            if name == 'poll' and number < 0:  # arm64 uses ppoll
                continue
            count = int(name == 'sendto')
            if number < 0 or lib.seccomp_rule_add_array(
                    policy, 0x7fff0000, number, count, ctypes.byref(no_address)):
                raise OSError('Cannot restrict application')
        if lib.seccomp_load(policy):
            raise OSError('Cannot install application filter')
    finally:
        lib.seccomp_release(policy)


def serve_application(request):
    import socket
    import struct
    from wsgiref.simple_server import make_server

    source = application_source()
    with make_server('127.0.0.1', request['port'], None) as server:
        # Linux passes these deadlines to accepted sockets. Browser preconnects
        # and abandoned responses must not block every subsequent request.
        for option in (socket.SO_RCVTIMEO, socket.SO_SNDTIMEO):
            server.socket.setsockopt(socket.SOL_SOCKET, option, struct.pack('ll', 0, 500000))
        # Keep only a one-way startup acknowledgement. Standard streams all
        # point to /dev/null. No user imports or compilation before lockdown.
        ready = os.dup(1)
        os.dup2(2, 0)
        os.dup2(2, 1)
        restrict_application(request['parent'])
        module = {'__name__': 'wsgi', '__file__': 'wsgi.py'}
        exec(compile(source, 'wsgi.py', 'exec'), module)
        if not callable(module.get('application')):
            raise ValueError('Expected WSGI application')
        server.set_app(module['application'])
        os.write(ready, b'ready\n')
        os.close(ready)
        server.serve_forever()


if __name__ == '__main__':
    request = json.loads(sys.stdin.readline())
    project = request['cwd'].split('/')
    if len(project) < 2 or project[0] != 'projects':
        sys.exit(1)
    with directory(project) as root:
        os.fchdir(root)
    if request['op'] == 'wsgi':
        serve_application(request)
        sys.exit(0)
    with ThreadingHTTPServer(('127.0.0.1', request['port']), StaticFiles) as server:
        print('ready', flush=True)
        while sys.stdin not in select.select([sys.stdin, server], [], [])[0]:
            server.handle_request()
