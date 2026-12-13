"""Private v1 Bot Computer peer. Each Bot owns one independent X session."""

import asyncio
from contextlib import suppress
import ctypes
import json
import os
from pathlib import Path
import secrets
import socket
import struct
import sys
import tempfile
import uuid

# Isolated mode (-I) excludes even the image's read-only script directory.
if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parent))
from browser import BrowserView, Chromium, foreign_download
import browser_actions
from lifecycle import ScreenPool

CHROMIUM = Chromium()
UNAVAILABLE = {"status": "temporarily_unavailable"}
DISPLAY_HELPER = str(Path(__file__).with_name("display.py"))
# Only user tasks and terminals search user-writable paths. Screen management
# continues to use the system interpreter and the launcher's trusted PATH.
USER_PATH = "/home/desktop/.local/bin:/home/desktop/.local/share/mise/shims:/opt/desktop/bin:" + os.environ["PATH"]


def authority(number, cookie):
    # Xauthority FamilyLocal, with the same cookie before and after -displayfd
    # allocates a free display. No display number comes from the caller.
    fields = [socket.gethostname().encode(), number, b"MIT-MAGIC-COOKIE-1", cookie]
    return struct.pack("!H", 256) + b"".join(struct.pack("!H", len(f)) + f for f in fields)


# Translate physical KeyboardEvent codes to fixed X keysyms. Never pass a
# client-supplied command, option, display or window selector to xdotool.
KEYS = {
    **{f'Key{c}': c.lower() for c in 'ABCDEFGHIJKLMNOPQRSTUVWXYZ'},
    **{f'Digit{n}': str(n) for n in range(10)},
    **{f'F{n}': f'F{n}' for n in range(1, 13)},
    **{'Arrow' + direction: direction for direction in ('Up', 'Down', 'Left', 'Right')},
    **{key: key for key in ('Tab', 'Escape', 'Delete', 'Home', 'End', 'Insert')},
    'ControlLeft': 'Control_L', 'ControlRight': 'Control_R', 'ShiftLeft': 'Shift_L',
    'ShiftRight': 'Shift_R', 'AltLeft': 'Alt_L', 'AltRight': 'Alt_R',
    'MetaLeft': 'Super_L', 'MetaRight': 'Super_R', 'Enter': 'Return', 'NumpadEnter': 'KP_Enter',
    'Space': 'space', 'Backspace': 'BackSpace', 'PageUp': 'Prior', 'PageDown': 'Next',
    'Minus': 'minus', 'Equal': 'equal', 'Backquote': 'grave', 'BracketLeft': 'bracketleft',
    'BracketRight': 'bracketright', 'Backslash': 'backslash', 'Semicolon': 'semicolon',
    'Quote': 'apostrophe', 'Comma': 'comma', 'Period': 'period', 'Slash': 'slash',
}


def input_args(event):
    kind = event['kind']
    if kind in ('key', 'button') and type(event['pressed']) is not bool:
        raise ValueError('Invalid input state')
    if kind == 'key':
        return ['keydown' if event['pressed'] else 'keyup', KEYS[event['code']]]
    x, y = event['x'], event['y']
    if type(x) is not int or type(y) is not int or not (0 <= x < 1280 and 0 <= y < 800):
        raise ValueError('Invalid pointer')
    args = ['mousemove', str(x), str(y)]
    if kind == 'button' and type(event['button']) is int and 1 <= event['button'] <= 3:
        args.extend(['mousedown' if event['pressed'] else 'mouseup', str(event['button'])])
    elif kind == 'wheel':
        for axis, negative, positive in [('dx', '6', '7'), ('dy', '4', '5')]:
            steps = event[axis]
            if type(steps) is not int or abs(steps) > 4:
                raise ValueError('Invalid wheel delta')
            args.extend(['click', negative if steps < 0 else positive] * abs(steps))
    elif kind != 'move':
        raise ValueError('Invalid pointer event')
    return args


