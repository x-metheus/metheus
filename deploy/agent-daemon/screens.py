"""Private v1 Bot Computer peer. Each Bot owns one independent X session."""

import asyncio
import json
import os
from pathlib import Path
import secrets
import socket
import struct
import sys
import tempfile
import uuid


sys.path.insert(0, str(Path(__file__).resolve().parent))
from browser import BrowserView, Chromium

CHROMIUM = Chromium()
UNAVAILABLE = {"status": "temporarily_unavailable"}
DISPLAY_HELPER = str(Path(__file__).with_name("display.py"))


def authority(number, cookie):
    # Xauthority FamilyLocal, with the same cookie before and after -displayfd
    # allocates a free display. No display number comes from the caller.
    fields = [socket.gethostname().encode(), number, b"MIT-MAGIC-COOKIE-1", cookie]
    return struct.pack("!H", 256) + b"".join(struct.pack("!H", len(f)) + f for f in fields)


class Desktop:
    def __init__(self):
        self.runtime = tempfile.TemporaryDirectory(prefix="screen-")
        self.env = dict(os.environ, XDG_RUNTIME_DIR=self.runtime.name, TMPDIR=self.runtime.name,
                        XAUTHORITY=self.runtime.name + "/Xauthority")
        self.services = []
        self.browser = None

    async def launch(self, *args, output=False, stdin=None):
        return await asyncio.create_subprocess_exec(
            *args, env=self.env, start_new_session=True, stdin=stdin,
            stdout=asyncio.subprocess.PIPE if output else asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )

    async def display(self, op, text=None):
        if op == "input":
            helper = await self.launch("xdotool", "type", "--delay", "1", "--file", "-",
                                       stdin=asyncio.subprocess.PIPE)
        else:
            helper = await self.launch(sys.executable, "-I", DISPLAY_HELPER, op, output=True)
        try:
            async with asyncio.timeout(2 if op == "terminal" else 0.8):
                output, _ = await helper.communicate(text)
            if helper.returncode:
                raise OSError("Cannot query display")
            if output:
                return json.loads(output)
        finally:
            if helper.returncode is None:
                helper.kill()
                await helper.wait()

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
        # windows. Starting xterm from its startup hook avoids an unfocused client.
        self.services.append(await self.launch(
            "openbox", "--startup", "xterm -title Terminal -geometry 96x32 -e /bin/bash"))
        await self.display("terminal")

    async def close(self):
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
        self.runtime.cleanup()


