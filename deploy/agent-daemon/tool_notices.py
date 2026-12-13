"""Regenerate the conservative mise and uv registry notice set (Python 3.11+)."""

import hashlib
from pathlib import Path
import sys
import tarfile
import tempfile
import tomllib
import urllib.request


TOOLS = {
    'mise': ('jdx/mise/v2026.3.10', 'c5e318a6910acba745312b77701ed204585e9a2ed5d802c8adebc457c076677a'),
    'uv': ('astral-sh/uv/0.11.1', '0fa67ff3e3da5d286e92946858ea51f80deee0e8347184d8ba176eb370f97335'),
}
ROOT = Path(__file__).resolve().parent


def download(path, url, digest):
    if not path.exists():
        with urllib.request.urlopen(url, timeout=90) as stream:
            path.write_bytes(stream.read())
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(url)
    return data


def collect(cache):
    packages = {}
    extra = {}
    for row in (ROOT / 'notices/tool-sources.tsv').read_text().splitlines():
        slug, url, digest = row.split('\t')
        extra[slug] = download(cache / digest, url, digest).decode()
    for tool, (revision, digest) in TOOLS.items():
        lock = download(cache / revision.split('/')[-1], f'https://raw.githubusercontent.com/{revision}/Cargo.lock', digest)
        for p in tomllib.loads(lock.decode())['package']:
            if 'source' in p:
                if p['source'] != 'registry+https://github.com/rust-lang/crates.io-index':
                    raise ValueError(p['name'])
                packages.setdefault((p['name'], p['version'], p['checksum']), []).append(tool)
    texts = {}
    for (name, version, digest), tools in sorted(packages.items()):
        slug = f'{name}-{version}'
        path = cache / f'{slug}.crate'
        download(path, f'https://static.crates.io/crates/{name}/{path.name}', digest)
        with tarfile.open(path) as crate:
            manifest = tomllib.loads(crate.extractfile(slug + '/Cargo.toml').read().decode())['package']
            notices = []
            for item in crate:
                file = Path(item.name)
                if item.isfile() and file.suffix != '.rs' and file.name.upper().startswith(
                        ('COPYING', 'COPYRIGHT', 'LICENSE', 'LICENCE', 'NOTICE', 'UNLICENSE')):
                    notices.append(crate.extractfile(item).read().decode())
            if slug in extra:
                notices.append(extra[slug])
            if slug == 'bech32-0.9.1':
                notices.append(crate.extractfile(slug + '/src/lib.rs').read().decode().split('\n\n')[0])
            license_id = manifest.get('license', 'see crate')
            if not notices:
                if 'Apache-2.0' in license_id:
                    notices.append((ROOT / 'notices/uv/LICENSE-APACHE').read_text())
                elif 'MPL-2.0' in license_id:
                    notices.append(extra['rops-0.1.6'])
                elif license_id == 'MIT' and manifest.get('authors'):
                    grant = (ROOT.parents[1] / 'LICENSE').read_text().split('\n\n', 2)[2]
                    notices.append('Authors from Cargo.toml: ' + ', '.join(manifest['authors']) + '\n\n' + grant)
                else:
                    raise ValueError(f'Review missing license for {slug}')
            refs = set()
            for notice in notices:
                text = '\n'.join(line.rstrip() for line in notice.strip().splitlines())
                if text:
                    refs.add(texts.setdefault(text, len(texts) + 1))
            print(name, version, ','.join(tools), license_id, digest, ','.join(map(str, sorted(refs))), sep='\t')
    for text, index in texts.items():
        print(f'\n--- Notice {index} ---\n{text}')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        collect(Path(sys.argv[1]) if len(sys.argv) > 1 else Path(tmp))
