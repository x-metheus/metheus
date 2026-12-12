"""Exercise the private protocol against a disposable, offline Chromium desktop."""

from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import sys
import uuid

import test_browser as fixture
from test_browser import BASE, HANDLER, SERVER, Screen, desktop


BARRIER = '''
entered = threading.Event()
clicking = threading.Event()
armed = threading.Event()
release = threading.Event()
class HeldSite(BrowserSite):
    def do_GET(self):
        if self.path == '/wait':
            entered.set()
            release.wait(8)
            self.reply('demo')
        elif self.path == '/before-click':
            if armed.is_set():
                clicking.set()
                release.wait(8)
            self.reply('demo')
        elif self.path == '/arm':
            armed.set()
            self.reply('armed')
        elif self.path == '/entered':
            self.reply(str(entered.wait(5) and clicking.wait(5)))
        elif self.path == '/release':
            release.set()
            self.reply('done')
        elif self.path == '/report':
            self.reply('<a href="/download/A">Report</a>', 'session=fixture', 'text/html')
        elif self.path == '/visual':
            self.reply('<canvas>Drawn challenge</canvas>', content_type='text/html')
        elif self.path == '/verify':
            self.reply('<input autocomplete="one-time-code"><button>Verify</button>', content_type='text/html')
        else:
            super().do_GET()
BrowserSite = HeldSite
'''


def get(path):
    return fixture.run({}, 'python3', '-I', '-c', f'import urllib.request; print(urllib.request.urlopen("{BASE}{path}").read().decode())')


def action(screen, op, **args):
    reply = screen.call(op, **args)
    assert reply.get('revision') == screen.revision and 'web' in reply, reply
    return reply['web']


def exercise():
    a, b = Screen('A'), Screen('B')
    assert a.call('probe').get('browser_actions') is True
    opened = action(a, 'web_open', url=BASE + '/A')
    page = opened['page']
    assert opened['url'] == BASE + '/A'
    assert action(a, 'web_pages')['pages'] == [{'page': page, 'url': BASE + '/A'}]
    assert action(b, 'web_pages')['pages'] == []
    assert 'web' not in a.call('web_open', url='file:///etc/passwd')
    print('Navigation and page inventory scoped to one Bot')

    action(a, 'web_open', url=BASE + '/auth/demo')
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
    assert fixture.run({}, 'head', '-c', '20', path) == 'owner-A'
    assert action(a, 'web_download', **download) == {'effect': 'stale'}
    print('Owned download, file inspection and single-use link')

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
        stopped = str(uuid.uuid4())
        assert a.call('stop', next_revision=stopped)['status'] == 'stopped'
        get('/release')
        assert 'web' not in delayed.result()
        assert 'web' not in click.result()
    a.revision = stopped
    resumed = str(uuid.uuid4())
    assert a.call('resume', next_revision=resumed)['status'] == 'available'
    a.revision = resumed
    assert 'web' not in a.call('web_read', **form, **account)
    assert fixture.run({}, 'ls', 'Downloads/' + a.bot) == 'report.txt'
    print('Human verification, concurrent page progress and Takeover during read and before click')


if __name__ == '__main__':
    fixture.container = sys.argv[1]
    site = Path(__file__).resolve().parents[2] / 'tools/bot-screen-probe/fixture.py'
    site_code = HANDLER + BARRIER + SERVER
    with subprocess.Popen(desktop({}, 'python3', '-I', '-c', site.read_text() + site_code),
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as server:
        try:
            assert server.stdout.readline().strip() == 'ready'
            exercise()
            if '--conversation' in sys.argv:
                from test_work import conversation
                conversation(fixture.container, 'bot_computer::official::browser::linux_browser_download',
                             'METHEUS_TEST_BROWSER_SOCKET')
        finally:
            server.stdin.close()
