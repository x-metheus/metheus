"""Run inside a disposable offline image as desktop, with test_screens.py beside this file."""

import base64
from concurrent.futures import ThreadPoolExecutor
from io import BytesIO
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import uuid

from PIL import Image
from test_screens import TERMINALS


GTK = '''
import gi, json, os, signal, sys
from pathlib import Path
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, GLib

side, path = sys.argv[1:]
window = Gtk.Window(title='Ledger')
window.set_default_size(400, 300)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
window.add(box)
field = Gtk.Entry()
field.get_accessible().set_name('Note ' + side)
box.pack_start(field, False, False, 0)
count = Gtk.ToggleButton(label='Count ' + side)
box.pack_start(count, False, False, 0)
show = Gtk.Button(label='Confirm')
box.pack_start(show, False, False, 0)
swatch = Gtk.EventBox()
box.pack_start(swatch, True, True, 0)
css = Gtk.CssProvider()
color = '#bb3311' if side == 'A' else '#1177aa'
css.load_from_data(('* { background-color: ' + color + ' }').encode())
swatch.get_style_context().add_provider(css, Gtk.STYLE_PROVIDER_PRIORITY_USER)

dialog = Gtk.Dialog(title='Decision', transient_for=window, modal=True)
comment = Gtk.Entry()
comment.get_accessible().set_name('Comment')
comment.connect('changed', lambda field: Path(path + '.comment').write_text(field.get_text()))
dialog.get_content_area().add(comment)
dialog.add_button('Accept', Gtk.ResponseType.OK)
dialog.connect('response', lambda *args: dialog.hide())
show.connect('clicked', lambda *args: dialog.show_all())
cover = Gtk.Window(title='Cover')
cover.set_default_size(850, 660)

def command():
    order = Path(path + '.action')
    if order.exists():
        action = order.read_text()
        if action == 'cover':
            cover.show_all()
        elif action == 'dismiss':
            dialog.response(Gtk.ResponseType.OK)
        else:
            cover.hide()
            window.present()
        order.unlink()
    return True
GLib.timeout_add(10, command)

def report(*args):
    temp = Path(path + '.tmp')
    temp.write_text(json.dumps([field.get_text(), count.get_active()]))
    temp.replace(path)
    if Path(path + '.block').exists():
        os.kill(os.getpid(), signal.SIGSTOP)

field.connect('changed', report)
count.connect('toggled', report)
window.show_all()
report()
Gtk.main()
'''


def until(check):
    deadline = time.monotonic() + 8
    while not (result := check()):
        assert time.monotonic() < deadline, check
        time.sleep(0.02)
    return result


