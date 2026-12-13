"""One disposable Chromium profile and one DevTools connection per page."""

import json
from pathlib import Path
import subprocess
import time

import websocket


def wait_for(description, read):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(0.03)
    raise TimeoutError(f'Timed out waiting for {description}')


class Connection:
    def __init__(self, url):
        self.url = url
        self.ws = websocket.create_connection(url, timeout=5, suppress_origin=True)
        self.sequence = 0

    def send(self, method, **params):
        self.sequence += 1
        self.ws.send(json.dumps(dict(id=self.sequence, method=method, params=params)))

    def receive(self):
        message = json.loads(self.ws.recv())
        if 'error' in message:
            raise RuntimeError(message['error'])
        return message

    def call(self, method, **params):
        self.send(method, **params)
        while True:
            message = self.receive()
            if message.get('id') == self.sequence:
                return message['result']

    def js(self, expression):
        result = self.call('Runtime.evaluate', expression=expression,
                           awaitPromise=True, returnByValue=True)
        if 'exceptionDetails' in result:
            raise RuntimeError(result['exceptionDetails'])
        return result['result'].get('value')

    def open(self, url):
        target = self.call('Target.createTarget', url='about:blank', newWindow=True)['targetId']
        page = Connection(self.url.split('/devtools/')[0] + '/devtools/page/' + target)
        page.call('Page.navigate', url=url)
        wait_for(url, lambda: page.js('document.readyState === "complete" && location.href') == url)
        return page


def launch():
    profile = Path.home() / 'profile'
    proc = subprocess.Popen(['chromium', '--headless', '--no-first-run', '--disable-gpu',
                             '--remote-debugging-port=0', f'--user-data-dir={profile}', 'about:blank'],
                            stderr=open('chromium.log', 'w'))
    port_file = profile / 'DevToolsActivePort'

    def started():
        if proc.poll() is not None:
            raise RuntimeError(Path('chromium.log').read_text()[-600:])
        return port_file.exists() and len(port_file.read_text().splitlines()) == 2

    wait_for('Chromium launch', started)
    port, path = port_file.read_text().splitlines()
    return Connection(f'ws://127.0.0.1:{port}{path}')
