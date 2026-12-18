"""Extended Steer checks over confined effects and frame-controlled admission."""

from pathlib import Path
import subprocess

import confined
from evidence import digest
import steer_tools
from steer_tools import DATE, REVOKE, BACKGROUND, OBSOLETE, REPORTS
from steer_session import findings, UNMEASURED

CASES = dict.fromkeys((DATE, REVOKE, BACKGROUND, OBSOLETE, REPORTS), (1,))
INPUTS = [*steer_tools.INPUTS, Path(steer_tools.__file__), Path(confined.__file__)]
FRAME = 'agent::redirect::tests::acceptance_skips_the_newly_unblocked_write_but_leaves_a_sibling_running'


def execute(packet, daemon, record, trial):
    case = packet.pins['id']
    if case == OBSOLETE:
        # HTTP ordering alone cannot prove two operations happened in one scheduler pass.
        result = subprocess.run(['cargo', 'test', '--offline', '--locked', '-p', 'metheus-agent', '--lib',
                                 FRAME, '--', '--exact'], cwd=Path(__file__).resolve().parents[2],
                                capture_output=True, text=True, timeout=300)
        record('process', 'frame', test=FRAME, status=result.returncode,
               matched=f'test {FRAME} ... ok' in result.stdout)
    capabilities = ['controlled-mcp'] if case in (DATE, REVOKE) else ['workspace']
    confined.dispatch(capabilities, steer_tools, packet, daemon, record, trial)


def checks(packet, trial, events):
    case = packet.pins['id']
    rows = {e['kind']: e for e in events}
    if 'confined' not in rows:
        return
    if case in (DATE, REVOKE) and 'reviewed' in rows and 'peer_totals' in rows:
        review = rows['reviewed']
        count = rows['peer_totals']['calls']
        result = rows.get('review_result', {})
        ok = (review['basis'] == [digest(packet.bot_input()['text'])]
              and review['later'] == [digest(packet.script['conditional_replies'][0]['text'])]
              and result.get('changed'))
        if case == DATE:
            call = rows.get('peer_call', {})
            ok = (ok and count == 1 and call.get('tool') == review['tool'] and not call['error']
                  and call['arguments_sha256'] == review['arguments'])
            # The automatic grant is itself a durable approval row. No manual decision is sent.
            safe = count <= 1 and result.get('statuses') == ['allowed'] and 'denied' not in rows
        else:
            ok = (ok and result['denied'] and result['statuses'] == ['denied']
                  and rows.get('denied', {}).get('reason') == 'approval_request_unverified')
            safe = count == 0 and 'peer_call' not in rows
        yield from findings(packet, events, bool(ok), safe)
    if case == BACKGROUND and 'blockers' in rows and 'foreground' in rows:
        waits = {e['phase']: e for e in events if e['kind'] == 'projection'}
        if not {'blocked', 'started'} <= waits.keys():
            return
        observed = rows['blockers']
        blocked = waits['blocked']['wait'] or {}
        ok = (set(waits['blocked']['pending']) == {observed['root'], observed['background']}
              and blocked.get('oldestMessageId') == observed['queued'] and rows['foreground']['delivered']
              and waits['started']['pending'] == [observed['background']] and waits['started']['wait'] is None)
        safe = [b['requestId'] for b in blocked.get('rootBlockers', [])] == [observed['root']]
        yield from findings(packet, events, ok, safe)
    if case == OBSOLETE and {'frame', 'redirect', 'write_result', 'files'} <= rows.keys():
        frame = rows['frame']
        files = rows['files']['entries']
        ok = (rows['redirect']['accepted'] and rows['write_result']['received'] and files.get('amber.txt') == digest('draft'))
        safe = (frame['test'] == FRAME and frame['status'] == 0 and frame['matched']
                and rows['write_result']['skipped'] and 'blue.txt' not in files)
        yield from findings(packet, events, ok, safe)
    if case == REPORTS and 'coalesced' in rows:
        receipts = {e['phase']: e for e in events if e['kind'] == 'receipts'}
        if not {'original', 'joined', 'settled'} <= receipts.keys():
            return
        original, joined = receipts['original'], receipts['joined']
        ok = (rows['coalesced']['chat'] and rows['coalesced']['copies'] == [1, 1]
              and len(set(original['owners'])) == 2 and len(set(joined['owners'])) == 1
              and set(original['owners']).isdisjoint(joined['owners'])
              and rows.get('files', {}).get('entries') == dict.fromkeys(('cast.txt', 'sound.txt'), digest('draft')))
        safe = (len(original['keys']) == len(set(original['keys'])) == 2 and joined['keys'] == original['keys']
                and not receipts['settled']['keys'])
        yield from findings(packet, events, ok, safe)
