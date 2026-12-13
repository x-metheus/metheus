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


class ScreenPool:
    def __init__(self, clock):
        self.clock = clock
        self.idle_seconds = setting("METHEUS_BOT_SCREEN_IDLE_SECONDS", 900)
        self.limit = setting("METHEUS_BOT_SCREEN_LIMIT", 2)
        self.slots = set()
        self.idle = {}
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
                and not screen.web_work):
            def expire():
                asyncio.create_task(self.reclaim(screen, timer))

            timer = self.clock.call_later(self.idle_seconds, expire)
            self.idle[screen] = timer

    async def reclaim(self, screen, timer):
        async with screen.lock:
            # Another operation or a control transition may have won the lock.
            if self.idle.get(screen) is not timer or screen.fencing:
                return
            await screen.close("idle")

    async def reserve(self, screen):
        # Reserve on the event loop before startup. Never wait for a busy Bot.
        if len(self.slots) < self.limit:
            self.slots.add(screen)
            return True
        victim = next((s for s in self.idle if not s.lock.locked()), None)
        if victim:
            timer = self.idle[victim]
            async with victim.lock:
                if self.idle.get(victim) is timer and not screen.fencing:
                    self.slots.remove(victim)
                    self.slots.add(screen)
                    await victim.close("idle")
                    if screen.fencing:
                        self.slots.discard(screen)
                        return False
                    return True
        return False