class Desktop:
    def __init__(self):
        self.runtime = tempfile.TemporaryDirectory(prefix="screen-")
        # Keep Bash recall local to this desktop. A fresh terminal must not
        # replay another Bot's commands from the shared home on Up/Enter.
        self.env = dict(os.environ, XDG_RUNTIME_DIR=self.runtime.name, TMPDIR=self.runtime.name,
                        HISTFILE=self.runtime.name + "/bash_history",
                        XAUTHORITY=self.runtime.name + "/Xauthority")
        self.services = []
        self.terminal = None
        self.emulator = None
        self.display_writer = None
        self.capture = None
        self.application_worker = None
        self.input_unsettled = False
        self.elements = secrets.token_hex(16)
        self.browser = None

    async def launch(self, *args, output=False, stdin=None):
        return await asyncio.create_subprocess_exec(
            *args, env=self.env, start_new_session=True, stdin=stdin,
            stdout=asyncio.subprocess.PIPE if output else asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )

    async def stop_capture(self):
        helper, self.capture = self.capture, None
        if helper:
            if helper.returncode is None:
                try:
                    helper.kill()
                except ProcessLookupError:
                    pass
            await helper.communicate()

    async def frame(self):
        # The screen lock serializes pulls. The helper never samples on its
        # own and is discarded on errors, control change and last release.
        if not self.capture:
            self.capture = await asyncio.create_subprocess_exec(
                sys.executable, "-I", DISPLAY_HELPER, "frame", env=self.env, start_new_session=True,
                stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.DEVNULL, limit=1_400_000)
        try:
            async with asyncio.timeout(1.5):
                self.capture.stdin.write(b"frame\n")
                await self.capture.stdin.drain()
                return json.loads(await self.capture.stdout.readline())
        except (OSError, ValueError, asyncio.CancelledError):
            await self.stop_capture()
            raise

    async def display(self, op, text=None, event=None):
        if op in ('windows', 'foreground', 'drain'):
            # The screen lock orders these requests. Reuse the shortcut
            # process's X connection, even under load. Never accept a late
            # focus check from a previous stop attempt.
            nonce = secrets.token_hex(16)
            async with asyncio.timeout(.8):
                self.display_writer.write(f'{nonce} {op}\n'.encode())
                await self.display_writer.drain()
                while line := await self.display_reader.readline():
                    token, result = json.loads(line)
                    if token == nonce:
                        if result is None:
                            break
                        return result
                raise OSError('Cannot verify display')
        if event is not None:
            helper = await self.launch('xdotool', *input_args(event))
        elif op == 'input':
            # xdotool can exit successfully even with no window to receive text.
            target = await self.display('foreground')
            if target == self.terminal_window and self.emulator.returncode is None and not text.isascii():
                helper = await self.launch(sys.executable, '-I', DISPLAY_HELPER, 'commit',
                                           str(target), self.text_prefix, stdin=asyncio.subprocess.PIPE)
            else:
                # Give GTK time to consume temporary non-ASCII key mappings.
                delay = '1' if text.isascii() else '15'
                helper = await self.launch('xdotool', 'type', '--delay', delay, '--file', '-',
                                           stdin=asyncio.subprocess.PIPE)
        else:
            helper = await self.launch(sys.executable, "-I", DISPLAY_HELPER, op, output=True)
        try:
            # A one-shot preview must cold-start PIL even on a busy desktop.
            # Give it the live capture budget without extending input deadlines.
            async with asyncio.timeout(1.5 if op == "thumbnail" else 0.8):
                output, _ = await helper.communicate(text)
            if helper.returncode:
                raise OSError("Cannot query display")
            if output:
                return json.loads(output)
        finally:
            if helper.returncode is None:
                helper.kill()
                await helper.wait()

    def cancel_application(self):
        if self.application_worker:
            self.application_worker.stdin.close()

    async def application(self, message, reader, fenced):
        # EOF is a cooperative fence. Never acknowledge stop until the helper
        # exits, including the final readback of any already dispatched input.
        helper = await self.launch(sys.executable, '-I', str(Path(__file__).with_name('application.py')),
                                   output=True, stdin=asyncio.subprocess.PIPE)
        self.application_worker = helper
        disconnected = asyncio.create_task(reader.read(1))
        output = asyncio.create_task(helper.stdout.read())
        try:
            if fenced() or reader.at_eof():
                return UNAVAILABLE
            mutating = message['op'] in ('type_text', 'click')
            if mutating:
                self.input_unsettled = True
            helper.stdin.write(json.dumps(dict(message, generation=self.elements)).encode() + b'\n')
            async with asyncio.timeout(4):
                done, _ = await asyncio.wait((output, disconnected), return_when=asyncio.FIRST_COMPLETED)
                if disconnected in done:
                    self.cancel_application()
                data = await output
                if await helper.wait():
                    raise OSError('Desktop operation failed')
                result = json.loads(data)
                if mutating:
                    # A reopened dialog can have the same complete control tree.
                    # A prior input token must never replay that submission.
                    if result['effect'] != 'stale':
                        self.elements = secrets.token_hex(16)
                    self.input_unsettled = False
                return result
        finally:
            self.cancel_application()
            self.application_worker = None
            disconnected.cancel()
            if helper.returncode is None:
                helper.kill()
                await helper.wait()
            await asyncio.gather(output, disconnected, return_exceptions=True)

    async def start(self):
        auth = Path(self.env["XAUTHORITY"])
        cookie = secrets.token_bytes(16)
        auth.write_bytes(authority(b"", cookie))
        server = await self.launch("Xvfb", "-displayfd", "1", "-auth", str(auth), "-nolisten", "tcp",
                                   "-screen", "0", "1280x800x24", "-noreset", output=True)
        self.services.append(server)
        number = (await server.stdout.readline()).strip()
        if not number.isdigit():
            raise OSError("Display startup failed")
        auth.write_bytes(authority(number, cookie))
        self.env["DISPLAY"] = ":" + number.decode()
        bus = await self.launch("dbus-daemon", "--session", "--nofork", "--print-address=1",
                                "--address=unix:path=" + self.runtime.name + "/bus", output=True)
        self.services.append(bus)
        self.env["DBUS_SESSION_BUS_ADDRESS"] = (await bus.stdout.readline()).strip().decode()
        # Openbox publishes its EWMH support before it is ready to manage
        # windows. Wait for its startup hook before mapping the terminal.
        manager = await self.launch('openbox', '--startup', '/usr/bin/echo ready', output=True)
        self.services.append(manager)
        while (line := await manager.stdout.readline()) != b'ready\n':
            if not line:
                raise OSError('Window manager unavailable')
        # Keep the emulator and its window alive across a shell fence. The
        # supervisor owns the slave and its own private control pipes only.
        master, slave = os.openpty()
        try:
            # Bind each possible non-NUL UTF-8 byte (up to F4) to xterm's
            # literal string action. PropertyNotify stays ordered with key
            # events even when xterm reads them after xdotool has restored
            # the keyboard map. No keyboard shortcut invokes these actions.
            self.text_prefix = 'METHEUS_' + secrets.token_hex(16) + '_'
            actions = (f'<Prop>{self.text_prefix}{b}:string(0x{b:02x})' for b in range(1, 0xF5))
            translation = '*VT100.translations: #override ' + r'\n'.join(actions)
            self.emulator = await asyncio.create_subprocess_exec(
                'xterm', '-title', 'Terminal', '-geometry', '96x32', f'-S{os.ttyname(slave)}/{master}',
                # The default bitmap font renders some CJK characters as identical boxes.
                '-fa', 'DejaVu Sans Mono', '-fd', 'WenQuanYi Zen Hei Mono', '-fs', '11',
                '-xrm', translation,
                env=self.env, start_new_session=True, pass_fds=(master,), stderr=asyncio.subprocess.DEVNULL)
            self.terminal = await asyncio.create_subprocess_exec(
                sys.executable, '-I', str(Path(__file__).with_name('work.py')), str(slave),
                pass_fds=(slave,), env=dict(self.env, PATH=USER_PATH), start_new_session=True,
                stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE)
        finally:
            os.close(master)
            os.close(slave)
        ready = await self.terminal.stdout.readline()
        if not ready.startswith(b'ready '):
            raise OSError('Shell unavailable')
        self.terminal_window = int(ready.split()[1])
        local, child = socket.socketpair()
        with child:
            self.display_reader, self.display_writer = await asyncio.open_connection(sock=local, limit=1 << 20)
            self.shortcuts = await self.launch(sys.executable, '-I', DISPLAY_HELPER, 'terminal',
                                               output=True, stdin=child)
        self.services.append(self.shortcuts)
        if await self.shortcuts.stdout.readline() != b'ready\n':
            raise OSError('Terminal unavailable')

    async def verify_terminal(self, *, reset):
        # A normal shell exit has already reaped its descendants. Closing the
        # terminal does not invalidate other windows on this desktop.
        if self.terminal.returncode == 0:
            return
        # A late acknowledgement after a timeout cannot satisfy a retry.
        operation = b'R' if reset else b'?'
        challenge = operation + secrets.token_hex(16).encode() + b'\n'
        self.terminal.stdin.write(challenge)
        await self.terminal.stdin.drain()
        while (reply := await self.terminal.stdout.readline()) != challenge:
            if not reply:
                raise OSError('Terminal cleanup unconfirmed')

    async def close(self):
        if self.display_writer:
            self.display_writer.close()
        if self.terminal:
            self.terminal.stdin.close()
        if self.emulator:
            self.services.insert(0, self.emulator)
        if self.browser:
            await self.browser.close()
        # Disconnect only this display's clients. Independent services on the
        # shared account must not be killed by UID or program name.
        for service in self.services:
            if service.returncode is None:
                try:
                    service.terminate()
                    await asyncio.wait_for(service.wait(), timeout=1)
                except TimeoutError:
                    service.kill()
                except ProcessLookupError:
                    pass
            await service.wait()
        if self.terminal:
            await self.terminal.wait()
        self.runtime.cleanup()


