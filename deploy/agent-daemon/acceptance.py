"""Serial release checks for a schema-10 predecessor and a local candidate."""

import argparse
from pathlib import Path
import subprocess
import sys
import uuid


HERE = Path(__file__).resolve().parent


def run(*command):
    print('Running', Path(command[-1] if command[0] == 'docker' else command[2]).name, flush=True)
    subprocess.run(command, check=True)


def image_id(image):
    return subprocess.check_output(['docker', 'image', 'inspect', '--format', '{{.Id}}', image], text=True).strip()


def desktop(image, profile, test):
    name = 'metheus418-' + uuid.uuid4().hex[:12]
    try:
        run('docker', 'run', '--rm', '--pull=never', '--name', name, '--init', '--network=none',
            '--user=desktop', '--cap-drop=ALL', '--security-opt=no-new-privileges',
            '--security-opt', 'seccomp=' + str(profile), '--shm-size=256m', '-w', '/home/desktop',
            '-v', f'{HERE}:/tests:ro', '--entrypoint=env', image, '-i', 'HOME=/home/desktop',
            'USER=desktop', 'LOGNAME=desktop', 'SHELL=/bin/bash', 'LANG=C.UTF-8',
            'PATH=/usr/local/bin:/usr/bin:/bin', 'PYTHONPATH=/usr/local/lib/metheus',
            'python3', '-B', '/tests/' + test)
    finally:
        subprocess.run(['docker', 'rm', '-fv', name], capture_output=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous', help='local Bot Card schema-13 image with the graphical test harness')
    parser.add_argument('candidate', help='local image with a newer schema')
    parser.add_argument('profile', type=Path, help='output of browser-seccomp.py')
    args = parser.parse_args()
    if not __debug__ or not args.profile.is_file():
        parser.error('Enable assertions and supply the Chromium profile')
    previous, candidate = map(image_id, (args.previous, args.candidate))
    print('Previous', previous, 'candidate', candidate, flush=True)
    if previous == candidate:
        parser.error('The downgrade refusal test requires two different images')
    profile = args.profile.resolve()
    run(sys.executable, '-B', HERE / 'test_notices.py', candidate)
    run(sys.executable, '-B', HERE / 'test_work.py', candidate)
    run(sys.executable, '-B', HERE / 'test_upgrade.py', previous, candidate, profile)
    run(sys.executable, '-B', HERE / 'test.py', previous, candidate)
    for test in ('test_lifecycle.py', 'test_automation.py', 'test_concurrency.py'):
        desktop(candidate, profile, test)
    for test in ('test_takeover.py', 'test_screen_recovery.py', 'measure_screens.py'):
        run(sys.executable, '-B', HERE / test, candidate, profile)
    print('Image checks passed. Record native desktop results separately.')


if __name__ == '__main__':
    main()
