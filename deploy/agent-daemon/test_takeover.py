"""Paired clients and a scripted Chat Completions provider in an offline image."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import base64
import http.client
import io
import json
from pathlib import Path
import queue
import select
import shlex
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def exercise(image, profile, human):
    name = 'metheus415-' + uuid.uuid4().hex[:12]

    def docker(*args, **kwargs):
        return subprocess.check_output(['docker', *args], text=True, **kwargs).strip()

    with tempfile.TemporaryDirectory(prefix='paired-') as tmp:
        tls = Path(tmp) / 'tls'
        tls.mkdir()
        cert, key = Path(tmp) / 'cert', Path(tmp) / 'key'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-subj', '/CN=localhost', '-addext', 'subjectAltName=IP:127.0.0.1',
                        '-keyout', key, '-out', cert], check=True, stderr=subprocess.DEVNULL)
        pem = tls / 'server.pem'
        pem.write_bytes(cert.read_bytes() + key.read_bytes())
        pem.chmod(0o444)
        docker('run', '--pull=never', '-d', '--network=none', '--name', name, '--user=0:0',
               '--cap-drop=ALL', '--cap-add=SETUID', '--cap-add=SETGID', '--security-opt=no-new-privileges',
               '--shm-size=256m', '--security-opt=seccomp=' + str(Path(profile).resolve()),
               '-v', f'{tls}:/home/daemon/tls:ro', '-v', f'{Path(__file__).resolve()}:/test.py:ro',
               '-e', 'OPENAI_BASE_URL=http://127.0.0.1:5800/v1', image)
        try:
            deadline = time.monotonic() + 45
            while True:
                try:
                    docker('exec', '-u', 'metheus', name, 'python3', '-Ic',
                           'import socket; socket.create_connection(("127.0.0.1",8443),1)', stderr=subprocess.DEVNULL)
                    break
                except subprocess.CalledProcessError:
                    if time.monotonic() >= deadline or docker('inspect', '-f', '{{.State.Running}}', name) != 'true':
                        raise
            codes = [docker('exec', name, 'pair-device', 'Fixture ' + side) for side in 'AB']
            subprocess.run(['docker', 'exec', '-i', '-u', 'nobody', '-w', '/', name, 'python3', '-Iu', '/test.py'],
                           text=True, input=json.dumps([cert.read_text(), codes, human]), check=True, timeout=240)
        finally:
            docker('rm', '-fv', name)


TIMEOUT = 15
BASE = 'http://127.0.0.1:5800'
requests = queue.Queue()
received = []
COLORS = {'A': 'bb3311', 'B': '1177aa', 'childA': '22aa33', 'childB': 'ddaa22'}
changed = threading.Condition()
records = []
positions = {}
interrupted_side = None


def record(*entry):
    with changed:
        records.append(entry)
        changed.notify_all()


def wait(*entry):
    with changed:
        assert changed.wait_for(lambda: entry in records, TIMEOUT), (entry, records[-8:])


def page(name):
    side = name[-1]
    action = 'window.close()' if name.startswith('child') else f"window.open('/child{side}')"
    return f'''<meta name="current-user" content="demo"><title>Page {name}</title>
    <body bgcolor="#{COLORS[name]}">
    <style>input,button{{position:absolute;left:20px;width:280px;height:50px}}</style>
    <input style="top:30px" name="memo" oninput="log('input',this.value)" onblur="log('blur',this.value)">
    <button style="top:100px" onclick="{action}">Popup</button>
    <input style="top:170px" type="file" onchange="this.files[0].text().then(t=>log('file',t))">
    <button style="top:240px" onclick="log('submit','counted')">Submit</button>
    <script>
    function log(kind, text) {{fetch('/record',{{method:'POST',body:JSON.stringify(['{name}',kind,text]),keepalive:true}})}}
    fetch('/identity').then(r=>r.text()).then(account=>log('account',account))
    </script>'''


def get(path, timeout=TIMEOUT):
    with urllib.request.urlopen(BASE + path, timeout=timeout) as reply:
        return reply.read().decode()


def terminal(side):
    # A desktop macro launched through the paired terminal before handback.
    # It inherits only this screen's session. An approved command starts it.
    def x(*args):
        subprocess.run(['xdotool', *map(str, args)], check=True, timeout=TIMEOUT, stdout=subprocess.DEVNULL)

    filename = Path.home() / (side + '.txt')
    filename.write_text('fixture-' + side)
    left, top = json.loads(get('/ready/' + side, 90))

    def click(y):
        x('mousemove', left + 90, top + y, 'click', 1)

    x('key', 'ctrl+l', 'type', 'clip' + side.lower())
    x('key', 'ctrl+a', 'ctrl+c')
    click(55)
    x('type', 'bot' + side.lower())
    get('/typing/' + side, 60)
    x('key', 'ctrl+v')
    click(125)
    get('/popup/' + side)
    click(55)
    x('type', 'child' + side.lower())
    click(125)
    get('/main/' + side)
    click(195)
    x('search', '--sync', '--onlyvisible', '--name', '^Choose file$')
    x('key', 'ctrl+l', 'type', str(filename))
    x('key', 'Return')
    get('/chosen/' + side)
    click(55)
    x('key', 'End', 'ctrl+v')
    get('/done/' + side)


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, text, mime='text/plain', **headers):
        self.send_response(200)
        self.send_header('Content-Type', mime + '; charset=utf-8')
        for name, value in headers.items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(text.encode())

    def do_GET(self):
        if self.path == '/page':
            return self.reply('<meta name="current-user" content="demo"><a href="/report">Report</a>',
                              'text/html', **{'Set-Cookie': 'login=demo; HttpOnly; Path=/'})
        if self.path == '/report':
            assert self.headers.get('Cookie') == 'login=demo'
            return self.reply('Metheus-418-核对', **{'Content-Disposition': 'attachment; filename="report.txt"'})
        action, _, side = self.path[1:].partition('/')
        if action == 'browser-visible':
            record(side, action)
            return self.reply('ok')
        if action in ('ready', 'work', 'typing', 'popup', 'main', 'chosen', 'done'):
            record(side, action)
            if action == 'ready':
                with changed:
                    assert changed.wait_for(lambda: (side, 'work') in records, 90)
                return self.reply(json.dumps(positions[side]))
            if action in ('work', 'typing') and side == interrupted_side:
                # Release both scripts at the grant. If either is still alive
                # it can now paste or deliver its result. Waiting for the
                # scripts' own timeouts would hide a missed cancellation.
                wait(side, 'controlled')
                if select.select([self.connection], [], [], 0)[0] and not self.connection.recv(1):
                    record(side, action, 'closed')
                    return
                record(side, action, 'late')
                return self.reply('completed-' + side)
            if action == 'work':
                wait(side, 'done')
            elif action != 'done':
                wait(side, action, 'continue')
            return self.reply('completed-' + side)
        if self.path == '/identity':
            record('identity', 'request')
        if (self.path == '/identity' and self.headers.get('Cookie') == 'login=demo'
                and ('identity', 'hold') in records and ('identity', 'closed') not in records):
            record('identity', 'started')
            self.connection.settimeout(TIMEOUT)
            assert not self.connection.recv(1)
            record('identity', 'closed')
            return
        if self.path == '/identity':
            self.reply('demo' if self.headers.get('Cookie') == 'login=demo' else 'signed out')
        elif self.path in ('/verifyA', '/verifyB'):
            self.reply(page(self.path[-1]).replace('name="memo"', 'autocomplete="one-time-code"'), 'text/html')
        elif self.path[1:] in COLORS:
            self.reply(page(self.path[1:]), 'text/html',
                       **({'Set-Cookie': 'login=demo; Path=/; HttpOnly'} if self.path == '/A' else {}))
        else:
            self.send_error(404)

    def do_POST(self):
        if self.path == '/record':
            record(*json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            return self.reply('ok')
        assert self.path == '/v1/chat/completions'
        assert self.headers['Authorization'] == 'Bearer fixture-provider-key'
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        received.append(request)
        response = queue.Queue()
        review = 'Bot approval reviewer' in str(request['messages'][0]['content'])
        if review:
            calls = []
        else:
            requests.put((request, response))
            calls = response.get(timeout=TIMEOUT)
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        delta = dict(role='assistant')
        if calls:
            delta['tool_calls'] = [dict(index=i, id='call_' + uuid.uuid4().hex[:12], type='function',
                                        function=dict(name=name, arguments=json.dumps(args)))
                                   for i, (name, args) in enumerate(calls)]
        else:
            delta['content'] = (json.dumps(dict(always_ask='no_match', allow_without_asking='no_match'))
                                if review else 'Done.')
        for data, finish in [(delta, None), ({}, 'tool_calls' if calls else 'stop')]:
            chunk = dict(id='chatcmpl-fixture', object='chat.completion.chunk', created=1,
                         model=request['model'], choices=[dict(index=0, delta=data, finish_reason=finish)])
            self.wfile.write(('data: ' + json.dumps(chunk) + '\n\n').encode())
        self.wfile.write(b'data: [DONE]\n\n')


def model():
    return requests.get(timeout=TIMEOUT)


def events(response):
    for line in response:
        if line.startswith(b'event:'):
            kind = line[6:].strip().decode()
        if line.startswith(b'data:'):
            yield kind, json.loads(line[5:])


class Client:
    def __init__(self, side, code, tls):
        self.side, self.tls = side, tls
        self.token = None
        self.protocol = self.request('/health')['protocolVersion']
        self.token = self.request('/api/pairing/exchange', dict(code=code))['token']
        self.bot = '/bots/' + self.request('/bots', dict(name=side), status=201)['id']
        self.approvals = events(self.request(self.bot + '/events', stream=True))
        self.connect()

    def request(self, path, body=None, *, status=200, stream=False, method=None):
        conn = http.client.HTTPSConnection('127.0.0.1', 8443, context=self.tls, timeout=TIMEOUT)
        headers = {'Content-Type': 'application/json', 'Connection': 'close'}
        if self.token:
            headers['Authorization'] = 'Bearer ' + self.token
            headers['X-Metheus-Protocol-Version'] = str(self.protocol)
        conn.request(method or ('POST' if body is not None else 'GET'), path,
                     json.dumps(body) if body is not None else None, headers)
        reply = conn.getresponse()
        assert reply.status == status, (path, reply.status)
        if stream:
            return reply
        with reply:
            data = reply.read()
            return json.loads(data) if data else None

    def connect(self, status='running'):
        self.stream = self.request(self.bot + '/computer/controller', stream=True)
        self.controls = events(self.stream)
        self.expect(status)

    def frame(self, feed, name):
        from PIL import Image

        deadline = time.monotonic() + TIMEOUT
        for kind, data in feed:
            assert time.monotonic() < deadline, name
            if kind != 'frame':
                continue
            image = Image.open(io.BytesIO(base64.b64decode(data['jpeg'], validate=True)))
            assert image.size == (1280, 800)

            def matches(point, label):
                return max(abs(x - y) for x, y in zip(image.getpixel(point), bytes.fromhex(COLORS[label]))) < 12

            for label in COLORS:
                if label[-1] != self.side:
                    assert not matches((600, 400), label), 'Frame crossed Bot Screens'
            if matches((600, 400), name):
                left = next(x for x in range(640) if matches((x, 400), name))
                top = next(y for y in range(400) if matches((600, y), name))
                return left, top
        raise AssertionError('Missing frame for ' + name)

    def expect(self, status):
        for kind, data in self.controls:
            if kind == 'control':
                assert data['status'] == status, (status, data['status'], data.get('reason'))
                self.state = data
                return
        raise AssertionError('Controller disconnected')

    def change(self, action, *, stale=None, **args):
        state = stale or self.state
        self.request(self.bot + '/computer/control', dict(connection=state['connection'],
                     revision=state['revision'], action=action, **args),
                     status=409 if stale else 204 if action in ('input', 'event') else 202)

    def takeover(self, **help_request):
        start = time.monotonic()
        self.change('assist' if help_request else 'takeover', **help_request)
        self.expect('stopping')
        self.expect('controlled')
        assert self.state['controller']
        print(self.side, 'controlled in', round((time.monotonic() - start) * 1000), 'ms')

    def handback(self):
        self.change('handback')
        self.expect('handing_back')
        self.expect('running')

    def key(self, *codes):
        for pressed, keys in ((True, codes), (False, reversed(codes))):
            for code in keys:
                self.change('event', event=dict(kind='key', code=code, pressed=pressed))

    def click(self, position):
        for pressed in (True, False):
            self.change('event', event=dict(kind='button', x=position[0], y=position[1], button=1, pressed=pressed))

    def approval(self, name, status='pending'):
        for kind, data in self.approvals:
            if kind == 'approval' and data['status'] == status:
                assert data['tool'] == 'bot_computer_' + name, data['tool']
                return self.bot + '/approvals/' + data['id']
        raise AssertionError('Conversation disconnected')

    def approve(self, name):
        path = self.approval(name)
        self.request(path, dict(decision='approve'), status=202)
        assert self.approval(name, 'allowed') == path

    def message(self, text):
        return self.request(self.bot + '/messages', dict(text=f'On Bot Computer {self.side} {text}'), stream=True)

    def start(self, name, **args):
        stream = self.message('use bot_computer_' + name + '.')
        invoke(model(), name, **args)
        return stream

    def tool(self, name, **args):
        stream = self.start(name, **args)
        self.approve(name)
        request, response = model()
        response.put([])
        assert b'event: committed' in stream.read()
        return request['messages'][-1]['content']


def invoke(call, name, **args):
    request, response = call
    name = 'bot_computer_' + name
    if name not in [tool['function']['name'] for tool in request['tools']]:
        response.put([('tool_search', dict(query=name, source='builtin'))])
        request, response = model()
        assert name in [tool['function']['name'] for tool in request['tools']]
    response.put([(name, args)])


def service():
    with urllib.request.urlopen('http://127.0.0.1:18081/', timeout=3) as response:
        assert response.read().strip() == b'surviving'


def verification(client):
    # No frame wait before requesting help. A cold browser can reach the
    # verification page before the native window acquires focus.
    stream = client.start('browser_open', url=BASE + '/verify' + client.side)
    client.approve('browser_open')
    call = model()
    page_result = call[0]['messages'][-1]['content']
    assert '"page"' in page_result, page_result
    invoke(call, 'browser_read', **json.loads(page_result))
    client.approve('browser_read')
    help_request = next(item['help'] for kind, item in client.approvals
                        if kind == 'item' and item['kind'] == 'computer_help')
    assert help_request['status'] == 'pending' and help_request['reason']['kind'] == 'verification'
    client.takeover(request=help_request['id'])
    left, top = client.frame(client.controls, client.side)
    client.click((left + 90, top + 55))
    client.change('input', text='checked')
    wait(client.side, 'input', 'checked')
    client.handback()
    result, response = model()
    assert 'handback' in str(result['messages'][-1])
    response.put([])
    assert b'event: committed' in stream.read()
    print('Cold verification reached the original field on', client.side)


def capture(client):
    from PIL import Image

    current = client.tool('screenshot')
    url, = [item['image_url']['url'] for item in current if item['type'] == 'image_url']
    assert url.startswith('data:image/png;base64,')
    with Image.open(io.BytesIO(base64.b64decode(url.split(',', 1)[1], validate=True))) as screenshot:
        assert screenshot.getpixel((600, 400)) == tuple(bytes.fromhex(COLORS[client.side]))
    stream = client.start('screenshot')
    client.approve('screenshot')
    before = len(received)
    client.takeover()
    client.frame(client.controls, client.side)
    assert len(received) == before
    client.handback()
    request, response = model()
    assert 'data:image/' not in json.dumps(request)
    assert 'interrupted' in str(request['messages'][-1])
    response.put([])
    assert b'event: committed' in stream.read()
    print('Interrupted screenshot did not reach the image model')


def simultaneous(human, bot):
    side = human.side
    other = bot.side
    with bot.request(bot.bot + '/computer/watch', stream=True) as watch:
        feed = events(watch)
        positions[other] = bot.frame(feed, other)
        command = bot.start('shell', command='python3 /test.py work ' + other)
        bot.approve('shell')
        wait(other, 'typing')
        wait(other, 'input', 'bot' + other.lower())
        text = 'bot' + side.lower()
        for stage, part in zip(('typing', 'popup', 'main', 'chosen'), ('中文', 'English', '继续', 'OK')):
            if stage == 'popup':
                wait('child' + other, 'account', 'demo')
                bot.frame(feed, 'child' + other)
            if stage == 'main':
                wait('child' + other, 'input', 'child' + other.lower())
                bot.frame(feed, other)
            if stage == 'chosen':
                wait(other, 'file', 'fixture-' + other)
            wait(other, stage)
            human.change('input', text=part)
            text += part
            wait(side, 'input', text)
            human.frame(human.controls, side)
            record(other, stage, 'continue')
        request, response = model()
        assert 'completed-' + other in str(request['messages'][-1])
        response.put([])
        assert b'event: committed' in command.read()
        automated = ('bot' + other + 'clip' + other + 'clip' + other).lower()
        wait(other, 'input', automated)
        human.key('ControlLeft', 'KeyV')
        text += 'clip' + side.lower()
        wait(side, 'input', text)
        # An extra keystroke must fail even if a later edit corrected it.
        expected = {side: text, other: automated, 'child' + other: 'child' + other.lower()}
        for entry in records:
            if entry[1] == 'input':
                assert expected[entry[0]].startswith(entry[2]), 'Input crossed screens or fields'
        assert not any(r[:2] == (side, 'blur') for r in records)
        print('Human', side, 'kept focus and clipboard through', other, 'popup, chooser and paste')


def interrupt(human, bot):
    side = human.side
    with human.request(human.bot + '/computer/watch', stream=True) as watch:
        positions[side] = human.frame(events(watch), side)
        command = human.message('submit this form and delegate the coding task.')
        prompt = 'Run the local coding task on Bot Computer ' + side
        model()[1].put([('task', dict(description='Coding task', prompt=prompt))])
        first, second = model(), model()
        root, child = (first, second) if first[0]['messages'][-1]['role'] == 'tool' else (second, first)
        assert prompt in str(child[0]['messages'][-1])
        invoke(child, 'shell', command='python3 /test.py work ' + side)
        human.approve('shell')
        wait(side, 'typing')
        wait(side, 'input', 'bot' + side.lower())
        submit = next(e['element'] for e in human.elements if e['label'] == 'Submit')
        invoke(root, 'browser_click', **human.page, element=submit)
        human.approve('browser_click')
        wait(side, 'submit', 'counted')
        record('identity', 'hold')
        invoke(model(), 'browser_read', **human.page)
        human.approve('browser_read')
        wait('identity', 'started')
        before = len(received)
        human.takeover()
        record(side, 'controlled')
        wait('identity', 'closed')
        service()
        wait(side, 'work', 'closed')
        wait(side, 'typing', 'closed')
        human.frame(human.controls, side)
        assert human.request(human.bot + '/computer/thumbnail') == dict(botComputer='paused')
        checks = records.count(('identity', 'request'))
        simultaneous(human, bot)
        # The new popup checks its account. No other account reads or old
        # page retries may slip through while the person is typing.
        assert records.count(('identity', 'request')) == checks + 1
        # Only the other Bot's discovery, tool and result requests were sent.
        assert len(received) == before + 3, 'Unexpected model request during Takeover'
        for request in received[before:]:
            assert 'On Bot Computer ' + bot.side + ' use bot_computer_shell.' in str(request['messages'])
            assert 'data:image/' not in str(request) and '中文' not in str(request['messages'])
        human.handback()
        for _ in range(2):
            request, response = model()
            assert 'interrupted' in str(request['messages'][-1])
            assert 'completed-' + side not in str(request) and 'data:image/' not in str(request)
            response.put([])
        report, response = model()
        assert 'Done.' in str(report['messages'][-1]) and 'data:image/' not in str(report)
        response.put([])
        assert b'event: committed' in command.read()
        assert records.count((side, 'submit', 'counted')) == 1
        print('Interrupted Subagent, terminal and browser with one counted submission')


def dual(a, b):
    retry = 'echo late > projects/public/retry'
    first = a.start('shell', command=retry)
    a.request(a.approval('shell'), dict(decision='deny'), status=202)
    denied, response = model()
    assert 'denied' in str(denied['messages'][-1])
    response.put([])
    assert b'event: committed' in first.read()
    stream = a.start('shell', command=retry)
    pending = a.approval('shell')
    before = len(received)
    together = threading.Barrier(2, timeout=TIMEOUT)

    def control(client):
        together.wait()
        client.takeover()
        left, top = client.frame(client.controls, client.side)
        client.click((left + 90, top + 55))
        client.key('ControlLeft', 'KeyA')
        client.change('input', text='双' + client.side)
        wait(client.side, 'input', '双' + client.side)

    with ThreadPoolExecutor(2) as pool:
        list(pool.map(control, (a, b)))
    assert a.approval('shell', 'stale') == pending
    service()
    stale = a.state
    a.change('event', event=dict(kind='key', code='ShiftLeft', pressed=True))
    with b.request(a.bot + '/computer/control', stream=True) as observer:
        states = events(observer)
        assert next(states)[1]['status'] == 'controlled'
        a.stream.close()
        after = next(states)[1]
        if after['status'] == 'stopping':
            after = next(states)[1]
        assert after['status'] == 'paused', (after['status'], after.get('reason'))
    a.change('input', stale=stale, text='stale')
    b.key('KeyF')
    b.change('input', text='inish')
    wait('B', 'input', '双Bfinish')
    b.handback()
    assert a.request(a.bot + '/computer/thumbnail') == dict(botComputer='paused')
    assert len(received) == before
    a.connect('paused')
    a.takeover()
    a.change('input', stale=stale, text='late')
    a.change('handback', stale=stale)
    a.key('KeyB')
    a.change('input', text='ack')
    wait('A', 'input', '双Aback')
    a.handback()
    a.request(pending, dict(decision='approve'), status=409)
    request, response = model()
    assert 'interrupted' in str(request['messages'][-1])
    response.put([])
    assert b'event: committed' in stream.read()
    service()
    assert 'no-retry' in a.tool('shell', command='test ! -e projects/public/retry && echo no-retry')
    print('Both controlled, one disconnected, stale input, handback and pending approval rejected')


def desktop_workflow(client=None):
    """Script the same provider for a native desktop or our paired test client."""
    call = model()

    def operation(name, **args):
        nonlocal call
        invoke(call, name, **args)
        if client:
            client.approve(name)
        call = model()
        return call[0]['messages'][-1]['content']

    page = json.loads(operation('browser_open', url=BASE + '/page'))
    page.update(account='demo', identity_path='/identity')
    link = json.loads(operation('browser_read', **page))['elements'][0]
    report = json.loads(operation('browser_download', **page, element=link['element']))['path']
    assert report.startswith('Downloads/') and report.endswith('/report.txt')
    assert 'Metheus-418-核对' in operation('shell', command='cat ' + shlex.quote(report))
    assert 'Attached' in operation('attach', path=report)
    setup = 'mkdir -p projects/public && echo Metheus-loopback > projects/public/index.html'
    assert json.loads(operation('shell', command=setup))['exit_code'] == 0
    assert 'Serving' in operation('shell', command='http.server start 18081', cwd='projects/public')
    local = json.loads(operation('browser_open', url='http://127.0.0.1:18081/'))
    assert 'Metheus-loopback' in operation('browser_read', **local)
    call[1].put([])
    print('Verified report, approved commands, attachment and loopback page', flush=True)


def scheduled(client):
    text = 'Report build results when I send a webhook.'
    with client.request(client.bot + '/messages', dict(text=text), stream=True) as reply:
        model()[1].put([('discover_scheduled_tasks', {})])
        request, response = model()
        assert 'scheduled_tasks' in [tool['function']['name'] for tool in request['tools']]
        response.put([('scheduled_tasks', dict(action='create', name='Build results', evidence=text,
                      instructions='Report build results.', trigger=dict(kind='webhook')))])
        request, response = model()
        response.put([])
        plan = json.loads(request['messages'][-1]['content'])['plan']
        assert b'event: committed' in reply.read()
    hook = client.request(client.bot + '/scheduled-tasks/' + plan['id'] + '/webhook')
    client.request(client.bot + '/computer/open', method='POST')
    with closing(http.client.HTTPSConnection('127.0.0.1', 8443, context=client.tls, timeout=TIMEOUT)) as conn:
        conn.request('POST', hook['path'], json.dumps(dict(build=1)),
                     {'Authorization': 'Bearer ' + hook['token'], 'Content-Type': 'application/json'})
        assert conn.getresponse().status == 202
    request, response = model()
    client.takeover()
    assert next(data for kind, data in client.controls if kind == 'frame')['jpeg']
    name = 'bot_computer_windows'
    response.put([('tool_search', dict(query=name))])
    request, response = model()
    assert json.loads(request['messages'][-1]['content'])['reason'] == 'paused'
    assert name not in [tool['function']['name'] for tool in request['tools']]
    response.put([(name, {})])
    request, response = model()
    blocked = request['messages'][-1]['content']
    assert 'paused' in blocked and 'Takeover' in blocked
    response.put([])
    result = next(data for kind, data in client.approvals if kind == 'committed' and data.get('background'))
    assert result['text'] == 'Done.'
    assert client.request(client.bot + '/capabilities')['botComputer'] == 'paused'
    client.handback()
    print('Scheduled Run could neither discover nor invoke window observation during Takeover')


def run(cert, codes, human):
    global interrupted_side
    interrupted_side = human
    tls = ssl.create_default_context(cadata=cert)
    server = ThreadingHTTPServer(('127.0.0.1', 5800), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    a, b = [Client(side, code, tls) for side, code in zip('AB', codes)]
    a.request('/settings', dict(provider='openai', model='gpt-4.1-mini', apiKey='fixture-provider-key'), method='PUT')
    if human == 'desktop':
        with a.message('download, inspect and attach the report, then serve and read the local project.') as reply:
            desktop_workflow(a)
            assert b'event: committed' in reply.read()
        timeline = a.request(a.bot)['items']
        message = [item['message'] for item in timeline if item['kind'] == 'message'][-1]
        attachment, = message['attachments']
        assert attachment['name'] == 'report.txt'
        with a.request(a.bot + '/attachments/' + attachment['id'], stream=True) as result:
            assert result.read().decode() == 'Metheus-418-核对'
        print('Verified paired attachment bytes')
        return
    if human == 'scheduled':
        scheduled(a)
        return
    if human == 'shortcut':
        a.request(a.bot + '/computer/open', method='POST')
        a.takeover()
        assert next(data for kind, data in a.controls if kind == 'frame')['jpeg']
        # Observe the new window from this terminal without opening it through
        # an executor shortcut or relying on a fixed startup delay.
        a.change('input', text='python3 /test.py visible A')
        a.key('Enter')
        a.key('ControlLeft', 'AltLeft', 'KeyB')
        wait('A', 'browser-visible')
        a.key('ControlLeft', 'KeyL')
        a.change('input', text=BASE + '/A')
        a.key('Enter')
        a.frame(a.controls, 'A')
        a.handback()
        print('Cold browser shortcut preserved the controller through navigation and handback')
        return
    if human == 'verification':
        verification(a)
        verification(b)
        return
    owner, other = (a, b) if human == 'A' else (b, a)
    setup = 'mkdir -p projects/public && echo surviving > projects/public/index.html'
    assert json.loads(owner.tool('shell', command=setup))['exit_code'] == 0
    assert 'Serving' in owner.tool('shell', command='http.server start 18081', cwd='projects/public')
    for client in (a, b):
        client.request(client.bot + '/computer/open', method='POST')
        client.takeover()
        # As in the client, type only after the first live terminal frame.
        assert next(data for kind, data in client.controls if kind == 'frame')['jpeg']
        client.change('input', text='python3 /test.py terminal ' + client.side)
        client.key('Enter')
        wait(client.side, 'ready')
        client.handback()
        opened = client.tool('browser_open', url=BASE + '/' + client.side)
        assert '"page"' in opened, opened
        client.page = json.loads(opened)
        wait(client.side, 'account', 'demo')
        client.page.update(account='demo', identity_path='/identity')
        client.elements = json.loads(client.tool('browser_read', **client.page))['elements']
    interrupt(owner, other)
    capture(owner)
    dual(a, b)
    assert records.count((human, 'submit', 'counted')) == 1
    assert 'Stopped' in owner.tool('shell', command='http.server stop 18081', cwd='projects/public')
    print('Independent service survived,', len(received), 'model requests received')


if __name__ == '__main__':
    if sys.argv[0] == '/test.py' and len(sys.argv) == 3:
        if sys.argv[1] == 'visible':
            subprocess.run(['xdotool', 'search', '--sync', '--onlyvisible', '--name', 'Chromium$'],
                           check=True, timeout=TIMEOUT)
            get('/browser-visible/' + sys.argv[2])
        elif sys.argv[1] == 'terminal':
            terminal(sys.argv[2])
        else:
            print(get('/work/' + sys.argv[2], 60))
    elif sys.argv[1:] == ['--desktop-fixture'] and __debug__:
        TIMEOUT = 600
        with ThreadingHTTPServer(('127.0.0.1', 5800), Fixture) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            print('Ready for one paired desktop Conversation', flush=True)
            desktop_workflow()
            server.shutdown()
    elif len(sys.argv) == 3 and __debug__:
        for scenario in ('shortcut', 'verification', 'A', 'B', 'scheduled', 'desktop'):
            exercise(*sys.argv[1:], scenario)
    elif sys.argv == ['/test.py'] and __debug__:
        run(*json.load(sys.stdin))
    else:
        sys.exit('Usage: python3 test_takeover.py IMAGE BROWSER_SECCOMP_JSON')
