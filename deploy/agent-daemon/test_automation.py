"""Run inside the offline Linux image as desktop, with a disposable home."""

import asyncio
import json
import os
import signal
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

from Xlib import X, display

from test_application import GTK
from test_lifecycle import SessionTest, identifier
from test_screens import CRASH, TERMINALS


def terminals():
    return json.loads(subprocess.check_output([sys.executable, '-I', '-c', TERMINALS]))


class Automation(SessionTest):
    async def held_readback(self, bot, lease=None):
        await self.start(limit=1)
        before = terminals()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        if lease:
            await self.request(bot, 'retain', revision, kind='viewer', lease=lease)
        state = Path(self.path).with_name('A')
        gtk = await asyncio.create_subprocess_exec(sys.executable, '-I', '-c', GTK, 'A', state,
                                                   env=os.environ | env)

        async def cleanup():
            if gtk.returncode is None:
                gtk.kill()
            await gtk.wait()

        self.addAsyncCleanup(cleanup)
        async with asyncio.timeout(8):
            while not state.exists():
                await asyncio.sleep(.02)
            while True:
                reply = await self.request(bot, 'controls', revision)
                note = next((item for item in reply['controls'] if item['name'] == 'Note A'), None)
                if note:
                    break
                await asyncio.sleep(.02)
            # The fixture records the edit and stops before answering AT-SPI.
            state.with_suffix('.block').touch()
            typing = asyncio.create_task(self.request(bot, 'type_text', revision,
                                                       element=note['element'], text='甲'))
            while json.loads(state.read_text())[0] != '甲':
                await asyncio.sleep(.01)
        self.assertFalse(typing.done())
        return revision, env, gtk, typing

    async def test_display_lost_during_readback_stays_lost_under_pressure(self):
        bot = identifier()
        _, env, _, typing = await self.held_readback(bot)
        crash = await asyncio.create_subprocess_exec(sys.executable, '-I', '-c', CRASH, env=os.environ | env)
        self.assertEqual(await crash.wait(), 0)
        await typing
        await self.wait_screen(bot, 'lost')
        # Loss is visible while the old display is still being torn down.
        second = identifier()
        await self.request(second, 'open', (await self.request(second))['revision'])
        await self.wait_screen(second, 'active')
        await self.open(identifier())
        self.clock.advance(901)
        self.assertEqual((await self.request(bot))['screen'], 'lost')

    async def test_readback_after_viewer_release_admits_waiting_screen(self):
        bot, waiting, lease = identifier(), identifier(), identifier()
        revision, _, gtk, typing = await self.held_readback(bot, lease)
        other = (await self.request(waiting))['revision']
        self.assertEqual((await self.request(waiting, 'open', other))['screen'], 'queued')
        await self.request(bot, 'release', revision, lease=lease)
        self.assertEqual((await self.request(waiting))['screen'], 'queued')
        gtk.send_signal(signal.SIGCONT)
        self.assertEqual((await typing).get('effect'), 'verified')
        await self.wait_screen(waiting, 'active')
        self.assertEqual((await self.request(bot))['screen'], 'idle')

    async def wait_for_window(self, env, title):
        async with asyncio.timeout(5):
            while True:
                query = await asyncio.create_subprocess_exec(
                    'xdotool', 'getactivewindow', 'getwindowname', env=os.environ | env,
                    stdout=asyncio.subprocess.PIPE)
                output, _ = await query.communicate()
                if output.strip() == title.encode():
                    return
                await asyncio.sleep(.02)

    async def test_terminal_renders_distinct_chinese_glyphs(self):
        await self.start()
        before = terminals()
        bot, grant = identifier(), identifier()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        stopped = await self.request(bot, 'stop', revision, next_revision=grant)
        self.assertEqual(stopped['status'], 'stopped')
        with patch.dict(os.environ, env):
            connection = display.Display()
        self.addCleanup(connection.close)
        terminal = connection.get_input_focus().focus
        size = terminal.get_geometry()
        self.assertLessEqual(size.width, connection.screen().width_in_pixels)
        self.assertLessEqual(size.height, connection.screen().height_in_pixels)
        # Separate glyphs so antialiasing from a neighbor cannot affect the comparison.
        command = r"printf '\033[2J\033[H 执 测 执 试 \n\033]2;Rendered\007'" + '\n'
        result = await self.request(bot, 'input', grant, text=command)
        self.assertEqual(result['status'], 'delivered')
        await self.wait_for_window(env, 'Rendered')
        # The 96 by 32 terminal has two pixels of internal padding.
        width, height = size.width // 96, size.height // 32
        cells = [terminal.get_image(2 + column * width, 2, 2 * width, height, X.ZPixmap, 0xffffffff).data
                 for column in (1, 4, 7, 10)]
        self.assertEqual(cells[0], cells[2])
        self.assertEqual(len(set(cells)), 3)

    async def test_busy_terminal_receives_committed_text_before_enter(self):
        await self.check_committed_text('printf %s metheus-测试 > ~/webkit-result', 'metheus-测试')

    async def test_busy_terminal_receives_a_mixed_commit_in_order(self):
        await self.check_committed_text(["printf %s '7-A  测试 文字 B|' >> ~/webkit-result"], '7-A  测试 文字 B|')

    async def check_committed_text(self, commits, expected):
        await self.start()
        bot, control = identifier(), identifier()
        before = terminals()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        stopped = await self.request(bot, 'stop', revision, next_revision=control)
        self.assertEqual(stopped['status'], 'stopped')
        stale = await self.request(bot, 'input', revision, text='过期')
        self.assertEqual(stale['status'], 'temporarily_unavailable')
        # A paste that takes either selection would evict the existing owner.
        with patch.dict(os.environ, env):
            connection = display.Display()
        self.addCleanup(connection.close)
        owner = connection.screen().root.create_window(0, 0, 1, 1, 0, X.CopyFromParent)
        selections = [connection.intern_atom(name) for name in ('PRIMARY', 'CLIPBOARD')]
        for selection in selections:
            owner.set_selection_owner(selection, X.CurrentTime)
        connection.sync()
        receipt = Path('webkit-result')
        self.addCleanup(receipt.unlink, missing_ok=True)
        terminal = int(subprocess.check_output(['xdotool', 'getactivewindow', 'getwindowpid'],
                                               env=os.environ | env))
        wake = None
        for text in commits:
            if not text.isascii() and wake is None:
                # Simulate a busy terminal while the X server continues processing input.
                os.kill(terminal, signal.SIGSTOP)
                wake = asyncio.get_running_loop().call_later(.25, os.kill, terminal, signal.SIGCONT)
                self.addCleanup(wake.cancel)
            result = await self.request(bot, 'input', control, text=text)
            self.assertEqual(result['status'], 'delivered', result)
        for pressed in (True, False):
            event = dict(kind='key', code='Enter', pressed=pressed)
            result = await self.request(bot, 'input', control, event=event)
            self.assertEqual(result['status'], 'delivered', result)
        resumed = await self.request(bot, 'resume', control, next_revision=identifier())
        self.assertEqual(resumed['status'], 'available')
        async with asyncio.timeout(2):
            while not receipt.exists() or not receipt.stat().st_size:
                await asyncio.sleep(.01)
        self.assertEqual(receipt.read_bytes(), expected.encode())
        for selection in selections:
            self.assertEqual(connection.get_selection_owner(selection), owner)

    async def test_text_requires_a_foreground_window_after_terminal_loss(self):
        await self.start()
        before = terminals()
        bot, grant = identifier(), identifier()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        stopped = await self.request(bot, 'stop', revision, next_revision=grant)
        self.assertEqual(stopped['status'], 'stopped')
        terminal = int(subprocess.check_output(['xdotool', 'getactivewindow', 'getwindowpid'],
                                               env=os.environ | env))
        self.assertEqual(Path(f'/proc/{terminal}/comm').read_text().strip(), 'xterm')
        os.kill(terminal, signal.SIGKILL)
        async with asyncio.timeout(3):
            while terminals() != before:
                await asyncio.sleep(.01)
        for text in ('测试', 'example'):
            with self.subTest(text=text):
                result = await self.request(bot, 'input', grant, text=text)
                self.assertEqual(result['status'], 'temporarily_unavailable')
        self.assertEqual((await self.request(bot))['status'], 'paused')

    async def test_exiting_the_terminal_does_not_lose_the_desktop(self):
        await self.start()
        before = terminals()
        bot = identifier()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        process = await asyncio.create_subprocess_exec('xdotool', 'type', '--delay', '2', 'exit\n',
                                                       env=os.environ | env)
        self.assertEqual(await process.wait(), 0)
        async with asyncio.timeout(5):
            while True:
                result = await self.request(bot, 'windows', revision)
                self.assertEqual(result.get('screen'), 'active', result)
                if 'Terminal' not in result['windows']:
                    break
        self.assertEqual((await self.request(bot))['screen'], 'active')


if __name__ == '__main__':
    unittest.main()
