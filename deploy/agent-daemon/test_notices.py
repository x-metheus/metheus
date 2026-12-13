"""Check the shipped files as the ordinary desktop user with no network."""

import gzip
import hashlib
import subprocess
import sys
from pathlib import Path


def check():
    root = Path('/usr/share/doc/metheus')
    assert 'ColinShen' in (root / 'LICENSE').read_text()
    packages = subprocess.check_output(['dpkg-query', '-W', '-f=${Package}\t${Version}\t${source:Package}\t${source:Version}\n'])
    assert packages == (root / 'debian.tsv').read_bytes()
    for row in packages.decode().splitlines():
        name, version, source, revision = row.split('\t')
        assert version and source and revision and (Path('/usr/share/doc') / name / 'copyright').read_bytes(), name
    assert Path('/usr/share/common-licenses/GPL-2').is_file()
    rust = root / 'rust'
    entries = (rust / 'crates.tsv').read_text().splitlines()
    for row in entries:
        name, version, license_id, source, digest = row.split('\t')
        assert license_id and source.endswith(f'/{name}-{version}.crate') and len(digest) == 64
        assert any((rust / f'{name}-{version}').iterdir())
        if 'MPL-2.0' in license_id:
            archive = rust / f'{name}-{version}.crate'
            assert hashlib.sha256(archive.read_bytes()).hexdigest() == digest
    assert {'rig-core', 'specta', 'selectors', 'ring', 'webpki-root-certs'} <= {r.split('\t')[0] for r in entries}
    assert (rust / 'COPYRIGHT-library.html').is_file()
    for path in ['mise/LICENSE', 'uv/LICENSE-APACHE', 'uv/LICENSE-MIT', 'python/LICENSE.tcl.txt',
                 'python/LICENSE.openssl-3.txt', 'SOURCES.md']:
        assert (root / path).read_bytes(), path
    with gzip.open(root / 'tool-crates.txt.gz', 'rt') as stream:
        index, texts = stream.read().split('\n\n--- Notice 1 ---\n', 1)
    count = texts.count('\n--- Notice ') + 1
    assert len(index.splitlines()) == 1304
    for row in index.splitlines():
        name, version, tools, license_id, digest, refs = row.split('\t')
        assert name and version and tools and license_id and len(digest) == 64
        assert all(1 <= int(ref) <= count for ref in refs.split(','))
    runtime = next(Path('/opt/desktop/python').glob('cpython-3.13.12-*'))
    assert (runtime / 'BUILD').read_text().strip() == '20260320'
    python = runtime / 'lib/python3.13'
    assert (python / 'LICENSE.txt').is_file()
    assert list(python.glob('site-packages/pip-*.dist-info/licenses/src/pip/_vendor/*/LICENSE*'))
    print('Verified notices for', len(packages.splitlines()), 'Debian packages and', len(entries), 'daemon dependencies')


if __name__ == '__main__':
    if not __debug__:
        sys.exit('Assertions must be enabled')
    if sys.argv == ['-']:
        check()
    elif len(sys.argv) == 2:
        subprocess.run(['docker', 'run', '--pull=never', '--rm', '--network=none', '--user=desktop',
                        '--cap-drop=ALL', '--security-opt=no-new-privileges', '--entrypoint=python3',
                        '-i', sys.argv[1], '-I', '-'], input=Path(__file__).read_bytes(), check=True)
    else:
        sys.exit('Usage: python3 test_notices.py IMAGE')
