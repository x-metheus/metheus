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
python3 ../../deploy/agent-daemon/browser-seccomp.py > "$scratch/probe.json"

COPYFILE_DISABLE=1 tar --format=ustar -cf - ./*.py | docker run --rm -i --init --name "$name" --network none \
  --security-opt "seccomp=$scratch/probe.json" --security-opt no-new-privileges \
  --cap-drop ALL --memory 1500m --shm-size 256m --pids-limit 256 --ulimit core=0 \
  "$image" timeout 90 sh -ec 'tar -xf -; exec python3 -u probe.py'
