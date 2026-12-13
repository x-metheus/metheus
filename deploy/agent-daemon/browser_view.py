"""One display's native browser UI. No profile, DevTools or target discovery."""

import base64
import json
import os
from pathlib import Path
import sys

import gi

gi.require_version('Gtk', '3.0')
gi.require_version('Gdk', '3.0')
from gi.repository import Gdk, GdkPixbuf, GLib, Gtk

sys.path.insert(0, str(Path(__file__).resolve().parent))
import display


window = Gtk.Window(title='Chromium', resizable=False)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
window.add(box)
bar = Gtk.Box()
box.pack_start(bar, False, False, 0)
address = Gtk.Entry(placeholder_text='https://')
bookmarks = Gtk.Box(no_show_all=True)
box.pack_start(bookmarks, False, False, 0)
tabs = Gtk.Notebook(scrollable=True)
box.pack_end(tabs, True, True, 0)
pages = {}


def current():
    return tabs.get_nth_page(tabs.get_current_page())


def send(page, kind, **params):
    if page:
        print(json.dumps(dict(target=page.target, kind=kind, **params)), flush=True)


def update(page):
    tabs.set_tab_label_text(page, page.title[:28])
    window.set_title(page.title[:128] + ' — Chromium')
    address.set_text(page.url)


def focus_address():
    address.grab_focus()
    address.select_region(0, -1)


def go(entry):
    url = entry.get_text().strip()
    if '://' not in url and url != 'about:blank':
        url = 'https://' + url
    send(current(), 'navigate', url=url)
    current().grab_focus()


def modifiers(event):
    flags = Gdk.ModifierType
    return sum(value for mask, value in ((flags.MOD1_MASK, 1), (flags.CONTROL_MASK, 2),
                                          (flags.SUPER_MASK, 4), (flags.SHIFT_MASK, 8))
               if event.state & mask)


def mouse(page, event, kind):
    params = dict(type=kind, x=event.x, y=event.y, modifiers=modifiers(event))
    if kind == 'mouseWheel':
        direction = Gdk.ScrollDirection
        dx, dy = {direction.LEFT: (-100, 0), direction.RIGHT: (100, 0),
                  direction.UP: (0, -100), direction.DOWN: (0, 100)}.get(event.direction, (0, 0))
        params.update(deltaX=dx, deltaY=dy)
    elif kind == 'mouseMoved':
        params['buttons'] = 1 if event.state & Gdk.ModifierType.BUTTON1_MASK else 0
    else:
        page.grab_focus()
        params.update(button={1:'left', 2:'middle', 3:'right'}.get(event.button, 'none'), clickCount=1)
    send(page, 'mouse', event=params)
    return True


KEYS = {'Return': ('Enter', 13), 'BackSpace': ('Backspace', 8), 'Tab': ('Tab', 9),
        'Escape': ('Escape', 27), 'Delete': ('Delete', 46), 'Left': ('ArrowLeft', 37),
        'Right': ('ArrowRight', 39), 'Up': ('ArrowUp', 38), 'Down': ('ArrowDown', 40),
        'Home': ('Home', 36), 'End': ('End', 35)}


def type_key(page, event, kind):
    name = Gdk.keyval_name(event.keyval)
    if name == 'v' and modifiers(event) == 2:
        if kind == 'keyDown':
            clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
            text = clipboard.wait_for_text()
            if text and len(text.encode()) < 8000:
                send(page, 'paste', text=text)
        return True
    char = chr(Gdk.keyval_to_unicode(event.keyval))
    text = char if char.isprintable() or char == '\r' else ''
    code = ord(char.upper()) if char.isascii() else 0
    key, code = KEYS.get(name, (text or name, code))
    send(page, 'key', event=dict(type=kind, key=key, windowsVirtualKeyCode=code,
                                 text=text if kind == 'keyDown' and not modifiers(event) & 7 else '',
                                 modifiers=modifiers(event)))
    return True


def key(_, event):
    name = Gdk.keyval_name(event.keyval)
    if modifiers(event) == 1 and name and name in '123456789' and bookmarks.get_visible():
        if len(bookmarks.get_children()) >= int(name):
            bookmarks.get_children()[int(name) - 1].clicked()
        return True
    if event.state & Gdk.ModifierType.CONTROL_MASK:
        if name == 'l':
            focus_address()
            return True
        shortcuts = {'t': 'new', 'w': 'close', 'r': 'reload', 'd': 'bookmark', 'B': 'bar'}
        if name in shortcuts:
            send(current(), shortcuts[name])
            return True
    return False


