"""Drive a disposable Linux executor with real X input and a loopback-only site."""

from concurrent.futures import ThreadPoolExecutor, as_completed
import json
from pathlib import Path
import subprocess
import sys
import threading
import time
import uuid

from test_screens import EXCHANGE, TERMINALS


HANDLER = """
class BrowserSite(Site):
    def do_GET(self):
        if self.path.startswith('/auth/'):
            action = self.path[6:]
            cookie = None
            if action in ('demo', 'switch', 'expired'):
                value = 'fixture' if action == 'demo' else action
                cookie = f'session={value}; Max-Age=' + ('0' if action == 'expired' else '3600')
            if action == 'logout':
                cookie = 'session=; Max-Age=0'
            self.reply('''<script>
                sessionStorage.side ||= Math.random().toString();
                fetch('/identity').then(r=>r.text()).then(user=>document.title=user+' '+sessionStorage.side);
                </script>''', cookie, 'text/html')
        elif self.path == '/identity':
            self.reply('demo' if self.signed_in() else 'switched' if self.headers.get('Cookie') == 'session=switch' else 'guest')
        elif self.path.startswith('/permission/'):
            self.reply('''<body bgcolor="#22aa33"><button style="width:240px;height:120px" onclick="
                navigator.clipboard.readText().then(s=>document.title=s,()=>document.title='denied')
            ">Read clipboard</button><a style="position:absolute;left:8px;top:180px" href="/download/''' + self.path[-1] + '''">Download report</a>''', content_type='text/html')
        elif self.path.startswith('/download/'):
            self.send_response(200)
            self.send_header('Content-Disposition', 'attachment; filename="report.txt"')
            self.end_headers()
            self.wfile.write(('owner-' + self.path[-1]).encode())
        elif self.path.startswith('/control/'):
            side = self.path[-1]
            color = '#bb3311' if side == 'A' else '#1177aa'
            self.reply(f'''<body bgcolor="{color}"><input style="width:240px;height:100px" id="field">
                <button style="position:absolute;top:150px;left:8px;width:160px;height:80px"
                    onclick="document.title=prompt('Code')">Dialog</button>
                <script>let wheel = 0;
                function report() {{document.title = '{side} ' + field.value + ' ' + wheel}}
                field.oninput = report;
                document.onwheel = e => {{wheel += Math.sign(e.deltaY); report()}};
                </script>''', content_type='text/html')
        elif self.path == '/dialog':
            self.reply('''<body bgcolor="#ddaa22"><button style="width:200px;height:100px" onclick="
                document.title = prompt('Enter code') || 'dismissed'">Prompt</button>''', content_type='text/html')
        elif self.path == '/recorded':
            self.reply(json.dumps(self.server.effects))
        elif self.path.startswith('/static/'):
            side = self.path[-1]
            color = '#bb3311' if side == 'A' else '#1177aa'
            self.reply(f'<title>Static {side}</title><body bgcolor="{color}">', content_type='text/html')
        else:
            super().do_GET()
"""
SERVER = """
server = ThreadingHTTPServer(('127.0.0.1', 8703), BrowserSite)
server.effects = []
threading.Thread(target=server.serve_forever, daemon=True).start()
print('ready', flush=True)
import sys
sys.stdin.read()
server.shutdown()
"""
SITE = HANDLER + SERVER
BASE = 'http://127.0.0.1:8703'
PIXEL = '''
from Xlib import X, display
root = display.Display().screen().root
print(root.get_image(600, 400, 1, 1, X.ZPixmap, 0xffffffff).data[2::-1].hex())
'''


ORIGIN = '''
from Xlib import X, display
import sys
root = display.Display().screen().root
color = bytes.fromhex(sys.argv[1])[::-1]
row = root.get_image(0, 400, 1280, 1, X.ZPixmap, 0xffffffff).data
column = root.get_image(600, 0, 1, 800, X.ZPixmap, 0xffffffff).data
print(row.index(color) // 4, column.index(color) // 4)
'''


def wait_for(description, check):
    deadline = time.monotonic() + 20
    while not check():
        assert time.monotonic() < deadline, description
        time.sleep(0.05)


