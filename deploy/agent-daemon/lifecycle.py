"""Admission and idle deadlines for the private executor's Bot Screens."""

import asyncio
import os
import subprocess


def setting(name, default):
    # Consume the two bootstrap settings before creating any desktop clients.
    raw = os.environ.pop(name, None)
    if raw is None:
        return default
    if not raw.isdecimal() or not 0 < int(raw) <= 2**31 - 1:
        raise ValueError(f"{name} must be a positive 32-bit integer")
    return int(raw)


def warm_fonts():
    # On a fresh volume, racing Openbox instances can each rebuild the same
    # font cache and exhaust their startup deadline. This is best effort.
    try:
        subprocess.run(["fc-list"], timeout=3, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except (OSError, subprocess.TimeoutExpired):
        pass


class WaitingScreen:
    def __init__(self, revision, owner):
        self.revision = revision
        # Non-interactive graphical work has no client cancellation ticket.
        self.owners = {owner}


class ScreenPool:
    def __init__(self, clock):
        self.clock = clock
        self.idle_seconds = setting("METHEUS_BOT_SCREEN_IDLE_SECONDS", 900)
        self.limit = setting("METHEUS_BOT_SCREEN_LIMIT", 2)
        self.slots = set()
        self.closing = 0
        self.idle = {}
        self.waiting = {}
        self.fonts = None

    async def prepare(self):
        if self.fonts is None:
            self.fonts = asyncio.create_task(asyncio.to_thread(warm_fonts))
        await asyncio.shield(self.fonts)

    def protect(self, screen):
        timer = self.idle.pop(screen, None)
        if timer:
            timer.cancel()

    def activity(self, screen):
        self.protect(screen)
        if (screen.desktop and not screen.paused and not screen.fencing and not screen.leases
                and not screen.web_work and not screen.application_task):
            def expire():
                asyncio.create_task(self.reclaim(screen, timer))

            timer = self.clock.call_later(self.idle_seconds, expire)
            self.idle[screen] = timer

    async def reclaim(self, screen, timer, pressure=False):
        async with screen.lock:
            # Another operation or a control transition may have won the lock.
            if self.idle.get(screen) is not timer or screen.fencing:
                return
            # Simultaneous releases must not sacrifice two desktops to one waiter.
            if pressure and sum(s not in self.slots for s in self.waiting) <= self.closing:
                return
            await screen.close("idle")

    async def dispose(self, screen, desktop):
        if screen not in self.slots:
            await desktop.close()  # Direct replacement already owns this slot.
            return
        self.closing += 1
        try:
            await desktop.close()
        finally:
            self.closing -= 1
        self.free(screen)

    def next_waiter(self):
        return next((s for s in self.waiting if s not in self.slots), None)

    def cancel(self, screen):
        if screen not in self.waiting:
            return False
        self.free(screen)
        return True

    def ticket(self, screen, device):
        pending = self.waiting.get(screen)
        if (not pending or screen in self.slots or pending.revision != screen.revision
                or screen.paused or screen.fencing):
            return None
        return next((owner[1] for owner in pending.owners if owner and owner[0] == device), None)

    def cancel_open(self, screen, owner):
        pending = self.waiting.get(screen)
        if not pending or screen in self.slots or owner not in pending.owners:
            return False
        pending.owners.remove(owner)
        if not pending.owners:
            self.free(screen)
        return True

    async def reserve(self, screen, owner=None):
        # On one event loop, reserve before startup. Never join a busy Bot's
        # input queue or hold a global lock through teardown or startup.
        if screen in self.waiting:
            pending = self.waiting[screen]
            if owner and any(item and item[0] == owner[0] for item in pending.owners):
                return False
            if owner and len(pending.owners) >= 64:
                raise OSError('Too many pending opens')
            pending.owners.add(owner)
            return False
        if len(self.slots) < self.limit:
            self.slots.add(screen)
            return True
        victim = next((s for s in self.idle if not s.lock.locked()), None)
        if victim and not self.next_waiter() and not self.closing:
            timer = self.idle[victim]
            async with victim.lock:
                if self.idle.get(victim) is timer and not screen.fencing:
                    self.slots.remove(victim)
                    self.slots.add(screen)
                    await victim.close("idle")
                    if screen.fencing:
                        self.free(screen)
                        return False
                    return True
        self.waiting[screen] = WaitingScreen(screen.revision, owner)
        if victim in self.idle:
            asyncio.create_task(self.reclaim(victim, self.idle[victim], pressure=True))
        return False

    def free(self, screen):
        # A slot stays occupied through teardown. On direct replacement the
        # incoming Bot already owns that slot and waits for teardown to finish.
        self.waiting.pop(screen, None)
        if screen in self.slots:
            self.slots.remove(screen)
            if waiter := self.next_waiter():
                self.slots.add(waiter)
                asyncio.create_task(self.start_waiter(waiter, self.waiting[waiter]))

    async def start_waiter(self, screen, pending):
        # Keep queued visible until startup finishes. Never replay observation,
        # input or any other payload from the original request.
        async with screen.lock:
            if self.waiting.get(screen) is not pending:
                return  # Cancelled or superseded before dispatch.
            if screen.revision != pending.revision or screen.fencing:
                self.cancel(screen)
                return
            try:
                await screen.open()
            except (OSError, ValueError):
                return  # Startup failure is visible as lost on probe.
            finally:
                self.waiting.pop(screen, None)
            self.activity(screen)

    def released(self, screen):
        self.activity(screen)
        if self.next_waiter() and screen in self.idle:
            asyncio.create_task(self.reclaim(screen, self.idle[screen], pressure=True))
