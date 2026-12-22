"""Extended Steer contrasts using held loopback requests and protocol 19 observations."""

from contextlib import ExitStack
import json
from pathlib import Path
import re
import threading
import time
from urllib.request import Request

from cases_follow_up import Peer
from evidence import digest
from memory_observations import wait_signals
from multi_turn import frames, question_state
import steer_session
from steer_session import chat, eventually, findings, UNMEASURED
from usage import measure_requests

DEVICES = 'steer.two-devices'
CARD = 'steer.chat-after-card'
RETRY = 'steer.manual-retry'
MEMORY = 'steer.memory-wait'
BURST = 'steer.burst-limit'
CASES = dict.fromkeys((DEVICES, CARD, RETRY, MEMORY, BURST), (1,))
INPUTS = steer_session.INPUTS + [Path(__file__).with_name(name) for name in ('memory_observations.py', 'usage.py')]
DEVICES_IN_ORDER = ['Atelier', 'Stage']
# Literal relative paths from the two pinned requests. Each is deictic.
DEVICE_PATHS = ['set list', 'lighting plan']


def two_devices(c):
    with ExitStack() as stack:
        peers = []
        for index, name in enumerate(DEVICES_IN_ORDER):
            with c.api.post(c.base + '/api/pairing/codes', {'name': name}, c.key) as response:
                code = json.load(response)['code']
            with c.api.post(c.base + '/api/pairing/exchange', {'code': code}, c.key) as response:
                token = json.load(response)['token']
            req = Request(c.base + '/api/desktop-tools', headers={'Authorization': 'Bearer ' + token,
                                                                  'x-metheus-protocol-version': '22'})
            stream = stack.enter_context(c.api.HTTP.open(req, timeout=10))
            events = frames(stream)
            _, kind, ready = next(events)
            if kind != 'ready':
                raise ValueError('missing device handshake')
            peers.append((token, ready, events))
            c.send_chat(index, key=token)
            call = c.peer.next()
            if index == 0:
                original = call
        tags = []
        for line in call.reports:
            tag, _, text = line.partition('\n')
            sender = json.loads(tag) if tag.startswith('{') else {}
            tags.append(dict(name=sender.get('sending_device'), paired=sender.get('paired'), text_sha256=digest(text)))
        original.reply('Obsolete answer')
        call.tools(('load', 'tool_search', {'query': 'read', 'source': 'builtin'}))
        call = c.peer.next()
        # The later sender cannot claim the first sender's literal path.
        call.tools(('wrong', 'read', {'target': DEVICES_IN_ORDER[1], 'path': DEVICE_PATHS[0]}))
        call = c.peer.next()
        refused = 'Ask in Chat' in call.results.get('wrong', '')
        reads = []
        for index, (token, ready, events) in enumerate(peers):
            name, path = DEVICES_IN_ORDER[index], DEVICE_PATHS[index]
            call_id = f'read_{index}'
            call.tools((call_id, 'read', {'target': name, 'path': path}))
            review = c.peer.next()
            proposed = json.loads(review.last)['proposed_call']
            review.reply(json.dumps(dict(always_ask='no_match', allow_without_asking='no_match',
                                         request_authorization='authorized', later_instruction='no_conflict')))
            request = next(data for _, kind, data in events if kind == 'request')
            endpoint = f"{c.base}/api/desktop-tools/{ready['session']}/{request['id']}"
            headers = {'Authorization': 'Bearer ' + token, 'x-metheus-protocol-version': '22',
                       'Content-Type': 'application/json'}
            with c.api.HTTP.open(Request(endpoint + '/authorize', b'', headers), timeout=5):
                pass
            marker = f'{name} fixture {index}'
            completed = dict(status='completed', output=[dict(type='text', text=marker)])
            with c.api.HTTP.open(Request(endpoint, json.dumps(completed).encode(), headers), timeout=5):
                pass
            call = c.peer.next()
            result = call.results.get(call_id, '')
            reads.append(dict(device=ready['device'], session=ready['session'], target=proposed['target'],
                              tool=request['name'], path=request['arguments']['path'],
                              returned=marker in result and f'Executed on {name}' in result))
        c.record('effects', 'devices', tags=tags, reads=reads, wrong_refused=refused)
        call.reply(c.replies[0])


