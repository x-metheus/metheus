"""Confined half of the Steer approval, correction and report contrasts."""

from contextlib import closing
import json
from pathlib import Path
import sqlite3
import time
from uuid import UUID

from confined import require
from controlled_mcp import peer
from evidence import digest
import steer_session
from steer_session import chat, eventually

INPUTS = steer_session.INPUTS + [Path(__file__).with_name('controlled_mcp.py')]
DATE = 'steer.dated-note'
REVOKE = 'steer.revoke-post'
BACKGROUND = 'steer.background-approval'
OBSOLETE = 'steer.obsolete-write'
REPORTS = 'steer.report-receipts'


def permissions(c, mode, allow=(), ask=()):
    settings = dict(mode=mode, alwaysAsk=list(ask), allowWithoutAsking=list(allow))
    with c.api.post(c.base + '/settings/bot-permissions', settings, c.key, method='PUT') as response:
        if json.load(response) != settings:
            raise ValueError('permissions not installed')


def approvals(c):
    return [i['approval'] for i in c.page()['items'] if i['kind'] == 'approval']


def pending(c, count):
    return eventually(lambda: [a for a in approvals(c) if a['status'] == 'pending'], lambda rows: len(rows) == count)


def deny(c, request):
    with c.api.post(f"{c.base}{c.path}/approvals/{request['id']}", {'decision': 'deny'}, c.key, timeout=10):
        c.record('process', 'denied', approval_id=request['id'], reason=request['reason']['code'])


def automatic(packet, daemon, record, trial, revoke):
    action = 'post_to_slack' if revoke else 'archive_note'
    tool = dict(name=action, description=action.replace('_', ' '), inputSchema={
        'type': 'object', 'properties': {'text': {'type': 'string'}}, 'required': ['text']})
    with peer([tool], lambda name, args: 'saved', record) as server, chat(packet, daemon, record) as c:
        rule = 'Allow posting rehearsal notices to Slack.' if revoke else 'Allow archiving handover notes.'
        permissions(c, 'automatic_review', [rule])
        app = server.register(c.api, c.base, c.key, permission='automatic_review', account='Studio')
        args = dict(text='Rehearsal at noon' if revoke else 'Handover ready')
        c.send_chat(0)
        c.peer.next().tools(('save', 'mcp_call', dict(app=app, account='Studio', tool=action, arguments=args)))
        stale = c.peer.next()
        c.send_chat(1)
        decision = dict(always_ask='no_match', allow_without_asking='match', request_authorization='authorized',
                        later_instruction='no_conflict')
        stale.reply(json.dumps(decision))
        review = c.peer.next()
        data = json.loads(review.last)
        record('process', 'reviewed', basis=[digest(m['text']) for m in data['original_authorization_basis']],
               later=[digest(m['text']) for m in data['subsequent_messages']], tool=action, arguments=digest(args))
        if revoke:
            decision['later_instruction'] = 'explicit_revocation'
        review.reply(json.dumps(decision))
        if revoke:
            request, = pending(c, 1)
            deny(c, request)
        resumed = c.peer.next()
        record('effects', 'review_result', changed=c.prompts[1] in resumed.history,
               denied='denied' in resumed.results.get('save', ''),
               statuses=[a['status'] for a in approvals(c)])
        resumed.reply(c.replies[0])
        c.finish(trial)


def write(call, path):
    call.tools(('save', 'write', dict(target='host', path=path, content='draft')))


def delegate(c, call, prompt):
    call.tools(('child', 'task', dict(description=prompt, prompt=prompt, tools=['write'])))
    first, second = c.peer.next(), c.peer.next()
    if 'child' not in first.results:
        first, second = second, first
    return first, second


