"""Bounded structured operations on the requesting Bot Screen's own pages."""

import asyncio
import base64
import hashlib
import json
import os
from pathlib import Path
import stat
from urllib.parse import urljoin, urlsplit
import uuid

from browser import BrowserView

STAMP_KEY = os.urandom(32)
COMMON = {'version', 'bot', 'revision', 'op'}
PAGE = {'page', 'url', 'account', 'identity_path'}
OPERATIONS = {'web_open': {'url'}, 'web_pages': set(), 'web_read': PAGE,
              'web_download': PAGE | {'element'}, 'web_click': PAGE | {'element'},
              'web_fill': PAGE | {'element', 'text'}, 'web_upload': PAGE | {'element', 'path'}}

# Only these fixed functions run, in a Chromium isolated world. Neither a page
# nor a caller supplies code, a selector, a session or a debugging target.
HUMAN = '''
    const challenge = (root, text) => root.querySelector('input[type=password],input[autocomplete=one-time-code],iframe[src*=captcha i]') ||
        /captcha|verify you are human|人机验证|验证码/i.test(text) ||
        (!text.trim() && root.querySelector('canvas, video, img:not([alt]), iframe'));
    const body = document.body?.innerText || '';
    const modal = '[aria-modal="true" i]';
    const needsHuman = challenge(document, body) || document.querySelector(':modal') ||
        Array.from(document.querySelectorAll(modal)).some(n => n.checkVisibility({visibilityProperty:true}));
'''

# One cancellable deadline for all probes. A controlling service worker could
# synthesize an old response even for a no-store request.
NETWORK = '''
    const controller = self.metheusAbort = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(3200)]);
    const fetchText = async (url, credentials, guestCheck = false) => {
        if (navigator.serviceWorker?.controller) throw Error();
        const response = await fetch(url, {mode:'same-origin', credentials, referrerPolicy:'no-referrer',
            cache:'no-store', redirect:guestCheck ? 'manual' : 'error', signal});
        if (guestCheck && (response.type === 'opaqueredirect' || [401,403].includes(response.status))) return null;
        const type = response.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
        if (!response.ok || response.url !== url || !['text/html','text/plain'].includes(type)) throw Error();
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let source = '', size = 0;
        while (true) {
            const {done, value} = await reader.read();
            if (done) break;
            if ((size += value.length) > 1048576) { controller.abort(); throw Error(); }
            source += decoder.decode(value, {stream:true});
        }
        source += decoder.decode();
        if (navigator.serviceWorker?.controller) throw Error();
        const template = document.createElement('template');
        if (type === 'text/html') template.innerHTML = source;
        return {type, source, root:template.content};
    };
'''

# Re-request the approved resource without credentials. Never derive anonymous
# output from a potentially signed-in DOM or give it actionable handles.
ANONYMOUS = '''async function(url) {''' + HUMAN + NETWORK + '''
    const stop = {effect:'human'};
    try {
        if (needsHuman || location.href !== url) return stop;
        let {type, source, root} = await fetchText(url, 'omit');
        if (location.href !== url || challenge(document, document.body.innerText)) return stop;
        if (type === 'text/html') {
            for (const n of root.querySelectorAll('script,style,template,noscript,[hidden],textarea,select')) n.remove();
            for (const n of root.querySelectorAll('p,div,li,br,h1,h2,h3,tr,button')) n.after('\\n');
            source = root.textContent;
        }
        if (!source.trim() || challenge(root, source)) return stop;
        return {text:source.trim().slice(0,8000), elements:[]};
    } catch { return stop; }
    finally { self.metheusAbort = null; }
}'''

# HTML must identify the current account both on this document and in a
# fresh credentialed response. A public profile can show the same name to
# everyone, so compare a credential-free request to the same path as well.
IDENTITY = '''async function(path, account) {''' + HUMAN + NETWORK + '''
    const markers = root => Array.from(root.querySelectorAll(
        'meta[name="user-login"],meta[name="current-user"],[data-current-user],#account-email,#current-user'
    ), n => (n.localName === 'meta' ? n.content : n.getAttribute('data-current-user') ?? n.textContent).trim());
    const matches = root => {
        const ids = markers(root);
        return ids.length > 0 && ids.every(id => id === account);
    };
    try {
        const url = new URL(path, location.origin).href;
        const guest = await fetchText(url, 'omit', true);
        if (guest && (guest.source.trim() === account || markers(guest.root).some(Boolean))) return false;
        const live = await fetchText(url, 'same-origin');
        if (live.type === 'text/plain') {
            if (live.source.trim() !== account) return false;
            return markers(document).length ? matches(document) : 'unmarked';
        }
        for (const n of live.root.querySelectorAll('script,style,template')) n.remove();
        return matches(live.root) && !challenge(live.root, live.root.textContent) && matches(document);
    } catch { return false; }
    finally { self.metheusAbort = null; }
}'''

