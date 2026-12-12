"""Drive the private peer as the daemon and real X clients as the desktop user."""

from concurrent.futures import ThreadPoolExecutor
import json
import subprocess
import threading
import sys
import time
import uuid


EXCHANGE = '''
import os, socket, sys
with socket.socket(socket.AF_UNIX) as peer:
    peer.settimeout(10)
    peer.connect(os.environ["METHEUS_BOT_COMPUTER_SOCKET"])
    peer.sendall(sys.stdin.buffer.read() + b"\\n")
    sys.stdout.buffer.write(peer.makefile("rb").readline())
'''

# Discover the newly opened terminal as an ordinary user. Neither a display
# selector nor a crash switch belongs on the production wire protocol.
TERMINALS = '''
import json, pathlib
sessions = []
for process in pathlib.Path("/proc").glob("[0-9]*"):
    try:
        if (process / "comm").read_text().strip() != "xterm" or "(zombie)" in (process / "status").read_text():
            continue
        env = dict(item.split("=", 1) for item in (process / "environ").read_text().split("\\0") if item)
        assert process.stat().st_uid == 12001 and env["HOME"] == "/home/desktop"
        assert not any(k.startswith("METHEUS_") for k in env)
        sessions.append({k: env[k] for k in ("DISPLAY", "XAUTHORITY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS")})
    except FileNotFoundError:
        pass
print(json.dumps(sessions))
'''

CRASH = '''
import os, pathlib, signal
for proc in pathlib.Path("/proc").glob("[0-9]*"):
    try:
        if (proc / "comm").read_text().strip() == "Xvfb" and os.environ["XAUTHORITY"] in (proc / "cmdline").read_text().split("\\0"):
            os.kill(int(proc.name), signal.SIGKILL)
            break
    except FileNotFoundError:
        pass
else:
    raise AssertionError("Display missing")
'''

DIALOG = '''
import subprocess, sys, tkinter as tk, time
from Xlib import display, X

side = sys.argv[1]
color, x = ("#ff0000", 100) if side == "A" else ("#0000ff", 200)
root = tk.Tk()
root.title("Same title")
root.geometry("450x300+400+300")
root.update()
dialog = tk.Toplevel(root, bg=color)
dialog.title("Confirm")
dialog.transient(root)
dialog.geometry("380x150+400+300")
field = tk.Entry(dialog)
field.pack()
dialog.update()
dialog.grab_set()
field.focus_force()
root.clipboard_clear()
root.clipboard_append("paste" + side)
root.update()
# Continue a visible, unattended task before, during and after viewing.
import select
label = tk.Label(dialog, font=("monospace", 18))
label.pack()
print("ready", flush=True)
tick = 0
while True:
    label.config(text=f"{side} task step {tick:06}")
    root.update()
    tick += 1
    if select.select([sys.stdin], [], [], 0.1)[0]:
        command = input()
        if command == "start":
            break
        assert command == "progress"
        print(tick, flush=True)
keys = subprocess.Popen(["xdotool", "mousemove", str(x), "120", "type", "--delay", "20", "typed" + side * 16])
while keys.poll() is None:
    root.update()
assert keys.returncode == 0
subprocess.run(["xdotool", "key", "ctrl+v"], check=True)
deadline = time.monotonic() + 4
while field.get() != "typed" + side * 16 + "paste" + side:
    root.update()
    assert time.monotonic() < deadline, field.get()
assert root.clipboard_get() == "paste" + side
assert root.winfo_pointerxy() == (x, 120)
assert root.focus_get() == field and root.grab_current() == dialog
screen = display.Display().screen().root
pixel = screen.get_image(dialog.winfo_rootx() + 25, dialog.winfo_rooty() + 80, 1, 1, X.ZPixmap, 0xffffffff)
assert pixel.data[:3] == (b"\\x00\\x00\\xff" if side == "A" else b"\\xff\\x00\\x00")
root.destroy()
'''


