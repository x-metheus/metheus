"""A local-only site. Never accept or log real credentials."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import threading


PAGE = '''<!doctype html>
<style>
body { height: 8000px; background: OWNER; }
#marker { position: fixed; top: 0; left: 20px; width: 20px; height: 20px; background: black; }
input, button { position: fixed; left: 20px; width: 300px; height: 40px; }
</style>
<div id="marker"></div>
<div id="pulse" style="position:fixed;left:40px;top:0;width:20px;height:20px;background:white"></div>
<input id="field" style="top:45px" oninput="marker.style.background=`rgb(${value.length*10},0,0)`">
<button style="top:110px" onclick="ACTION">Popup</button>
<input id="file" type="file" style="top:175px">
<button style="top:240px" onclick="send()">Submit</button>
<output id="answer"></output><output id="receipt"></output>
<script>
setInterval(() => pulse.hidden = !pulse.hidden, 200);
const account = () => fetch('/account').then(r => r.text());
const login = () => fetch('/login', {method:'POST'}).then(account);
const logout = () => fetch('/logout', {method:'POST'}).then(account);
async function send() {
    const selected = file.files[0];
    const body = JSON.stringify([location.pathname.slice(1), field.value, answer.textContent,
                                 selected.name, await selected.text()]);
    const result = await fetch('/submit', {method: 'POST', body});
    receipt.textContent = await result.text();
}
</script>'''


class Site(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, text, cookie=None, content_type='text/plain'):
        self.send_response(200)
        self.send_header('Cache-Control', 'no-store')
        self.send_header('Content-Type', content_type)
        if cookie:
            self.send_header('Set-Cookie', cookie + '; HttpOnly; SameSite=Strict; Path=/')
        self.end_headers()
        self.wfile.write(text.encode())

    def signed_in(self):
        return self.headers.get('Cookie') == 'session=fixture'

    def do_GET(self):
        colors = {'/A': '#b31', '/B': '#17a', '/popup/A': '#2a3', '/popup/B': '#da2'}
        if self.path in colors:
            if self.path.startswith('/popup/'):
                action = 'opener.answer.textContent = field.value; window.close()'
            else:
                action = "window.child = open('/popup' + location.pathname, '_blank', 'popup')"
            self.reply(PAGE.replace('OWNER', colors[self.path]).replace('ACTION', action),
                       content_type='text/html')
        elif self.path == '/account':
            self.reply('demo' if self.signed_in() else 'guest')
        elif self.path == '/effects' and self.signed_in():
            self.reply(json.dumps(self.server.effects), content_type='application/json')
        else:
            self.send_error(404)

    def do_POST(self):
        if self.path == '/login':
            self.reply('', 'session=fixture')
        elif self.path == '/submit' and self.signed_in():
            data = self.rfile.read(int(self.headers['Content-Length']))
            self.server.effects.append(json.loads(data))
            self.reply('accepted')
        elif self.path == '/logout':
            self.reply('', 'session=; Max-Age=0')
        else:
            self.send_error(404)


def serve():
    server = ThreadingHTTPServer(('127.0.0.1', 0), Site)
    server.effects = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f'http://127.0.0.1:{server.server_port}'