class Screen:
    def __init__(self, pool, bot):
        self.bot = bot
        self.pool = pool
        self.lock = asyncio.Lock()
        self.revision = str(uuid.uuid4())
        self.desktop = None
        self.state = "idle"
        self.leases = {}
        self.help_writers = {}
        self.web_work = set()
        self.upload_reads = set()
        self.application_lock = asyncio.Lock()
        self.application_task = None
        self.paused = False
        self.controlled = False
        self.fencing = False
        self.jobs = set()
        self.listeners = {}
        self.listener_startup = None
        self.cleanup_uncertain = False

    @staticmethod
    async def stop_listener(process):
        # Both modes own one process. Even a suspended or busy application
        # must stop without cooperation. Drain any rejected startup output.
        process.stdin.close()
        with suppress(ProcessLookupError):
            process.kill()
        async with asyncio.timeout(1):
            await process.stdout.read()
            await process.wait()

    async def loopback(self, message, reader):
        # Called under the Bot lock. No shell, executable, arguments or env
        # from a job. Only the image worker can outlive the screen.
        fields = {'version', 'bot', 'revision', 'op', 'port'}
        if message['op'] in ('serve', 'wsgi'):
            fields.add('cwd')
        if message.keys() != fields:
            return UNAVAILABLE
        port = message['port']
        if type(port) is not int or not 1024 <= port <= 65535:
            return UNAVAILABLE
        process = self.listeners.get(port)
        if process and process.returncode is not None:
            del self.listeners[port]
            process = None
        if message['op'] == 'unserve':
            if not process:
                return self.status(result=dict(kind='shell', exit_code=1, output='No such listener for this Bot'))
            await self.stop_listener(process)
            del self.listeners[port]
            output = 'Stopped'
        else:
            if process:
                return self.status(result=dict(kind='shell', exit_code=1, output='Already serving'))
            process = await asyncio.create_subprocess_exec(
                sys.executable, '-I', '-S', str(Path(__file__).with_name('loopback.py')),
                env={'LANG': 'C.UTF-8'}, stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)

            async def ready():
                if await process.stdout.read(6) != b'ready\n':
                    return False
                # The application has to relinquish the acknowledgement pipe.
                return message['op'] != 'wsgi' or not await process.stdout.read(1)

            self.listener_startup = asyncio.create_task(ready())
            disconnected = asyncio.create_task(reader.read(1))
            try:
                if reader.at_eof() or self.fencing:
                    return UNAVAILABLE
                request = dict(op=message['op'], cwd=message['cwd'], port=port, parent=os.getpid())
                process.stdin.write(json.dumps(request).encode() + b'\n')
                await asyncio.wait((self.listener_startup, disconnected), timeout=3,
                                   return_when=asyncio.FIRST_COMPLETED)
                if disconnected.done() or reader.at_eof() or self.fencing or self.listener_startup.cancelled():
                    return UNAVAILABLE
                if not self.listener_startup.done() or not self.listener_startup.result():
                    error = ('Check wsgi.py, project directory, port and Linux isolation support'
                             if message['op'] == 'wsgi' else 'Check project directory and port')
                    return self.status(result=dict(kind='shell', exit_code=1, output=error))
                self.listeners[port] = process
            finally:
                disconnected.cancel()
                self.listener_startup.cancel()
                await asyncio.gather(self.listener_startup, disconnected, return_exceptions=True)
                self.listener_startup = None
                if port not in self.listeners:
                    await self.stop_listener(process)
            output = f'Serving on 127.0.0.1:{port}'
        return UNAVAILABLE if self.fencing else self.status(result=dict(kind='shell', exit_code=0, output=output))

    async def work(self, message, reader):
        if 'path' in message and foreign_download(self.bot, Path(message['path'])):
            return UNAVAILABLE
        async with self.lock:
            if self.fencing or self.paused or message['revision'] != self.revision:
                return UNAVAILABLE
            worker = await asyncio.create_subprocess_exec(
                sys.executable, '-I', str(Path(__file__).with_name('work.py')),
                stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.DEVNULL, env=dict(os.environ, PATH=USER_PATH))
            # A disconnect or a stop during process creation must not launch
            # even a short command. No work has been sent yet.
            if reader.at_eof() or self.fencing or self.paused or message['revision'] != self.revision:
                worker.kill()
                await worker.wait()
                return UNAVAILABLE
            self.jobs.add(worker)
            worker.stdin.write(json.dumps(message).encode() + b'\n')
        disconnected = asyncio.create_task(reader.read(1))
        completed = asyncio.create_task(worker.stdout.read())
        try:
            done, _ = await asyncio.wait((completed, disconnected), return_when=asyncio.FIRST_COMPLETED)
            if disconnected in done:
                worker.stdin.close()
            output = await completed
            if await worker.wait() != 0:
                return UNAVAILABLE
            if disconnected.done() or self.fencing or self.paused or message['revision'] != self.revision:
                return UNAVAILABLE
            result = json.loads(output)
            return self.status(result=result) if result else UNAVAILABLE
        finally:
            disconnected.cancel()
            worker.stdin.close()
            if worker.returncode is None:
                await worker.wait()
            if worker.returncode != 0:
                self.cleanup_uncertain = True
            self.jobs.discard(worker)

    async def stop_work(self, *, reset_terminal):
        try:
            # Leave time for the focus and input checks within the daemon's
            # stop deadline. The supervisors continue cleanup after timeout.
            async with asyncio.timeout(.65):
                if self.desktop:
                    await self.desktop.verify_terminal(reset=reset_terminal)
                for worker in list(self.jobs):
                    if await worker.wait() != 0:
                        self.cleanup_uncertain = True
        except OSError:
            return False
        return not self.cleanup_uncertain

    async def revoke_viewers(self):
        for writer in self.help_writers.values():
            writer.close()
        self.help_writers.clear()
        self.leases = {key: kind for key, kind in self.leases.items() if kind == "work"}
        if self.desktop:
            await self.desktop.stop_capture()

    async def release(self, lease):
        kind = self.leases.pop(lease, None)
        if kind:
            if writer := self.help_writers.pop(lease, None):
                writer.close()
            if kind == 'viewer' and self.desktop and "viewer" not in self.leases.values():
                await self.desktop.stop_capture()
            self.pool.released(self)

    async def drain_application(self):
        if self.application_task:
            self.desktop.cancel_application()
            await asyncio.gather(self.application_task, return_exceptions=True)

    async def close(self, state):
        await self.drain_application()
        await self.revoke_viewers()
        # Application cleanup can rearm the idle timer while close is waiting.
        self.pool.protect(self)
        desktop, self.desktop = self.desktop, None
        self.revision = str(uuid.uuid4())
        self.state = state
        self.controlled = False
        self.pool.cancel(self)
        if desktop:
            await self.pool.dispose(self, desktop)
            if desktop.terminal and desktop.terminal.returncode != 0:
                # Losing the supervisor can orphan a detached descendant.
                # Reopening the display cannot prove that it has exited.
                self.cleanup_uncertain = True

    async def watch(self, desktop, service):
        await service.wait()
        async with self.lock:
            if self.desktop is desktop:
                await self.close("lost")

    async def open(self):
        desktop = None
        try:
            desktop = Desktop()
            async with asyncio.timeout(5):
                await self.pool.prepare()
                await desktop.start()
        except (OSError, TimeoutError, ValueError):
            if desktop:
                await desktop.close()
            self.pool.free(self)
            self.state = "lost"
            raise
        self.desktop = desktop
        self.state = "active"
        for service in desktop.services:
            asyncio.create_task(self.watch(desktop, service))
        asyncio.create_task(self.shortcuts(desktop))

    async def shortcuts(self, desktop):
        while await desktop.shortcuts.stdout.readline():
            revision = self.revision
            # The controller still has to release Ctrl+Alt+B. Starting the
            # shared headless process and checking its sandbox can outlast
            # the input deadline. Neither step needs this desktop's lock.
            unavailable = False
            if self.desktop is desktop and self.controlled and not self.fencing:
                try:
                    await CHROMIUM.start()
                except (OSError, ValueError):
                    unavailable = True
            # Only the original grant may map a window or an error dialog.
            async with self.lock:
                if self.desktop is not desktop or self.fencing or revision != self.revision:
                    continue
                if self.paused and not self.controlled:
                    continue
                try:
                    if unavailable:
                        self.browser_view().unavailable = True
                        raise OSError('Browser unavailable')
                    await self.open_browser('about:blank')
                except OSError:
                    if not self.fencing:
                        await desktop.launch(sys.executable, '-I', DISPLAY_HELPER, 'browser-unavailable')
                finally:
                    self.pool.activity(self)

    def browser_view(self):
        if not self.desktop.browser:
            self.desktop.browser = BrowserView(CHROMIUM, self.desktop, self.bot, lambda: self.pool.activity(self))
        return self.desktop.browser

    async def open_browser(self, url):
        desktop = self.desktop
        if desktop.browser and desktop.browser.lost:
            if desktop.browser.crashed and not desktop.browser.disconnected:
                raise OSError('Renderer cleanup requires a stop')
            await desktop.browser.close()
            desktop.browser = None
        return await self.browser_view().open(url)

    def status(self, **fields):
        if self.desktop and self.desktop.browser:
            fields['browser'] = self.desktop.browser.status
        result = dict(fields, status="paused" if self.paused else "available",
                      revision=self.revision, screen=self.state, application=True,
                      browser_actions=not self.desktop or not self.desktop.browser or
                      self.desktop.browser.status not in ('lost', 'unavailable'))
        if self in self.pool.waiting:
            result.update(screen="queued", reason="screen_limit")
        return result

    async def transition(self, message):
        # Fence queued work before waiting for this Bot's current operation.
        stopping = message["op"] == "stop"
        revision = str(uuid.UUID(message["next_revision"]))
        if revision == self.revision or (not stopping and not self.paused):
            return UNAVAILABLE
        self.fencing = True
        # Startup holds the Bot lock. Interrupt a pending launch before waiting
        # for it, without touching already independent services.
        if self.listener_startup:
            self.listener_startup.cancel()
        self.pool.protect(self)
        for task in self.web_work:
            task.cancel()
        if self.desktop:
            self.desktop.cancel_application()
            if self.desktop.browser:
                self.desktop.browser.blocked = True
                for page in self.desktop.browser.pages.values():
                    page.handle = str(uuid.uuid4())
                    page.selection = None
        try:
            async with self.lock:
                if message["revision"] != self.revision or (not stopping and self.leases):
                    return UNAVAILABLE
                retry = self.paused and (stopping or self.controlled)
                # Handback preserves text the user already entered into the
                # terminal. Only a verified stop permits this fast path.
                reset_terminal = stopping or not self.controlled
                self.paused = True
                self.pool.cancel(self)
                self.controlled = False
                self.revision = revision
                # EOF is idempotent if cancellation and Takeover race. Signal
                # workers before waiting for the display or capture processes.
                for worker in self.jobs:
                    worker.stdin.close()
                # Closing a program launched from Bash can put the terminal
                # under the user's cursor. Still stop work if focus is unknown.
                original_target = None
                if self.desktop and stopping:
                    try:
                        async with asyncio.timeout(.1):
                            original_target = await self.desktop.display('foreground')
                    except (OSError, ValueError):
                        pass
                await self.revoke_viewers()
                # A work lease needs independent confirmation from its owner.
                # Signal all supervisors before waiting for a stalled toolkit.
                # Keep the fence until its outstanding readback has settled too.
                work_stopped = await self.stop_work(reset_terminal=reset_terminal)
                await self.drain_application()
                if not work_stopped:
                    return dict(UNAVAILABLE, reason='stop_unconfirmed')
                if not self.desktop:
                    return dict(UNAVAILABLE, screen=self.state)
                if self.desktop.input_unsettled:
                    return UNAVAILABLE
                browser = self.desktop.browser
                if browser and browser.writer:
                    # The live GTK process runs the same X release and focus
                    # check in order with UI delivery, within the stop deadline.
                    browser.blocked = True
                    await browser.drain(revision, release=True, retry=retry, reenter=retry and stopping)
                else:
                    await self.desktop.display('drain')
                if any(s.returncode is not None for s in self.desktop.services):
                    await self.close("lost")
                    return dict(UNAVAILABLE, screen=self.state)
                if self.leases or self.upload_reads:
                    return dict(UNAVAILABLE, reason='stop_unconfirmed')
                if stopping and (not original_target or original_target != await self.desktop.display('foreground')):
                    return dict(UNAVAILABLE, reason='stop_unconfirmed')
                if browser and not browser.lost:
                    browser.blocked = False
                if stopping:
                    self.controlled = True
                    return dict(status="stopped", revision=revision, screen=self.state,
                                input_idle=True, observation_idle=True,
                                cleanup_complete=True, target_verified=True)
                self.paused = False
                return self.status()
        finally:
            self.fencing = False
            self.pool.released(self)

    async def application(self, message, reader):
        # Only desktop helpers share the control generation, pointer and
        # readback state. A toolkit round trip must not stall independent pages.
        async with self.application_lock:
            async with self.lock:
                if self.fencing or message['revision'] != self.revision or reader.at_eof():
                    return UNAVAILABLE
                if self.paused:
                    return self.status()
                if self.desktop and any(s.returncode is not None for s in self.desktop.services):
                    await self.close('lost')
                if self.state == 'lost':
                    return UNAVAILABLE
                if not self.desktop:
                    if not await self.pool.reserve(self):
                        return UNAVAILABLE if self.fencing else self.status()
                    await self.open()
                desktop = self.desktop
                if self.fencing or desktop.input_unsettled:
                    return UNAVAILABLE
                self.pool.protect(self)
                self.application_task = asyncio.create_task(
                    desktop.application(message, reader, lambda: self.fencing))
            try:
                result = await self.application_task
                if (self.fencing or self.paused or self.revision != message['revision'] or result == UNAVAILABLE
                        or desktop is not self.desktop or any(s.returncode is not None for s in desktop.services)):
                    return UNAVAILABLE
                return self.status(**result)
            finally:
                self.application_task = None
                self.pool.released(self)

    async def dispatch(self, message, reader):
        op = message["op"]
        if op == "probe":
            if 'device' in message:
                device = str(uuid.UUID(message['device']))
                if ticket := self.pool.ticket(self, device):
                    return self.status(device=device, request=ticket)
            return self.status()
        if self.fencing or message.get("revision") != self.revision:
            # Loss rotates the revision before the old controller can hand
            # back. Report the loss without releasing the pause or a new grant.
            if op == "resume" and self.paused and self.state == "lost":
                return dict(UNAVAILABLE, screen=self.state)
            return UNAVAILABLE
        if op in ("stop", "resume"):
            return await self.transition(message)
        if op in ('controls', 'type_text', 'click', 'screenshot'):
            return await self.application(message, reader)
        if op in browser_actions.OPERATIONS:
            return await browser_actions.dispatch(self, message, reader)
        if op in ('shell', 'install', 'read', 'write', 'edit', 'attach'):
            return await self.work(message, reader)
        async with self.lock:
            if self.desktop and any(s.returncode is not None for s in self.desktop.services):
                await self.close("lost")
            if self.fencing or message["revision"] != self.revision:
                return UNAVAILABLE
            if op == "control_frame":
                # The pause protects the desktop. A controller never acquires
                # a viewer lease or bypasses the normal frame/thumbnail fence.
                if not self.paused or not self.controlled or not self.desktop:
                    return UNAVAILABLE
                jpeg = await self.desktop.frame()
                if self.fencing or any(s.returncode is not None for s in self.desktop.services):
                    return UNAVAILABLE
                return dict(status="control_frame", revision=self.revision, jpeg=jpeg)
            if op == "input":
                text = message.get("text")
                event = message.get('event')
                if not self.controlled or (self.desktop.browser and self.desktop.browser.lost):
                    return UNAVAILABLE
                browser = self.desktop.browser
                if isinstance(event, dict) and text is None:
                    if browser and event.get('kind') == 'button' and event.get('pressed') is False:
                        browser.releasing_button = {1: 'left', 2: 'middle', 3: 'right'}.get(event.get('button'))
                    try:
                        await self.desktop.display('input', event=event)
                        if browser:
                            await browser.drain(self.revision)
                    finally:
                        if browser:
                            browser.releasing_button = None
                elif event is None and isinstance(text, str) and text and '\0' not in text:
                    inserted = browser and await browser.insert_text(self.revision, text)
                    if self.fencing:
                        return UNAVAILABLE
                    if not inserted:
                        await self.desktop.display('input', text.encode())
                    if browser:
                        await browser.drain(self.revision)
                else:
                    return UNAVAILABLE
                return dict(status="delivered", revision=self.revision)
            if op == "release":
                lease = str(uuid.UUID(message["lease"]))
                await self.release(lease)
                return self.status()
            if op == 'cancel_open':
                owner = (str(uuid.UUID(message['device'])), str(uuid.UUID(message['request'])))
                if self.paused or not self.pool.cancel_open(self, owner):
                    return UNAVAILABLE
                if self not in self.pool.waiting:
                    self.revision = str(uuid.uuid4())
                return self.status(cancelled=True)
            if op == "cancel":
                if not self.pool.cancel(self):
                    return UNAVAILABLE
                self.revision = str(uuid.uuid4())
                return self.status()
            if self.paused:
                # After loss, an explicit open may restore the human's target.
                # It never clears a pause or grants input on its own.
                if op == "open" and not self.desktop and await self.pool.reserve(self):
                    await self.open()
                return self.status()
            if op in ('serve', 'wsgi', 'unserve'):
                return await self.loopback(message, reader)
            if op in ("thumbnail", "frame"):
                if not self.desktop or self.state != "active":
                    return UNAVAILABLE
                if op == "frame" and self.leases.get(message.get("lease")) != "viewer":
                    return UNAVAILABLE
                jpeg = await self.desktop.frame() if op == "frame" else await self.desktop.display(op)
                if self.fencing or any(s.returncode is not None for s in self.desktop.services):
                    return UNAVAILABLE
                return self.status(jpeg=jpeg)
            if op == "retain":
                lease = str(uuid.UUID(message["lease"]))
                kind = message.get("kind")
                if not self.desktop or kind not in ("viewer", "work", "help") or self.leases.get(lease, kind) != kind:
                    return UNAVAILABLE
                if kind == 'help' and message.get('stream') is not True:
                    return UNAVAILABLE
                if message.get("stream") and (kind == "work" or lease in self.leases):
                    return UNAVAILABLE
                self.leases[lease] = kind
                self.pool.protect(self)
                return self.status()
            if op == "close":
                if self.leases or self.web_work or self.application_task:
                    return UNAVAILABLE
                await self.close("idle")
                return self.status()
            if op not in ('open', 'windows', 'browser') or (op != 'open' and self.state == 'lost'):
                return UNAVAILABLE
            if not self.desktop:
                owner = None
                if op == 'open' and 'request' in message:
                    owner = (str(uuid.UUID(message['device'])), str(uuid.UUID(message['request'])))
                if not await self.pool.reserve(self, owner):
                    if self.fencing:
                        return UNAVAILABLE
                    if owner and (ticket := self.pool.ticket(self, owner[0])):
                        return self.status(device=owner[0], request=ticket)
                    return self.status()
                await self.open()
            try:
                if op == 'browser' and not self.fencing:
                    try:
                        await self.open_browser(message.get('url', 'about:blank'))
                    except (OSError, ValueError):
                        return dict(UNAVAILABLE, browser='unavailable')
                if op == "windows" and not self.fencing:
                    titles = await self.desktop.display("windows")
                    return UNAVAILABLE if self.fencing else self.status(windows=titles)
                return UNAVAILABLE if self.fencing else self.status()
            finally:
                self.pool.activity(self)


