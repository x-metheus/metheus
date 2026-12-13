"""A minimal live Chromium page view on one X display."""

import base64
import sys
from pathlib import Path

import gi

gi.require_version('Gtk', '3.0')
gi.require_version('Gdk', '3.0')
from gi.repository import Gdk, GdkPixbuf, GLib, Gtk

from browser import Connection


class View:
    def __init__(self, url, parent=None):
        self.page = Connection(url)
        self.parent = parent
        self.child = None
        self.window = Gtk.Window(title='Page')
        if parent:
            self.window.set_transient_for(parent.window)
        self.window.set_decorated(False)
        self.window.set_default_size(800, 600)
        self.image = Gtk.Image()
        self.window.add(self.image)
        self.window.add_events(Gdk.EventMask.SCROLL_MASK | Gdk.EventMask.BUTTON_PRESS_MASK |
                               Gdk.EventMask.BUTTON_RELEASE_MASK)
        self.window.connect('button-press-event', self.mouse, 'mousePressed')
        self.window.connect('button-release-event', self.mouse, 'mouseReleased')
        self.window.connect('scroll-event', self.scroll)
        self.window.connect('key-press-event', self.key, 'keyDown')
        self.window.connect('key-release-event', self.key, 'keyUp')
        self.window.show_all()
        self.window.get_window().focus(Gdk.CURRENT_TIME)
        GLib.io_add_watch(self.page.ws.sock, GLib.IO_IN, self.event)
        self.page.send('Emulation.setDeviceMetricsOverride', width=800, height=600,
                       deviceScaleFactor=1, mobile=False)
        self.page.send('Page.enable')
        self.page.send('Page.setInterceptFileChooserDialog', enabled=True)
        self.page.send('Page.startScreencast', format='png')
        if not parent:
            self.page.send('Target.setDiscoverTargets', discover=True)

    def event(self, *_):
        message = self.page.receive()
        method = message.get('method')
        if method == 'Target.targetCreated':
            target = message['params']['targetInfo']
            base, page_id = self.page.url.rsplit('/', 1)
            if target.get('openerId') == page_id and target['type'] == 'page':
                self.child = View(base + '/' + target['targetId'], self)
        elif method == 'Inspector.detached' and self.parent:
            self.window.destroy()
            self.parent.window.get_window().focus(Gdk.CURRENT_TIME)
            self.parent.child = None
            return False
        elif method == 'Page.fileChooserOpened':
            self.choose(message['params']['backendNodeId'])
        elif method == 'Page.screencastFrame':
            frame = message['params']
            loader = GdkPixbuf.PixbufLoader.new_with_type('png')
            loader.write(base64.b64decode(frame['data']))
            loader.close()
            self.image.set_from_pixbuf(loader.get_pixbuf())
            self.page.send('Page.screencastFrameAck', sessionId=frame['sessionId'])
        return True

    def choose(self, node):
        dialog = Gtk.FileChooserDialog(transient_for=self.window,
                                       action=Gtk.FileChooserAction.OPEN, modal=True)
        dialog.add_buttons('Cancel', Gtk.ResponseType.CANCEL, '_Open', Gtk.ResponseType.ACCEPT)
        dialog.set_default_response(Gtk.ResponseType.ACCEPT)
        dialog.set_current_folder(str(Path.home()))

        def respond(widget, response):
            files = [widget.get_filename()] if response == Gtk.ResponseType.ACCEPT else []
            widget.destroy()
            self.window.get_window().focus(Gdk.CURRENT_TIME)
            self.page.send('DOM.setFileInputFiles', backendNodeId=node, files=files)

        dialog.connect('response', respond)
        dialog.show_all()
        dialog.get_window().focus(Gdk.CURRENT_TIME)
        GLib.idle_add(dialog.set_title, 'Choose file')

    def mouse(self, _, event, kind):
        self.page.send('Input.dispatchMouseEvent', type=kind, x=event.x, y=event.y,
                       button='left', clickCount=1)

    def scroll(self, _, event):
        self.page.send('Input.dispatchMouseEvent', type='mouseWheel', x=event.x, y=event.y,
                       deltaX=0, deltaY=100 if event.direction == Gdk.ScrollDirection.DOWN else -100)

    def key(self, _, event, kind):
        key = Gdk.keyval_name(event.keyval)
        if len(key) == 1:
            self.page.send('Input.dispatchKeyEvent', type=kind, key=key,
                           text=key if kind == 'keyDown' else '')


if __name__ == '__main__':
    View(sys.argv[1])
    Gtk.main()