CONTROLS = HUMAN + '''
    const available = n => n.isConnected && !n.matches(':disabled') && n.type !== 'hidden' &&
        !n.closest('[inert], [aria-disabled=true]') && n.checkVisibility({visibilityProperty:true,opacityProperty:true});
'''

READ = '''function(snapshot) {''' + CONTROLS + '''
    self.metheusVerify = null;
    self.metheus?.observer.disconnect();
    self.metheus = null;
    if (needsHuman) return {effect:'human'};
    const nodes = Array.from(document.querySelectorAll('input, textarea, button, a[href], select'))
        .filter(available).slice(0,64);
    // Closing a dialog does not restore the authority of an earlier read.
    // A custom dialog may be mounted but hidden between uses. Invalidate
    // handles even if the dialog appeared and closed in a single script turn.
    const containsModal = n => n.nodeType === 1 && (n.matches(modal) || n.querySelector(modal));
    const changedModal = r => r.type === 'childList'
        ? Array.from(r.addedNodes).some(containsModal) || Array.from(r.removedNodes).some(containsModal)
        : r.attributeName === 'aria-modal' || (r.target.localName === 'dialog' && r.attributeName === 'open') ||
            containsModal(r.target);
    const observer = new MutationObserver(records => {
        if (records.some(changedModal)) {
            observer.disconnect();
            self.metheus = null;
        }
    });
    observer.observe(document, {subtree:true, childList:true,
        attributeFilter:['open','aria-modal','hidden','class','style']});
    self.metheus = {snapshot, nodes, observer, html:nodes.map(n => n.outerHTML)};
    return {text:body.slice(0,8000), elements:nodes.map(n => ({
        kind:n.type || n.localName, href:n.localName === 'a' ? n.href : '',
        label:(n.getAttribute('aria-label') || n.labels?.[0]?.innerText || n.innerText || n.placeholder || n.name || n.id || '').slice(0,120)
    }))};
}'''


ACT = '''function(snapshot, index, op, value) {''' + CONTROLS + '''
    const state = self.metheus;
    state?.observer.disconnect();
    self.metheus = null;
    if (needsHuman) return 'human';
    const n = state?.nodes[index];
    if (!n || state.snapshot !== snapshot || !available(n) || n.outerHTML !== state.html[index]) return 'stale';
    if (op === 'web_fill' && ['text','email','search','tel','url','number','textarea'].includes(n.type) && !n.readOnly) {
        n.value = value;
        n.dispatchEvent(new Event('input', {bubbles:true}));
        n.dispatchEvent(new Event('change', {bubbles:true}));
        self.metheusVerify = () => available(n) && n.value === value;
        return 'pending';
    }
    if (op === 'web_upload' && n.type === 'file') {
        const transfer = new DataTransfer();
        const bytes = Uint8Array.from(atob(value.data), c => c.charCodeAt(0));
        const file = new File([bytes], value.name);
        transfer.items.add(file);
        n.files = transfer.files;
        n.dispatchEvent(new Event('input', {bubbles:true}));
        n.dispatchEvent(new Event('change', {bubbles:true}));
        self.metheusVerify = () => available(n) && n.files[0] === file;
        return 'pending';
    }
    if (op === 'web_download' && (n.localName !== 'a' || n.origin !== location.origin)) return 'stale';
    if (!['web_click','web_download'].includes(op) || n.type === 'file' ||
        (n.localName === 'a' && !['http:', 'https:'].includes(n.protocol))) return 'stale';
    n.click();
    return 'uncertain';
}'''


VERIFY = '''function() {''' + CONTROLS + '''
    const verify = self.metheusVerify;
    self.metheusVerify = null;
    return !needsHuman && verify?.() ? 'verified' : 'uncertain';
}'''