async def watch_screen(screen, message, reader, writer):
    # A streaming retain is owned by this socket, including while its reply is
    # in flight. EOF, an invalid command or a stalled consumer ends the lease.
    lease = str(uuid.UUID(message["lease"]))
    frame = dict(version=1, bot=message["bot"], revision=message["revision"], lease=lease, op="frame")
    reply = await screen.dispatch(message, reader)
    if reply.get("status") != "available":
        writer.write(json.dumps(dict(reply, version=1, bot=message["bot"])).encode() + b"\n")
        return
    try:
        if message['kind'] == 'help':
            # A help request pins this revision without any frame traffic.
            # Stop and desktop loss close the peer even if the caller is idle.
            screen.help_writers[lease] = writer
            writer.write(json.dumps(dict(reply, version=1, bot=message['bot'])).encode() + b'\n')
            await writer.drain()
            await reader.read(1)
            return
        while True:
            async with asyncio.timeout(5):
                writer.write(json.dumps(dict(reply, version=1, bot=message["bot"])).encode() + b"\n")
                await writer.drain()
                if reply.get("status") != "available" or json.loads(await reader.readuntil(b"\n")) != frame:
                    return
            reply = await screen.dispatch(frame, reader)
    finally:
        async with screen.lock:
            if screen.leases.get(lease) == message['kind']:
                await screen.release(lease)


