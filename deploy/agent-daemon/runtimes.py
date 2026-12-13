"""Build-time only. Keep the default tools outside the persistent user volume."""

import hashlib
import os
import platform
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
from pathlib import Path


ARCH = platform.machine()
MISE = '2026.3.10'
UV = '0.11.1'
PYTHON = '3.13.12'
BIN = Path('/opt/desktop/bin')


def install(url, member, digests):
    with tempfile.TemporaryFile() as archive:
        with urllib.request.urlopen(url, timeout=120) as response:
            shutil.copyfileobj(response, archive)
        archive.seek(0)
        if hashlib.file_digest(archive, 'sha256').hexdigest() != digests[ARCH]:
            raise ValueError('Runtime digest mismatch')
        archive.seek(0)
        target = BIN / Path(member).name
        with tarfile.open(fileobj=archive) as package, target.open('xb') as output:
            shutil.copyfileobj(package.extractfile(member), output)
        target.chmod(0o755)


BIN.mkdir(parents=True)
mise_arch = {'aarch64': 'arm64', 'x86_64': 'x64'}[ARCH]
install(f'https://github.com/jdx/mise/releases/download/v{MISE}/mise-v{MISE}-linux-{mise_arch}.tar.gz',
        'mise/bin/mise', {
            'aarch64': 'a35e582652881e3ac524b58ee628756723bb9347c3cded9e6252292e8a925db2',
            'x86_64': '49594965d3df2023a1080e4f67be8cb2ec8d54ebbe13ac24d2ecfc5b179aa010',
        })
uv = f'uv-{ARCH}-unknown-linux-gnu'
install(f'https://github.com/astral-sh/uv/releases/download/{UV}/{uv}.tar.gz', f'{uv}/uv', {
    'aarch64': '1340e62da1ee3c1109764340e1247e8a1a232c30dde4a0f0548976dcaa90f06d',
    'x86_64': '7c0c8069053e6e99e5911ff32b916be571f3419cd8e11bd28fb7da2c7dcaa553',
})
subprocess.run([BIN / 'uv', 'python', 'install', '--no-cache', '--default', PYTHON], check=True,
               env=dict(os.environ, UV_PYTHON_INSTALL_DIR='/opt/desktop/python',
                        UV_PYTHON_BIN_DIR=str(BIN)))
