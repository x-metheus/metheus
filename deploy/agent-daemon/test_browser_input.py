"""Exercise the ordered GTK and Chromium streams when a popup closes itself."""

import asyncio
import json
import socket
import unittest

from browser import BrowserView, Chromium, Page


class BrowserInput(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.chrome = Chromium()
        self.view = BrowserView(self.chrome, None, 'fixture', lambda: None)
        self.view.presented.set()
        self.cdp = await self.connect(self.chrome)
        self.gtk = await self.connect(self.view)
        for target in ('main', 'popup'):
            page = Page(self.view, target)
            page.session = target + '-session'
            self.chrome.sessions[page.session] = page

    async def finish(self, task):
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)

    async def connect(self, endpoint):
        local, remote = socket.socketpair()
        incoming, endpoint.writer = await asyncio.open_connection(sock=local)
        reader, writer = await asyncio.open_connection(sock=remote)
        receiver = asyncio.create_task(endpoint.receive(incoming))
        self.addCleanup(endpoint.writer.close)
        self.addAsyncCleanup(self.finish, receiver)
        self.addCleanup(writer.close)
        return reader, writer

    async def release(self, target):
        self.gtk[1].write(json.dumps(dict(target=target, kind='mouse',
            event=dict(type='mouseReleased', button='left', x=70, y=100))).encode() + b'\n')
        command = json.loads((await self.cdp[0].readuntil(b'\0'))[:-1])
        self.assertEqual(command['sessionId'], target + '-session')
        self.assertEqual(command['method'], 'Input.dispatchMouseEvent')

    async def close_popup(self):
        # Chromium can destroy the popup during onclick without ever sending
        # the Input.dispatchMouseEvent reply. The main tab stays connected.
        event = dict(method='Target.targetDestroyed', params=dict(targetId='popup'))
        self.cdp[1].write(json.dumps(event).encode() + b'\0')
        self.assertEqual(json.loads(await self.gtk[0].readline())['kind'], 'close')

    async def drain(self):
        stop = asyncio.create_task(self.view.drain('stop', release=True))
        self.addAsyncCleanup(self.finish, stop)
        while True:
            command = json.loads(await self.gtk[0].readline())
            if command['kind'] == 'drain':
                break
        self.gtk[1].write(json.dumps(dict(command, verified=True)).encode() + b'\n')
        return stop

    async def test_popup_destruction_ends_only_its_own_pending_input(self):
        async with asyncio.timeout(2):
            await self.release('popup')
            await self.close_popup()
            stop = await self.drain()
            command = json.loads((await self.cdp[0].readuntil(b'\0'))[:-1])
            self.assertEqual(command['method'], 'Target.getTargetInfo')
            self.assertEqual(command['params']['targetId'], 'main')
            result = dict(targetInfo=dict(targetId='main'))
            self.cdp[1].write(json.dumps(dict(id=command['id'], result=result)).encode() + b'\0')
            await stop

    async def test_other_tab_still_needs_its_input_acknowledgement(self):
        async with asyncio.timeout(3):
            await self.release('main')
            await self.close_popup()
            stop = await self.drain()
            with self.assertRaises(TimeoutError):
                await stop


if __name__ == '__main__':
    unittest.main()
