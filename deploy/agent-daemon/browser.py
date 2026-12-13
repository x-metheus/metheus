"""One private Chromium pipe per executor. Only this process addresses targets."""

import asyncio
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import uuid
from urllib.parse import urlsplit


PROFILE = Path.home() / '.local/share/metheus/chromium'
VIEW = str(Path(__file__).with_name('browser_view.py'))
STAGING = PROFILE / 'incoming'
PREFERENCES = PROFILE.parent / 'browser.json'

# Chromium's permission overrides apply across a browser context, including
# peer tabs of the same origin. Broker single clipboard requests instead. Never
# grant a site global permission or connect Chromium to either X clipboard.
CLIPBOARD = '''
if (self === top && isSecureContext && navigator.clipboard) {
    let pending;
    const ask = (op, text) => new Promise((resolve, reject) => {
        if (pending || text.length > 8000) return reject(new DOMException('Denied', 'NotAllowedError'));
        pending = {resolve, reject};
        requestClipboard(JSON.stringify({op, text}));
    });
    navigator.clipboard.readText = () => ask('read', '');
    navigator.clipboard.writeText = text => ask('write', String(text));
    self.clipboardResult = (allow, text) => {
        if (allow) pending?.resolve(text);
        else pending?.reject(new DOMException('Denied', 'NotAllowedError'));
        pending = null;
    };
}
'''


def foreign_download(bot, path):
    # Ordinary home files are shared. The UUID directories created by the
    # download broker belong to their respective Bots.
    parts = path.parts
    if len(parts) < 2 or parts[0] != 'Downloads':
        return False
    try:
        owner = str(uuid.UUID(parts[1]))
    except ValueError:
        return False
    return owner != bot


def launch(fd):
    # A connected socket pair cannot be reopened via /proc/<pid>/fd like an
    # anonymous pipe. Chromium expects a NUL-delimited DevTools stream on 3/4.
    os.dup2(fd, 3, inheritable=True)
    os.dup2(fd, 4, inheritable=True)
    os.execv('/usr/lib/chromium/chromium', [
        'chromium', '--headless', '--disable-gpu', '--no-first-run', '--disable-extensions',
        '--no-default-browser-check', '--remote-debugging-pipe', f'--user-data-dir={PROFILE}',
        '--disable-background-networking', '--disable-sync', 'about:blank',
    ])


