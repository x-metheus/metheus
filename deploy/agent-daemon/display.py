"""Handle one X session's input checks, shortcuts or bounded capture."""

import json
import sys
import time

operation = sys.argv[1] if __name__ == '__main__' else None
if operation not in ('thumbnail', 'frame', 'screenshot'):
    from Xlib import X, display
    from Xlib.error import BadWindow, XError
    from Xlib.ext import xtest
    from Xlib.protocol import request

    connection = display.Display()
    root = connection.screen().root


def property_value(window, name, length=1):
    value = window.get_property(connection.get_atom(name), X.AnyPropertyType, 0, length)
    return value.value if value else []


def titles():
    for identifier in property_value(root, "_NET_CLIENT_LIST", 128):
        window = connection.create_resource_object("window", identifier)
        try:
            title = property_value(window, "_NET_WM_NAME", 256) or property_value(window, "WM_NAME", 256)
        except BadWindow:
            # A terminal can close after the window manager listed it.
            continue
        if title:
            yield bytes(title).decode(errors="replace")


def foreground():
    # Ask X for both live values in one round trip. Only the atom ID is
    # cached. The original and final foreground checks stay independent.
    pending = request.GetInputFocus(display=root.display, defer=True)
    active = property_value(root, "_NET_ACTIVE_WINDOW")
    pending.reply()
    focus = pending.focus
    # The focus can be a child widget of the active top-level window.
    while active and hasattr(focus, "id") and focus != root:
        if focus.id == active[0]:
            return focus.id
        focus = focus.query_tree().parent
    return None


def held():
    for index, byte in enumerate(connection.query_keymap()):
        for bit in range(8):
            if byte & (1 << bit):
                yield X.KeyRelease, index * 8 + bit
    buttons = root.query_pointer().mask
    for button in range(1, 6):
        if buttons & (X.Button1Mask << (button - 1)):
            yield X.ButtonRelease, button


def drain():
    for event, detail in held():
        xtest.fake_input(connection, event, detail)
    connection.sync()
    target = foreground()
    if target and not list(held()) and target == foreground():
        return target
    return None


def commit_terminal_text(window, prefix, text):
    from Xlib import Xatom
    from Xlib.error import CatchError

    top = connection.create_resource_object('window', window)
    widget, = top.query_tree().children
    atoms = {byte: connection.intern_atom(f'{prefix}{byte}') for byte in set(text)}
    if foreground() != window:
        raise OSError('Terminal unavailable')
    # Each change sends a PropertyNotify, even for repeated bytes. The
    # property has no payload and does not touch PRIMARY or CLIPBOARD.
    errors = CatchError()
    for byte in text:
        widget.change_property(atoms[byte], Xatom.STRING, 8, b'', onerror=errors)
    connection.sync()
    if errors.get_error():
        raise OSError('Terminal input failed')


if operation == 'commit':
    commit_terminal_text(int(sys.argv[2]), sys.argv[3], sys.stdin.buffer.read())
elif operation == "terminal":
    import select
    import socket

    while not foreground() or not list(titles()):
        time.sleep(0.01)
    for mask in (0, X.LockMask, X.Mod2Mask, X.LockMask | X.Mod2Mask):
        root.grab_key(connection.keysym_to_keycode(ord('b')), X.ControlMask | X.Mod1Mask | mask,
                      False, X.GrabModeAsync, X.GrabModeAsync)
    connection.sync()
    print('ready', flush=True)
    # Use a separate duplex channel for checks. A shortcut can itself be
    # waiting for the screen lock held by the caller of drain().
    with socket.socket(fileno=0) as control, control.makefile('rb', buffering=0) as requests:
        while True:
            while connection.pending_events():
                if connection.next_event().type == X.KeyPress:
                    print('browser', flush=True)
            if control in select.select([connection, control], [], [])[0]:
                line = requests.readline().decode('ascii')
                if not line:
                    break
                nonce, op = line.split()
                try:
                    if op == 'windows':
                        result = list(titles())
                    elif op == 'foreground':
                        result = foreground()
                    elif op == 'drain':
                        result = drain()
                    else:
                        result = None
                except XError:
                    result = None
                control.sendall(json.dumps([nonce, result]).encode() + b'\n')
elif operation == 'browser-unavailable':
    from tkinter import messagebox
    messagebox.showerror('Chromium', 'Browser unavailable. Check the container sandbox and profile.')
elif operation in ("thumbnail", "frame", "screenshot"):
    import base64
    import io
    import os
    from PIL import Image, ImageGrab

    def capture(live):
        # An explicit display uses Pillow's XCB path directly. Never fall back
        # to another screen or a system screenshot program.
        image = ImageGrab.grab(xdisplay=os.environ['DISPLAY'])
        if image.size != (1280, 800):
            raise OSError('Unexpected desktop size')
        if operation == 'screenshot':
            with io.BytesIO() as output:
                image.save(output, format='PNG')
                print(json.dumps(base64.b64encode(output.getvalue()).decode('ascii')))
            return
        if not live:
            image = image.resize((320, 200), Image.Resampling.BOX)
        for quality in ((85, 60) if live else (70,)):
            with io.BytesIO() as output:
                image.save(output, format="JPEG", quality=quality, subsampling=0 if live else 2)
                if output.tell() <= (1024 if live else 45) * 1024:
                    print(json.dumps(base64.b64encode(output.getvalue()).decode("ascii")), flush=True)
                    return
        sys.exit(1)

    if operation != "frame":
        capture(False)
    else:
        while sys.stdin.readline() == "frame\n":
            capture(True)