def upload(bot, path):
    # Pin every directory relative to HOME, then give Chromium bounded bytes
    # so a later symlink swap cannot change the approved file.
    parts = path.split('/')
    project = len(parts) >= 3 and parts[0] == 'projects'
    download = len(parts) == 3 and parts[:2] == ['Downloads', bot]
    if (not (project or download) or len(path.encode()) > 1024 or '\\' in path or ':' in path
            or any(not part or part.startswith('.') for part in parts)
            or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in path)):
        raise ValueError('Invalid upload')
    directory = os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open(Path.home(), directory)
    try:
        for part in parts[:-1]:
            child = os.open(part, directory, dir_fd=fd)
            os.close(fd)
            fd = child
        name = parts[-1]
        file = os.open(name, os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
        with os.fdopen(file, 'rb') as source:
            info = os.fstat(file)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                raise ValueError('Invalid file')
            data = source.read(1024 * 1024 + 1)
            if len(data) > 1024 * 1024:
                raise ValueError('Upload too large')
            return dict(name=name, data=base64.b64encode(data).decode())
    finally:
        os.close(fd)


def describe(page):
    url = urlsplit(page.url)
    public = url._replace(query='', fragment='').geturl() if url.scheme in ('http', 'https') and url.username is None else ''
    return dict(page=page.handle, url=public[:2048])


class Attempt:
    def __init__(self, screen, message, reader):
        self.screen = screen
        self.args = message
        self.reader = reader
        self.page = None
        self.context = None

    def check(self):
        screen = self.screen
        if (screen.paused or screen.fencing or screen.revision != self.args['revision'] or self.reader.at_eof()
                or self.reader.exception() or (screen.desktop and any(s.returncode is not None for s in screen.desktop.services))):
            raise OSError('Screen unavailable')
        page = self.page
        if page and (not screen.desktop or screen.desktop.browser is not page.view or page.view.lost
                     or page.view.blocked or not page.session or page.view.pages.get(page.target) is not page
                     or (self.context and (page.context != self.context or describe(page)['url'] != self.args['url']))):
            raise OSError('Page changed')

    async def invoke(self, function, *values):
        self.check()
        result = await self.page.call('Runtime.callFunctionOn', uniqueContextId=self.world,
                                      functionDeclaration=function, arguments=[dict(value=v) for v in values],
                                      returnByValue=True, awaitPromise=True)
        self.check()
        if 'exceptionDetails' in result:
            raise OSError('Page action failed')
        return result['result']['value']

    async def deliver(self, work):
        # A cancelled caller cannot retract a command already written to the
        # pipe. Keep it in BrowserView's stop barrier until Chromium answers.
        async def command():
            try:
                return await work
            except TimeoutError:
                self.page.view.uncertain = True
                raise

        return await asyncio.shield(self.page.view.task(command()))

    async def navigate(self):
        self.check()
        return await self.page.call('Page.navigate', url=self.args['url'])

    async def probe(self, function, *args):
        # Leave the probe registered on cancellation so the takeover barrier
        # can stop the renderer's fetch as well as the Python waiter.
        self.page.identity_probe = self.world
        result = await self.invoke(function, *args)
        self.page.identity_probe = None
        return result

    async def session_stamp(self, *additional_urls):
        # Compare only cookies applicable to the approved URLs. Never return,
        # log or persist their contents. The stamp alone cannot identify a user.
        self.check()
        reply = await self.page.call('Network.getCookies', urls=[self.args['url'], *additional_urls])
        self.check()
        cookies = sorted((c['domain'], c['path'], c['name'], c['value']) for c in reply['cookies'])
        if cookies:
            return hashlib.blake2b(json.dumps(cookies).encode(), key=STAMP_KEY).digest()

    async def identify(self):
        path, account = self.args['identity_path'], self.args['account']
        if (not path.startswith('/') or path.startswith('//') or '\\' in path or len(path) > 512
                or not account.strip() or len(account) > 256 or account.lower() in ('guest', 'anonymous', 'public')):
            return False
        # A login change elsewhere does not refresh an already-rendered page.
        # Do not let a new expected account relabel that old document.
        if self.page.identity not in (None, (path, account)):
            return False
        # A delayed identity reply can describe a session that another page
        # has already replaced, even when the document has an account marker.
        identity_url = urljoin(self.args['url'], path)
        before = await self.session_stamp(identity_url)
        proof = await self.probe(IDENTITY, path, account)
        if not proof or before != await self.session_stamp(identity_url):
            return False
        if proof == 'unmarked':
            # A live account endpoint alone cannot identify an old document.
            stamp = self.page.navigation_stamp
            if not stamp or stamp != await self.session_stamp():
                return False
        self.page.identity = (path, account)
        return True

    async def execute(self):
        page = self.page
        self.check()
        if self.args['op'] == 'web_open':
            stamp = await self.session_stamp()
            page.ready.clear()
            result = await self.deliver(self.navigate())
            if result.get('errorText'):
                raise OSError('Navigation failed')
            await asyncio.wait_for(page.ready.wait(), 4)
            if page.loader != result.get('loaderId'):
                raise OSError('Page changed')
            if page.url == self.args['url']:
                page.navigation_stamp = stamp
            return describe(page)
        if page.awaiting_response:
            return dict(effect='human')
        self.context = page.context
        if not self.context or not describe(page)['url']:
            raise OSError('No active document')
        self.check()
        world = await page.call('Page.createIsolatedWorld', frameId=page.target, worldName='metheus-actions')
        if not page.action_world or page.action_world['id'] != world['executionContextId']:
            raise OSError('Document replaced')
        self.world = page.action_world['uniqueId']
        if self.args['op'] == 'web_read' and 'account' not in self.args:
            page.selection = None
            return await self.probe(ANONYMOUS, self.args['url'])
        value = self.args.get('text')
        if value is not None and len(value) > 4096:
            raise ValueError('Input too long')
        if self.args['op'] == 'web_upload':
            # Cancelling the request cannot stop a thread in read(2). Keep the
            # read visible to Takeover even after its consumer has gone away.
            read = asyncio.create_task(asyncio.to_thread(upload, self.screen.bot, self.args['path']))
            self.screen.upload_reads.add(read)
            read.add_done_callback(self.screen.upload_reads.discard)
            value = await asyncio.shield(read)
            self.check()
        if not await self.identify():
            page.selection = None
            return dict(effect='identity_changed')
        if page.awaiting_response:
            return dict(effect='human')
        if self.args['op'] != 'web_read':
            return await self.act(value)
        snapshot = str(uuid.uuid4())
        result = await self.invoke(READ, snapshot)
        if not await self.identify():
            return dict(effect='identity_changed')
        if page.awaiting_response:
            return dict(effect='human')
        elements = {}
        for index, node in enumerate(result.get('elements', [])):
            key = node['element'] = str(uuid.uuid4())
            elements[key] = index, node.pop('href')
        page.selection = (self.binding(), snapshot, elements)
        return result

    def binding(self):
        return self.context, self.world, self.args['revision'], self.args['identity_path'], self.args['account']

    async def act(self, value):
        page = self.page
        key = self.args['element']
        if not page.selection or page.selection[0] != self.binding() or key not in page.selection[2]:
            return dict(effect='stale')
        _, snapshot, elements = page.selection
        page.selection = None
        index, href = elements[key]
        future = asyncio.get_running_loop().create_future()
        op = self.args['op']
        if op == 'web_download':
            page.download = (href, future)
        try:
            async def interact():
                # Delivery runs in a tracked task. A browser prompt can arrive
                # between scheduling it and writing to Chromium's pipe.
                if page.awaiting_response:
                    return 'human'
                return await self.invoke(ACT, snapshot, index, op, value)

            effect = await self.deliver(interact())
            if effect == 'pending':
                # Event handlers may replace the control during the session
                # check. Read back that exact node after the final network wait.
                if not await self.identify() or page.awaiting_response:
                    return dict(effect='uncertain')
                effect = await self.invoke(VERIFY)
            if effect != 'uncertain' or op != 'web_download':
                return dict(effect=effect)
            path = await asyncio.wait_for(future, 3)
            return dict(path=path) if await self.identify() else dict(effect='uncertain')
        finally:
            page.download = None


async def dispatch(screen, message, reader):
    op = message['op']
    fields = {'page', 'url'} if op == 'web_read' and 'account' not in message else OPERATIONS[op]
    if set(message) != COMMON | fields or not all(isinstance(message[k], str) for k in fields):
        raise ValueError('Invalid browser operation')
    attempt = Attempt(screen, message, reader)
    async with screen.lock:
        attempt.check()
        view = screen.desktop and screen.desktop.browser
        if view and view.lost:
            raise OSError('Browser lost')
        if op == 'web_pages':
            pages = [describe(p) for p in view.pages.values() if p.session] if view else []
            return screen.status(web=dict(pages=pages[:64]))
        if op == 'web_open':
            url = message['url']
            BrowserView.check_url(url)
            parsed = urlsplit(url)
            if parsed.scheme not in ('http', 'https') or parsed.username is not None or '\\' in url:
                raise ValueError('Unsupported URL')
            if not screen.desktop:
                if screen.state == 'lost':
                    raise OSError('Screen lost')
                if not await screen.pool.reserve(screen):
                    return screen.busy()
                await screen.open()
            try:
                attempt.check()
                attempt.page = await screen.open_browser('about:blank')
            finally:
                screen.pool.activity(screen)
        elif view:
            attempt.page = next((p for p in view.pages.values() if p.handle == message['page']), None)
        if not attempt.page:
            raise OSError('Unknown page')
        screen.web_work.add(asyncio.current_task())
        screen.pool.protect(screen)

    # Only conflicting requests on this page serialize. Recheck after every
    # wait, including contention with a preceding read or form operation.
    try:
        async with attempt.page.actions:
            result = await attempt.execute()
            attempt.check()
            return screen.status(web=result)
    except asyncio.CancelledError:
        if screen.fencing or screen.revision != message['revision']:
            raise OSError('Browser interrupted') from None
        raise
    finally:
        screen.web_work.discard(asyncio.current_task())
        screen.pool.activity(screen)
