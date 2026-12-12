"""Exercise the real session socket inside the deployment image as desktop."""

import asyncio
import contextlib
import json
import os
from pathlib import Path
import socket
import tempfile
import unittest
import uuid
import zipfile

import screens


def identifier():
    return str(uuid.uuid4())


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
    async def test_project_install_uses_the_image_uv_and_a_fresh_local_target(self):
        await self.start()
        bot = identifier()
        revision = (await self.request(bot))['revision']
        root = Path('projects')
        root.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=root) as directory:
            project = Path(directory)
            wheel = project / 'demo-1.0-py3-none-any.whl'
            with zipfile.ZipFile(wheel, 'w') as archive:
                archive.writestr('demo.py', 'answer = 42\n')
                archive.writestr('demo-1.0.dist-info/METADATA', 'Metadata-Version: 2.1\nName: demo\nVersion: 1.0\n')
                archive.writestr('demo-1.0.dist-info/WHEEL', 'Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n')
                archive.writestr('demo-1.0.dist-info/RECORD', 'demo.py,,\n')
            target = project / '.packages'
            target.symlink_to(Path.home())
            args = dict(cwd=str(project), package=wheel.name)
            self.assertNotIn('result', await self.request(bot, 'install', revision, **args))
            target.unlink()
            result = await self.request(bot, 'install', revision, **args)
            self.assertEqual(result.get('screen'), 'idle', result)
            self.assertEqual(result['result']['exit_code'], 0, result)
            self.assertEqual((target / 'demo.py').read_text(), 'answer = 42\n')
            self.assertNotIn('result', await self.request(bot, 'install', revision, **args))

    async def test_thumbnail_requires_active_screen_and_preserves_idle_deadline(self):
        await self.start(idle_seconds=12, limit=1)
        a, b, lease = identifier(), identifier(), identifier()
        ra = await self.open(a)
        await self.request(a, 'retain', ra, kind='work', lease=lease)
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

    async def test_retained_activity(self):
        await self.start(idle_seconds=12)
        bot = identifier()
        revision = await self.open(bot)
        for kind in ('viewer', 'work'):
            lease = identifier()
            self.clock.advance(11)
            result = await self.request(bot, 'retain', revision, kind=kind, lease=lease)
            self.assertEqual(result.get('screen'), 'active', result)
            self.clock.advance(900)
            self.assertEqual((await self.request(bot))['screen'], 'active')
            await self.request(bot, 'release', revision, lease=lease)
        self.clock.advance(11)
        await self.request(bot, 'release', revision, lease=lease)
        self.assertEqual((await self.request(bot))['screen'], 'active')
        self.clock.advance(1)
        await self.wait_screen(bot, 'idle')

    async def test_takeover_and_pending_handback(self):
        await self.start(idle_seconds=12)
        bot = identifier()
        revision = await self.open(bot)
        work, viewer = identifier(), identifier()
        await self.request(bot, 'retain', revision, kind='work', lease=work)
        await self.request(bot, 'retain', revision, kind='viewer', lease=viewer)
        failed = identifier()
        result = await self.request(bot, 'stop', revision, next_revision=failed)
        self.assertEqual(result['status'], 'temporarily_unavailable')
        self.assertEqual((await self.request(bot))['status'], 'paused')
        self.assertEqual((await self.request(bot, 'resume', failed, next_revision=identifier()))['status'],
                         'temporarily_unavailable')
        self.assertEqual((await self.request(bot))['revision'], failed)
        await self.request(bot, 'release', failed, lease=work)
        controlled = identifier()
        self.assertEqual((await self.request(bot, 'stop', failed, next_revision=controlled))['status'], 'stopped')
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

    async def test_stop_invalidates_pending_open_and_keeps_other_bots_running(self):
        await self.start(limit=1)
        a, b, c = identifier(), identifier(), identifier()
        ra = await self.open(a)
        rb = (await self.request(b))['revision']
        rc = (await self.request(c))['revision']
        one, two = identifier(), identifier()
        await self.request(a, 'retain', ra, kind='viewer', lease=one)
        await self.request(a, 'retain', ra, kind='work', lease=two)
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

    async def test_simultaneous_release_only_reclaims_one_screen_per_waiter(self):
        await self.start(limit=2)
        a, b, c = identifier(), identifier(), identifier()
        ra, rb, rc = await self.open(a), await self.open(b), (await self.request(c))['revision']
        viewer, work = identifier(), identifier()
        await self.request(a, 'retain', ra, kind='viewer', lease=viewer)
        await self.request(b, 'retain', rb, kind='work', lease=work)
        self.assertEqual((await self.request(c, 'open', rc))['screen'], 'queued')
        await asyncio.gather(self.request(a, 'release', ra, lease=viewer),
                             self.request(b, 'release', rb, lease=work))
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
        await self.request(second['bot'], 'retain', second['revision'], kind='work', lease=protected)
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