def exercise(directory, path):
    def request(bot, op, **fields):
        with socket.socket(socket.AF_UNIX) as peer:
            peer.settimeout(10)
            peer.connect(path)
            peer.sendall(json.dumps(dict(version=1, bot=bot, op=op, **fields)).encode() + b'\n')
            reply = json.loads(peer.makefile('rb').readline())
            assert reply['bot'] == bot and reply['version'] == 1, reply
            return reply

    def terminals():
        return json.loads(subprocess.check_output([sys.executable, '-I', '-c', TERMINALS]))

    def open_app(side):
        before = terminals()
        bot = str(uuid.uuid4())
        revision = request(bot, 'probe')['revision']
        assert request(bot, 'open', revision=revision)['screen'] == 'active'
        env, = [env for env in terminals() if env not in before]
        state = directory / side
        app = subprocess.Popen([sys.executable, '-I', '-c', GTK, side, state], env=dict(os.environ, **env))
        until(state.exists)
        return (lambda op, **args: request(bot, op, revision=revision, **args)), env, app

    (a, env, _), (b, _, second) = open_app('A'), open_app('B')

    def find(peer, name):
        def poll():
            reply = peer('controls')
            assert 'controls' in reply, reply
            return next((item for item in reply['controls'] if item['name'] == name), None)
        return until(poll)

    first = find(a, 'Note A')
    assert first['window'] == 'Ledger' and first['editable']
    assert find(b, 'Note B')['window'] == 'Ledger'
    assert 'Note A' not in str(b('controls')) and 'Note B' not in str(a('controls'))

    def state(side):
        return json.loads((directory / side).read_text())

    def type_into(peer, item, text):
        return peer('type_text', element=item['element'], text=text)['effect']

    assert type_into(b, first, 'wrong screen') == 'stale'
    assert type_into(a, first, '你好 A') == 'verified'
    assert type_into(a, first, 'replay') == 'stale'
    assert state('A') == ['你好 A', False] and state('B') == ['', False]
    button = find(b, 'Count B')
    result = b('click', element=button['element'])
    assert result.get('effect') == 'verified', (result, state('B'))
    assert state('B') == ['', True] and state('A') == ['你好 A', False]

    def colors(peer):
        image = Image.open(BytesIO(base64.b64decode(peer('screenshot')['screenshot'])))
        assert image.size == (1280, 800)
        return set(color for _, color in image.getcolors(1280 * 800))

    red, blue = (187, 51, 17), (17, 119, 170)
    assert colors(a) & {red, blue} == {red}
    assert colors(b) & {red, blue} == {blue}

    def foreground():
        # Openbox may briefly have no active client while closing a dialog.
        return subprocess.run(['xdotool', 'getactivewindow', 'getwindowname'],
                              env=dict(os.environ, **env), text=True, capture_output=True).stdout.strip()

    covered = find(a, 'Count A')
    (directory / 'A.action').write_text('cover')
    until(lambda: foreground() == 'Cover')
    assert a('click', element=covered['element'])['effect'] == 'stale'
    assert foreground() == 'Cover' and state('A') == ['你好 A', False]
    (directory / 'A.action').write_text('uncover')
    until(lambda: foreground() == 'Ledger')
    # A button that opens a dialog has no check state to confirm the action.
    confirm = find(a, 'Confirm')['element']
    assert a('click', element=confirm)['effect'] == 'uncertain'
    assert find(a, 'Accept')['window'] == 'Decision'
    assert type_into(a, find(a, 'Note A'), 'blocked') == 'stale'
    assert state('A') == ['你好 A', False]
    assert type_into(a, find(a, 'Comment'), 'modal') == 'verified'
    assert (directory / 'A.comment').read_text() == 'modal'
    (directory / 'A.action').write_text('dismiss')
    until(lambda: foreground() == 'Ledger')

    assert a('click', element=confirm)['effect'] == 'stale'
    note = find(a, 'Note A')
    with ThreadPoolExecutor() as pool:
        pending = pool.submit(a, 'type_text', element=note['element'], text='x' * 1024)
        until(lambda: state('A')[0].endswith('x'))
        queued = pool.submit(a, 'controls')
        (directory / 'A.action').write_text('cover')
        until(lambda: foreground() == 'Cover')
        subprocess.run(['xdotool', 'getactivewindow', 'mousemove', '--window', '%1', '80', '80',
                        'keydown', 'Shift_L', 'mousedown', '1'],
                       env=dict(os.environ, **env), check=True)
        assert not queued.done()
        stopped = a('stop', next_revision=str(uuid.uuid4()))
        assert stopped['status'] == 'stopped', stopped
        assert pending.result()['status'] != 'available'
        assert 'controls' not in queued.result()
        partial = state('A')[0]
        assert 0 < partial.count('x') < 1024
        assert 'screenshot' not in a('screenshot')
        assert type_into(b, find(b, 'Note B'), 'other screen') == 'verified'
        assert state('B') == ['other screen', True]
        assert foreground() == 'Cover', foreground()
        assert state('A')[0] == partial, (len(partial), len(state('A')[0]))
        subprocess.run([sys.executable, '-I', '-c',
                        'from Xlib import X, display; c = display.Display(); '
                        'assert not any(c.query_keymap()) and not c.screen().root.query_pointer().mask & X.Button1Mask'],
                       env=dict(os.environ, **env), check=True)

        # Lose the application response after dispatch. Reaping the helper
        # cannot establish that the toolkit finished processing the input.
        note_b = find(b, 'Note B')
        with socket.create_server(('127.0.0.1', 0)) as server:
            port = server.getsockname()[1]
            command = f"""python3 -c 'import socket; socket.create_connection(("127.0.0.1", {port})).recv(1)'"""
            job = pool.submit(b, 'shell', command=command)
            server.settimeout(8)
            connection, _ = server.accept()
        with connection:
            (directory / 'B.block').touch()
            pending = pool.submit(b, 'type_text', element=note_b['element'], text='!')
            until(lambda: state('B')[0].endswith('!'))
            try:
                stopping = pool.submit(b, 'stop', next_revision=str(uuid.uuid4()))
                # The stalled toolkit cannot delay cancellation of other work.
                connection.settimeout(8)
                assert connection.recv(1) == b'' and not pending.done()
                assert 'result' not in job.result()
                failed = stopping.result()
                assert failed['status'] == 'temporarily_unavailable', failed
                assert b('probe')['status'] == 'paused'
                assert pending.result()['status'] != 'available'
            finally:
                second.kill()
                second.wait()


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as scratch, socket.socket(socket.AF_UNIX) as listener:
        path = scratch + '/peer'
        listener.bind(path)
        listener.listen()
        script = Path(sys.argv[1]) if len(sys.argv) > 1 else Path('/usr/local/lib/metheus/screens.py')
        with subprocess.Popen([sys.executable, '-I', script, str(listener.fileno())],
                              pass_fds=(listener.fileno(),)) as worker:
            try:
                exercise(Path(scratch), path)
            finally:
                worker.terminate()