class Chromium:
    def __init__(self):
        self.lock = asyncio.Lock()
        self.process = None
        self.writer = None
        self.pending = {}
        self.sequence = 0
        self.sessions = {}
        self.targets = {}
        self.downloads = {}
        self.preferences = dict(bookmarks=[], show=False)

    def bookmark(self, url):
        preferences = dict(self.preferences)
        if url is None:
            preferences['show'] = not preferences['show']
        else:
            saved = preferences['bookmarks']
            preferences['bookmarks'] = [item for item in saved if item != url] if url in saved else saved + [url]
        with tempfile.NamedTemporaryFile(dir=PREFERENCES.parent, delete=False, mode='w') as file:
            json.dump(preferences, file)
        os.replace(file.name, PREFERENCES)
        self.preferences = preferences
        for view in {page.view for page in self.targets.values()}:
            view.send(None, 'preferences', **preferences)

    async def start(self):
        async with self.lock:
            if self.writer:
                return
            # Chromium also takes its native profile lock. Never relaunch while
            # the previous writer could still be alive after transport loss.
            if self.process and self.process.returncode is None:
                raise OSError('Previous browser still running')
            PROFILE.mkdir(mode=0o700, parents=True, exist_ok=True)
            if PREFERENCES.is_file():
                data = json.loads(PREFERENCES.read_text())
                if (not isinstance(data, dict) or not isinstance(data.get('bookmarks'), list)
                        or not all(isinstance(url, str) for url in data['bookmarks'])):
                    raise OSError('Invalid browser preferences')
                self.preferences = dict(bookmarks=data['bookmarks'], show=data.get('show') is True)
            local, child = socket.socketpair()
            with child:
                self.process = await asyncio.create_subprocess_exec(
                    sys.executable, '-I', __file__, str(child.fileno()), pass_fds=(child.fileno(),),
                    stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL,
                    stderr=asyncio.subprocess.DEVNULL, start_new_session=True)
            reader, self.writer = await asyncio.open_connection(sock=local, limit=16 << 20)
            self.receiver = asyncio.create_task(self.receive(reader))
            try:
                async with asyncio.timeout(6):
                    await self.check_sandbox()
                    STAGING.mkdir(exist_ok=True)
                    await self.call('Browser.setDownloadBehavior', behavior='allowAndName',
                                    downloadPath=str(STAGING), eventsEnabled=True)
                    await self.call('Target.setDiscoverTargets', discover=True)
            except BaseException:
                await self.shutdown()
                raise

    async def check_sandbox(self):
        target = (await self.call('Target.createTarget', url='chrome://sandbox/'))['targetId']
        session = (await self.call('Target.attachToTarget', targetId=target, flatten=True))['sessionId']
        while True:
            result = await self.call('Runtime.evaluate', session, expression='document.body?.innerText')
            text = ' '.join(result['result'].get('value', '').split())
            if 'Seccomp-BPF sandbox' in text:
                break
            await asyncio.sleep(0.05)
        for check in ('Layer 1 Sandbox Namespace', 'PID namespaces Yes',
                      'Network namespaces Yes', 'Seccomp-BPF sandbox Yes'):
            if check not in text:
                raise OSError('Chromium sandbox unavailable')
        await self.call('Target.closeTarget', targetId=target)

    async def shutdown(self):
        if self.writer:
            try:
                await self.call('Browser.close')
            except OSError:
                pass
        if self.process:
            try:
                await asyncio.wait_for(self.process.wait(), 2)
            except TimeoutError:
                self.process.kill()
                await self.process.wait()
            await self.receiver

    async def call(self, method, session=None, *, input_page=None, **params):
        if not self.writer:
            raise OSError('Chromium unavailable')
        self.sequence += 1
        key = self.sequence
        message = dict(id=key, method=method, params=params)
        if session:
            message['sessionId'] = session
        reply = self.pending[key] = asyncio.get_running_loop().create_future()
        human_release = (input_page and input_page.view.releasing_button and not input_page.dialog
                         and params.get('type') == 'mouseReleased'
                         and params.get('button') == input_page.view.releasing_button)
        try:
            self.writer.write(json.dumps(message).encode() + b'\0')
            async with asyncio.timeout(4):
                await self.writer.drain()
                if input_page:
                    # A page can synchronously enter a modal JS prompt while
                    # handling this event. Keep the real acknowledgement alive
                    # but let the GTK reader process the user's dialog response.
                    await asyncio.wait((reply, input_page.prompt, input_page.destroyed),
                                       return_when=asyncio.FIRST_COMPLETED)
                    if not reply.done():
                        # A popup may close itself in onclick and never reply.
                        # Only Chromium's destruction of this exact target ends
                        # the wait. Never deliver the event to its opener.
                        if input_page.destroyed.done():
                            raise OSError('Page closed during input')
                        view = input_page.view
                        view.modal_inputs[reply] = input_page.dialog if human_release else None
                        reply.add_done_callback(lambda result: self.finish_modal_input(key, input_page.view, result))
                        return
                return await reply
        finally:
            if not input_page or reply not in input_page.view.modal_inputs:
                self.pending.pop(key, None)

    def finish_modal_input(self, key, view, reply):
        self.pending.pop(key, None)
        view.modal_inputs.pop(reply, None)
        if reply.cancelled() or reply.exception():
            view.uncertain = True

    def download(self, event, params):
        guid = params['guid']
        if event == 'Browser.downloadWillBegin':
            owner = next((page for page in self.targets.values() if params['frameId'] in page.frames), None)
            if owner:
                ticket = owner.download
                if ticket and ticket[0] == params['url']:
                    owner.download = None
                else:
                    ticket = None
                self.downloads[guid] = owner, Path(params['suggestedFilename']).name, ticket
        elif params['state'] != 'inProgress':
            record = self.downloads.pop(guid, None)
            source = STAGING / guid
            try:
                if record and params['state'] == 'completed':
                    page, name, ticket = record
                    directory = Path.home() / 'Downloads' / page.view.bot
                    directory.mkdir(parents=True, exist_ok=True)
                    if directory.resolve() != directory or not name or name in ('.', '..'):
                        raise OSError('Invalid download destination')
                    destination = directory / name
                    try:
                        os.link(source, destination)
                    except FileExistsError:
                        destination = directory / (guid + '-' + name)
                        os.link(source, destination)
                    page.view.send(page.target, 'download', path=str(destination))
                    if ticket and not ticket[1].done():
                        ticket[1].set_result(str(destination.relative_to(Path.home())))
            except OSError:
                if record:
                    record[0].view.send(record[0].target, 'error')
            finally:
                source.unlink(missing_ok=True)

    async def receive(self, reader):
        try:
            while True:
                message = json.loads((await reader.readuntil(b'\0'))[:-1])
                if 'id' in message:
                    reply = self.pending.get(message['id'])
                    if reply and not reply.done():
                        if 'error' in message:
                            reply.set_exception(OSError('Chromium command failed'))
                        else:
                            reply.set_result(message['result'])
                    continue
                page = self.sessions.get(message.get('sessionId'))
                params = message['params']
                if message['method'] in ('Browser.downloadWillBegin', 'Browser.downloadProgress'):
                    self.download(message['method'], params)
                elif message['method'] == 'Target.targetCreated':
                    info = params['targetInfo']
                    opener = self.targets.get(info.get('openerId'))
                    if opener and info['type'] == 'page':
                        popup = Page(opener.view, info['targetId'])
                        opener.view.task(popup.attach())
                elif message['method'] == 'Target.targetInfoChanged':
                    info = params['targetInfo']
                    if tab := self.targets.get(info['targetId']):
                        tab.url = info['url']
                        tab.view.send(tab.target, 'info', url=tab.url)
                elif message['method'] == 'Target.targetCrashed':
                    if crashed := self.targets.get(params['targetId']):
                        crashed.view.crashed.add(crashed)
                        crashed.view.blocked = True
                        crashed.view.send(crashed.target, 'crashed')
                elif message['method'] == 'Target.targetDestroyed':
                    if closed := self.targets.get(params['targetId']):
                        closed.destroyed.set_result(None)
                        closed.detach()
                elif page:
                    page.event(message['method'], params)
        except (OSError, ValueError, asyncio.IncompleteReadError, asyncio.LimitOverrunError):
            pass
        finally:
            self.writer.close()
            self.writer = None
            for reply in self.pending.values():
                if not reply.done():
                    reply.set_exception(OSError('Chromium disconnected'))
            self.downloads.clear()
            for page in list(self.targets.values()):
                page.view.fail()
                page.detach()


