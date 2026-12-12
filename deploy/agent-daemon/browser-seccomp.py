"""Generate a per-container Docker profile from the pinned Moby 27.5.1 default."""

import hashlib
import json
import sys
from urllib.request import urlopen


url = 'https://raw.githubusercontent.com/moby/moby/v27.5.1/profiles/seccomp/default.json'
with urlopen(url, timeout=30) as response:
    raw = response.read()
if hashlib.sha256(raw).hexdigest() != '9c1025c88ccaa517b648da571961838744ea2137f176bfe6a48b21294cae9c76':
    sys.exit('Unexpected Moby seccomp baseline')
profile = json.loads(raw)
# Chromium's namespace sandbox uses SIGCHLD with NEWUSER, NEWPID or
# NEWUSER|NEWPID|NEWNET, and unshares NEWUSER. Keep other flags restricted.
for syscall, flags in [('clone', 0x10000011), ('clone', 0x70000011), ('clone', 0x20000011),
                       ('unshare', 0x10000000)]:
    profile['syscalls'].append(dict(names=[syscall], action='SCMP_ACT_ALLOW',
                                    args=[dict(index=0, op='SCMP_CMP_EQ', value=flags)]))
profile['syscalls'].append(dict(names=['chroot'], action='SCMP_ACT_ALLOW'))
json.dump(profile, sys.stdout)
