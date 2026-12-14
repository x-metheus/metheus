"""Measure the desktop BotAvatar in an ephemeral Linux WebKitGTK 4.1 view."""

import json
import math
import os
from pathlib import Path
import subprocess
import time

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("WebKit2", "4.1")
from gi.repository import GLib, Gtk, WebKit2


# Scenario, mounted rows, rows given live activity, expected moving rows.
CASES = [
    ("header", 1, 1, 1),
    ("sidebar", 10, 1, 1),
    ("all live", 10, 10, 10),
    ("mixed", 110, 110, 10),
    ("offscreen", 100, 100, 0),
    ("still", 10, 0, 0),
    ("hidden", 10, 10, 0),
    ("restored", 10, 10, 10),
    ("unmounted", 0, 0, 0),
]


def cpu_seconds(pid):
    # utime + stime for GTK and its WebKit children, including worker threads.
    process = Path(f"/proc/{pid}")
    try:
        fields = (process / "stat").read_text().rsplit(") ", 1)[1].split()
    except FileNotFoundError:
        return 0
    total = (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
    for file in process.glob("task/*/children"):
        try:
            total += sum(cpu_seconds(child) for child in file.read_text().split())
        except FileNotFoundError:
            continue
    return total


def percentile(samples, fraction):
    return sorted(samples)[math.ceil(len(samples) * fraction) - 1] if samples else None


def wait(milliseconds):
    loop = GLib.MainLoop()
    GLib.timeout_add(milliseconds, loop.quit)
    loop.run()


def evaluate(view, script):
    loop = GLib.MainLoop()
    results = []

    def completed(_, result):
        results.append(result)
        loop.quit()

    timeout = GLib.timeout_add_seconds(10, loop.quit)
    view.evaluate_javascript(script, -1, None, None, None, completed)
    loop.run()
    if not results:
        raise TimeoutError(script)
    GLib.source_remove(timeout)
    return view.evaluate_javascript_finish(results[0]).to_string()


def measure(window, view):
    for name, count, live, expected in CASES:
        if name == "restored":
            window.show_all()
        else:
            evaluate(view, f"mount({count}, {live}, {json.dumps(name == 'offscreen')})")
        if name == "hidden":
            wait(500)
            window.hide()
        wait(1500)
        evaluate(view, "begin()")
        start_cpu = cpu_seconds(os.getpid())
        start = time.monotonic()
        wait(5000)
        elapsed = time.monotonic() - start
        cpu = (cpu_seconds(os.getpid()) - start_cpu) * 100 / elapsed
        data = json.loads(evaluate(view, "finish()"))
        callbacks = data.pop("callbacks")
        intervals = data.pop("intervals")
        print(name, {**data, "seconds": round(elapsed, 3), "cpu%": round(cpu, 2),
                     "callbacks": len(callbacks), "interval_ms_p50": percentile(intervals, .5),
                     "interval_ms_p95": percentile(intervals, .95),
                     "callback_ms_p95": percentile(callbacks, .95)}, flush=True)
        if data["mounted"] != count or data["changed"] != expected or data["hidden"] != (name == "hidden"):
            raise AssertionError(f"{name}: expected {expected} moving avatars among {count}")
        if expected and not intervals:
            raise AssertionError(f"{name}: no continuous motion")
        if not expected and (callbacks or data["pending"]):
            raise AssertionError(f"{name}: frame work did not stop")


if __name__ == "__main__":
    bundle = subprocess.check_output([
        "bun", "build", str(Path(__file__).with_suffix(".tsx")),
        "--target=browser", "--production", "--minify", "--format=iife",
    ], text=True)
    window = Gtk.Window()
    window.set_default_size(480, 700)
    view = WebKit2.WebView.new_with_context(WebKit2.WebContext.new_ephemeral())
    window.add(view)
    window.show_all()
    try:
        view.load_html('<!doctype html><meta http-equiv="Content-Security-Policy" '
                       'content="default-src \'none\'; style-src \'unsafe-inline\'"><main></main>', None)
        deadline = time.monotonic() + 10
        while view.is_loading():
            if time.monotonic() >= deadline:
                raise TimeoutError("Loading the offline WebView")
            wait(20)
        evaluate(view, bundle + "\n;void 0")
        measure(window, view)
    finally:
        window.destroy()