def desktop(env, *args):
    return ['docker', 'exec', '-i', '-u', 'desktop', '-w', '/home/desktop', container,
            'env', '-i', 'HOME=/home/desktop', 'LANG=C.UTF-8', 'PATH=/usr/bin:/bin',
            *(k + '=' + v for k, v in env.items()), *args]


def run(env, *args):
    return subprocess.check_output(desktop(env, *args), timeout=10, text=True).strip()


class Screen:
    def __init__(self, side):
        self.side = side
        self.bot = str(uuid.uuid4())
        self.revision = None
        self.revision = self.call('probe')['revision']
        before = json.loads(run({}, 'python3', '-I', '-c', TERMINALS))
        opened = self.call('open')
        assert opened.get('screen') == 'active', opened
        [self.env] = [s for s in json.loads(run({}, 'python3', '-I', '-c', TERMINALS)) if s not in before]

    def call(self, op, **params):
        request = dict(version=1, bot=self.bot, revision=self.revision, op=op) | params
        reply = json.loads(subprocess.check_output(
            ['docker', 'exec', '-i', '-u', 'metheus', container, 'python3', '-I', '-c', EXCHANGE],
            input=json.dumps(request), text=True, timeout=15))
        assert reply['bot'] == self.bot and reply['version'] == 1, reply
        return reply

    def x(self, *args):
        if args == ('getactivewindow', 'getwindowname'):
            # Openbox briefly clears focus between a page and a modal dialog.
            return run(self.env, 'sh', '-c', 'xdotool getactivewindow getwindowname 2>/dev/null || true')
        return run(self.env, 'xdotool', *args)

    def navigate(self, path):
        self.x('key', 'ctrl+l', 'type', '--delay', '3', BASE + path)
        self.x('key', 'Return')

    def auth(self, action, expected):
        self.navigate('/auth/' + action)
        title = lambda: self.x('getactivewindow', 'getwindowname')
        try:
            wait_for(self.side + ' ' + expected, lambda: title().startswith(expected + ' '))
        except AssertionError:
            print('Account page showed', title().split(' ')[0] if title().startswith(('demo ', 'guest ', 'switched ')) else 'no fixture account')
            raise
        return title().split()[1]

    def frame(self, popup=False, color=None):
        color = color or (('22aa33' if self.side == 'A' else 'ddaa22') if popup else
                 ('bb3311' if self.side == 'A' else '1177aa'))
        wait_for(self.side + ' ' + color, lambda: run(self.env, 'python3', '-I', '-c', PIXEL) == color)
        self.left, self.top = map(int, run(self.env, 'python3', '-I', '-c', ORIGIN, color).split())

    def click(self, y):
        self.x('mousemove', str(self.left + 88), str(self.top + y), 'click', '1')

    def form(self):
        self.navigate('/' + self.side)
        self.frame()
        self.click(65)
        self.x('type', '--delay', '5', 'type' + self.side)
        self.click(130)
        self.frame(popup=True)
        self.click(65)
        self.x('type', '--delay', '5', 'child' + self.side)
        self.click(130)
        self.frame()
        path = '/home/desktop/' + self.side + '.txt'
        run({}, 'sh', '-c', 'printf "%s" "$1" > "$2"', 'sh', 'fixture-' + self.side, path)
        self.click(190)
        wait_for('native chooser', lambda: self.x('getactivewindow', 'getwindowname') == 'Choose file')
        self.x('key', 'ctrl+l', 'type', '--delay', '6', path)
        self.x('key', 'Return')
        wait_for('chooser closed', lambda: self.x('getactivewindow', 'getwindowname').endswith('Chromium'))
        self.click(260)

    def permission(self):
        self.navigate('/permission/' + self.side)
        wait_for('permission page', lambda: run(self.env, 'python3', '-I', '-c', PIXEL) == '22aa33')
        self.x('key', 'ctrl+l', 'type', 'clip' + self.side)
        self.x('key', 'ctrl+a', 'ctrl+c')
        self.click(65)
        wait_for('permission prompt', lambda: self.x('getactivewindow', 'getwindowname') == 'Clipboard permission')
        self.x('key', 'alt+a' if self.side == 'A' else 'Escape')
        expected = 'clipA' if self.side == 'A' else 'denied'
        wait_for(self.side + ' ' + expected, lambda: self.x('getactivewindow', 'getwindowname').startswith(expected))
        self.click(190)
        path = '/home/desktop/Downloads/' + self.bot + '/report.txt'
        wait_for('download ' + self.side, lambda: run({}, 'sh', '-c', 'test ! -e "$1" || cat "$1"', 'sh', path) == 'owner-' + self.side)

    def static(self):
        opened = self.call('browser', url=BASE + '/static/' + self.side)
        assert opened.get('browser') == 'active', opened
        color = 'bb3311' if self.side == 'A' else '1177aa'
        wait_for(self.side + ' static first frame', lambda: run(self.env, 'python3', '-I', '-c', PIXEL) == color)


