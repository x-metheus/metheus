"""One bounded AT-SPI inspection or input operation on the owning X session."""

import hashlib
import json
import select
import sys
import time

import pyatspi as at
from gi.repository import GLib
from Xlib import X, display, protocol
from Xlib.ext import xtest


connection = display.Display()
root = connection.screen().root


def cancelled():
    return bool(select.select([sys.stdin], [], [], 0)[0])


def prop(window, name, length=1):
    value = window.get_property(connection.intern_atom(name), X.AnyPropertyType, 0, length)
    return value.value if value else []


def windows():
    for xid in prop(root, '_NET_CLIENT_LIST', 128):
        window = connection.create_resource_object('window', xid)
        pid = prop(window, '_NET_WM_PID')
        title = prop(window, '_NET_WM_NAME', 256)
        if pid and title and window.get_attributes().map_state == X.IsViewable:
            yield pid[0], bytes(title).decode(errors='replace'), window


def controls(revision, generation):
    clients = list(windows())
    for app in at.Registry.getDesktop(0):
        pid = app.get_process_id()
        frames = list(app)
        for frame in frames:
            title = frame.name
            matches = [w for p, name, w in clients if (p, name) == (pid, title)]
            if len(matches) != 1 or sum(f.name == title for f in frames) != 1:
                continue
            window, = matches
            stack = [frame]
            for _ in range(256):
                if not stack or cancelled():
                    break
                node = stack.pop()
                state = node.getState()
                if not state.contains(at.STATE_SHOWING):
                    continue
                stack.extend(node[i] for i in reversed(range(min(node.childCount, 128))))
                if node == frame or node.getRole() == at.ROLE_PASSWORD_TEXT:
                    continue
                editable = state.contains(at.STATE_EDITABLE) and 'EditableText' in node.get_interfaces()
                clickable = node.getRole() in (at.ROLE_PUSH_BUTTON, at.ROLE_CHECK_BOX, at.ROLE_TOGGLE_BUTTON)
                if not (editable or clickable or node.getRole() == at.ROLE_LABEL):
                    continue
                item = dict(window=title, role=node.getRoleName(), name=node.name[:256],
                            editable=editable, clickable=clickable, checked=state.contains(at.STATE_CHECKED))
                if editable:
                    item['text'] = node.queryText().getText(0, 1024)
                identity = [revision, generation, pid, window.id, app.app.bus_name, frame.path, node.path, item]
                # Keep a stable target for duplicate-effect checks across new
                # snapshots. Dispatch still verifies the complete live handle.
                target = [app.name, item['role'], item['name']]
                fingerprint = hashlib.sha256(json.dumps(target).encode()).hexdigest()
                item['element'] = fingerprint + '.' + hashlib.sha256(json.dumps(identity).encode()).hexdigest()
                yield item, window, node


def allowed(window, node):
    node.clear_cache()
    state = node.getState()
    modal = connection.intern_atom('_NET_WM_STATE_MODAL')
    clients = [other for _, _, other in windows()]
    return (window in clients and state.contains(at.STATE_SENSITIVE) and state.contains(at.STATE_SHOWING)
            and not any(other != window and modal in prop(other, '_NET_WM_STATE', 64)
                        for other in clients))


def insert(window, node, expected, text):
    editor = node.queryEditableText()
    content = node.queryText()
    for char in text:
        if not allowed(window, node) or content.getText(0, -1) != expected or cancelled():
            return 'interrupted'
        # Keep only one character in flight and always read it back. No
        # clipboard, synthesized keystrokes, focus change or restoration.
        editor.insertText(len(expected), char, len(char.encode()))
        expected += char
        if content.getText(0, -1) != expected:
            return 'uncertain'
    return 'verified'


def click(window, node, checked):
    x, y, width, height = node.queryComponent().getExtents(at.DESKTOP_COORDS)
    x, y = x + width // 2, y + height // 2
    if width <= 0 or height <= 0 or not allowed(window, node):
        return 'stale'
    # A server grab makes the foreground, stacking and hit checks atomic
    # with delivery. Never activate a background window to force a click.
    ping = connection.intern_atom('_NET_WM_PING')
    if ping not in (window.get_wm_protocols() or []):
        return 'stale'
    root.change_attributes(event_mask=X.SubstructureNotifyMask)
    connection.grab_server()
    try:
        if list(prop(root, '_NET_ACTIVE_WINDOW')) != [window.id]:
            return 'stale'
        target = root
        while target != window:
            target = target.translate_coords(root, x, y).child
            if not target:
                return 'stale'
        if cancelled():
            return 'interrupted'
        xtest.fake_input(connection, X.MotionNotify, x=x, y=y)
        xtest.fake_input(connection, X.ButtonPress, 1)
        xtest.fake_input(connection, X.ButtonRelease, 1)
        stamp = time.monotonic_ns() & 0xffffffff
        window.send_event(protocol.event.ClientMessage(
            window=window, client_type=connection.intern_atom('WM_PROTOCOLS'),
            data=(32, [ping, stamp, window.id, 0, 0])))
    finally:
        connection.ungrab_server()
        connection.sync()
    # The X server can finish before the target consumes its events. Require
    # an ordered application round trip before declaring the input drained.
    while True:
        event = connection.next_event()
        if event.type == X.ClientMessage and list(event.data[1][:3]) == [ping, stamp, window.id]:
            break
    if node.getRole() not in (at.ROLE_CHECK_BOX, at.ROLE_TOGGLE_BUTTON):
        return 'uncertain'
    # The toolkit publishes accessibility changes asynchronously. Observe
    # the new state without ever clicking again or replaying the request.
    deadline = time.monotonic() + 0.4
    context = GLib.MainContext.default()
    while time.monotonic() < deadline:
        context.iteration(False)
        node.clear_cache()
        state = node.getState()
        if state.contains(at.STATE_DEFUNCT):
            break
        if state.contains(at.STATE_CHECKED) != checked:
            return 'verified'
        if cancelled():
            break
    return 'uncertain'


def main(message):
    from itertools import islice
    if message['op'] == 'screenshot':
        import base64
        from io import BytesIO
        from PIL import Image
        if cancelled():
            return {}
        bounds = root.get_geometry()
        width, height = bounds.width, bounds.height
        raw = root.get_image(0, 0, width, height, X.ZPixmap, 0xffffffff)
        image = Image.frombytes('RGB', (width, height), raw.data, 'raw', 'BGRX')
        buffer = BytesIO()
        image.save(buffer, 'PNG')
        return dict(screenshot=base64.b64encode(buffer.getvalue()).decode('ascii'))
    items = islice(controls(message['revision'], message['generation']), 64)
    if message['op'] == 'controls':
        return dict(controls=[item for item, _, _ in items])
    for item, window, node in items:
        if message.get('element') != item['element'] or not allowed(window, node):
            continue
        if message['op'] == 'type_text' and item['editable']:
            text = message.get('text')
            if isinstance(text, str) and 0 < len(text) <= 1024 and '\0' not in text:
                return dict(effect=insert(window, node, item['text'], text))
        if message['op'] == 'click' and item['clickable']:
            return dict(effect=click(window, node, item['checked']))
    return dict(effect='stale')


print(json.dumps(main(json.loads(sys.stdin.buffer.readline()))))
