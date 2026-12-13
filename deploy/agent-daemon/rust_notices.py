"""Collect redistribution materials from the daemon build's own Cargo registry."""

import hashlib
import json
import os
import shutil
import subprocess
import tomllib
from pathlib import Path


def output(*command):
    return subprocess.check_output(command, text=True).strip()


def collect(destination):
    destination.mkdir(parents=True)
    sysroot = Path(output('rustc', '--print', 'sysroot'))
    docs = sysroot / 'share/doc/rust'
    shutil.copy(docs / 'COPYRIGHT-library.html', destination)
    shutil.copytree(docs / 'licenses', destination / 'licenses')
    (destination / 'compiler.txt').write_text(output('rustc', '-vV') + '\n')
    graph = output('cargo', 'tree', '--locked', '--offline', '-p', 'metheus-agent-daemon',
                   '-p', 'metheus-bot-screen-executor',
                   '--no-default-features', '-e', 'normal,no-proc-macro', '--prefix', 'none',
                   '--format', '{p}|{l}')
    lock = tomllib.loads(Path('Cargo.lock').read_text())
    packages = {(p['name'], p['version']): p for p in lock['package']}
    registry = Path(os.environ['CARGO_HOME']) / 'registry'
    # Cargo separates the two package roots with a blank line.
    for line in sorted({line.removesuffix(' (*)') for line in graph.splitlines() if line}):
        package, license_id = line.split('|')
        name, version, *location = package.split()
        version = version.removeprefix('v')
        entry = packages[name, version]
        if 'source' not in entry and location:
            continue  # Local workspace members are covered by the repository LICENSE.
        if entry['source'] != 'registry+https://github.com/rust-lang/crates.io-index' or not license_id:
            raise ValueError(f'Review source and license for {name}')
        slug = f'{name}-{version}'
        archive, = (registry / 'cache').glob(f'index.crates.io-*/{slug}.crate')
        with archive.open('rb') as data:
            digest = hashlib.file_digest(data, 'sha256').hexdigest()
        if digest != entry['checksum']:
            raise ValueError(f'Unexpected crate checksum for {slug}')
        source = registry / 'src' / archive.parent.name / slug
        target = destination / slug
        target.mkdir()
        for path in source.rglob('*'):
            if path.name.upper().startswith(('LICENSE', 'LICENCE', 'COPYING', 'COPYRIGHT', 'NOTICE', 'UNLICENSE')) and path.is_file():
                notice = target / path.relative_to(source)
                notice.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(path, notice)
        if 'MPL-2.0' in license_id:
            shutil.copyfile(archive, destination / archive.name)
        if not any(target.iterdir()):
            if slug == 'selectors-0.38.0':
                shutil.copyfile(destination / 'cssparser-0.37.0/LICENSE', target / 'LICENSE')
            else:
                revision = json.loads((source / '.cargo_vcs_info.json').read_text())['git']['sha1']
                fallback = Path('deploy/agent-daemon/notices') / f'{revision}.LICENSE'
                if not fallback.is_file():
                    raise ValueError(f'Missing notice for {slug}')
                shutil.copyfile(fallback, target / 'LICENSE')
        url = f'https://static.crates.io/crates/{name}/{archive.name}'
        with (destination / 'crates.tsv').open('a') as index:
            print(name, version, license_id, url, digest, sep='\t', file=index)


if __name__ == '__main__':
    collect(Path('/notices/rust'))