def human_input(screen, both):
    side = screen.side
    revision = str(uuid.uuid4())
    assert screen.call('stop', next_revision=revision)['status'] == 'stopped'
    screen.revision = revision
    point = dict(x=screen.left + 80, y=screen.top + 45)

    def event(kind, **data):
        reply = screen.call('input', event=dict(kind=kind, **data))
        assert reply['status'] == 'delivered', reply

    for pressed in (True, False):
        event('button', button=1, pressed=pressed, **point)
    assert screen.call('input', text='replace')['status'] == 'delivered'
    title = lambda: screen.x('getactivewindow', 'getwindowname')
    wait_for('field focused', lambda: title().startswith(side + ' replace 0'))
    for code, pressed in [('ControlLeft', True), ('KeyA', True), ('KeyA', False), ('ControlLeft', False)]:
        event('key', code=code, pressed=pressed)
    text = side + '中文测试English'
    assert screen.call('input', text=text)['status'] == 'delivered'
    event('wheel', dx=0, dy=-1, **point)
    wait_for('own input and wheel on ' + side, lambda: title().startswith(side + ' ' + text + ' -1'))
    for disconnected in 'AB':
        both.wait()
        if side == disconnected:
            event('key', code='ShiftLeft', pressed=True)
            event('button', button=1, pressed=True, **point)
            fresh = str(uuid.uuid4())
            assert screen.call('stop', next_revision=fresh)['status'] == 'stopped'
            assert screen.call('input', text='stale')['status'] == 'temporarily_unavailable'
            screen.revision = fresh
        both.wait()
        if side != disconnected:
            for pressed in (True, False):
                event('button', button=1, pressed=pressed, x=screen.left + 80, y=screen.top + 190)
            wait_for('own prompt on ' + side, lambda: title() == 'Site dialog')
            # The human click is already in the prompt handler. A disconnect
            # must let a new controller answer that prompt without replaying it.
            for _ in ('disconnect', 'reenter'):
                fresh = str(uuid.uuid4())
                assert screen.call('stop', next_revision=fresh)['status'] == 'stopped'
                assert screen.call('input', text='stale')['status'] == 'temporarily_unavailable'
                screen.revision = fresh
                assert screen.call('probe')['status'] == 'paused' and title() == 'Site dialog'
            assert screen.call('input', text='verified' + side)['status'] == 'delivered'
            for pressed in (True, False):
                event('key', code='Enter', pressed=pressed)
            wait_for('own result on ' + side, lambda: title().startswith('verified' + side))
        both.wait()
        if side == disconnected:
            fresh = str(uuid.uuid4())
            assert screen.call('stop', next_revision=fresh)['status'] == 'stopped'
            screen.revision = fresh
    assert screen.call('resume', next_revision=str(uuid.uuid4()))['status'] == 'available'


