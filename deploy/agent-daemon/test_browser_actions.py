"""Exercise the private protocol against a disposable, offline Chromium desktop."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import urllib.request
import uuid

BASE = 'http://127.0.0.1:8703'


BARRIER = '''
import select
from pathlib import Path
project = Path('projects/demo')
project.mkdir(parents=True)
(project / 'docs').mkdir()
(project / 'docs/invoice.txt').write_text('Invoice 14')
(project / 'link').symlink_to('docs/invoice.txt')
(project / 'folder').symlink_to('docs')
(project / 'private').write_text('private')
(project / 'alias').hardlink_to(project / 'private')
(project / '.hidden').write_text('private')
(project / 'oversized').write_bytes(b'x' * (1024 * 1024 + 1))
entered = threading.Event()
clicking = threading.Event()
armed = threading.Event()
release = threading.Event()
cancelled = threading.Event()
downloads = []
class HeldSite(BrowserSite):
    def do_POST(self):
        if not self.path.startswith('/order/') or not self.signed_in():
            return super().do_POST()
        outcome = self.path.split('/')[-1]
        self.server.effects.append(outcome)
        if outcome == 'unknown':
            # The submission arrived, but its acknowledgement never did.
            self.close_connection = True
        elif outcome == 'rejected':
            self.send_error(409)
        else:
            self.reply('accepted')

    def wait_for_cancel(self):
        release.wait(8)
        if select.select([self.connection], [], [], 0.5)[0] and not self.connection.recv(1):
            cancelled.set()
        else:
            self.reply('demo')

    def do_GET(self):
        if self.path.startswith('/order/'):
            self.reply("""<meta name="current-user" content="demo"><body>
                <button style="width:100%;height:95%;background:#1177aa" onclick="submitOnce()">Submit</button><output id="receipt"></output>
                <script>function submitOnce() {
                    const request = new XMLHttpRequest();
                    request.open('POST', location.pathname, false);
                    try { request.send(); receipt.textContent = request.status === 409 ? 'rejected' : request.responseText; }
                    catch { receipt.textContent = 'unknown'; }
                }</script>""", 'session=fixture', 'text/html')
        elif self.path == '/wait':
            entered.set()
            self.wait_for_cancel()
        elif self.path == '/static-name':
            self.reply('demo')
        elif self.path == '/before-click':
            if not self.signed_in():
                self.reply('guest')
            elif armed.is_set():
                clicking.set()
                self.wait_for_cancel()
            else:
                self.reply('demo')
        elif self.path == '/arm':
            armed.set()
            self.reply('armed')
        elif self.path == '/entered':
            self.reply(str(entered.wait(5) and clicking.wait(5)))
        elif self.path == '/release':
            release.set()
            self.reply(str(cancelled.wait(1)))
        elif self.path == '/downloads':
            self.reply(json.dumps(downloads))
        elif self.path.startswith('/download/'):
            downloads.append(self.path)
            super().do_GET()
        elif self.path in ('/settings', '/orders', '/profile', '/ambiguous', '/mention'):
            user = 'demo' if self.signed_in() else 'switched' if self.headers.get('Cookie') == 'session=switch' else ''
            if self.path == '/profile':
                user = 'demo'
            marker = f'<meta name="user-login" content="{user}">' if user else ''
            if self.path == '/ambiguous':
                marker += '<span id="account-email">another</span>'
            if self.path == '/mention':
                marker = ''
            self.reply(marker + '<p>Contact demo</p><input name="reference"><input type="file" '
                       'onchange="this.files[0].text().then(s=>document.body.append(s))">', content_type='text/html')
        elif self.path == '/notice':
            body = 'private inbox' if self.headers.get('Cookie') else 'Public notice'
            self.reply('<p>' + body + '</p><button>Send</button><script>document.body.append("session data")</script>',
                       content_type='text/html')
        elif self.path == '/report':
            # This navigation establishes the session in its response, so
            # the document itself must attest to its signed-in account.
            self.reply('<meta name="current-user" content="demo"><a href="/download/A">Report</a>',
                       'session=fixture', 'text/html')
        elif self.path == '/visual':
            self.reply('<canvas>Drawn challenge</canvas>', content_type='text/html')
        elif self.path == '/verify':
            self.reply('<title>Verification</title><input style="width:95vw;height:85vh;background:#1177aa" autocomplete="one-time-code" '
                       'oninput="document.title=`Checked-${this.value}`"><button>Verify</button>', content_type='text/html')
        else:
            super().do_GET()
BrowserSite = HeldSite
'''


def get(path):
    with urllib.request.urlopen(BASE + path, timeout=10) as response:
        return response.read().decode()


class Screen:
    def __init__(self):
        self.bot = str(uuid.uuid4())
        self.revision = None
        self.revision = self.call('probe')['revision']

    def call(self, op, **args):
        message = dict(version=1, bot=self.bot, revision=self.revision, op=op, **args)
        with socket.socket(socket.AF_UNIX) as peer:
            peer.settimeout(20)
            peer.connect(os.environ['METHEUS_BOT_COMPUTER_SOCKET'])
            peer.sendall(json.dumps(message).encode() + b'\n')
            reply = json.loads(peer.makefile('rb').readline())
            assert reply['bot'] == self.bot and reply['version'] == 1, reply
            return reply


def action(screen, op, **args):
    reply = screen.call(op, **args)
    assert reply.get('revision') == screen.revision and 'web' in reply, reply
    return reply['web']


def exercise():
    a, b = Screen(), Screen()
    assert a.call('probe').get('browser_actions') is True
    opened = action(a, 'web_open', url=BASE + '/A')
    page = opened['page']
    assert opened['url'] == BASE + '/A'
    assert action(a, 'web_pages')['pages'] == [{'page': page, 'url': BASE + '/A'}]
    assert action(b, 'web_pages')['pages'] == []
    assert 'web' not in a.call('web_open', url='file:///etc/passwd')
    print('Navigation and page inventory scoped to one Bot')

    action(a, 'web_open', url=BASE + '/auth/demo')
    notice = action(a, 'web_open', url=BASE + '/notice')
    public = action(a, 'web_read', **notice)
    assert 'Public notice' in public['text'] and 'private' not in public['text'] and 'session data' not in public['text'], public
    assert public['elements'] == []
    assert 'web' not in a.call('web_click', **notice, element=str(uuid.uuid4()))
    assert 'web' not in a.call('web_read', **notice, account='public')
    assert 'web' not in b.call('web_read', **notice)
    assert 'private inbox' in action(a, 'web_read', **notice, account='demo', identity_path='/identity')['text']
    prompt = action(a, 'web_open', url=BASE + '/verify')
    assert action(a, 'web_read', **prompt) == {'effect': 'human'}
    print('Anonymous text without login state or handles, shared login preserved')
    orders = action(a, 'web_open', url=BASE + '/orders')
    for path in ('/static-name', '/mention', '/profile', '/ambiguous', '//example.org/settings'):
        assert action(a, 'web_read', **orders, account='demo', identity_path=path) == {'effect': 'identity_changed'}
    signed = dict(**orders, account='demo', identity_path='/settings')
    read = action(a, 'web_read', **signed)
    assert 'elements' in read, read
    field = read['elements'][0]
    assert action(a, 'web_fill', **signed, element=field['element'], text='reference') == {'effect': 'verified'}
    file = action(a, 'web_read', **signed)['elements'][1]
    selection = dict(**signed, element=file['element'])
    for path in ('projects/demo/link', 'projects/demo/folder/invoice.txt', 'projects/demo/alias',
                 'projects/demo/.hidden', 'projects/demo/oversized', 'projects/demo/../demo/docs/invoice.txt',
                 'projects//demo/docs/invoice.txt', '/home/desktop/projects/demo/docs/invoice.txt',
                 '.local/share/metheus/chromium/Local State', f'Downloads/{b.bot}/report.txt'):
        assert 'web' not in a.call('web_upload', **selection, path=path), path
    assert action(a, 'web_upload', **selection, path='projects/demo/docs/invoice.txt') == {'effect': 'verified'}
    read = action(a, 'web_read', **signed)
    assert 'Invoice 14' in read['text'], read
    print('Shared project file bytes, rejected links, private, oversized and out-of-scope paths')
    field = read['elements'][0]
    unread = action(a, 'web_open', url=BASE + '/orders')
    unmarked = action(a, 'web_open', url=BASE + '/notice')
    ambiguous = action(a, 'web_open', url=BASE + '/ambiguous')
    assert action(a, 'web_read', **ambiguous, account='demo', identity_path='/identity') == {'effect': 'identity_changed'}
    action(b, 'web_open', url=BASE + '/auth/switch')
    for target in (unread, unmarked):
        result = action(a, 'web_read', **target, account='switched', identity_path='/identity')
        assert result == {'effect': 'identity_changed'}
    print('First read after a shared login switch refuses both marked and unmarked old documents')
    assert action(a, 'web_fill', **signed, element=field['element'], text='wrong') == {'effect': 'identity_changed'}
    assert action(a, 'web_read', **signed) == {'effect': 'identity_changed'}
    assert action(a, 'web_read', **unread, account='switched', identity_path='/settings') == {'effect': 'identity_changed'}
    action(b, 'web_open', url=BASE + '/auth/logout')
    assert action(a, 'web_read', **signed) == {'effect': 'identity_changed'}
    action(b, 'web_open', url=BASE + '/auth/demo')
    print('Live HTML account check rejects mentions, static and ambiguous profiles, stale tabs, switch and logout')
    form = action(a, 'web_open', url=BASE + '/A')
    account = dict(account='demo', identity_path='/identity')
    read = action(a, 'web_read', **form, **account)
    assert 'Submit' in read['text'] and read['elements'][0]['label'] == 'field', read
    assert 'web' not in b.call('web_read', **form, **account)
    assert 'web' not in a.call('web_read', **form, **account, expression='document.cookie')
    action(b, 'web_open', url=BASE + '/auth/switch')
    assert action(a, 'web_read', **form, **account) == {'effect': 'identity_changed'}
    # A fresh account check cannot relabel an old document from a different session.
    assert action(a, 'web_read', **form, account='switched', identity_path='/identity') == {'effect': 'identity_changed'}
    print('Signed-in structured read, isolation and live account switch')

    action(a, 'web_open', url=BASE + '/auth/demo')
    report = action(a, 'web_open', url=BASE + '/permission/A')
    link = action(a, 'web_read', **report, **account)['elements'][1]
    download = dict(**report, **account, element=link['element'])
    assert action(b, 'web_pages')['pages']
    assert 'web' not in b.call('web_download', **download)
    saved = action(a, 'web_download', **download)
    path = 'Downloads/' + a.bot + '/report.txt'
    assert saved == {'path': path}, saved
    assert action(a, 'web_download', **download) == {'effect': 'stale'}
    print('Owned download and single-use link')

    def element(index):
        read = action(a, 'web_read', **form, **account)
        return dict(**form, **account, element=read['elements'][index]['element'])

    assert action(a, 'web_fill', **element(0), text='合同') == {'effect': 'verified'}
    upload = element(2)
    for invalid in (path.replace(a.bot, b.bot), '../report.txt', '.local/share/metheus/chromium/Local State'):
        assert 'web' not in a.call('web_upload', **upload, path=invalid)
    assert action(a, 'web_upload', **upload, path=path) == {'effect': 'verified'}
    submit = element(3)
    action(b, 'web_open', url=BASE + '/auth/switch')
    assert action(a, 'web_click', **submit) == {'effect': 'identity_changed'}
    action(b, 'web_open', url=BASE + '/auth/demo')
    submit = element(3)
    assert action(a, 'web_click', **submit) == {'effect': 'uncertain'}
    assert action(a, 'web_click', **submit) == {'effect': 'stale'}
    records = get('/recorded')
    assert json.loads(records) == [['A', '合同', '', 'report.txt', 'owner-A']], records
    assert 'accepted' in action(a, 'web_read', **form, **account)['text']
    print('Form upload, account recheck and one counted submission')

    verification = action(a, 'web_open', url=BASE + '/verify')
    assert action(a, 'web_read', **verification, **account) == {'effect': 'human'}
    visual = action(a, 'web_open', url=BASE + '/visual')
    assert action(a, 'web_read', **visual, **account) == {'effect': 'human'}
    waiting = action(a, 'web_open', url=BASE + '/A')
    before = action(a, 'web_open', url=BASE + '/report')
    target = dict(**before, account='demo', identity_path='/before-click')
    link = action(a, 'web_read', **target)['elements'][0]
    get('/arm')
    with ThreadPoolExecutor() as pool:
        delayed = pool.submit(a.call, 'web_read', **waiting, account='demo', identity_path='/wait')
        click = pool.submit(a.call, 'web_click', **target, element=link['element'])
        assert get('/entered') == 'True'
        assert 'elements' in action(a, 'web_read', **report, **account)
        assert not delayed.done() and not click.done()
        stopped = str(uuid.uuid4())
        assert a.call('stop', next_revision=stopped)['status'] == 'stopped'
        assert get('/release') == 'True'
        assert 'web' not in delayed.result()
        assert 'web' not in click.result()
    a.revision = stopped
    resumed = str(uuid.uuid4())
    assert a.call('resume', next_revision=resumed)['status'] == 'available'
    a.revision = resumed
    assert 'web' not in a.call('web_read', **form, **account)
    assert json.loads(get('/downloads')) == ['/download/A']
    print('Human verification, concurrent page progress and Takeover during read and before click')


def conversation(name, test, socket_variable):
    import select, socketserver, tempfile
    from threading import Lock, Thread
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
        path = str(Path(directory) / 'screen.sock')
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


if __name__ == '__main__' and sys.argv[1] == '--inside':
    exercise()
elif __name__ == '__main__':
    import test_browser as fixture
    fixture.container = sys.argv[1]
    site = Path(__file__).resolve().parents[2] / 'tools/bot-screen-probe/fixture.py'
    site_code = fixture.HANDLER + BARRIER + fixture.SERVER
    with subprocess.Popen(fixture.desktop({}, 'python3', '-I', '-c', site.read_text() + site_code),
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as server:
        try:
            assert server.stdout.readline().strip() == 'ready'
            if '--handback' in sys.argv:
                conversation(fixture.container, 'computer_control::browser_control::linux_counted_handback',
                             'METHEUS_TEST_BROWSER_SOCKET')
                recorded = fixture.run({}, 'python3', '-I', '-c',
                                       f'import urllib.request; print(urllib.request.urlopen("{BASE}/recorded").read().decode())')
                assert json.loads(recorded) == ['accepted', 'rejected', 'unknown'], recorded
                print('Exactly one human submission, one rejection and one submission with lost acknowledgement')
            elif '--conversation' in sys.argv:
                conversation(fixture.container, 'bot_computer::official::browser::linux_browser_download',
                             'METHEUS_TEST_BROWSER_SOCKET')
                conversation(fixture.container, 'bot_computer::official::browser::linux_browser_verification',
                             'METHEUS_TEST_BROWSER_SOCKET')
            else:
                # Keep the test on the Unix peer. Multiple Docker launches
                # between a held response and Takeover can mask a late input.
                subprocess.run(['docker', 'exec', '-i', '-u', 'metheus', fixture.container,
                                'python3', '-I', '-u', '-', '--inside'],
                               input=Path(__file__).read_bytes(), check=True)
        finally:
            server.stdin.close()