async def serve(listener, *, clock=None):
    pool = ScreenPool(clock or asyncio.get_running_loop())
    screens = {}

    async def handle(reader, writer):
        try:
            async with asyncio.timeout(2):
                message = json.loads(await reader.readuntil(b"\n"))
            bot = str(uuid.UUID(message["bot"]))
            if message["version"] != 1 or not isinstance(message["op"], str):
                return
            if bot not in screens:
                screens[bot] = Screen(pool, bot)
            if message["op"] == "retain" and message.get("stream") is True:
                await watch_screen(screens[bot], message, reader, writer)
                return
            try:
                reply = await screens[bot].dispatch(message, reader)
            except (OSError, ValueError):
                reply = UNAVAILABLE
            writer.write(json.dumps(dict(reply, version=1, bot=bot)).encode() + b"\n")
            await writer.drain()
        except (OSError, ValueError, TypeError, KeyError, AttributeError,
                asyncio.IncompleteReadError, asyncio.LimitOverrunError):
            pass
        finally:
            writer.close()

    async with await asyncio.start_unix_server(handle, sock=listener, limit=512 * 1024) as server:
        if '--shutdown-on-eof' not in sys.argv:
            try:
                await server.serve_forever()
            finally:
                # A paused screen refuses client close requests. The embedded
                # executor still owns those terminals until server shutdown.
                for screen in tuple(screens.values()):
                    async with screen.lock:
                        for process in screen.listeners.values():
                            await screen.stop_listener(process)
                        if screen.desktop:
                            await screen.close('lost')
        shutdown = asyncio.Event()
        loop = asyncio.get_running_loop()
        loop.add_reader(0, shutdown.set)
        await shutdown.wait()
        loop.remove_reader(0)
    await CHROMIUM.shutdown()


if __name__ == "__main__":
    # Do not expose the executor's inherited descriptors via same-UID /proc.
    if ctypes.CDLL(None).prctl(4, 0, 0, 0, 0) != 0:  # PR_SET_DUMPABLE
        sys.exit(1)
    os.chdir(Path.home())
    asyncio.run(serve(socket.socket(fileno=int(sys.argv[1]))))
