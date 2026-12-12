#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$0")"
scratch=$(mktemp -d "${TMPDIR:-/tmp}/metheus-395.XXXXXXXX")
name=$(basename "$scratch" | tr '[:upper:]' '[:lower:]')
image=${PROBE_IMAGE:-$name}
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  if [[ -z ${PROBE_IMAGE:-} ]]; then docker image rm "$name" >/dev/null 2>&1 || true; fi
  rm -rf "$scratch"
}
trap cleanup EXIT
if [[ -z ${PROBE_IMAGE:-} ]]; then
  docker build --build-arg "MIRROR=${MIRROR:-https://deb.debian.org}" -t "$image" - < Dockerfile
fi

# Match the prior deployment experiment on Docker 27.5.1. Scope to this run only.
curl -fsSL --max-time 30 https://raw.githubusercontent.com/moby/moby/v27.5.1/profiles/seccomp/default.json > "$scratch/base.json"
python3 - "$scratch/base.json" > "$scratch/probe.json" <<'PY'
import hashlib, json, pathlib, sys
raw = pathlib.Path(sys.argv[1]).read_bytes()
if hashlib.sha256(raw).hexdigest() != '9c1025c88ccaa517b648da571961838744ea2137f176bfe6a48b21294cae9c76':
    sys.exit('Unexpected Moby seccomp baseline')
profile = json.loads(raw)
for name, flags in [('clone', 0x10000011), ('clone', 0x70000011), ('clone', 0x20000011), ('unshare', 0x10000000)]:
    profile['syscalls'].append(dict(names=[name], action='SCMP_ACT_ALLOW',
                                    args=[dict(index=0, op='SCMP_CMP_EQ', value=flags)]))
profile['syscalls'].append(dict(names=['chroot'], action='SCMP_ACT_ALLOW'))
json.dump(profile, sys.stdout)
PY

COPYFILE_DISABLE=1 tar --format=ustar -cf - ./*.py | docker run --rm -i --init --name "$name" --network none \
  --security-opt "seccomp=$scratch/probe.json" --security-opt no-new-privileges \
  --cap-drop ALL --memory 1500m --shm-size 256m --pids-limit 256 --ulimit core=0 \
  "$image" timeout 90 sh -ec 'tar -xf -; exec python3 -u probe.py'