def button(label, kind):
    widget = Gtk.Button(label=label)
    widget.connect('clicked', lambda _: send(current(), kind))
    bar.pack_start(widget, False, False, 0)


button('←', 'back')
button('→', 'forward')
button('Reload', 'reload')
bar.pack_start(address, True, True, 0)
button('☆', 'bookmark')
button('Bookmarks', 'bar')
button('+', 'new')
button('Close tab', 'close')
address.connect('activate', go)
tabs.connect('switch-page', lambda _, page, index: update(page))
window.connect('key-press-event', key)


def close(*_):
    for page in list(pages.values()):
        send(page, 'close')
    return True


window.connect('delete-event', close)
# Mapping the first native window and moving focus are asynchronous. Chromium
# can finish navigation while the terminal is still in the foreground.
window.connect('focus-in-event', lambda *_: send(current(), 'presented'))


def choose(page, data):
    dialog = page.dialog = Gtk.FileChooserDialog(title='Choose file', transient_for=window,
                                                  action=Gtk.FileChooserAction.OPEN, modal=True)
    dialog.set_select_multiple(data['multiple'])
    dialog.add_buttons('Cancel', Gtk.ResponseType.CANCEL, '_Open', Gtk.ResponseType.ACCEPT)
    dialog.set_default_response(Gtk.ResponseType.ACCEPT)
    dialog.set_current_folder(os.path.expanduser('~'))

    def respond(_, response):
        files = dialog.get_filenames() if response == Gtk.ResponseType.ACCEPT else []
        send(page, 'files', node=data['node'], files=files)
        dialog.destroy()
        page.dialog = None
        window.present()

    dialog.connect('response', respond)
    dialog.show_all()
    dialog.present()


def site_dialog(page, data):
    dialog = page.dialog = Gtk.MessageDialog(transient_for=window, modal=True, title='Site dialog',
                                             text=data['url'][:128])
    dialog.prompt_token = data['token']
    dialog.format_secondary_text(data['message'])
    entry = Gtk.Entry(text=data['default'], activates_default=True)
    if data['type'] == 'prompt':
        dialog.get_content_area().add(entry)
    if data['type'] != 'alert':
        dialog.add_button('Cancel', Gtk.ResponseType.CANCEL)
    dialog.add_button('OK', Gtk.ResponseType.ACCEPT)
    dialog.set_default_response(Gtk.ResponseType.ACCEPT)

    def respond(_, response):
        send(page, 'dialog', token=dialog.prompt_token, accept=response == Gtk.ResponseType.ACCEPT,
             text=entry.get_text()[:4000])
        dialog.destroy()
        page.dialog = None
        window.present()

    dialog.connect('response', respond)
    dialog.show_all()
    dialog.present()
    if data['type'] == 'prompt':
        entry.grab_focus()


def permission(page, data):
    if page != current() or page.dialog:
        send(page, 'permission', token=data['token'], allow=False, text='')
        return
    write = data['op'] == 'write'
    action = 'replace' if write else 'read'
    dialog = page.dialog = Gtk.MessageDialog(transient_for=window, modal=True,
        title='Clipboard permission', text=f"Allow {data['origin']} to {action} clipboard text once?")
    dialog.add_buttons('Deny', Gtk.ResponseType.CANCEL, '_Allow', Gtk.ResponseType.ACCEPT)
    dialog.set_default_response(Gtk.ResponseType.CANCEL)

    def respond(_, response):
        allow = response == Gtk.ResponseType.ACCEPT
        text = ''
        if allow:
            clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
            if write:
                clipboard.set_text(data['text'], -1)
            else:
                text = clipboard.wait_for_text() or ''
                if len(text) > 8000:
                    allow, text = False, ''
        send(page, 'permission', token=data['token'], allow=allow, text=text)
        page.dialog = None
        dialog.destroy()
        window.present()

    dialog.connect('response', respond)
    dialog.show_all()
    dialog.present()


