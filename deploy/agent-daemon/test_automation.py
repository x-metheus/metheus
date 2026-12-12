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


# A synthetic coding task. The launcher exits, the agent leads its own session
# and has no terminal descriptors. Each prompt reads the active window and
# enters a shell command. EOF externally witnesses the end of the task.
AGENT = '''
import os, socket, subprocess, sys
if len(sys.argv) == 2:
    subprocess.Popen([sys.executable, __file__, sys.argv[1], 'agent'], start_new_session=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    sys.exit()
with socket.create_connection(('127.0.0.1', int(sys.argv[1]))) as client:
    client.sendall(str(os.getuid()).encode() + b'\\n')
    for line in client.makefile():
        if line == 'stream\\n':
            while True:
                title = subprocess.check_output(['xdotool', 'getactivewindow', 'getwindowname'])
                subprocess.run(['xdotool', 'key', 'Shift_L'], check=True)
                client.sendall(title)
        title = subprocess.check_output(['xdotool', 'getactivewindow', 'getwindowname'])
        subprocess.run(['xdotool', 'type', '--delay', '1', 'echo done > ' + line], check=True)
        client.sendall(title)
'''


def terminals():
    return json.loads(subprocess.check_output([sys.executable, '-I', '-c', TERMINALS]))


SERVICE = '''
visits = 0
def application(environ, start_response):
    global visits
    visits += 1
    start_response('200 OK', [('Content-Type', 'text/plain')])
    return [f'still serving {visits}'.encode()]
'''


