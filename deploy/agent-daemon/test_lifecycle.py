"""Exercise the real session socket inside the deployment image as desktop."""

import asyncio
import contextlib
import json
import os
from pathlib import Path
import signal
import socket
import tempfile
import threading
import unittest
from unittest.mock import patch
import uuid

import screens


def identifier():
    return str(uuid.uuid4())


async def renderer_pid(page):
    """Read the main frame's process ID from the test page's own trace."""
    done = asyncio.Event()
    pids = set()
    forward = page.event

    def event(method, params):
        if method == 'Tracing.dataCollected':
            for entry in params['value']:
                if entry['name'] == 'TracingStartedInBrowser':
                    pids.update(frame['processId'] for frame in entry['args']['data']['frames']
                                if frame['frame'] == page.target)
        elif method == 'Tracing.tracingComplete':
            done.set()
        else:
            forward(method, params)

    with patch.object(page, 'event', event):
        await page.call('Tracing.start', categories='disabled-by-default-devtools.timeline',
                        transferMode='ReportEvents')
        await page.call('Tracing.end')
        await asyncio.wait_for(done.wait(), 2)
    pid, = pids
    return pid


class Clock:
    def __init__(self):
        self.now = 0
        self.timers = {}

    def call_later(self, seconds, callback, *args):
        handle = asyncio.get_running_loop().create_future()
        self.timers[handle] = (self.now + seconds, callback, args)
        return handle

    def advance(self, seconds):
        self.now += seconds
        for handle, (deadline, callback, args) in list(self.timers.items()):
            if deadline <= self.now:
                del self.timers[handle]
                if not handle.cancelled():
                    callback(*args)


class SessionTest(unittest.IsolatedAsyncioTestCase):
    async def start(self, idle_seconds=None, limit=None):
        self.clock = Clock()
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = str(Path(directory.name) / 'sessions.sock')
        listener = socket.socket(socket.AF_UNIX)
        listener.bind(self.path)
        listener.listen()
        if idle_seconds:
            os.environ['METHEUS_BOT_SCREEN_IDLE_SECONDS'] = str(idle_seconds)
        if limit:
            os.environ['METHEUS_BOT_SCREEN_LIMIT'] = str(limit)
        # The embedded server runs on a new loop per test. Close its one
        # shared Chromium process before that loop goes away.
        self.enterContext(patch.object(screens, 'CHROMIUM', screens.Chromium()))
        self.addAsyncCleanup(screens.CHROMIUM.shutdown)
        server = asyncio.create_task(screens.serve(listener, clock=self.clock))

        async def shutdown():
            server.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await server

        self.addAsyncCleanup(shutdown)
        self.addAsyncCleanup(self.cleanup_screens)
        self.bots = set()

    async def request(self, bot, op='probe', revision=None, **fields):
        self.bots.add(bot)
        async with asyncio.timeout(10):
            reader, writer = await asyncio.open_unix_connection(self.path)
            try:
                message = dict(version=1, bot=bot, op=op, **fields)
                if revision:
                    message['revision'] = revision
                writer.write(json.dumps(message).encode() + b'\n')
                await writer.drain()
                result = json.loads(await reader.readline())
                self.assertEqual((result['version'], result['bot']), (1, bot))
                return result
            finally:
                writer.close()
                await writer.wait_closed()

    async def cleanup_screens(self):
        for bot in self.bots:
            current = await self.request(bot)
            await self.request(bot, 'close', current['revision'])

    async def wait_screen(self, bot, screen):
        async with asyncio.timeout(10):
            while True:
                result = await self.request(bot)
                if result.get('screen') == screen:
                    return result

    async def open(self, bot):
        revision = (await self.request(bot))['revision']
        result = await self.request(bot, 'open', revision)
        self.assertEqual(result.get('screen'), 'active', result)
        return revision