def message(data):
    target, kind = data['target'], data['kind']
    if kind == 'lost':
        for page in pages.values():
            if page.dialog:
                page.dialog.destroy()
        box.set_sensitive(False)
        window.set_title('Chromium unavailable')
        for page in pages.values():
            page.get_child().clear()
    elif kind == 'preferences':
        for child in bookmarks.get_children():
            child.destroy()
        for url in data['bookmarks']:
            link = Gtk.Button(label=url[:24], tooltip_text=url)
            link.connect('clicked', lambda _, value=url: send(current(), 'navigate', url=value))
            bookmarks.add(link)
            link.show()
        bookmarks.set_visible(data['show'])
    elif kind == 'drain':
        # XSync brings queued events into GDK. Reply at idle priority, after
        # GTK has delivered those events to the ordered return stream.
        target = display.drain() if data['release'] else None
        Gdk.Display.get_default().sync()

        def verify():
            data['verified'] = not data['release'] or bool(
                target and display.foreground() == target and not list(display.held()))
            page = current()
            if (data['release'] and page and page.dialog and page.dialog.is_active()
                    and page.dialog.get_window().get_xid() == target):
                data['prompt'] = getattr(page.dialog, 'prompt_token', None)
            if (not data['release'] and page and page.has_focus() and window.is_active()
                    and window.get_window().get_xid() == display.foreground()):
                data['focused'] = page.target
            print(json.dumps(data), flush=True)

        GLib.idle_add(verify)
    elif kind == 'open':
        page = pages[target] = Gtk.EventBox(can_focus=True)
        page.target = target
        page.dialog = None
        page.add_events(Gdk.EventMask.SCROLL_MASK | Gdk.EventMask.POINTER_MOTION_MASK)
        page.connect('button-press-event', mouse, 'mousePressed')
        page.connect('button-release-event', mouse, 'mouseReleased')
        page.connect('motion-notify-event', mouse, 'mouseMoved')
        page.connect('scroll-event', mouse, 'mouseWheel')
        page.connect('key-press-event', type_key, 'keyDown')
        page.connect('key-release-event', type_key, 'keyUp')
        page.url = ''
        page.title = 'New tab'
        image = Gtk.Image()
        image.set_size_request(1120, 640)
        page.add(image)
        tabs.append_page(page, Gtk.Label(label=page.title))
        window.show_all()
        tabs.set_current_page(-1)
        window.present()
        focus_address()
    elif page := pages.get(target):
        if kind in ('close', 'dismiss', 'choose', 'dialog') and page.dialog:
            page.dialog.destroy()
            page.dialog = None
        if kind == 'crashed':
            page.get_child().clear()
            page.title = 'Page unavailable'
            tabs.set_tab_label_text(page, page.title)
            if page == current():
                update(page)
        elif kind == 'choose':
            choose(page, data)
        elif kind == 'dialog':
            site_dialog(page, data)
        elif kind == 'close':
            pages.pop(target)
            tabs.remove_page(tabs.page_num(page))
            if not pages:
                window.hide()
        elif kind == 'info':
            page.url = data['url']
            if page == current():
                address.set_text(page.url)
        elif kind == 'title':
            page.title = data['title'] or 'New tab'
            tabs.set_tab_label_text(page, page.title[:28])
            if page == current():
                window.set_title(page.title + ' — Chromium')
        elif kind == 'permission':
            permission(page, data)
        elif kind == 'download':
            window.set_title('Saved ' + data['path'] + ' — Chromium')
        elif kind == 'error':
            window.set_title('Browser action unavailable — Chromium')
        elif kind == 'frame':
            loader = GdkPixbuf.PixbufLoader.new_with_type('png')
            loader.write(base64.b64decode(data['data']))
            loader.close()
            page.get_child().set_from_pixbuf(loader.get_pixbuf())


def receive(*_):
    chunk = os.read(0, 65536)
    if not chunk:
        Gtk.main_quit()
        return False
    buffer.extend(chunk)
    while (end := buffer.find(b'\n')) >= 0:
        message(json.loads(buffer[:end]))
        del buffer[:end + 1]
    return True


buffer = bytearray()
GLib.io_add_watch(0, GLib.IO_IN | GLib.IO_HUP, receive)
Gtk.main()
