"""Run on a disposable desktop with the production executor and sandboxed Chromium."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import uuid

from test_application import GTK, TERMINALS, until
from test_browser_actions import Screen, action


@contextmanager
def hold_identity(site):
    entered, release = threading.Event(), threading.Event()
    site.gate = entered, release
    try:
        yield entered
    finally:
        site.gate = None
        release.set()


class Site(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == '/changed' or self.path.startswith('/submit/'):
            if self.path == '/changed':
                self.server.changed.set()
            else:
                self.server.submissions.append((self.path, self.headers.get('Cookie')))
            self.send_response(204)
            self.end_headers()
            return
        if self.path == '/identity':
            body = 'demo' if self.headers.get('Cookie') == 'session=demo' else 'guest'
            if body == 'demo' and (gate := self.server.gate):
                self.server.gate = None
                gate[0].set()
                gate[1].wait(8)
            self.send_response(200)
            self.send_header('Content-Type', 'text/plain')
        else:
            body = '''<meta name="current-user" content="demo"><input name="note">
                <button onclick="fetch('/submit' + location.pathname)">Submit</button>
                <output></output><dialog>Review</dialog>
                <div role="dialog" aria-modal="true" hidden>Confirm</div><script>
                if (location.pathname === '/visible') document.querySelector('[aria-modal]').hidden = false;
                const channel = new BroadcastChannel('ledger');
                document.querySelector('input').onchange = e => {
                    document.querySelector('output').textContent = e.target.value;
                    if (location.pathname === '/second') channel.postMessage(e.target.value);
                    if (e.target.value === 'discard') e.target.replaceWith(document.createElement('input'));
                };
                channel.onmessage = ({data}) => {
                    if (location.pathname === '/other' && data === 'permission') {
                        navigator.clipboard.readText();
                        fetch('/changed');
                    }
                    if (location.pathname !== '/first') return;
                    const dialog = document.querySelector('dialog'), button = document.querySelector('button');
                    if (data === 'modal') { dialog.showModal(); dialog.close(); }
                    else if (data === 'custom') {
                        const modal = document.querySelector('[aria-modal]');
                        modal.hidden = false;
                        modal.hidden = true;
                    }
                    else if (data === 'replace') button.replaceWith(button.cloneNode(true));
                    else if (data === 'inert') button.parentElement.inert = true;
                    else return;
                    fetch('/changed');
                };</script>'''
            self.send_response(200)
            if self.path in ('/first', '/login', '/switch'):
                self.send_header('Set-Cookie', 'session=other' if self.path == '/switch' else 'session=demo')
            self.send_header('Content-Type', 'text/html')
        self.end_headers()
        try:
            self.wfile.write(body.encode())
        except BrokenPipeError:
            # Takeover aborts the held identity request in Chromium.
            if self.path != '/identity':
                raise


def exercise(directory, site):
    base = f'http://127.0.0.1:{site.server_port}'

    def terminals():
        return json.loads(subprocess.check_output([sys.executable, '-I', '-c', TERMINALS]))

    before = terminals()
    a = Screen()
    first, second = [dict(action(a, 'web_open', url=base + path), account='demo', identity_path='/identity')
                     for path in ('/first', '/second')]
    env, = [env for env in terminals() if env not in before]
    state = directory / 'A'
    app = subprocess.Popen([sys.executable, '-I', '-c', GTK, 'A', state], env=dict(os.environ, **env))
    try:
        until(state.exists)
        note = until(lambda: next((item for item in a.call('controls')['controls'] if item['name'] == 'Note A'), None))
        with ThreadPoolExecutor() as pool:
            # Stall the toolkit after delivery, before the accessibility readback.
            state.with_suffix('.block').touch()
            typing = pool.submit(a.call, 'type_text', element=note['element'], text='甲')
            try:
                until(lambda: json.loads(state.read_text())[0] == '甲')
                for page, text in ((first, 'one'), (second, 'two')):
                    field = action(a, 'web_read', **page)['elements'][0]
                    assert action(a, 'web_fill', **page, element=field['element'], text=text) == {'effect': 'verified'}
                    assert text in action(a, 'web_read', **page)['text']
                assert not typing.done(), typing.result()
            finally:
                state.with_suffix('.block').unlink()
                app.send_signal(signal.SIGCONT)
            assert typing.result().get('effect') == 'verified', typing.result()
            assert json.loads(state.read_text()) == ['甲', False]
            print('Both pages progressed during GTK computation and retained their own text')

            visible = action(a, 'web_open', url=base + '/visible')
            assert action(a, 'web_read', **visible, account='demo', identity_path='/identity') == {'effect': 'human'}
            b = Screen()
            action(b, 'web_open', url=base + '/login')
            button = action(a, 'web_read', **first)['elements'][1]['element']
            with hold_identity(site) as entered:
                click = pool.submit(action, a, 'web_click', **first, element=button)
                assert entered.wait(5)
                action(b, 'web_open', url=base + '/switch')
                assert not click.done()
            assert click.result() == {'effect': 'identity_changed'}, click.result()
            assert not site.submissions, site.submissions
            print('Rejected the old identity response after B changed the shared account')
            other = dict(action(b, 'web_open', url=base + '/login'), account='demo', identity_path='/identity')

            def foreground():
                return subprocess.run(['xdotool', 'getactivewindow', 'getwindowname'], env=dict(os.environ, **env),
                                      capture_output=True, text=True).stdout.strip()

            # Give Chromium focus, then bring the ledger forward while the
            # background page is waiting on its account check.
            active = dict(action(a, 'web_open', url=base + '/other'), account='demo', identity_path='/identity')
            until(lambda: foreground().endswith('Chromium'))
            button = action(a, 'web_read', **first)['elements'][1]['element']
            field = action(a, 'web_read', **second)['elements'][0]['element']
            with hold_identity(site) as entered:
                click = pool.submit(action, a, 'web_click', **first, element=button)
                assert entered.wait(5)
                duplicate = pool.submit(action, a, 'web_click', **first, element=button)
                state.with_suffix('.action').write_text('present')
                until(lambda: foreground() == 'Ledger')
                note = next(item for item in a.call('controls')['controls'] if item['name'] == 'Note A')
                assert a.call('type_text', element=note['element'], text='乙')['effect'] == 'verified'
                assert action(a, 'web_fill', **second, element=field, text='独立') == {'effect': 'verified'}
                assert not click.done() and not duplicate.done()
            assert click.result() == {'effect': 'uncertain'}, click.result()
            assert duplicate.result() == {'effect': 'stale'}, duplicate.result()
            assert until(lambda: site.submissions) == [('/submit/first', 'session=demo')]
            assert json.loads(state.read_text()) == ['甲乙', False] and foreground() == 'Ledger'
            assert '独立' in action(a, 'web_read', **second)['text']
            assert 'one' in action(a, 'web_read', **first)['text']
            print('Focus changed during the account check, both inputs arrived and only one submission ran')

            for change in ('replace', 'modal', 'custom', 'inert'):
                button = action(a, 'web_read', **first)['elements'][1]['element']
                field = action(a, 'web_read', **second)['elements'][0]['element']
                site.changed.clear()
                with hold_identity(site) as entered:
                    click = pool.submit(action, a, 'web_click', **first, element=button)
                    assert entered.wait(5)
                    assert action(a, 'web_fill', **second, element=field, text=change) == {'effect': 'verified'}
                    assert site.changed.wait(3) and not click.done()
                assert click.result() == {'effect': 'stale'}, (change, click.result())
                assert len(site.submissions) == 1, site.submissions
            print('Replaced, inert and transiently blocked controls invalidated the pending click')

            button = action(a, 'web_read', **active)['elements'][1]['element']
            field = action(a, 'web_read', **second)['elements'][0]['element']
            site.changed.clear()
            with hold_identity(site) as entered:
                click = pool.submit(action, a, 'web_click', **active, element=button)
                assert entered.wait(5)
                assert action(a, 'web_fill', **second, element=field, text='permission') == {'effect': 'verified'}
                assert site.changed.wait(3) and not click.done()
            assert click.result() == {'effect': 'human'}, click.result()
            assert len(site.submissions) == 1, site.submissions
            print('A browser permission prompt opening during identity verification prevented the click')

            field = action(a, 'web_read', **second)['elements'][0]['element']
            discarded = action(a, 'web_fill', **second, element=field, text='discard')
            assert discarded == {'effect': 'uncertain'}, discarded
            print('An input detached by the change handler could not verify delivery')

            button = action(a, 'web_read', **second)['elements'][1]['element']
            with hold_identity(site) as entered:
                click = pool.submit(a.call, 'web_click', **second, element=button)
                assert entered.wait(5)
                queued = pool.submit(a.call, 'web_click', **second, element=button)
                field = action(b, 'web_read', **other)['elements'][0]['element']
                assert not click.done() and not queued.done()
                revision = str(uuid.uuid4())
                stopped = a.call('stop', next_revision=revision)
                assert stopped['status'] == 'stopped', stopped
                assert 'web' not in click.result() and 'web' not in queued.result()
                a.revision = revision
                assert 'web' not in a.call('web_read', **second)
                assert action(b, 'web_fill', **other, element=field, text='B') == {'effect': 'verified'}
                assert 'B' in action(b, 'web_read', **other)['text']
            assert site.submissions == [('/submit/first', 'session=demo')], site.submissions
            print('Takeover cancelled both the pending and queued click while B kept working')
    finally:
        app.kill()
        app.wait()


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as scratch, socket.socket(socket.AF_UNIX) as listener, \
            ThreadingHTTPServer(('127.0.0.1', 0), Site) as site:
        site.gate = None
        site.submissions = []
        site.changed = threading.Event()
        threading.Thread(target=site.serve_forever, daemon=True).start()
        path = scratch + '/peer'
        listener.bind(path)
        listener.listen()
        script = Path('/usr/local/lib/metheus/screens.py')
        with subprocess.Popen([sys.executable, '-I', script, str(listener.fileno())],
                              pass_fds=(listener.fileno(),)) as worker:
            try:
                os.environ['METHEUS_BOT_COMPUTER_SOCKET'] = path
                exercise(Path(scratch), site)
            finally:
                worker.terminate()
                site.shutdown()
