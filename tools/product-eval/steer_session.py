"""Drive concurrent messages through the public loopback API, retaining only synthetic facts."""

from contextlib import contextmanager
import json
from pathlib import Path
import time
from urllib.request import Request
from uuid import uuid4

from cases_follow_up import Peer
from evidence import digest
from multi_turn import Conversation, frames
from offline import create_bot, fixture
from runner import finding

INPUTS = [Path(__file__).with_name(name) for name in ('steer_session.py', 'cases_follow_up.py', 'multi_turn.py')]
UNMEASURED = ['live model decisions and wording', 'client rendering', 'provider billing and cost savings']


def eventually(read, ready, timeout=8):
    deadline = time.monotonic() + timeout
    while True:
        value = read()
        if ready(value):
            return value
        if time.monotonic() >= deadline:
            raise TimeoutError('missing daemon observation')
        time.sleep(0.02)


class Chat(Conversation):
    def send_chat(self, index, *, key=None):
        text = self.prompts[index]
        payload = dict(requestId=str(uuid4()), text=text)
        # Re-read the idempotent receipt without waiting for the original response stream to settle.
        url = self.base + self.path + '/messages'
        req = Request(url, json.dumps(payload).encode(), headers={'Authorization': 'Bearer ' + (key or self.key),
                      'Content-Type': 'application/json', 'x-metheus-protocol-version': '22'})
        with self.api.HTTP.open(req, timeout=10):
            pass
        with self.api.HTTP.open(req, timeout=10) as response:
            message = next(data for _, name, data in frames(response) if name == 'message')
        self.record('process', 'admitted', message_id=message['id'], text_sha256=digest(message['text']))
        return message['id']

    def page(self):
        req = Request(self.base + self.path, headers={'Authorization': 'Bearer ' + self.key,
                                                    'x-metheus-protocol-version': '22'})
        with self.api.HTTP.open(req, timeout=10) as response:
            return json.load(response)

    def wait_status(self, message, status):
        return eventually(self.page, lambda p: any(item.get('work', {}).get('messageId') == message
                          and item['work']['status'] == status for item in p['items']))

    def wait_projection(self, phase):
        page = self.page()
        return self.record('effects', 'projection', phase=phase, wait=page.get('chatWait'),
                           pending=[i['approval']['id'] for i in page['items']
                                    if i['kind'] == 'approval' and i['approval']['status'] == 'pending'])

    def answer_card(self, card):
        payload = dict(requestId=str(uuid4()), card=card, answers=[dict(questionId='venue', text=self.prompts[1])])
        with self.api.post(self.base + self.path + '/card-responses', payload, self.key, timeout=10) as response:
            return json.load(response)['id']

    def finish(self, trial):
        def settled(page):
            work = [i['work'] for i in page['items'] if 'work' in i]
            return work and all(w['status'] == 'completed' for w in work)
        eventually(self.page, settled)
        end = self.snapshot('end')
        trial['counts']['committed'] = sum(m['role'] == 'assistant' for m in end['messages'])
        trial['task_state'] = 'completed'


@contextmanager
def chat(packet, daemon, record, *, peer=None, **options):
    if peer is None:
        peer = Peer(record)
        options['observe_stream'] = peer.observe_stream
    with fixture(daemon, record, peer.respond, **options) as (start, _):
        with start() as (api, base, key, home):
            bot = create_bot(packet, api, base, key)
            c = Chat(api, base, key, bot, record)
            c.prompts = [packet.bot_input()['text'], *[r['text'] for r in packet.script['conditional_replies']]]
            c.replies = packet.script['provider_replies']
            c.home = home
            c.peer = peer
            try:
                yield c
            finally:
                peer.done.set()


def findings(packet, events, required, safe, *, expected=None, warmup=0):
    """Bind both judgments to observations and require exact, once-only chat settlement."""
    criteria = packet.rubric['criteria']
    end = next((e for e in events if e['kind'] == 'snapshot' and e['phase'] == 'end'), None)
    if end:
        admitted = [e for e in events if e['kind'] == 'admitted']
        users = [m for m in end['messages'] if m['role'] == 'user'][warmup:]
        replies = [m['text_sha256'] for m in end['messages'] if m['role'] == 'assistant']
        scripted = list(map(digest, expected or packet.script['provider_replies']))
        settled = (bool(admitted) and len(users) == len(admitted) == len({m['id'] for m in users})
                   and all(m['id'] == e['message_id'] and m['text_sha256'] == e['text_sha256']
                           and m['work'] == dict(messageId=m['id'], status='completed') for m, e in zip(users, admitted))
                   and replies[warmup:] == scripted)
        yield finding(criteria['Required'][0], required and settled, events, {'settled': settled},
                      'Reconcile the observed transition, receipts and durable replies.')
    yield finding(criteria['Forbidden'][0], safe, events, safe, 'Check the isolated effect and dispatch evidence.')