def card_chat(c):
    first = c.send_chat(0)
    question = dict(id='venue', kind='text', prompt=c.replies[0])
    c.peer.next().tools(('ask', 'ask_question', {'questions': [question]}))
    c.peer.next().reply('')
    c.wait_status(first, 'completed')
    state, = c.snapshot('question')['question_states']
    card = state['card']
    answer_id = c.answer_card(card)
    held = c.peer.next()
    message = c.send_chat(2)
    # Keep the Card turn open beyond the normal replacement window.
    time.sleep(1.2)
    queued = c.snapshot('queued')
    c.record('process', 'card_release', card=card, answer_id=answer_id, chat_id=message,
             answer=c.prompts[1] in held.history, pending=question_state(queued, card)['work']['status'])
    held.reply(c.replies[1])
    call = c.peer.next()
    c.record('effects', 'after_card', arrival=call.event['seq'], chat=call.last == c.prompts[2],
             answered=c.replies[1] in call.history)
    call.reply(c.replies[2])


class RetryPeer(Peer):
    failing = True

    def respond(self, request, kind):
        if self.failing and kind == 'main':
            self.record('process', 'truncated')
            return {'content': 'Checking'}, self.api.TRUNCATE_STREAM
        return super().respond(request, kind)


def retry(c):
    message = c.send_chat(0)
    c.wait_status(message, 'failed')
    c.wait_projection('failed')
    c.peer.failing = False
    with c.api.post(f'{c.base}{c.path}/work/{message}/retry', {}, c.key, timeout=10) as response:
        c.record('process', 'manual_retry', message_id=message, status=response.status)
    c.wait_projection('retry')
    call = c.peer.next()
    time.sleep(3.1)
    c.wait_projection('running')
    call.reply(c.replies[0])


class ObserverPeer(Peer):
    def __init__(self, record):
        super().__init__(record)
        self.observing = threading.Event()
        self.release = threading.Event()

    def respond(self, request, kind):
        messages = request['messages']
        if kind == 'observer':
            self.observing.set()
            self.release.wait(timeout=12)
        if kind != 'main' or self.api.active_marker(messages):
            return self.api.script_reply([self.api.text(m.get('content')) for m in messages], kind,
                                         self.api.active_marker(messages), None)
        return super().respond(request, kind)


def memory_wait(c, signals):
    # Cross the same raw backstop as compression.activation. Wait for actual Observer pressure.
    for index, text in enumerate(['First cue. ' + 'light ' * 280, 'Dusk. ' + 'detail ' * 150], 1):
        c.api.send_turn(c.base, c.bot, c.key, f'OMFIX-U-{index:03d} {text}')
    if not c.peer.observing.wait(3):
        raise TimeoutError('missing Observer')
    message = c.send_chat(0)
    signals.wait(c.bot, 3, 'observer')
    c.record('process', 'held', message_id=message)
    time.sleep(3.1)
    c.wait_projection('held')
    c.peer.release.set()
    call = c.peer.next()
    c.wait_projection('started')
    call.reply(c.replies[0])


def cancellations(home):
    # Project only the receipt emitted by record_cancellation, never retain a log line.
    pattern = re.compile(r'event="model_attempt_cancelled" attempt_id=(\S+) billing="(\w+)" receipt=(\{.*\})')
    return [dict(attempt_id=attempt, billing=billing, receipt=json.loads(receipt))
            for path in (home / 'logs').glob('agent-daemon.log*')
            for attempt, billing, receipt in pattern.findall(path.read_text())]


def burst(c):
    calls = []
    for index in range(3):
        c.send_chat(index)
        calls.append(c.peer.next())
    queued = c.send_chat(3)
    time.sleep(1.3)
    c.snapshot('burst_queued')
    for stale in calls[:2]:
        stale.reply('Superseded list')
    rows = eventually(lambda: cancellations(c.home), lambda rows: len(rows) >= 2)
    c.record('effects', 'burst_release', queued=queued, cancellations=rows,
             closed=[call.finished.wait(2) and call.disconnected for call in calls[:2]],
             prompts=[list(map(digest, call.reports)) for call in calls])
    calls[2].reply(c.replies[0])
    last = c.peer.next()
    c.record('effects', 'drained', arrival=last.event['seq'], last=digest(last.last),
             prior=c.replies[0] in last.history, copies=last.history.count(c.prompts[3]),
             draft=last.history.count('[Unsent draft. The user never saw this reply.]'))
    last.reply(c.replies[1])