def exercise(mode):
    a = Screen('A')
    if mode == 'blocked':
        reply = a.call('browser')
        assert reply['status'] == 'temporarily_unavailable' and reply['browser'] == 'unavailable', reply
        assert a.call('windows')['windows'] == ['Terminal']
        assert a.call('probe')['browser'] == 'unavailable'
        print('Sandbox unavailable, terminal retained')
        return
    if mode == 'dialog':
        a.static()
        a.navigate('/dialog')
        a.frame(color='ddaa22')
        a.click(65)
        wait_for('site prompt', lambda: a.x('getactivewindow', 'getwindowname') == 'Site dialog')
        a.x('type', 'verified')
        a.x('key', 'Return')
        wait_for('dialog result', lambda: a.x('getactivewindow', 'getwindowname').startswith('verified'))
        print('Verified site prompt')
        return
    if mode in ('seed', 'restored', 'logout', 'cleared'):
        a.x('key', 'ctrl+alt+b')
        wait_for('keyboard launcher', lambda: a.call('probe').get('browser') == 'active')
        wait_for('browser ready', lambda: a.x('getactivewindow', 'getwindowname').endswith('Chromium'))
        if mode == 'seed':
            a.auth('demo', 'demo')
            a.navigate('/static/A')
            a.frame()
            a.x('key', 'ctrl+d', 'ctrl+shift+b')
        else:
            a.auth('check', 'guest' if mode == 'cleared' else 'demo')
            a.x('key', 'alt+1')
            a.frame()
            if mode == 'logout':
                a.auth('logout', 'guest')
        print('Verified keyboard launcher, account and bookmark bar in mode', mode)
        return
    b = Screen('B')
    if mode == 'input':
        for screen in (a, b):
            opened = screen.call('browser', url=BASE + '/control/' + screen.side)
            assert opened.get('browser') == 'active', opened
            screen.frame()
        both = threading.Barrier(2, timeout=30)
        with ThreadPoolExecutor(2) as pool:
            try:
                for task in as_completed([pool.submit(human_input, screen, both) for screen in (a, b)]):
                    task.result()
            finally:
                both.abort()
        # A prompt opened outside a controller's input has no such receipt.
        # Retrying a failed takeover cannot turn it into a controller prompt.
        a.revision = a.call('probe')['revision']
        a.navigate('/dialog')
        a.frame(color='ddaa22')
        a.click(65)
        wait_for('site prompt', lambda: a.x('getactivewindow', 'getwindowname') == 'Site dialog')
        for _ in range(2):
            fresh = str(uuid.uuid4())
            assert a.call('stop', next_revision=fresh)['status'] == 'temporarily_unavailable'
            a.revision = fresh
            assert a.call('probe')['status'] == 'paused'
            assert a.call('input', text='stale')['status'] == 'temporarily_unavailable'
            assert a.call('control_frame')['status'] == 'temporarily_unavailable'
        print('Verified independent Chromium input, dialog re-entry, held input release and stale grants')
        return
    assert a.call('browser', revision=b.revision)['status'] == 'temporarily_unavailable'
    def listeners():
        return run({}, 'sh', '-c', '''awk '$4=="0A" {print $2}' /proc/net/tcp* | sort''')

    before = listeners()
    a.static()
    b.static()
    assert listeners() == before, 'Browser added a TCP listener'
    # Run as an ordinary Bot task while the real profile is live. Neither the
    # private peer nor the browser's local command socket may be used directly.
    denied = a.call('shell', command='''python3 - <<'PY'
import socket
for path in ('/home/daemon/bot-computer.sock', '.local/share/metheus/chromium/SingletonSocket'):
    try:
        with socket.socket(socket.AF_UNIX) as peer:
            peer.connect(path)
    except PermissionError:
        print('denied')
    else:
        raise SystemExit('unexpected access')
PY''')
    assert denied['result'] == dict(kind='shell', exit_code=0, output='denied\ndenied\n'), denied
    print('Verified no debugging listener or direct command access to the peer or browser')
    assert b.call('browser', url='file:///home/desktop/')['status'] == 'temporarily_unavailable'
    assert a.call('close')['screen'] == 'idle'
    a = Screen('A')
    a.static()
    assert run(b.env, 'python3', '-I', '-c', PIXEL) == '1177aa'
    print('Verified static first frames, independent displays and reopen')
    first = a.auth('demo', 'demo')
    other = b.auth('check', 'demo')
    assert first != other
    assert a.auth('switch', 'switched') == first
    assert b.auth('check', 'switched') == other
    b.auth('logout', 'guest')
    a.auth('check', 'guest')
    a.auth('demo', 'demo')
    b.auth('expired', 'guest')
    a.auth('check', 'guest')
    a.auth('demo', 'demo')
    print('Verified navigation, shared sign-in, tab storage, account switch, logout and expiry')
    if mode in ('fence', 'loss'):
        control(a, b, mode)
        return
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(Screen.form, [a, b]))
    def records():
        return json.loads(run({}, 'python3', '-I', '-c',
                              f'from urllib.request import urlopen;print(urlopen("{BASE}/recorded").read().decode())'))
    wait_for('two submissions', lambda: len(records()) >= 2)
    assert sorted(records()) == [[s, 'type' + s, 'child' + s, s + '.txt', 'fixture-' + s] for s in 'AB'], records()
    print('Verified simultaneous keyboard, popup, native upload and exactly two submissions')
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(Screen.permission, [a, b]))
    print('Verified independent permission decisions and same-name downloads')
    control(a, b, mode)