class Page:
    def __init__(self, view, target):
        self.view = view
        self.target = target
        self.handle = str(uuid.uuid4())
        self.actions = asyncio.Lock()
        self.download = None
        self.selection = None
        self.identity = None
        self.navigation_stamp = None
        self.action_world = None
        self.identity_probe = None
        self.loader = None
        self.ready = asyncio.Event()
        self.url = 'about:blank'
        self.session = None
        self.chooser = None
        self.dialog = False
        self.prompt = asyncio.get_running_loop().create_future()
        self.destroyed = asyncio.get_running_loop().create_future()
        self.held = {}
        self.frames = {target}
        self.context = None
        self.permission = None
        self.view.chrome.targets[target] = self
        self.view.pages[target] = self

    @property
    def awaiting_response(self):
        return bool(self.dialog or self.chooser or self.permission)

    def detach(self):
        self.view.chrome.targets.pop(self.target, None)
        self.view.pages.pop(self.target, None)
        self.view.chrome.sessions.pop(self.session, None)
        if not self.view.disconnected:
            self.view.send(self.target, 'close')
        self.session = None

    async def call(self, method, **params):
        if not self.session or self.view.lost:
            raise OSError('Page closed')
        return await self.view.chrome.call(method, self.session, **params)

    async def attach(self):
        chrome = self.view.chrome
        reply = await chrome.call('Target.attachToTarget', targetId=self.target, flatten=True)
        if self.target not in self.view.pages:
            return
        self.session = reply['sessionId']
        chrome.sessions[self.session] = self
        self.view.send(self.target, 'open')
        await self.call('Page.enable')
        await self.call('Page.setInterceptFileChooserDialog', enabled=True)
        await self.call('Runtime.enable')
        await self.call('Runtime.addBinding', name='requestClipboard')
        await self.call('Page.addScriptToEvaluateOnNewDocument', source=CLIPBOARD, runImmediately=True)
        await self.call('Runtime.addBinding', name='reportTitle', executionContextName='tab')
        await self.call('Page.addScriptToEvaluateOnNewDocument', worldName='tab', runImmediately=True,
                        source='''if (top === self) {
                            let previous;
                            const report = () => {
                                if (previous !== document.title) reportTitle(document.title.slice(0, 128));
                                previous = document.title;
                            };
                            new MutationObserver(report).observe(document, {subtree:true, childList:true});
                            report();
                        }''')
        await self.call('Emulation.setDeviceMetricsOverride', width=1120, height=640,
                        deviceScaleFactor=1, mobile=False)
        await self.call('Page.startScreencast', format='png')
        await self.snapshot()

    def event(self, method, params):
        if method == 'Page.frameAttached':
            self.frames.add(params['frameId'])
        elif method == 'Page.frameDetached':
            self.frames.discard(params['frameId'])
        elif method == 'Runtime.executionContextCreated':
            context = params['context']
            aux = context.get('auxData', {})
            if aux.get('frameId') == self.target:
                if aux.get('isDefault'):
                    self.context = context
                elif context['name'] == 'metheus-actions':
                    self.action_world = context
        elif method == 'Runtime.executionContextsCleared':
            self.context = self.permission = self.action_world = self.identity_probe = None
        elif method == 'Runtime.bindingCalled' and params['name'] == 'requestClipboard':
            if not self.context or self.permission or self.context['id'] != params['executionContextId']:
                return
            try:
                request = json.loads(params['payload'])
                if request['op'] not in ('read', 'write') or not isinstance(request['text'], str):
                    return
            except (ValueError, KeyError, TypeError, RecursionError):
                return
            self.selection = None
            self.permission = self.context['uniqueId']
            self.view.send(self.target, 'permission', origin=self.context['origin'], token=self.permission,
                           op=request['op'], text=request['text'][:8000])
        elif method == 'Runtime.bindingCalled' and params['name'] == 'reportTitle':
            self.view.send(self.target, 'title', title=params['payload'])
        elif method == 'Page.javascriptDialogOpening':
            self.selection = None
            self.dialog = uuid.uuid4().hex
            if not self.prompt.done():
                self.prompt.set_result(None)
            self.view.send(self.target, 'dialog', token=self.dialog, url=params['url'], type=params['type'],
                           message=params['message'][:1024], default=params.get('defaultPrompt', '')[:1024])
        elif method == 'Page.javascriptDialogClosed':
            self.dialog = False
            self.prompt = asyncio.get_running_loop().create_future()
            self.view.send(self.target, 'dismiss')
        elif method == 'Page.fileChooserOpened' and 'backendNodeId' in params:
            self.selection = None
            self.chooser = params['backendNodeId']
            self.view.send(self.target, 'choose', node=self.chooser, multiple=params['mode'] == 'selectMultiple')
        elif method == 'Page.domContentEventFired':
            self.ready.set()
        elif method == 'Page.frameNavigated' and 'parentId' not in params['frame']:
            self.selection = self.identity = self.navigation_stamp = None
            self.ready.clear()
            self.loader = params['frame']['loaderId']
            self.url = params['frame']['url']
            self.chooser = None
            self.view.send(self.target, 'dismiss')
        elif method == 'Page.screencastFrame':
            self.view.send(self.target, 'frame', data=params['data'])
            self.view.task(self.ack(params['sessionId']))
        elif method == 'Page.loadEventFired':
            self.view.task(self.snapshot())

    async def ack(self, number):
        # Bound the producer when one GTK process is slow or suspended.
        await self.view.writer.drain()
        await self.call('Page.screencastFrameAck', sessionId=number)

    async def snapshot(self):
        # A static document may produce no damage after screencast attaches.
        image = await self.call('Page.captureScreenshot', format='png')
        if self.session:
            self.view.send(self.target, 'frame', data=image['data'])