class Screen:
    def __init__(self):
        self.lock = asyncio.Lock()
        self.revision = str(uuid.uuid4())
        self.desktop = None
        self.state = "idle"
        self.paused = False
        self.controlled = False
        self.fencing = False

    async def close(self, state):
        desktop, self.desktop = self.desktop, None
        self.revision = str(uuid.uuid4())
        self.state = state
        self.controlled = False
        if desktop:
            await desktop.close()

    async def watch(self, desktop, service):
        await service.wait()
        async with self.lock:
            if self.desktop is desktop:
                await self.close("lost")

    async def open(self):
        desktop = Desktop()
        try:
            async with asyncio.timeout(5):
                await desktop.start()
        except (OSError, TimeoutError, ValueError):
            await desktop.close()
            self.state = "lost"
            raise
        self.desktop = desktop
        self.state = "active"
        for service in desktop.services:
            asyncio.create_task(self.watch(desktop, service))

    def status(self, **fields):
        if self.desktop and self.desktop.browser:
            view = self.desktop.browser
            fields['browser'] = 'lost' if view.lost else ('active' if view.pages else 'idle')
        return dict(fields, status="paused" if self.paused else "available",
                    revision=self.revision, screen=self.state)

    async def transition(self, message):
        # Fence queued work before waiting for this Bot's current operation.
        stopping = message["op"] == "stop"
        revision = str(uuid.UUID(message["next_revision"]))
        if revision == self.revision or (not stopping and not self.paused):
            return UNAVAILABLE
        self.fencing = True
        if self.desktop and self.desktop.browser:
            self.desktop.browser.blocked = True
        try:
            async with self.lock:
                if message["revision"] != self.revision:
                    return UNAVAILABLE
                self.paused = True
                self.controlled = False
                self.revision = revision
                if not self.desktop:
                    return UNAVAILABLE
                await self.desktop.display("drain")
                browser = self.desktop.browser
                if browser:
                    browser.blocked = True
                    await browser.drain(revision)
                    await self.desktop.display('drain')
                if any(s.returncode is not None for s in self.desktop.services):
                    await self.close("lost")
                    return UNAVAILABLE
                if browser:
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

    async def dispatch(self, message):
        op = message["op"]
        if op == "probe":
            return self.status()
        if self.fencing or message.get("revision") != self.revision:
            return UNAVAILABLE
        if op in ("stop", "resume"):
            return await self.transition(message)
        async with self.lock:
            if self.desktop and any(s.returncode is not None for s in self.desktop.services):
                await self.close("lost")
            if self.fencing or message["revision"] != self.revision:
                return UNAVAILABLE
            if op == "input":
                text = message.get("text")
                if not self.controlled or not isinstance(text, str) or not text or "\0" in text:
                    return UNAVAILABLE
                await self.desktop.display("input", text.encode())
                if self.desktop.browser:
                    await self.desktop.browser.drain(self.revision)
                return dict(status="delivered", revision=self.revision)
            if self.paused:
                # After loss, an explicit open may restore the human's target.
                # It never clears a pause or grants input on its own.
                if op == "open" and not self.desktop:
                    await self.open()
                return self.status()
            if op == "close":
                await self.close("idle")
                return self.status()
            if op not in ("open", "windows", "browser") or (op != "open" and self.state == "lost"):
                return UNAVAILABLE
            if not self.desktop:
                await self.open()
            if op == 'browser' and not self.fencing:
                if self.desktop.browser and self.desktop.browser.lost:
                    await self.desktop.browser.close()
                    self.desktop.browser = None
                if not self.desktop.browser:
                    self.desktop.browser = BrowserView(CHROMIUM, self.desktop, str(uuid.UUID(message['bot'])))
                try:
                    await self.desktop.browser.open(message.get('url', 'about:blank'))
                except (OSError, ValueError):
                    return dict(UNAVAILABLE, browser='unavailable')
            if op == "windows" and not self.fencing:
                titles = await self.desktop.display("windows")
                return UNAVAILABLE if self.fencing else self.status(windows=titles)
            return UNAVAILABLE if self.fencing else self.status()


async def serve(listener):
    screens = {}

    async def handle(reader, writer):
        try:
            async with asyncio.timeout(2):
                message = json.loads(await reader.readuntil(b"\n"))
            bot = str(uuid.UUID(message["bot"]))
            if message["version"] != 1 or not isinstance(message["op"], str):
                return
            if bot not in screens:
                screens[bot] = Screen()
            try:
                reply = await screens[bot].dispatch(message)
            except (OSError, ValueError):
                reply = UNAVAILABLE
            writer.write(json.dumps(dict(reply, version=1, bot=bot)).encode() + b"\n")
            await writer.drain()
        except (OSError, ValueError, TypeError, KeyError, AttributeError,
                asyncio.IncompleteReadError, asyncio.LimitOverrunError):
            pass
        finally:
            writer.close()

    async with await asyncio.start_unix_server(handle, sock=listener) as server:
        if '--shutdown-on-eof' not in sys.argv:
            await server.serve_forever()
        shutdown = asyncio.Event()
        loop = asyncio.get_running_loop()
        loop.add_reader(0, shutdown.set)
        await shutdown.wait()
        loop.remove_reader(0)
    await CHROMIUM.shutdown()


if __name__ == "__main__":
    os.chdir(Path.home())
    asyncio.run(serve(socket.socket(fileno=int(sys.argv[1]))))