def control(a, b, mode):
    a.navigate('/A')
    a.frame()
    a.click(65)
    old, stopped, resumed = a.revision, str(uuid.uuid4()), str(uuid.uuid4())
    a.x('keydown', 'Shift_L')
    assert a.call('stop', next_revision=stopped)['status'] == 'stopped'
    a.revision = stopped
    assert a.call('browser', url=BASE + '/auth/logout')['status'] == 'paused'
    assert 'jpeg' not in a.call('thumbnail')
    assert a.call('browser', revision=old)['status'] == 'temporarily_unavailable'
    assert a.call('input', text='human')['status'] == 'delivered'
    assert a.call('resume', next_revision=resumed)['status'] == 'available'
    a.revision = resumed
    assert a.call('input', revision=stopped, text='stale')['status'] == 'temporarily_unavailable'
    wait_for('only human keys', lambda: run(a.env, 'python3', '-I', '-c', PIXEL.replace('600, 400',
             f'{a.left + 25}, {a.top + 5}')) == '320000')
    b.auth('check', 'demo')
    print('Verified takeover, held key release, paused automation and stale input rejection')
    if mode == 'fence':
        pid = a.x('getactivewindow', 'getwindowpid')
        run(a.env, 'kill', '-STOP', pid)
        assert a.call('stop', next_revision=str(uuid.uuid4()))['status'] == 'temporarily_unavailable'
        assert a.call('probe')['status'] == 'paused'
        b.auth('switch', 'switched')
        print('Unresponsive browser prevents false stop confirmation, peer continues')
    if mode == 'loss':
        run({}, 'pkill', '-KILL', '-x', 'chromium')
        wait_for('browser loss', lambda: a.call('probe').get('browser') == b.call('probe').get('browser') == 'lost')
        assert a.call('probe')['screen'] == 'active'
        wait_for('visible loss', lambda: a.x('getactivewindow', 'getwindowname') == 'Chromium unavailable')
        print('Verified browser loss does not redirect keys to the terminal')
        failed, retry, released = (str(uuid.uuid4()) for _ in range(3))
        assert a.call('stop', next_revision=failed)['status'] == 'temporarily_unavailable'
        paused = a.call('probe')
        assert paused['status'] == 'paused' and paused['revision'] == failed
        assert a.call('input', revision=failed, text='stale')['status'] == 'temporarily_unavailable'
        assert a.call('stop', revision=failed, next_revision=retry)['status'] == 'stopped'
        assert a.call('probe')['status'] == 'paused'
        assert a.call('input', revision=failed, text='stale')['status'] == 'temporarily_unavailable'
        assert a.call('resume', revision=retry, next_revision=released)['status'] == 'available'
        a.revision = released
        assert a.call('browser', url=BASE + '/A')['browser'] == 'active'
        a.frame()
        assert b.call('probe')['browser'] == 'lost'
        assert a.call('close')['screen'] == 'idle'
        print('Verified explicit recovery after loss, fresh handback and screen release')
        return


if __name__ == '__main__':
    container = sys.argv[1]
    fixture = Path(__file__).resolve().parents[2] / 'tools/bot-screen-probe/fixture.py'
    with subprocess.Popen(desktop({}, 'python3', '-I', '-c', fixture.read_text() + SITE), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as site:
        try:
            assert site.stdout.readline().strip() == 'ready'
            exercise(sys.argv[2] if len(sys.argv) > 2 else 'normal')
        finally:
            site.stdin.close()