class BrowserView:
    def __init__(self, chrome, desktop, bot, activity):
        self.activity = activity
        self.bot = bot
        self.chrome = chrome
        self.browser_process = None
        self.desktop = desktop
        self.pages = {}
        self.jobs = set()
        self.modal_inputs = {}
        self.releasing_button = None
        self.writer = None
        self.disconnected = False
        self.crashed = set()
        self.unavailable = False
        self.blocked = False
        self.barrier = None
        self.presented = asyncio.Event()
        self.uncertain = False

    @property
    def lost(self):
        return self.disconnected or bool(self.crashed)

    @property
    def status(self):
        if self.lost:
            return 'lost'
        if self.unavailable:
            return 'unavailable'
        return 'active' if self.pages else 'idle'

    def fail(self):
        if not self.disconnected:
            self.send(None, 'lost')
            self.disconnected = True
            self.blocked = True

    def task(self, work):
        task = asyncio.create_task(work)
        self.jobs.add(task)
        task.add_done_callback(self.done)
        return task

    def done(self, task):
        self.jobs.discard(task)
        if not task.cancelled() and task.exception() and not isinstance(task.exception(), OSError):
            task.result()

    @staticmethod
    def check_url(url):
        if not isinstance(url, str) or len(url) > 8192:
            raise ValueError('Unsupported URL')
        parsed = urlsplit(url)
        if url != 'about:blank' and (parsed.scheme not in ('http', 'https') or not parsed.hostname):
            raise ValueError('Unsupported URL')

    async def open(self, url):
        self.check_url(url)
        try:
            await self.chrome.start()
        except (OSError, ValueError) as error:
            self.unavailable = True
            raise OSError('Browser unavailable') from error
        self.unavailable = False
        if self.blocked:
            raise OSError('Browser input stopped')
        if not self.writer:
            self.browser_process = self.chrome.process
            local, child = socket.socketpair()
            with child:
                self.process = await asyncio.create_subprocess_exec(
                    sys.executable, '-I', VIEW, env=dict(self.desktop.env, NO_AT_BRIDGE='1'),
                    stdin=child, stdout=child,
                    start_new_session=True)
            reader, self.writer = await asyncio.open_connection(sock=local)
            self.receiver = asyncio.create_task(self.receive(reader))
            self.send(None, 'preferences', **self.chrome.preferences)
        target = (await self.chrome.call('Target.createTarget', url='about:blank', newWindow=True))['targetId']
        page = Page(self, target)
        await page.attach()
        # Do not advertise a verification step before the initial native
        # window has taken focus. A stop must verify the same foreground
        # before and after draining input, even on a cold desktop.
        await asyncio.wait_for(self.presented.wait(), 1.5)
        if not self.blocked and url != 'about:blank':
            await page.call('Page.navigate', url=url)
        return page

    def send(self, target, kind, **params):
        if self.writer and not self.writer.is_closing():
            self.writer.write(json.dumps(dict(target=target, kind=kind, **params)).encode() + b'\n')

    async def receive(self, reader):
        try:
            while line := await reader.readline():
                message = json.loads(line)
                if message['kind'] == 'presented':
                    self.presented.set()
                    continue
                if message['kind'] == 'drain':
                    if self.barrier and not self.barrier.done():
                        self.barrier.set_result(message if message['verified'] else None)
                    continue
                page = self.pages.get(message['target'])
                if page and not self.blocked:
                    self.activity()
                    try:
                        await self.action(page, message)
                    except (OSError, ValueError) as error:
                        if isinstance(error, TimeoutError):
                            self.uncertain = True
                        self.send(page.target, 'error')
        finally:
            self.disconnected = True

    async def drain_view(self, revision, *, release):
        self.barrier = asyncio.get_running_loop().create_future()
        self.send(None, 'drain', revision=revision, release=release)
        reply = await self.barrier
        if not reply or reply['revision'] != revision or self.uncertain:
            raise OSError('Browser input uncertain')
        return reply

    async def retire_crashed_pages(self, revision):
        # A renderer is not the shared browser process. Prove destruction of
        # each affected target on the original transport before a fresh grant.
        async with asyncio.timeout(1.5):
            crashed = tuple(self.crashed)
            for page in crashed:
                if not page.destroyed.done():
                    await self.chrome.call('Target.closeTarget', targetId=page.target)
                    await asyncio.shield(page.destroyed)
                if (self.disconnected or self.chrome.process is not self.browser_process
                        or not self.chrome.writer or self.receiver.done() or self.uncertain):
                    raise OSError('Browser cleanup unconfirmed')
            # Target destruction only queues the GTK tab close. Let GTK hide
            # the last window before a retry samples the new foreground.
            await self.drain_view(revision, release=False)
            self.crashed.difference_update(crashed)
        # Require another explicit stop with the full input and focus checks.
        raise OSError('Browser page lost')

    async def drain(self, revision, *, release=False, retry=False, reenter=False):
        # The GTK/X event loop and the ordered DevTools calls must both pass
        # this barrier. Dropping a socket or a timeout cannot establish that.
        if not self.writer:
            return
        if self.crashed and not self.disconnected and release:
            await self.retire_crashed_pages(revision)
        lost = self.lost
        if lost:
            # A retry can verify the disabled loss notice once the old browser
            # has exited. Keep it in front of the terminal until explicit reopen.
            if not retry or self.pages or self.jobs or self.receiver.done():
                raise OSError('Browser lost')
            if self.browser_process is None or self.browser_process.returncode is None:
                raise OSError('Browser exit unconfirmed')
        async with asyncio.timeout(1.5):
            if not lost:
                await self.presented.wait()
            reply = await self.drain_view(revision, release=release)
            if self.lost != lost:
                raise OSError('Browser input uncertain')
            if release and self.modal_inputs:
                # Chromium defers the mouse-up reply until the prompt returns.
                # A human may re-enter that same prompt, but automation must
                # wait for the actual receipt. Never admit other pending input.
                token = reply.get('prompt')
                if (not reenter or not token or list(self.modal_inputs.values()) != [token]
                        or any(page.held for page in self.pages.values())
                        or not any(page.dialog == token for page in self.pages.values())):
                    raise OSError('Browser input awaiting dialog response')
            if self.jobs:
                await asyncio.wait(tuple(self.jobs))
                if self.uncertain:
                    raise OSError('Browser input uncertain')
            for page in list(self.pages.values()):
                if release and page.identity_probe:
                    result = await page.call('Runtime.callFunctionOn', uniqueContextId=page.identity_probe,
                                             functionDeclaration='function(){self.metheusAbort?.abort()}')
                    if 'exceptionDetails' in result:
                        raise OSError('Browser identity check still pending')
                    page.identity_probe = None
                if release:
                    for method, event in page.held.values():
                        await page.call(method, **event)
                    page.held.clear()
                info = await self.chrome.call('Target.getTargetInfo', targetId=page.target)
                if info['targetInfo']['targetId'] != page.target or not page.session:
                    raise OSError('Browser target changed')
            return reply.get('focused')

    async def insert_text(self, revision, text):
        # A committed IME string must reach the focused page intact. Do not
        # synthesize temporary X mappings or borrow either clipboard for it.
        target = await self.drain(revision)
        if not target:
            return False
        page = self.pages.get(target)
        if not page or self.blocked:
            raise OSError('Browser target changed')
        await page.call('Input.insertText', text=text)
        return True

    async def action(self, page, message):
        kind = message['kind']
        if kind == 'close':
            await self.chrome.call('Target.closeTarget', targetId=page.target)
        elif kind == 'new':
            await self.open('about:blank')
        elif kind == 'bookmark':
            self.check_url(page.url)
            self.chrome.bookmark(page.url)
        elif kind == 'bar':
            self.chrome.bookmark(None)
        elif kind == 'dialog' and page.dialog and page.dialog == message.get('token'):
            await page.call('Page.handleJavaScriptDialog', accept=message['accept'], promptText=message['text'])
        elif kind == 'files' and page.chooser is not None and message['node'] == page.chooser:
            node, page.chooser = page.chooser, None
            files = [Path(path).resolve(strict=True) for path in message['files']]
            if any(not path.is_relative_to(Path.home()) or path.is_relative_to(PROFILE)
                   or foreign_download(self.bot, path.relative_to(Path.home()))
                   or not path.is_file() for path in files):
                raise ValueError('Unsupported file')
            await page.call('DOM.setFileInputFiles', backendNodeId=node, files=list(map(str, files)))
        elif kind == 'permission' and page.permission and message['token'] == page.permission:
            context, page.permission = page.permission, None
            await page.call('Runtime.callFunctionOn', uniqueContextId=context,
                            functionDeclaration='function(ok,text){self.clipboardResult(ok,text)}',
                            arguments=[{'value': message['allow']}, {'value': message['text']}])
        elif kind in ('key', 'mouse'):
            event = message['event']
            method = 'Input.dispatchKeyEvent' if kind == 'key' else 'Input.dispatchMouseEvent'
            key = kind, event.get('key') or event.get('button')
            if event['type'] == 'keyDown':
                page.held[key] = method, dict(event, type='keyUp', text='', modifiers=0)
            elif event['type'] == 'mousePressed':
                page.held[key] = method, dict(event, type='mouseReleased', modifiers=0)
            await page.call(method, input_page=page, **event)
            if event['type'] in ('keyUp', 'mouseReleased'):
                page.held.pop(key, None)
        elif kind == 'paste':
            await page.call('Input.insertText', text=message['text'])
        elif kind == 'navigate':
            self.check_url(message['url'])
            await page.call('Page.navigate', url=message['url'])
        elif kind == 'reload':
            await page.call('Page.reload')
        elif kind in ('back', 'forward'):
            history = await page.call('Page.getNavigationHistory')
            index = history['currentIndex'] + (1 if kind == 'forward' else -1)
            if 0 <= index < len(history['entries']):
                await page.call('Page.navigateToHistoryEntry', entryId=history['entries'][index]['id'])

    async def close(self):
        self.blocked = True
        if self.writer:
            self.writer.close()
            try:
                await asyncio.wait_for(self.process.wait(), 1)
            except TimeoutError:
                self.process.kill()
                await self.process.wait()
            await asyncio.gather(self.receiver, return_exceptions=True)
        for page in list(self.pages.values()):
            page.detach()
            try:
                await self.chrome.call('Target.closeTarget', targetId=page.target)
            except OSError:
                pass


if __name__ == '__main__':
    launch(int(sys.argv[1]))