def exercise(name, a, b, while_lost, paired_control=None, paired_screen=None, paired_watch=None):
    def request(bot, op, revision=None, **fields):
        message = dict(version=1, bot=bot, op=op, **fields)
        if revision is not None:
            message["revision"] = revision
        reply = json.loads(subprocess.check_output(
            ["docker", "exec", "-i", "-u", "metheus", name, "python3", "-I", "-c", EXCHANGE],
            input=json.dumps(message), text=True, timeout=15))
        assert reply["bot"] == bot and reply["version"] == 1, reply
        return reply

    def command(env, *args):
        return ["docker", "exec", "-i", "-u", "desktop", "-w", "/home/desktop", name,
                "env", "-i", "HOME=/home/desktop", "LANG=C.UTF-8", "PATH=/usr/bin:/bin",
                *(k + "=" + v for k, v in env.items()), *args]

    def run(env, *args):
        return subprocess.check_output(command(env, *args), timeout=15, text=True).strip()

    def terminals():
        return json.loads(run({}, "python3", "-I", "-c", TERMINALS))

    def type_line(env, line):
        run(env, "xdotool", "type", "--delay", "8", line)
        run(env, "xdotool", "key", "Return")

    first, second = request(a, "probe"), request(b, "probe")
    assert first["screen"] == second["screen"] == "idle" and not terminals()
    ra, rb = first["revision"], second["revision"]
    assert uuid.UUID(ra) != uuid.UUID(rb)
    assert request(a, "thumbnail", ra)["status"] == "temporarily_unavailable"
    assert request(a, "probe") == first and not terminals()
    assert request(b, "open", ra)["status"] == "temporarily_unavailable"
    assert request(b, "probe") == second
    if paired_screen:
        assert paired_screen(a, "thumbnail") == {"botComputer": "temporarily_unavailable"}
        assert request(a, "probe") == first and not terminals()
        assert paired_screen(a, "open") == {"botComputer": "available", "screen": "active"}
        initial = paired_screen(a, "thumbnail")["jpeg"]
    opened = request(a, "open", ra)
    assert opened.get("screen") == "active" and opened["revision"] == ra, opened
    assert request(a, "open", ra) == opened
    assert request(a, "windows", ra)["windows"] == ["Terminal"]
    [left] = terminals()
    assert request(b, "probe") == second
    assert request(b, "windows", rb)["windows"] == ["Terminal"]
    assert request(b, "windows", ra)["status"] == "temporarily_unavailable"
    [right] = [env for env in terminals() if env != left]
    print("Verified lazy per-Bot desktops, repeated open, graphical work and ownership")

    with ThreadPoolExecutor(2) as pool:
        lines = ["id -u > userA && echo alpha > fileA", "id -u > userB && echo beta > fileB"]
        list(pool.map(type_line, [left, right], lines))
        list(pool.map(type_line, [left, right], ["cat fileB > readA", "cat fileA > readB"]))
    assert run({}, "cat", "userA", "userB", "readA", "readB") == "12001\n12001\nbeta\nalpha"
    dialogs = [subprocess.Popen(command(env, "python3", "-I", "-c", DIALOG, side),
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
               for env, side in [(left, "A"), (right, "B")]]
    try:
        for dialog, bot, revision in zip(dialogs, [a, b], [ra, rb]):
            assert dialog.stdout.readline().strip() == "ready"
            titles = request(bot, "windows", revision)["windows"]
            assert sorted(titles) == ["Confirm", "Same title", "Terminal"], titles
        assert request(b, "thumbnail", ra)["status"] == "temporarily_unavailable"
        for bot, revision, channel in [(a, ra, 0), (b, rb, 2)]:
            frame = request(bot, "thumbnail", revision)
            assert frame["revision"] == revision and len(frame["jpeg"]) <= 60 * 1024
            if paired_screen:
                frame = paired_screen(bot, "thumbnail")
                assert frame["botComputer"] == "available" and frame["jpeg"] != initial
            subprocess.run(command({}, "python3", "-I", "-c", '''
from PIL import Image
import base64, io, sys
image = Image.open(io.BytesIO(base64.b64decode(sys.stdin.read(), validate=True)))
assert image.format == "JPEG" and image.size == (320, 200)
pixel = image.getpixel((125, 100))
assert pixel[int(sys.argv[1])] > 220 and sum(pixel) < 300, pixel
''', str(channel)), input=frame["jpeg"], text=True, timeout=5, check=True)
        if paired_watch:
            def progress_count(dialog):
                dialog.stdin.write("progress\n")
                dialog.stdin.flush()
                return int(dialog.stdout.readline())

            def watch(bot, channel, dialog):
                before = progress_count(dialog)
                started = time.monotonic()

                def sample(events):
                    frames = []
                    size = 0
                    first = None
                    first_bytes = 0
                    while len(frames) < 12:
                        line = events.readline()
                        assert line and time.monotonic() - started < 20, "Live stream stalled"
                        size += len(line)
                        if line.startswith(b"data: "):
                            data = json.loads(line[6:])
                            if "jpeg" in data:
                                frames.append(data["jpeg"])
                                if first is None:
                                    first, first_bytes = time.monotonic(), size
                    duration = time.monotonic() - first
                    assert len(set(frames)) >= 3, "Task did not visibly progress"
                    print(f"Live channel {channel}: first frame {(first - started)*1000:.0f} ms, "
                          f"{len(frames)} frames, {size} SSE bytes, {11/duration:.2f} fps, "
                          f"{(size-first_bytes)/(duration*1024):.1f} KiB/s")
                    return frames

                frames = paired_watch(bot, sample)
                assert progress_count(dialog) > before
                subprocess.run(command({}, "python3", "-I", "-c", '''
from PIL import Image
import base64, io, sys
for frame in sys.stdin:
    image = Image.open(io.BytesIO(base64.b64decode(frame.strip(), validate=True)))
    assert image.size == (1280, 800)
    pixel = image.getpixel((500, 400))
    assert pixel[int(sys.argv[1])] > 220 and sum(pixel) < 300, pixel
''', str(channel)), input="\n".join(frames), text=True, timeout=10, check=True)

            with ThreadPoolExecutor(2) as pool:
                list(pool.map(watch, [a, b], [0, 2], dialogs))
            # Reconnect to A while B continues without a subscribed client.
            before = progress_count(dialogs[1])
            watch(a, 0, dialogs[0])
            assert progress_count(dialogs[1]) > before
        for dialog in dialogs:
            dialog.stdin.write("start\n")
            dialog.stdin.flush()
        for dialog in dialogs:
            assert dialog.wait(timeout=12) == 0
    finally:
        for dialog in dialogs:
            dialog.stdin.close()
            dialog.wait(timeout=10)
    print("Verified concurrent terminals, shared files, modal focus, clipboard, pointer and pixels")

    paused, resumed = str(uuid.uuid4()), str(uuid.uuid4())
    assert request(a, "input", ra, text="wrong")["status"] == "temporarily_unavailable"
    run(left, "xdotool", "keydown", "Shift_L", "mousedown", "1")
    stopped = request(a, "stop", ra, next_revision=paused)
    assert stopped["status"] == "stopped" and stopped["revision"] == paused, stopped
    assert all(stopped[k] for k in ("input_idle", "observation_idle", "cleanup_complete", "target_verified"))
    assert request(a, "probe")["status"] == "paused"
    assert request(a, "windows", paused)["status"] == "paused"
    assert "jpeg" not in request(a, "thumbnail", paused)
    assert "jpeg" not in request(a, "frame", paused)
    assert "jpeg" not in request(a, "control_frame", ra)
    frame = request(a, "control_frame", paused)
    assert frame["status"] == "control_frame" and frame["revision"] == paused and frame["jpeg"].startswith("/9j/")
    assert "jpeg" in request(b, "thumbnail", rb)
    assert request(a, "input", ra, text="stale")["status"] == "temporarily_unavailable"
    assert request(a, "input", paused, text="echo human > checked")["status"] == "delivered"
    run(left, "xdotool", "key", "Return")
    assert run({}, "cat", "checked") == "human"
    assert request(b, "windows", rb)["windows"] == ["Terminal"]
    assert request(a, "resume", paused, next_revision=resumed)["revision"] == resumed
    assert request(a, "input", paused, text="stale")["status"] == "temporarily_unavailable"
    assert "jpeg" not in request(a, "control_frame", resumed)
    if paired_control:
        paired_control()
        run(left, "xdotool", "key", "Return")
        assert run({}, "cat", "checked") == "paired"
        resumed = request(a, "probe")["revision"]
    print("Verified control revisions, release of held input, paused observation and handback")

    finish, progressed = threading.Event(), threading.Event()

    def keep_typing():
        n = 0
        while not finish.is_set():
            type_line(right, f"echo {n} >> progress")
            n += 1
            assert run({}, "cat", "progress").splitlines() == [str(i) for i in range(n)]
            progressed.set()

    def progress():
        progressed.clear()
        assert progressed.wait(timeout=8), "B stopped typing"

    with ThreadPoolExecutor(1) as pool:
        typing = pool.submit(keep_typing)
        try:
            progress()
            assert request(a, "close", resumed)["screen"] == "idle"
            assert request(a, "open", resumed)["status"] == "temporarily_unavailable"
            progress()
            ra = request(a, "probe")["revision"]
            assert request(a, "open", ra)["screen"] == "active"
            [left] = [env for env in terminals() if env != right]
            run(left, "python3", "-I", "-c", CRASH)
            progress()
            deadline = time.monotonic() + 8
            while (lost := request(a, "probe"))["screen"] != "lost":
                assert time.monotonic() < deadline
            assert lost["revision"] != ra
            assert request(a, "windows", ra)["status"] == "temporarily_unavailable"
            assert request(a, "windows", lost["revision"])["status"] == "temporarily_unavailable"
            while_lost()
            progress()
            assert request(a, "open", lost["revision"])["screen"] == "active"
            progress()
        finally:
            finish.set()
            typing.result(timeout=15)
    assert request(b, "windows", rb)["windows"] == ["Terminal"]
    assert request(a, "close", lost["revision"])["screen"] == "idle"
    assert request(b, "close", rb)["screen"] == "idle"
    idle = request(a, "probe")["revision"]
    failed = request(a, "stop", idle, next_revision=str(uuid.uuid4()))
    assert failed["status"] == "temporarily_unavailable" and failed["screen"] == "idle", failed
    assert request(a, "probe")["status"] == "paused"
    print("Verified A close, crash, stale observation rejection and restart while B keeps typing")


if __name__ == "__main__":
    exercise(sys.argv[1], str(uuid.uuid4()), str(uuid.uuid4()), lambda: None)
