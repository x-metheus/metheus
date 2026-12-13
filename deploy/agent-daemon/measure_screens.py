"""Exercise the graphical release image with disposable paired HTTPS clients."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager
import argparse
import base64
import http.client
import io
import json
from pathlib import Path
import ssl
import subprocess
import tempfile
import threading
import time
import uuid

from PIL import Image

from test_screens import EXCHANGE


# The site and counters share one process so sampling doesn't repeatedly start
# Docker clients or interpreters. Page receipts are independent of input ACKs.
SITE = r"""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import sys
import threading
import time

values = {}
colors = ['#bb3311', '#1177aa', '#118833', '#aa33bb']

class Page(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == '/favicon.ico':
            self.send_error(404)
            return
        side = self.path[1:]
        self.send_response(200)
        self.send_header('Content-Type', 'text/html; charset=utf-8')
        self.end_headers()
        self.wfile.write(f'''<!doctype html><title>Screen {side}</title>
            <body style="background:{colors[int(side)]};color:white;font:32px monospace">
            <h1>Screen {side}</h1><input autofocus style="font:32px monospace" id="field">
            <pre id="tick"></pre><script>
            let step = 0;
            setInterval(() => tick.textContent = `Task {side} step ${{++step}}`, 200);
            document.onclick = () => field.focus();
            field.oninput = () => fetch(location.pathname, {{method:'POST',body:field.value}});
            </script>'''.encode())

    def do_POST(self):
        values[self.path[1:]] = self.rfile.read(int(self.headers['Content-Length'])).decode()
        self.send_response(204)
        self.end_headers()

server = HTTPServer(('127.0.0.1', 8417), Page)
threading.Thread(target=server.serve_forever, daemon=True).start()
root = Path('/sys/fs/cgroup')
print('ready', flush=True)
for _ in sys.stdin:
    cpu = dict(line.split() for line in (root/'cpu.stat').read_text().splitlines())
    tx = sum(int(line.split()[9]) for line in Path('/proc/net/dev').read_text().splitlines()[2:]
             if line.split()[0] != 'lo:')
    print(json.dumps(dict(t=time.monotonic(), memory=int((root/'memory.current').read_text()),
                          peak=int((root/'memory.peak').read_text()),
                          cpu=int(cpu['usage_usec']), tx=tx, values=values)), flush=True)
"""


@contextmanager
def fixture(name):
    command = ['docker', 'exec', '-i', '-u', 'desktop', name, 'python3', '-I', '-c', SITE]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as site:
        assert site.stdout.readline().strip() == 'ready'

        def sample():
            site.stdin.write('\n')
            site.stdin.flush()
            return json.loads(site.stdout.readline())

        yield sample


output = threading.Lock()


def report(phase, **fields):
    with output:
        print(json.dumps(dict(phase=phase, **fields)), flush=True)


@contextmanager
def measure(phase, sample):
    start = sample()
    yield
    end = sample()
    seconds = end['t'] - start['t']
    report(phase, seconds=round(seconds, 3), memory_MiB=round(end['memory'] / 2**20, 1),
           cores=round((end['cpu'] - start['cpu']) / 1e6 / seconds, 3),
           tx_KiB_s=round((end['tx'] - start['tx']) / 1024 / seconds, 1))


def parallel(items, action):
    gate = threading.Barrier(len(items), timeout=15)

    def together(item):
        gate.wait()
        return action(item)

    with ThreadPoolExecutor(len(items)) as workers:
        return list(workers.map(together, items))


def peer(name, bot, op, revision=None, **fields):
    message = dict(version=1, bot=bot, op=op, **fields)
    if revision:
        message['revision'] = revision
    result = json.loads(subprocess.check_output(
        ['docker', 'exec', '-i', '-u', 'metheus', name, 'python3', '-I', '-c', EXCHANGE],
        input=json.dumps(message), text=True, timeout=20))
    assert result['bot'] == bot and result['status'] == 'available', result
    return result


def browser(name, bot, side):
    state = peer(name, bot, 'probe')
    assert state['screen'] == 'active', state
    result = peer(name, bot, 'browser', state['revision'], url=f'http://127.0.0.1:8417/{side}')
    assert result.get('browser') == 'active', result


def elapsed(start):
    return round((time.monotonic() - start) * 1000)


class Client:
    def __init__(self, connect, token, protocol, side):
        self.connect = connect
        self.headers = {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token,
                        'X-Metheus-Protocol-Version': str(protocol)}
        self.side = side
        self.bot = self.request('/bots', 'POST', 201, {'name': f'Screen {side}'})['id']
        self.path = f'/bots/{self.bot}/computer/'

    def request(self, path, method='GET', status=200, body=None):
        with closing(self.connect()) as conn:
            conn.request(method, path, json.dumps(body) if body else None, self.headers)
            with conn.getresponse() as response:
                assert response.status == status, (path, response.status)
                if status in (200, 201):
                    return json.load(response)

    def capabilities(self):
        return self.request(f'/bots/{self.bot}/capabilities')

    def open(self, expected='active'):
        state = self.request(self.path + 'open', 'POST')
        ticket = state.pop('queue') if expected == 'queued' else None
        assert state == {'botComputer': 'available', 'screen': expected}, state
        if expected == 'queued':
            assert set(ticket) == {'request', 'revision'}, ticket
            for value in ticket.values():
                assert str(uuid.UUID(value)) == value, ticket
        return ticket

    @contextmanager
    def stream(self, route):
        with closing(self.connect()) as conn:
            conn.request('GET', self.path + route, headers=self.headers)
            with conn.getresponse() as response:
                assert response.status == 200, (route, response.status)
                yield Events(response, self.side)

    def change(self, state, action, **fields):
        body = dict(connection=state['connection'], revision=state['revision'], action=action, **fields)
        self.request(self.path + 'control', 'POST', 204 if action in ('input', 'event') else 202, body)


class Events:
    def __init__(self, response, side):
        self.response = response
        self.side = side
        self.size = 0

    def read(self):
        while line := self.response.readline():
            self.size += len(line)
            if line.startswith(b'data:'):
                return json.loads(line[5:])
        raise AssertionError(f'Screen {self.side} stream disconnected')

    def expect(self, status):
        start = time.monotonic()
        while elapsed(start) < 10000:
            data = self.read()
            if data.get('status') == status:
                return data
            # A new subscriber can see the old owner until ingress propagates
            # its disconnect. Wait for the actual pause before doing anything.
            if status == 'paused' and data.get('status') == 'controlled' and data['controller'] is False:
                continue
            if 'status' in data:
                assert data['status'] in ('stopping', 'handing_back'), (self.side, data['status'], data.get('reason'))
        raise AssertionError(f'Screen {self.side} did not reach {status}')

    def frame(self, page=True):
        start = time.monotonic()
        while elapsed(start) < 10000:
            data = self.read()
            if not data:  # Static-frame heartbeat
                continue
            assert 'jpeg' in data, (self.side, data.get('status'))
            received = time.monotonic()
            with Image.open(io.BytesIO(base64.b64decode(data['jpeg'], validate=True))) as image:
                assert image.format == 'JPEG' and image.size == (1280, 800)
                if page:
                    expected = bytes.fromhex(('bb3311', '1177aa', '118833', 'aa33bb')[self.side])
                    pixel = image.getpixel((600, 400))
                    assert all(abs(a - b) < 15 for a, b in zip(pixel, expected)), (self.side, pixel)
            return received, data['jpeg']
        raise AssertionError(f'Screen {self.side} stopped changing')


def watch(client, seconds):
    start = time.monotonic()
    with client.stream('watch') as stream:
        first, initial = stream.frame()
        size = stream.size
        count = 0
        while True:
            last, jpeg = stream.frame()
            count += 1
            duration = last - first
            if duration >= seconds:
                break
        assert jpeg != initial and count >= 2
        report('watch', side=client.side, first_ms=round(1000 * (first - start)),
               fps=round(count / duration, 2), sse_KiB_s=round((stream.size - size) / 1024 / duration, 1))


def takeover(client, stream, state):
    start = time.monotonic()
    client.change(state, 'takeover')
    controlled = stream.expect('controlled')
    assert controlled['controller'] is True
    ack = elapsed(start)
    stream.frame()
    report('takeover', side=client.side, stopped_ms=ack, safe_ms=elapsed(start))
    return controlled


def exercise(name, connect, pair, protocol, count, sample, seconds):
    clients = [Client(connect, pair(), protocol, side) for side in range(count)]
    for client in clients:
        assert client.capabilities() == {'botComputer': 'available', 'screen': 'idle'}
    with measure('baseline', sample):
        time.sleep(seconds)

    def cold(client):
        start = time.monotonic()
        client.open()
        opened = elapsed(start)
        with client.stream('watch') as stream:
            stream.frame(page=False)
            report('cold', side=client.side, open_ms=opened, first_ms=elapsed(start))

    with measure('cold desktops', sample):
        parallel(clients, cold)
    with measure('idle', sample):
        time.sleep(seconds)
    with measure('start browser', sample):
        parallel(clients, lambda c: browser(name, c.bot, c.side))
    with measure('pages', sample):
        time.sleep(seconds)
    with measure('one viewer', sample):
        watch(clients[0], seconds)
    with measure('all viewers', sample):
        parallel(clients, lambda c: watch(c, seconds))

    extra = Client(connect, pair(), protocol, count)
    with ExitStack() as stack:
        streams = {c: stack.enter_context(c.stream('controller')) for c in clients}
        running = {c: streams[c].expect('running') for c in clients}
        # Request control with a live read-only stream on each screen.
        viewers = [stack.enter_context(c.stream('watch')) for c in clients]
        parallel(viewers, lambda viewer: viewer.frame())
        with measure('control', sample):
            states = parallel(clients, lambda c: takeover(c, streams[c], running[c]))
        owners = dict(zip(clients, states))
        # Only the requesting device receives the cancellation ticket. An old
        # ticket cannot withdraw a new request for the same Bot and revision.
        queued = {'botComputer': 'available', 'screen': 'queued'}
        ticket = extra.open('queued')
        assert clients[0].request(f'/bots/{extra.bot}/capabilities') == queued
        clients[0].request(extra.path + 'cancel', 'POST', 409, ticket)
        recovered = extra.capabilities()
        assert recovered == dict(queued, queue=ticket), recovered
        extra.request(extra.path + 'cancel', 'POST', 204, recovered['queue'])
        assert extra.capabilities() == {'botComputer': 'available', 'screen': 'idle'}
        replacement = extra.open('queued')
        assert replacement['request'] != ticket['request']
        extra.request(extra.path + 'cancel', 'POST', 409, ticket)
        assert extra.capabilities() == dict(queued, queue=replacement)

        def type_text(c):
            if step == 1:
                for pressed in (True, False):
                    c.change(owners[c], 'event', event=dict(kind='button', x=600, y=400, button=1, pressed=pressed))
            c.change(owners[c], 'input', text=f'甲{c.side}')
            streams[c].frame()

        with measure('input', sample):
            for step in range(1, 4 * seconds + 1):
                parallel(clients, type_text)
                expected = {str(c.side): f'甲{c.side}' * step for c in clients}
                wait_values(sample, expected)

    # The controller sockets are gone. Reconnecting must not resume the Bots.
    with ExitStack() as stack:
        streams = {c: stack.enter_context(c.stream('controller')) for c in clients}
        paused = {c: streams[c].expect('paused') for c in clients}
        with measure('waiting for handback', sample):
            time.sleep(seconds)
        assert extra.capabilities() == dict(queued, queue=replacement)
        first, *others = clients
        with measure('reclaim and admit', sample):
            first.change(paused[first], 'handback')
            streams[first].expect('running')
            deadline = time.monotonic() + 10
            while (state := extra.capabilities()).get('screen') != 'active':
                assert state.get('screen') == 'queued' and time.monotonic() < deadline, state
                time.sleep(0.05)
            assert state == {'botComputer': 'available', 'screen': 'active'}, state
            assert first.capabilities()['screen'] == 'idle'
            # A thumbnail verifies delivery without introducing another lease
            # whose asynchronous disconnect could change eviction order.
            assert extra.request(extra.path + 'thumbnail')['jpeg']

        # Keep every other desktop protected until the replacement is evicted.
        with measure('warm desktop', sample):
            start = time.monotonic()
            first.open()
            opened = elapsed(start)
            with first.stream('watch') as stream:
                stream.frame(page=False)
            report('warm', open_ms=opened, first_ms=elapsed(start))
        assert extra.capabilities()['screen'] == 'idle'
        with measure('warm browser', sample):
            browser(name, first.bot, first.side)

        def reenter(c):
            controlled = takeover(c, streams[c], paused[c])
            c.change(controlled, 'input', text='乙')
            return controlled

        owners = dict(zip(others, parallel(others, reenter)))
        for c in others:
            expected[str(c.side)] += '乙'
        wait_values(sample, expected)

        def handback(c):
            c.change(owners[c], 'handback')
            streams[c].expect('running')

        parallel(others, handback)

    for client in clients:
        assert client.capabilities() == {'botComputer': 'available', 'screen': 'active'}


def wait_values(sample, expected):
    deadline = time.monotonic() + 5
    while (values := sample()['values']) != expected:
        assert time.monotonic() < deadline, values
        time.sleep(0.05)


def docker(*args):
    return subprocess.check_output(['docker', *args], text=True).strip()


def run(args, directory, workload=exercise):
    name = 'metheus417-' + uuid.uuid4().hex[:12]
    cert, key = directory / 'cert.pem', directory / 'key.pem'
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                    '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1',
                    '-keyout', key, '-out', cert], check=True, stderr=subprocess.DEVNULL)
    tls = ssl.create_default_context(cafile=str(cert))
    mount = directory / 'tls'
    mount.mkdir()
    pem = mount / 'server.pem'
    pem.write_bytes(cert.read_bytes() + key.read_bytes())
    pem.chmod(0o444)
    settings = ['-e', f'METHEUS_BOT_SCREEN_LIMIT={args.limit}'] if args.limit else []
    report('host', image=docker('image', 'inspect', '-f', '{{.Id}}', args.image), limit=args.limit,
           engine=docker('info', '-f', '{{.Architecture}} {{.NCPU}} {{.MemTotal}} {{.KernelVersion}}'))
    start = time.monotonic()
    try:
        docker('run', '--pull=never', '-d', '--name', name, '--user=0:0', '--cap-drop=ALL',
               '--cap-add=SETUID', '--cap-add=SETGID', '--security-opt=no-new-privileges',
               '--security-opt', f'seccomp={args.seccomp.resolve()}', '--shm-size=256m',
               '-v', '/home/daemon/.metheus', '-v', '/home/daemon/.config/metheus', '-v', '/home/desktop',
               '-p', '127.0.0.1::8443', '-v', f'{mount}:/home/daemon/tls:ro', *settings, args.image)
        port = int(docker('port', name, '8443/tcp').split(':')[-1])

        def connect():
            return http.client.HTTPSConnection('127.0.0.1', port, context=tls, timeout=12)

        def pair():
            code = docker('exec', name, 'pair-device', 'Measurement ' + uuid.uuid4().hex[:8])
            with closing(connect()) as conn:
                conn.request('POST', '/api/pairing/exchange', json.dumps({'code': code}),
                             {'Content-Type': 'application/json'})
                with conn.getresponse() as response:
                    assert response.status == 200, response.status
                    return json.load(response)['token']

        while True:
            try:
                with closing(connect()) as conn:
                    conn.request('GET', '/health')
                    with conn.getresponse() as response:
                        health = json.load(response)
                        assert health['service'] == 'metheus-agent-daemon' and health['protocolVersion'] >= 11
                        break
            except (OSError, http.client.RemoteDisconnected):
                if elapsed(start) > 45000 or docker('inspect', '-f', '{{.State.Running}}', name) != 'true':
                    raise
                time.sleep(0.2)
        report('ready', ms=elapsed(start), chromium=docker('exec', name, 'dpkg-query', '-W', 'chromium'))
        with fixture(name) as sample:
            workload(name, connect, pair, health['protocolVersion'], args.limit or 2, sample, args.seconds)
            report('complete', peak_MiB=round(sample()['peak'] / 2**20, 1))
    finally:
        docker('rm', '-f', '-v', name)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('image')
    parser.add_argument('seccomp', type=Path, help='Profile generated by browser-seccomp.py')
    parser.add_argument('--limit', type=int, choices=(2, 3, 4), help='Explicit screen limit override')
    parser.add_argument('--seconds', type=int, default=5, help='Sample window in seconds (minimum 3)')
    args = parser.parse_args()
    if not __debug__ or args.seconds < 3 or not args.seccomp.is_file():
        parser.error('Enable assertions, use at least three seconds and supply the Chromium profile')
    with tempfile.TemporaryDirectory(prefix='metheus417-') as tmp:
        run(args, Path(tmp))