class Automation(SessionTest):
    async def test_command_cannot_connect_even_with_desktop_addresses_and_cookie(self):
        await self.start()
        before = terminals()
        bot = identifier()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        # Give the task the exact paths, including the session bus and X cookie.
        # The private peer here is deliberately reachable by the same UID.
        script = f'''python3 - <<'PY'
import os, socket, subprocess
os.environ.update({env!r})
print(subprocess.run(['xdotool', 'getactivewindow'], capture_output=True).returncode != 0)
for path in [{self.path!r}, os.environ['XDG_RUNTIME_DIR'] + '/bus', '/home/daemon/bot-computer.sock']:
    try:
        with socket.socket(socket.AF_UNIX) as peer:
            peer.connect(path)
    except OSError:
        print('blocked')
    else:
        print('accessible')
PY'''
        response = await self.request(bot, 'shell', revision, command=script)
        self.assertEqual(response['result']['output'], 'True\nblocked\nblocked\nblocked\n')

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

    async def test_takeover_cannot_redirect_input_when_cleanup_closes_a_window(self):
        await self.start()
        before = terminals()
        bot = identifier()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        command = "/usr/bin/python3 -Ic 'import tkinter as t; root=t.Tk(); root.title(\"Sign in\"); root.mainloop()'\n"
        process = await asyncio.create_subprocess_exec('xdotool', 'type', '--delay', '1', command,
                                                       env=os.environ | env)
        self.assertEqual(await process.wait(), 0)
        await self.wait_for_window(env, 'Sign in')
        control = identifier()
        result = await self.request(bot, 'stop', revision, next_revision=control)
        await self.wait_for_window(env, 'Terminal')
        self.assertEqual(result.get('reason'), 'stop_unconfirmed', result)
        self.assertEqual((await self.request(bot))['status'], 'paused')
        refused = await self.request(bot, 'input', control, text='wrong window')
        self.assertEqual(refused['status'], 'temporarily_unavailable')
        retry = await self.request(bot, 'stop', control, next_revision=identifier())
        self.assertEqual(retry['status'], 'stopped')

    async def test_closing_a_terminal_before_hangup_delivery_does_not_poison_the_screen(self):
        await self.start()
        bot = identifier()
        before = terminals()
        launch = asyncio.create_subprocess_exec

        async def delay_hangup(*args, **kwargs):
            if any(str(arg).endswith('/work.py') for arg in args):
                # The PTY can disappear before the supervisor handles SIGHUP.
                wrapper = ('import os, signal, sys; '
                           'signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGHUP]); '
                           'os.execv(sys.argv[1], sys.argv[1:])')
                args = (sys.executable, '-I', '-c', wrapper, *args)
            return await launch(*args, **kwargs)

        with patch.object(asyncio, 'create_subprocess_exec', delay_hangup):
            revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        terminal = int(subprocess.check_output(['xdotool', 'getactivewindow', 'getwindowpid'],
                                               env=os.environ | env))
        self.assertEqual(Path(f'/proc/{terminal}/comm').read_text().strip(), 'xterm')
        os.kill(terminal, signal.SIGKILL)
        async with asyncio.timeout(3):
            while terminals() != before:
                await asyncio.sleep(.01)
        closed = await self.request(bot, 'close', revision)
        self.assertEqual(closed['screen'], 'idle')
        stopped = await self.request(bot, 'stop', closed['revision'], next_revision=identifier())
        self.assertEqual(stopped['status'], 'temporarily_unavailable')
        self.assertEqual(stopped.get('screen'), 'idle', stopped)
        self.assertEqual((await self.request(bot))['status'], 'paused')

    async def test_handback_requires_a_responsive_terminal_supervisor(self):
        await self.start()
        before = terminals()
        bot = identifier()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        control = identifier()
        stopped = await self.request(bot, 'stop', revision, next_revision=control)
        self.assertEqual(stopped['status'], 'stopped')
        path = Path('supervisor')
        self.addCleanup(path.unlink, missing_ok=True)
        result = await self.request(bot, 'input', control, text='echo $PPID > supervisor\n')
        self.assertEqual(result['status'], 'delivered')
        async with asyncio.timeout(5):
            while not path.exists() or not path.read_text():
                await asyncio.sleep(.01)
        # A different focused window must not mask a terminal failure.
        app = await asyncio.create_subprocess_exec(
            '/usr/bin/python3', '-Ic', 'import tkinter as t; root=t.Tk(); root.title("Other"); root.mainloop()',
            env=os.environ | env)
        self.addAsyncCleanup(app.wait)
        self.addCleanup(app.terminate)
        await self.wait_for_window(env, 'Other')
        supervisor = int(path.read_text())
        os.kill(supervisor, signal.SIGKILL)
        async with asyncio.timeout(3):
            while Path(f'/proc/{supervisor}').exists():
                await asyncio.sleep(.01)
        after = identifier()
        result = await self.request(bot, 'resume', control, next_revision=after)
        self.assertEqual(result.get('reason'), 'stop_unconfirmed', result)
        self.assertEqual((await self.request(bot))['status'], 'paused')
        command = await self.request(bot, 'shell', after, command='echo wrong')
        self.assertEqual(command['status'], 'temporarily_unavailable')

    async def test_unresponsive_terminal_keeps_the_screen_paused_until_verified_retry(self):
        await self.start()
        before = terminals()
        bot = identifier()
        revision = await self.open(bot)
        env, = [env for env in terminals() if env not in before]
        # Suspend the terminal's parent as a fault injection. Only the public
        # stop, probe and input replies determine whether takeover succeeded.
        path = Path('stalled')
        self.addCleanup(path.unlink, missing_ok=True)
        command = 'kill -STOP $PPID && echo $PPID > stalled\n'
        process = await asyncio.create_subprocess_exec('xdotool', 'type', '--delay', '2', command,
                                                       env=os.environ | env)
        self.assertEqual(await process.wait(), 0)
        async with asyncio.timeout(5):
            while not path.exists() or not path.read_text():
                await asyncio.sleep(.01)
        control = identifier()
        try:
            async with asyncio.timeout(2):
                result = await self.request(bot, 'stop', revision, next_revision=control)
            self.assertEqual(result['status'], 'temporarily_unavailable')
            self.assertEqual(result['reason'], 'stop_unconfirmed')
            self.assertEqual((await self.request(bot))['status'], 'paused')
            refused = await self.request(bot, 'input', control, text='echo wrong')
            self.assertEqual(refused['status'], 'temporarily_unavailable')
        finally:
            os.kill(int(path.read_text()), signal.SIGCONT)
        retry = await self.request(bot, 'stop', control, next_revision=identifier())
        self.assertEqual(retry['status'], 'stopped')
        resumed = await self.request(bot, 'resume', retry['revision'], next_revision=identifier())
        self.assertEqual(resumed['status'], 'available')

    async def test_disconnecting_cancels_the_running_command_and_its_detached_child(self):
        await self.start()
        bot = identifier()
        revision = await self.open(bot)
        connections = asyncio.Queue()
        server = await asyncio.start_server(lambda *pair: connections.put_nowait(pair), '127.0.0.1', 0)
        self.addCleanup(server.close)
        port = server.sockets[0].getsockname()[1]
        _, client = await asyncio.open_unix_connection(self.path)
        self.addCleanup(client.close)
        command = f'''setsid python3 -c 'import socket; socket.create_connection(("127.0.0.1", {port})).recv(1)' & wait'''
        client.write(json.dumps(dict(version=1, bot=bot, revision=revision, op='shell', command=command)).encode() + b'\n')
        reader, writer = await asyncio.wait_for(connections.get(), 5)
        self.addCleanup(writer.close)
        client.close()
        await client.wait_closed()
        self.assertEqual(await asyncio.wait_for(reader.read(1), 2), b'')
        stopped = await self.request(bot, 'stop', revision, next_revision=identifier())
        self.assertEqual(stopped['status'], 'stopped', stopped)
        resumed = await self.request(bot, 'resume', stopped['revision'], next_revision=identifier())
        self.assertEqual(resumed['status'], 'available')

    async def test_takeover_stops_detached_terminal_agent_only_on_its_own_screen(self):
        await self.start()
        a, b = identifier(), identifier()
        connections = asyncio.Queue()
        server = await asyncio.start_server(lambda *pair: connections.put_nowait(pair), '127.0.0.1', 0)
        self.addCleanup(server.close)
        port = server.sockets[0].getsockname()[1]
        script = Path('agent.py')
        script.write_text(AGENT)
        self.addCleanup(script.unlink)

        async def launch(bot):
            before = terminals()
            revision = await self.open(bot)
            env, = [env for env in terminals() if env not in before]
            command = f'python3 agent.py {port}\n'
            process = await asyncio.create_subprocess_exec('xdotool', 'type', '--delay', '2', command,
                                                           env=os.environ | env)
            self.assertEqual(await process.wait(), 0)
            reader, writer = await connections.get()
            self.addCleanup(writer.close)
            self.assertEqual(await reader.readline(), b'12001\n')
            return revision, reader, writer, env

        async def prompt(reader, writer, name):
            writer.write(name.encode() + b'\n')
            self.assertEqual(await reader.readline(), b'Terminal\n')
            path = Path(name)
            self.addCleanup(path.unlink, missing_ok=True)
            while not path.exists() or not path.read_text():
                await asyncio.sleep(.01)
            self.assertEqual(path.read_text(), 'done\n')

        project = Path('projects/counter')
        project.mkdir(parents=True)
        self.addCleanup(project.rmdir)
        (project / 'wsgi.py').write_text(SERVICE)
        self.addCleanup((project / 'wsgi.py').unlink)
        http_port = 18085

        async def check_service(revision, expected):
            command = ("python3 -c 'from urllib.request import urlopen; "
                       f"print(urlopen(\"http://127.0.0.1:{http_port}\", timeout=2).read().decode())'")
            result = await self.request(b, 'shell', revision, command=command)
            self.assertEqual(result['result']['output'], f'still serving {expected}\n')

        async with asyncio.timeout(30):
            ra, left, wa, first = await launch(a)
            rb, right, wb, _ = await launch(b)
            service = await self.request(a, 'wsgi', ra, cwd=str(project), port=http_port)
            self.assertEqual(service['result']['exit_code'], 0, service)
            await check_service(rb, 1)
            await asyncio.gather(prompt(left, wa, 'left'), prompt(right, wb, 'right'))
            wa.write(b'stream\n')
            for _ in range(2):
                self.assertEqual(await left.readline(), b'Terminal\n')
            control = identifier()
            stopped = await self.request(a, 'stop', ra, next_revision=control)
            self.assertEqual(stopped['status'], 'stopped', stopped)
            await prompt(right, wb, 'again')
            self.assertNotIn('result', await self.request(a, 'unserve', control, port=http_port))
            await check_service(rb, 2)
            # Drain any in-flight replies. A surviving agent keeps the stream open.
            await asyncio.wait_for(left.read(), 1)
            result = await self.request(a, 'input', control, text='echo human > confirmed\n')
            self.assertEqual(result['status'], 'delivered')
            while not Path('confirmed').exists():
                await asyncio.sleep(.01)
            self.assertEqual(Path('confirmed').read_text(), 'human\n')
            Path('confirmed').unlink()
            # Text already delivered to the terminal belongs to the user.
            # Handback must keep the visible line (as in the paired suite).
            await self.request(a, 'input', control, text='echo kept > confirmed')
            resumed = await self.request(a, 'resume', control, next_revision=identifier())
            self.assertEqual(resumed['status'], 'available')
            stop = await self.request(a, 'unserve', resumed['revision'], port=http_port)
            self.assertEqual(stop['result']['exit_code'], 0, stop)
            process = await asyncio.create_subprocess_exec('xdotool', 'key', 'Return', env=os.environ | first)
            self.assertEqual(await process.wait(), 0)
            async with asyncio.timeout(2):
                while not Path('confirmed').exists():
                    await asyncio.sleep(.01)
            self.assertEqual(Path('confirmed').read_text(), 'kept\n')
            Path('confirmed').unlink()


if __name__ == '__main__':
    unittest.main()
