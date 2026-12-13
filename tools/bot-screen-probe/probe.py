"""Run only in the ephemeral, offline probe container."""

import os
import secrets
import signal
import socket
import subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import gi

gi.require_version('Gdk', '3.0')
from gi.repository import Gdk

from browser import launch, wait_for
from fixture import serve


class Screen:
    def __init__(self, owner, page, display):
        self.owner = owner
        self.page = page
        self.env = dict(os.environ, DISPLAY=display, NO_AT_BRIDGE='1', GSETTINGS_BACKEND='memory')
        subprocess.run(['xauth', 'add', display, '.', secrets.token_hex(16)], check=True)
        self.server = subprocess.Popen(['Xvfb', display, '-displayfd', '1', '-nolisten', 'tcp',
                                        '-screen', '0', '1280x960x24', '-auth', os.environ['XAUTHORITY']],
                                       stdout=subprocess.PIPE)
        assert self.server.stdout.readline().strip().decode() == display[1:]
        self.display = Gdk.Display.open(display)
        self.window = self.display.get_default_screen().get_root_window()
        self.view = subprocess.Popen(['python3', 'view.py', page.url], env=self.env)
        self.text = ''
        self.frame()

        def pulse():
            return Gdk.pixbuf_get_from_window(self.window, 50, 10, 1, 1).get_pixels()[0]

        first = pulse()
        wait_for(f'{owner} live page animation', lambda: pulse() != first)
        print(owner, 'live frames')

    def frame(self, popup_text=None):
        # Read the X server's root pixels independently of the Chromium screencast.
        colors = {'A': (187, 51, 17), 'B': (17, 119, 170)}
        text = self.text
        if popup_text is not None:
            colors = {'A': (34, 170, 51), 'B': (221, 170, 34)}
            text = popup_text

        def visible():
            rgb = Gdk.pixbuf_get_from_window(self.window, 10, 10, 21, 1).get_pixels()
            return tuple(rgb[:3]) == colors[self.owner] and rgb[60] == len(text) * 10

        wait_for(f'{self.owner} frame {colors[self.owner]} with {len(text)} characters', visible)

    def input(self, *args):
        subprocess.run(['xdotool', *args], env=self.env, check=True, timeout=5)

    def click(self, y):
        self.input('mousemove', '270', str(y), 'click', '1')

    def type_scroll(self, text, automated=False):
        before = self.page.js('scrollY')
        self.click(65)
        if automated:
            self.page.call('Input.insertText', text=text)
        else:
            self.input('type', text)
        self.input('mousemove', '200', '340', 'click', '5')
        self.text += text
        wait_for(f'{self.owner} text {self.text} and scroll past {before}',
                 lambda: self.page.js('field.value') == self.text and self.page.js('scrollY') > before)
        self.frame()
        print(self.owner, self.text, self.page.js('scrollY'))

    def disconnect(self):
        self.view.terminate()
        assert self.view.wait(timeout=4) == -signal.SIGTERM
        print(self.owner, 'view disconnected')


def exercise(pool, manual, peer):
    print('Manual input on', manual.owner, 'peer', peer.owner)
    concurrent = pool.submit(manual.type_scroll, 'one')
    peer.type_scroll('go', automated=True)
    peer.click(130)
    peer.frame(popup_text='')
    concurrent.result()
    concurrent = pool.submit(manual.type_scroll, 'two')
    peer.click(65)
    word = 'red' if peer.owner == 'A' else 'blue'
    peer.input('type', word)
    wait_for('popup text', lambda: peer.page.js('child.field.value') == word)
    peer.frame(popup_text=word)
    concurrent.result()
    peer.click(130)
    wait_for('popup reply', lambda: peer.page.js('answer.textContent') == word)
    peer.frame()
    print(peer.owner, 'popup', word)

    path = Path.home() / (peer.owner.lower() + '.txt')
    path.write_text('fixture-' + peer.owner)
    peer.click(195)
    search = ['xdotool', 'search', '--onlyvisible', '--name', '^Choose file$']
    wait_for('native chooser on ' + peer.owner,
             lambda: subprocess.run(search, stdout=subprocess.DEVNULL, env=peer.env).returncode == 0)
    concurrent = pool.submit(manual.type_scroll, 'three')
    peer.input('key', 'ctrl+l', 'type', str(path))
    concurrent.result()
    peer.input('key', 'Return')
    wait_for('file delivery', lambda: peer.page.js('file.files.length') == 1)
    assert peer.page.js('file.files[0].name') == path.name
    assert peer.page.js('file.files[0].text()') == path.read_text()
    print(peer.owner, 'chosen', path.name, path.read_text())
    peer.frame()
    assert peer.page.js('account()') == 'demo'
    peer.click(260)
    wait_for('submission receipt', lambda: peer.page.js('receipt.textContent') == 'accepted')


def main():
    if not __debug__ or not os.getuid() or {name for _, name in socket.if_nameindex()} != {'lo'}:
        raise RuntimeError('Requires assertions, an ordinary user and only loopback')
    origin = serve()
    browser = launch()
    sandbox = browser.open('chrome://sandbox/')
    status = ' '.join(sandbox.js('document.body.innerText').split())
    for check in ('Layer 1 Sandbox Namespace', 'PID namespaces Yes',
                  'Network namespaces Yes', 'Seccomp-BPF sandbox Yes'):
        assert check in status, status
    print(os.getuid(), browser.call('Browser.getVersion')['product'], status)
    sandbox.call('Page.close')
    a, b = [browser.open(origin + '/' + owner) for owner in 'AB']
    assert b.js('account()') == 'guest'
    assert a.js('login()') == 'demo'
    assert b.js('account()') == 'demo'
    print('A login, B recheck OK')
    os.environ['XAUTHORITY'] = os.path.abspath('authority')
    Path('authority').touch(mode=0o600)
    left = Screen('A', a, ':90')
    right = Screen('B', b, ':91')
    with ThreadPoolExecutor(2) as pool:
        other = pool.submit(right.type_scroll, 'beta', True)
        left.type_scroll('alpha', True)
        other.result()
        exercise(pool, left, right)
        exercise(pool, right, left)
    left.disconnect()
    right.type_scroll('end')
    assert a.js('field.value') == 'alphaonetwothreego'
    assert b.js('field.value') == 'betagoonetwothreeend'
    effects = b.js("fetch('/effects').then(r => r.json())")
    assert effects == [
        ['B', 'betago', 'blue', 'b.txt', 'fixture-B'],
        ['A', 'alphaonetwothreego', 'red', 'a.txt', 'fixture-A'],
    ], effects
    print('Authenticated effects', effects)
    right.disconnect()
    assert b.js('logout()') == 'guest'
    assert a.js('account()') == 'guest'
    print('B logout, A recheck OK')
    browser.call('Browser.close')
    print('PASS')


if __name__ == '__main__':
    main()
