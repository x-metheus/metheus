#!/usr/bin/env bash
set -euo pipefail
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
image=metheus-linux-app
mkdir -p "$root/.lane/linux-app/cargo" "$root/.lane/linux-app/build-home" "$root/.lane/linux-app/target" "$root/.lane/dist"
docker build --progress=plain --build-arg "linux_app_uid=$(id -u)" -t "$image" -f "$root/tools/release/linux-app/Dockerfile" "$root/tools/release/linux-app"
docker run --rm --user "$(id -u):$(id -g)" \
  -v "$root:/src" -w /src \
  -e HOME=/src/.lane/linux-app/build-home \
  -e CARGO_HOME=/src/.lane/linux-app/cargo \
  -e CARGO_TARGET_DIR=/src/.lane/linux-app/target \
  -e APP_VERSION -e TAURI_UPDATER_PUBKEY -e TAURI_UPDATER_ENDPOINT \
  -e TAURI_SIGNING_PRIVATE_KEY -e TAURI_SIGNING_PRIVATE_KEY_PASSWORD -e METHEUS_UPDATER_SMOKE \
  "$image" bash /src/tools/release/linux-app/build-in-container.sh
