"""Read-only HTTP on the shared computer. Run only with system Python -I -S."""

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


if __name__ == '__main__':
    # No user entry point, project imports, CGI, directory listings or outbound
    # connections. Only the executor's pipe can keep the listener alive.
    request = json.loads(sys.stdin.readline())
    project = request['cwd'].split('/')
    if len(project) < 2 or project[0] != 'projects':
        sys.exit(1)
    with directory(project) as root:
        os.fchdir(root)
    with ThreadingHTTPServer(('127.0.0.1', request['port']), StaticFiles) as server:
        print('ready', flush=True)
        while sys.stdin not in select.select([sys.stdin, server], [], [])[0]:
            server.handle_request()