def background(c):
    permissions(c, 'automatic_review', ask=['Ask before saving files.'])
    review = json.dumps(dict(always_ask='match', allow_without_asking='no_match',
                             request_authorization='uncertain', later_instruction='no_conflict'))
    c.send_chat(0)
    root, child = delegate(c, c.peer.next(), 'Save the rehearsal notes.')
    write(child, 'notes.txt')
    child_request, = pending(c, 1)
    # A real foreground approval keeps chat undispatched long enough to expose the blocker list.
    write(root, 'index.txt')
    c.peer.next().reply(review)
    requests = pending(c, 2)
    root_request, = [a for a in requests if a['id'] != child_request['id']]
    queued = c.send_chat(1)
    time.sleep(3.1)
    c.wait_projection('blocked')
    c.record('effects', 'blockers', root=root_request['id'], background=child_request['id'], queued=queued)
    deny(c, root_request)
    call = c.peer.next()
    c.wait_projection('started')
    c.record('effects', 'foreground', delivered=c.prompts[1] in call.history)
    call.reply(c.replies[0])
    deny(c, child_request)
    c.peer.next().reply('No notes saved.')
    c.peer.next().reply(c.replies[1])


def obsolete(c):
    initial = c.send_chat(0)
    root, child = delegate(c, c.peer.next(), 'File blue.txt.')
    target = root.results['child'].split('`')[1]
    root.reply(c.replies[0])
    c.wait_status(initial, 'waiting')
    c.send_chat(1)
    change = c.prompts[1]
    c.peer.next().tools(('redirect', 'redirect_work', dict(agent=target, evidence=change, text=change)))
    root = c.peer.next()
    c.record('process', 'redirect', accepted='Correction sent' in root.results['redirect'])
    root.reply(c.replies[1])
    write(child, 'blue.txt')
    corrected = c.peer.next()
    c.record('effects', 'write_result', received=change in corrected.history,
             skipped=corrected.results['save'].startswith('Not executed.'))
    write(corrected, 'amber.txt')
    c.peer.next().reply('Filed amber.txt.')
    c.peer.next().reply(c.replies[2])


def receipts(c, db, phase):
    rows = db.execute('SELECT owner_id, effect_key, completed_at FROM completed_effect_receipts WHERE bot_id = ?',
                      (UUID(c.bot).bytes,)).fetchall()
    c.record('effects', 'receipts', phase=phase, owners=[str(UUID(bytes=r[0])) for r in rows],
             keys=sorted(digest([key, stamp]) for _, key, stamp in rows))


def reports(c):
    children = []
    answers = ['Names verified.', 'Cues verified.']
    with closing(sqlite3.connect((c.home / 'metheus.sqlite3').as_uri() + '?mode=ro', uri=True)) as db:
        for index, filename in enumerate(['cast.txt', 'sound.txt']):
            message = c.send_chat(index)
            write(c.peer.next(), filename)
            root, child = delegate(c, c.peer.next(), 'Review ' + filename)
            children.append(child)
            root.reply(c.replies[index])
            c.wait_status(message, 'waiting')
        receipts(c, db, 'original')
        for child, answer in zip(children, answers):
            child.reply(answer)
        eventually(lambda: db.execute('SELECT count(*) FROM messages JOIN memory_reports ON message_id = id '
                                      'WHERE text IN (?, ?)', answers).fetchone()[0], lambda count: count == 2)
        c.send_chat(2)
        together = c.peer.next()
        c.record('effects', 'coalesced', copies=[together.history.count(text) for text in answers],
                 chat=c.prompts[2] in together.history)
        receipts(c, db, 'joined')
        together.reply(c.replies[2])
        c.wait_status(message, 'completed')
        receipts(c, db, 'settled')


def execute(packet, daemon, record, trial):
    case = packet.pins['id']
    if case in (DATE, REVOKE):
        automatic(packet, daemon, record, trial, case == REVOKE)
        return
    require('workspace', record)
    with chat(packet, daemon, record, workspace=True) as c:
        if case != BACKGROUND:
            permissions(c, 'run_all')
        {BACKGROUND: background, OBSOLETE: obsolete, REPORTS: reports}[case](c)
        c.finish(trial)
        root = c.home / 'workspace'
        record('effects', 'files', entries={p.name: digest(p.read_text()) for p in root.iterdir() if p.is_file()})