class Sessions(SessionTest):
    async def test_screen_rejects_legacy_workspace_operations_without_allocating_a_display(self):
        await self.start()
        bot = identifier()
        idle = await self.request(bot)
        operations = {
            'unserve': dict(port=18212),
            'serve': dict(port=18212, cwd='projects/demo'),
            'wsgi': dict(port=18212, cwd='projects/demo'),
            'shell': dict(command='pwd'),
            'install': dict(cwd='projects/demo', package='example'),
            'read': dict(path='report.txt'),
            'write': dict(path='report.txt', content='test'),
            'edit': dict(path='report.txt', old_text='test', new_text='edited'),
            'attach': dict(path='report.txt'),
        }
        for op, fields in operations.items():
            reply = await self.request(bot, op, idle['revision'], **fields)
            self.assertEqual(reply['status'], 'temporarily_unavailable', op)
            self.assertNotIn('result', reply)
        self.assertEqual(await self.request(bot), idle)

    async def test_stop_cannot_confirm_idle_while_an_upload_is_reading(self):
        await self.start(limit=2)
        bot, other = identifier(), identifier()
        revision = await self.open(bot)

        async def site(reader, writer):
            request = await reader.readuntil(b'\r\n\r\n')
            if request.startswith(b'GET /identity '):
                body = b'demo' if b'session=demo' in request else b'guest'
                headers = b'Content-Type: text/plain'
            else:
                headers = b'Content-Type: text/html\r\nSet-Cookie: session=demo'
                body = (b'<meta name="current-user" content="demo">'
                        b'<input type=file onchange="document.body.innerText=\'delivered\'">')
            writer.write(b'HTTP/1.0 200 OK\r\n' + headers + b'\r\n\r\n' + body)
            await writer.drain()
            writer.close()

        server = await asyncio.start_server(site, '127.0.0.1', 0)
        self.addCleanup(server.close)
        url = f'http://127.0.0.1:{server.sockets[0].getsockname()[1]}/'
        page = (await self.request(bot, 'web_open', revision, url=url))['web']
        signed = dict(**page, account='demo', identity_path='/identity')
        read = (await self.request(bot, 'web_read', revision, **signed))['web']
        entered, release, finished = (threading.Event() for _ in range(3))

        def blocked_read(bot, path):
            entered.set()
            release.wait(10)
            finished.set()
            return dict(name='data.txt', data='ZGF0YQ==')

        paused = identifier()
        with patch('browser_actions.upload', blocked_read):
            upload = asyncio.create_task(self.request(bot, 'web_upload', revision, **signed,
                element=read['elements'][0]['element'], path='projects/demo/data.txt'))
            try:
                self.assertTrue(await asyncio.to_thread(entered.wait, 3))
                stop = await self.request(bot, 'stop', revision, next_revision=paused)
                self.assertFalse(stop.get('observation_idle'), stop)
                self.assertNotEqual(stop['status'], 'stopped')
                await self.open(other)
            finally:
                release.set()
            self.assertTrue(await asyncio.to_thread(finished.wait, 3))
            self.assertNotIn('web', await upload)
        controlled, resumed = identifier(), identifier()
        self.assertEqual((await self.request(bot, 'stop', paused, next_revision=controlled))['status'], 'stopped')
        await self.request(bot, 'resume', controlled, next_revision=resumed)
        page = (await self.request(bot, 'web_pages', resumed))['web']['pages'][0]
        read = (await self.request(bot, 'web_read', resumed, **page, account='demo', identity_path='/identity'))['web']
        self.assertNotIn('delivered', read['text'])

    async def test_thumbnail_requires_active_screen_and_preserves_idle_deadline(self):
        await self.start(idle_seconds=12, limit=1)
        a, b, lease = identifier(), identifier(), identifier()
        ra = await self.open(a)
        await self.request(a, 'retain', ra, kind='viewer', lease=lease)
        idle = await self.request(b)
        rb = idle['revision']
        self.assertNotIn('jpeg', await self.request(b, 'thumbnail', rb))
        self.assertEqual(await self.request(b), idle)
        queued = await self.request(b, 'open', rb)
        self.assertEqual(queued['screen'], 'queued')
        self.assertNotIn('jpeg', await self.request(b, 'thumbnail', rb))
        self.assertEqual(await self.request(b), queued)

        await self.request(a, 'release', ra, lease=lease)
        self.assertEqual((await self.wait_screen(b, 'active'))['revision'], rb)
        self.clock.advance(11)
        frame = await self.request(b, 'thumbnail', rb)
        self.assertEqual((frame['screen'], frame['revision']), ('active', rb))
        self.assertTrue(frame['jpeg'])
        self.clock.advance(1)
        self.assertNotEqual((await self.wait_screen(b, 'idle'))['revision'], rb)

    async def test_live_frames_require_a_current_viewer_and_disconnect_releases_capacity(self):
        import base64
        import io
        from PIL import Image

        await self.start(idle_seconds=12, limit=1)
        a, b = identifier(), identifier()
        ra = await self.open(a)
        rb = (await self.request(b))['revision']
        lease = identifier()
        self.assertNotIn('jpeg', await self.request(a, 'frame', ra, lease=lease))
        async with asyncio.timeout(10):
            reader, writer = await asyncio.open_unix_connection(self.path, limit=2**21)
            self.addCleanup(writer.close)

            async def send(op, **fields):
                message = dict(version=1, bot=a, revision=ra, lease=lease, op=op, **fields)
                writer.write(json.dumps(message).encode() + b'\n')
                return json.loads(await reader.readline())

            retained = await send('retain', kind='viewer', stream=True)
            self.assertEqual(retained['screen'], 'active')
            self.clock.advance(60)
            self.assertEqual((await self.request(b, 'open', rb))['screen'], 'queued')
            frame = await send('frame')
            self.assertEqual((frame['bot'], frame['revision']), (a, ra))
            with Image.open(io.BytesIO(base64.b64decode(frame['jpeg']))) as image:
                self.assertEqual(image.size, (1280, 800))
                image.load()
            writer.close()
            await writer.wait_closed()
            self.assertEqual((await self.wait_screen(b, 'active'))['revision'], rb)
            self.assertNotIn('jpeg', await self.request(a, 'frame', ra, lease=lease))

    async def test_help_holds_only_the_original_screen_until_disconnect_or_stop(self):
        await self.start(limit=1)
        a, b = identifier(), identifier()
        revision = await self.open(a)
        for bot in (a, b):
            reader, writer = await asyncio.open_unix_connection(self.path)
            self.addCleanup(writer.close)
            lease = identifier()
            message = dict(version=1, bot=bot, op='retain', kind='help', stream=True,
                           lease=lease, revision=revision)
            writer.write(json.dumps(message).encode() + b'\n')
            await writer.drain()
            self.assertEqual(json.loads(await reader.readline())['status'], 'available')
            self.assertNotIn('jpeg', await self.request(bot, 'frame', revision, lease=lease))
            if bot == a:
                rb = (await self.request(b))['revision']
                self.assertEqual((await self.request(b, 'open', rb))['screen'], 'queued')
                self.clock.advance(3600)
                self.assertEqual((await self.request(a))['screen'], 'active')
                writer.close()
                await writer.wait_closed()
                revision = (await self.wait_screen(b, 'active'))['revision']
                self.assertEqual((await self.request(a))['screen'], 'idle')
            else:
                stopped = await self.request(b, 'stop', revision, next_revision=identifier())
                self.assertEqual(stopped['status'], 'stopped')
                self.assertEqual(await asyncio.wait_for(reader.read(1), 1), b'')

    async def test_retained_activity(self):
        await self.start(idle_seconds=12)
        bot = identifier()
        revision = await self.open(bot)
        lease = identifier()
        self.clock.advance(11)
        result = await self.request(bot, 'retain', revision, kind='viewer', lease=lease)
        self.assertEqual(result.get('screen'), 'active', result)
        self.clock.advance(900)
        self.assertEqual((await self.request(bot))['screen'], 'active')
        await self.request(bot, 'release', revision, lease=lease)
        self.clock.advance(11)
        await self.request(bot, 'release', revision, lease=lease)
        self.assertEqual((await self.request(bot))['screen'], 'active')
        self.clock.advance(1)
        await self.wait_screen(bot, 'idle')

    async def test_renderer_crash_allows_fresh_control_without_restarting_shared_chromium(self):
        await self.start(limit=2)
        a, b = identifier(), identifier()
        ra, rb = await self.open(a), await self.open(b)
        for bot, revision in ((a, ra), (b, rb)):
            opened = await self.request(bot, 'browser', revision, url='about:blank')
            self.assertEqual(opened.get('browser'), 'active')
        other = (await self.request(b, 'web_pages', rb))['web']
        browser = screens.CHROMIUM.process
        pages = {p.view.bot: p for p in screens.CHROMIUM.targets.values()}
        page = pages[a]
        # Page.crash can time out without a crash event. Terminate only the
        # verified renderer and require Chromium's real targetCrashed event.
        pid = await renderer_pid(page)
        self.assertNotEqual(pid, await renderer_pid(pages[b]))
        fd = os.pidfd_open(pid)
        try:
            self.assertIn(b'--type=renderer', Path(f'/proc/{pid}/cmdline').read_bytes())
            signal.pidfd_send_signal(fd, signal.SIGKILL)
        finally:
            os.close(fd)
        async with asyncio.timeout(2):
            while page not in page.view.crashed:
                await asyncio.sleep(.01)
        self.assertEqual((await self.request(a))['browser'], 'lost')
        # Model a slow GTK reader. Deliver the final tab close in order with
        # the next barrier, so a retry cannot accidentally rely on host speed.
        send = page.view.send
        pending = []

        def buffered(target, kind, **params):
            if kind == 'close' or pending:
                pending.append((target, kind, params))
                if kind != 'drain':
                    return
                for item, event, fields in pending:
                    send(item, event, **fields)
                pending.clear()
            else:
                send(target, kind, **params)

        failed = identifier()
        with patch.object(page.view, 'send', buffered):
            first = await self.request(a, 'stop', ra, next_revision=failed)
            self.assertNotEqual(first['status'], 'stopped')
            self.assertEqual((await self.request(a))['status'], 'paused')
            self.assertEqual((await self.request(b, 'web_pages', rb))['web'], other)
            grant = identifier()
            stopped = await self.request(a, 'stop', failed, next_revision=grant)
        self.assertFalse(pending)
        self.assertEqual(stopped['status'], 'stopped', stopped)
        self.assertTrue(all(stopped[key] for key in ('input_idle', 'target_verified', 'observation_idle', 'cleanup_complete')))
        self.assertEqual((await self.request(a, 'input', ra, text='stale'))['status'], 'temporarily_unavailable')
        fresh = identifier()
        resumed = await self.request(a, 'resume', grant, next_revision=fresh)
        self.assertEqual(resumed['status'], 'available')
        self.assertEqual((await self.request(a, 'browser', fresh, url='about:blank'))['browser'], 'active')
        self.assertIs(screens.CHROMIUM.process, browser)
        self.assertIsNone(browser.returncode)
        self.assertEqual((await self.request(b, 'web_pages', rb))['web'], other)

    async def test_browser_start_does_not_hold_keys_or_outlive_its_grant(self):
        await self.start()
        bot, controlled, resumed = identifier(), identifier(), identifier()
        stopped = await self.request(bot, 'stop', await self.open(bot), next_revision=controlled)
        self.assertEqual(stopped['status'], 'stopped')
        starting, release, finished = asyncio.Event(), asyncio.Event(), asyncio.Event()

        async def cold_start():
            starting.set()
            await release.wait()
            finished.set()
            raise OSError('Sandbox unavailable')

        async def key(code, pressed):
            event = dict(kind='key', code=code, pressed=pressed)
            reply = await self.request(bot, 'input', controlled, event=event)
            self.assertEqual(reply['status'], 'delivered')

        with patch.object(screens.CHROMIUM, 'start', cold_start):
            chord = ('ControlLeft', 'AltLeft', 'KeyB')
            for code in chord:
                await key(code, True)
            await asyncio.wait_for(starting.wait(), 2)
            try:
                async with asyncio.timeout(2):
                    for code in reversed(chord):
                        await key(code, False)
                    reply = await self.request(bot, 'resume', controlled, next_revision=resumed)
                    self.assertEqual(reply['status'], 'available')
            finally:
                release.set()
            await asyncio.wait_for(finished.wait(), 2)
            # Neither a late window nor an error dialog belongs to this grant.
            reply = await self.request(bot, 'windows', resumed)
            self.assertNotIn('browser', reply)
            self.assertEqual(reply['windows'], ['Terminal'])

    async def test_takeover_and_pending_handback(self):
        await self.start(idle_seconds=12)
        bot = identifier()
        revision = await self.open(bot)
        viewer = identifier()
        await self.request(bot, 'retain', revision, kind='viewer', lease=viewer)
        controlled = identifier()
        self.assertEqual((await self.request(bot, 'stop', revision, next_revision=controlled))['status'], 'stopped')
        self.clock.advance(1000)
        self.assertEqual((await self.request(bot, 'input', controlled, text='a'))['status'], 'delivered')
        # #397 sends a second stop on disconnect and keeps the pause durable.
        pending = identifier()
        self.assertEqual((await self.request(bot, 'stop', controlled, next_revision=pending))['status'], 'stopped')
        self.clock.advance(1000)
        self.assertEqual((await self.request(bot, 'input', controlled, text='b'))['status'], 'temporarily_unavailable')
        self.assertEqual((await self.request(bot, 'windows', pending))['status'], 'paused')
        result = await self.request(bot, 'resume', pending, next_revision=identifier())
        self.assertEqual(result['screen'], 'active')
        self.clock.advance(12)
        await self.wait_screen(bot, 'idle')

    async def test_default_limit_reclaims_idle_and_queues_a_third_open_until_release(self):
        await self.start()
        a, b, c, d = (identifier() for _ in range(4))
        ra, rb = await self.open(a), await self.open(b)
        lease = identifier()
        await self.request(a, 'retain', ra, kind='viewer', lease=lease)
        rc = await self.open(c)
        self.assertEqual((await self.request(b))['screen'], 'idle')
        self.assertIn('Terminal', (await self.request(a, 'windows', ra))['windows'])
        controlled = identifier()
        self.assertEqual((await self.request(c, 'stop', rc, next_revision=controlled))['status'], 'stopped')
        rd = (await self.request(d))['revision']
        queued = await self.request(d, 'open', rd)
        self.assertEqual((queued['status'], queued['screen'], queued['reason']),
                         ('available', 'queued', 'screen_limit'))
        self.assertEqual(await self.request(d), queued)
        self.assertEqual(await self.request(d, 'open', rd), queued)
        self.assertEqual((await self.request(c, 'input', controlled, text='c'))['status'], 'delivered')
        self.assertEqual((await self.request(d, 'cancel', rb))['status'], 'temporarily_unavailable')
        cancelled = await self.request(d, 'cancel', rd)
        self.assertEqual(cancelled['screen'], 'idle')
        self.assertNotEqual(cancelled['revision'], rd)
        rb = (await self.request(b))['revision']
        result = await self.request(b, 'windows', rb)
        self.assertEqual(result['screen'], 'queued')
        self.assertNotIn('windows', result)
        await self.request(a, 'release', ra, lease=lease)
        self.assertEqual((await self.wait_screen(b, 'active'))['revision'], rb)
        self.assertEqual((await self.request(a))['screen'], 'idle')
        self.assertEqual(await self.request(d), cancelled)
        self.assertEqual((await self.request(c, 'input', controlled, text='d'))['status'], 'delivered')
        await self.request(c, 'resume', controlled, next_revision=identifier())

    async def test_last_browser_operation_admits_an_existing_waiter(self):
        await self.start(limit=1)
        a, b, lease = identifier(), identifier(), identifier()
        revision = await self.open(a)
        await self.request(a, 'retain', revision, kind='viewer', lease=lease)
        entered, release = asyncio.Event(), asyncio.Event()

        async def site(reader, writer):
            request = await reader.readuntil(b'\r\n\r\n')
            if request.startswith(b'GET /slow '):
                entered.set()
                await release.wait()
            writer.write(b'HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n<title>Ready</title>')
            await writer.drain()
            writer.close()

        server = await asyncio.start_server(site, '127.0.0.1', 0)
        self.addCleanup(server.close)
        url = f'http://127.0.0.1:{server.sockets[0].getsockname()[1]}'
        slow = asyncio.create_task(self.request(a, 'web_open', revision, url=url + '/slow'))
        try:
            await asyncio.wait_for(entered.wait(), 5)
            self.assertEqual((await self.request(b, 'open', (await self.request(b))['revision']))['screen'], 'queued')
            self.assertIn('web', await self.request(a, 'web_open', revision, url=url + '/fast'))
            await self.request(a, 'release', revision, lease=lease)
            self.assertEqual((await self.request(b))['screen'], 'queued')
        finally:
            release.set()
        self.assertIn('web', await slow)
        await self.wait_screen(b, 'active')
        self.assertEqual((await self.request(a))['screen'], 'idle')

    async def test_stop_invalidates_pending_open_and_keeps_other_bots_running(self):
        await self.start(limit=1)
        a, b, c = identifier(), identifier(), identifier()
        ra = await self.open(a)
        rb = (await self.request(b))['revision']
        rc = (await self.request(c))['revision']
        one, two = identifier(), identifier()
        await self.request(a, 'retain', ra, kind='viewer', lease=one)
        await self.request(a, 'retain', ra, kind='viewer', lease=two)
        self.assertEqual((await self.request(b, 'windows', rb))['screen'], 'queued')
        self.assertEqual((await self.request(c, 'open', rc))['screen'], 'queued')
        stopped = identifier()
        self.assertEqual((await self.request(b, 'stop', rb, next_revision=stopped))['status'],
                         'temporarily_unavailable')
        self.assertEqual((await self.request(b, 'open', rb))['status'], 'temporarily_unavailable')
        await self.request(a, 'release', ra, lease=one)
        self.clock.advance(900)
        self.assertEqual((await self.request(a, 'close', ra))['status'], 'temporarily_unavailable')
        self.assertIn('Terminal', (await self.request(a, 'windows', ra))['windows'])
        await self.request(a, 'release', ra, lease=two)
        await self.wait_screen(c, 'active')
        paused = await self.request(b)
        self.assertEqual((paused['screen'], paused['status'], paused['revision']), ('idle', 'paused', stopped))

    async def test_cancel_open_only_withdraws_its_own_queued_request(self):
        await self.start(limit=1)
        a, b, lease = identifier(), identifier(), identifier()
        ra = await self.open(a)
        await self.request(a, 'retain', ra, kind='viewer', lease=lease)
        rb = (await self.request(b))['revision']
        first, second = [dict(device=identifier(), request=identifier()) for _ in range(2)]
        results = await asyncio.gather(*(self.request(b, 'open', rb, **owner) for owner in (first, second)))
        for result, owner in zip(results, (first, second)):
            self.assertEqual(result.get('request'), owner['request'])
        self.assertNotIn('request', await self.request(b))
        self.assertNotIn('request', await self.request(b, device=identifier()))
        for owner in (first, second):
            recovered = await self.request(b, device=owner['device'])
            self.assertEqual(recovered.get('request'), owner['request'])
            self.assertEqual(recovered.get('device'), owner['device'])
            self.assertEqual(recovered['revision'], rb)
            duplicate = await self.request(b, 'open', rb, device=owner['device'], request=identifier())
            self.assertEqual(duplicate.get('request'), owner['request'])
        wrong = dict(first, device=second['device'])
        self.assertNotIn('cancelled', await self.request(b, 'cancel_open', rb, **wrong))
        self.assertNotIn('cancelled', await self.request(b, 'cancel_open', identifier(), **first))
        self.assertTrue((await self.request(b, 'cancel_open', rb, **first))['cancelled'])
        self.assertEqual((await self.request(b))['screen'], 'queued')
        self.assertNotIn('cancelled', await self.request(b, 'cancel_open', rb, **first))
        self.assertTrue((await self.request(b, 'cancel_open', rb, **second))['cancelled'])
        idle = await self.request(b)
        self.assertEqual(idle['screen'], 'idle')
        self.assertNotEqual(idle['revision'], rb)
        new = dict(second, request=identifier())
        rb = idle['revision']
        await self.request(b, 'open', rb, **new)
        self.assertNotIn('cancelled', await self.request(b, 'cancel_open', rb, **second))
        await self.request(a, 'release', ra, lease=lease)
        await self.wait_screen(b, 'active')
        self.assertNotIn('cancelled', await self.request(b, 'cancel_open', rb, **new))
        self.assertNotIn('request', await self.request(b, device=new['device']))
        self.assertEqual((await self.request(b))['screen'], 'active')

    async def test_simultaneous_release_only_reclaims_one_screen_per_waiter(self):
        await self.start(limit=2)
        a, b, c = identifier(), identifier(), identifier()
        ra, rb, rc = await self.open(a), await self.open(b), (await self.request(c))['revision']
        viewer, other = identifier(), identifier()
        await self.request(a, 'retain', ra, kind='viewer', lease=viewer)
        await self.request(b, 'retain', rb, kind='viewer', lease=other)
        self.assertEqual((await self.request(c, 'open', rc))['screen'], 'queued')
        await asyncio.gather(self.request(a, 'release', ra, lease=viewer),
                             self.request(b, 'release', rb, lease=other))
        await self.wait_screen(c, 'active')
        self.assertCountEqual([(await self.request(bot))['screen'] for bot in (a, b)], ['idle', 'active'])

    async def test_concurrent_opens_and_repeated_release(self):
        await self.start(limit=2)
        bots = [identifier() for _ in range(5)]
        probes = await asyncio.gather(*(self.request(bot) for bot in bots))
        results = await asyncio.gather(*(self.request(p['bot'], 'open', p['revision']) for p in probes))
        active = [r for r in results if r.get('screen') == 'active']
        queued = [r for r in results if r.get('screen') == 'queued']
        self.assertEqual((len(active), len(queued)), (2, 3), results)
        first, second = active
        protected = identifier()
        await self.request(second['bot'], 'retain', second['revision'], kind='viewer', lease=protected)
        closes = await asyncio.gather(*(self.request(first['bot'], 'close', first['revision']) for _ in range(2)))
        self.assertCountEqual([r['status'] for r in closes], ['available', 'temporarily_unavailable'])
        async with asyncio.timeout(10):
            while True:
                statuses = await asyncio.gather(*(self.request(q['bot']) for q in queued))
                self.assertTrue(all(s['screen'] in ('queued', 'active') for s in statuses), statuses)
                if any(s['screen'] == 'active' for s in statuses):
                    break
        self.assertEqual(sum(s['screen'] == 'active' for s in statuses), 1)
        for status in statuses:
            if status['screen'] == 'queued':
                await self.request(status['bot'], 'cancel', status['revision'])
        self.assertIn('Terminal', (await self.request(second['bot'], 'windows', second['revision']))['windows'])
        await self.request(second['bot'], 'release', second['revision'], lease=protected)
        self.assertEqual((await self.request(second['bot']))['revision'], second['revision'])

    async def test_continuous_idle(self):
        await self.start()
        bot = identifier()
        revision = await self.open(bot)
        self.clock.advance(899)
        self.assertIn('Terminal', (await self.request(bot, 'windows', revision))['windows'])
        self.clock.advance(899)
        self.assertEqual((await self.request(bot))['screen'], 'active')
        self.clock.advance(1)
        idle = await self.wait_screen(bot, 'idle')
        self.assertNotEqual(idle['revision'], revision)
        self.assertEqual((await self.request(bot, 'open', revision))['status'], 'temporarily_unavailable')


if __name__ == '__main__':
    unittest.main()