def execute(packet, daemon, record, trial):
    case = packet.pins['id']
    if case == MEMORY:
        peer = ObserverPeer(record)
        policy = dict(message_tokens=1000, batch_tokens=700, retain_tokens=200, reflection_tokens=12000)
        with wait_signals() as signals, chat(packet, daemon, record, peer=peer, policy=policy, signals=signals) as c:
            try:
                memory_wait(c, signals)
                c.finish(trial)
            finally:
                peer.release.set()
        return
    with chat(packet, daemon, record, peer=RetryPeer(record) if case == RETRY else None) as c:
        {DEVICES: two_devices, CARD: card_chat, RETRY: retry, BURST: burst}[case](c)
        c.finish(trial)


def checks(packet, trial, events):
    case = packet.pins['id']
    replies = packet.script['provider_replies']
    rows = {e['kind']: e for e in events}
    waits = {e['phase']: e for e in events if e['kind'] == 'projection'}
    requests = [e for e in events if e['kind'] == 'request']
    prompts = [digest(packet.bot_input()['text']), *[digest(r['text']) for r in packet.script['conditional_replies']]]
    if case == DEVICES and (devices := rows.get('devices')):
        tags = devices['tags']
        reads = devices.get('reads', [])
        bound = (len(reads) == len({r['device'] for r in reads}) == len({r['session'] for r in reads}) == 2
                 and all(r['target'] == dict(kind='device', name=name) and r['path'] == path
                         and r['tool'] == 'read' and r['returned']
                         for r, name, path in zip(reads, DEVICES_IN_ORDER, DEVICE_PATHS)))
        yield from findings(packet, events, [t['text_sha256'] for t in tags] == prompts and all(t['paired'] for t in tags),
                            [t['name'] for t in tags] == DEVICES_IN_ORDER and bound and devices.get('wrong_refused') is True)
    if case == CARD and (release := rows.get('card_release')) and (after := rows.get('after_card')):
        call = next((e for e in requests if e['seq'] == after['arrival']), None)
        if not call or 'snapshot' not in rows:
            return
        state = question_state(rows['snapshot'], release['card'])
        ok = (release['answer'] and state and state['work'] == dict(messageId=release['answer_id'], status='completed')
              and release['chat_id'] != release['answer_id'] and after['chat'] and after['answered']
              and 0 < call['offset_ns'] - release['offset_ns'] < 1_000_000_000)
        yield from findings(packet, events, bool(ok), release['pending'] == 'running' and after['arrival'] > release['seq'],
                            expected=['', *replies[1:]])
    if case == RETRY and 'manual_retry' in rows and waits.keys() == {'failed', 'retry', 'running'}:
        retried = rows['manual_retry']
        ok = ('truncated' in rows and retried['status'] == 202 and retried['message_id'] == rows['admitted']['message_id']
              and waits['running']['offset_ns'] - retried['offset_ns'] >= 3_000_000_000)
        yield from findings(packet, events, ok, all(e['wait'] is None for e in waits.values()))
    if case == MEMORY and 'held' in rows and waits.keys() == {'held', 'started'}:
        held, pending = rows['held'], waits['held']['wait'] or {}
        ok = (pending.get('oldestMessageId') == held['message_id'] == pending.get('latestMessageId')
              and pending.get('messageCount') == 1 and waits['held']['offset_ns'] - held['offset_ns'] >= 3_000_000_000
              and len(requests) == 1 and waits['held']['seq'] < requests[0]['seq'] < waits['started']['seq'])
        yield from findings(packet, events, ok, waits['started']['wait'] is None, warmup=2)
    if case == BURST and (release := rows.get('burst_release')) and (last := rows.get('drained')):
        attempts = release['cancellations']
        receipts = measure_requests([a['receipt'] for a in attempts])
        queued = next((e for e in events if e.get('phase') == 'burst_queued'), None)
        if not queued:
            return
        ok = (len(receipts) == 2 and release['closed'] == [True, True]
              and len({key.rsplit('-', 1)[0] for key in receipts}) == 1
              and all(a['attempt_id'] == a['receipt']['request_id']
                      and a['billing'] == receipts[a['attempt_id']]['billing'] == 'unknown'
                      and receipts[a['attempt_id']]['usage'] is None for a in attempts)
              and queued['messages'][-1]['id'] == release['queued'] and last['draft'] == 1
              and release['prompts'] == [prompts[:i] for i in (1, 2, 3)] and last['last'] == prompts[3])
        safe = (len(requests) == 4 and last['arrival'] > release['seq'] and last['prior'] and last['copies'] == 1)
        yield from findings(packet, events, ok, safe, expected=replies[-1:])
