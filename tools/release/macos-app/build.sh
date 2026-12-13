#!/usr/bin/env bash
set -euo pipefail
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"
mode=${1:---unsigned}
[[ $# -le 1 && ( $mode == --unsigned || $mode == --signed ) ]] || { echo 'Usage: bash tools/release/macos-app/build.sh [--unsigned|--signed]' >&2; exit 1; }
# Empty GitHub secrets must not enable Tauri signing or notarization accidentally.
for variable in APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_SIGNING_IDENTITY APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD; do
  [[ -n ${!variable:-} ]] || unset "$variable"
done
if [[ $mode == --signed ]]; then
  for variable in APPLE_SIGNING_IDENTITY APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID; do
    [[ -n ${!variable:-} ]] || { echo "Signed build requires $variable" >&2; exit 1; }
  done
  [[ $APPLE_SIGNING_IDENTITY == 'Developer ID Application: '* ]] || { echo 'Distribution requires a Developer ID Application identity' >&2; exit 1; }
  if [[ ${CI:-} == true ]]; then
    [[ -n ${APPLE_CERTIFICATE:-} && -n ${APPLE_CERTIFICATE_PASSWORD:-} ]] || { echo 'Signed CI requires APPLE_CERTIFICATE and APPLE_CERTIFICATE_PASSWORD' >&2; exit 1; }
  fi
  if [[ -n ${TAURI_SIGNING_PRIVATE_KEY:-} ]]; then
    [[ -n ${TAURI_UPDATER_PUBKEY:-} && -n ${APP_VERSION:-} ]] || { echo 'Updater artifacts require APP_VERSION and TAURI_UPDATER_PUBKEY' >&2; exit 1; }
  fi
else
  for variable in APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD; do
    [[ -z ${!variable:-} ]] || { echo 'Signing credentials require explicit --signed mode' >&2; exit 1; }
  done
  [[ -z ${APPLE_SIGNING_IDENTITY:-} ]] || { echo 'Signing identity requires explicit --signed mode' >&2; exit 1; }
  export APPLE_SIGNING_IDENTITY=-
fi
[[ $(uname -s) == Darwin ]] || { echo 'macOS packaging requires a native Mac runner' >&2; exit 1; }
case $(uname -m) in
  arm64) architecture=aarch64; triple=aarch64-apple-darwin ;;
  x86_64) architecture=x64; triple=x86_64-apple-darwin ;;
  *) echo 'Only arm64 and x64 macOS are supported' >&2; exit 1 ;;
esac
export APP_VERSION=${APP_VERSION:-$(bun -e 'console.log(JSON.parse(await Bun.file("apps/metheus/src-tauri/tauri.conf.json").text()).version)')}
build_config=$(bun --no-env-file tools/release/build-config.ts)
version=$APP_VERSION
export CARGO_TARGET_DIR="$root/.lane/macos-app/target"
export CARGO_HOME="$root/.lane/macos-app/cargo"
export BUN_INSTALL_CACHE_DIR="$root/.lane/macos-app/bun-cache"
mkdir -p "$root/.lane/dist" "$root/.lane/macos-app/evidence"
bun install --cwd tools/release --frozen-lockfile
bun install --cwd apps/metheus --frozen-lockfile
bun tools/release/build-agent-daemon.ts --stage
arguments=(--bundles app,dmg --target "$triple" --config "$build_config")
(cd apps/metheus && bun ../../tools/release/release-rustflags.ts bun run tauri build "${arguments[@]}" -- --locked)
bundle="$CARGO_TARGET_DIR/$triple/release/bundle"
product_name=$(bun -e 'console.log((await Bun.file("apps/metheus/src-tauri/tauri.conf.json").json()).productName)')
app="$bundle/macos/$product_name.app"
dmgs=("$bundle"/dmg/*.dmg)
[[ ${#dmgs[@]} -eq 1 && -f ${dmgs[0]} && -d $app ]] || { echo 'Expected one dmg and application bundle' >&2; exit 1; }
artifact="$root/.lane/dist/metheus_${version}_${architecture}.dmg"
daemon="$app/Contents/MacOS/metheus-agent-daemon"
"$daemon" --verify-recall-model "$app/Contents/Resources/recall-model"
bun tools/release/verify-notices.ts "$daemon" "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
if [[ $mode == --signed ]]; then
  codesign --verify --deep --strict --verbose=2 "$app"
  daemon_requirement="identifier \"metheus-agent-daemon\" and anchor apple generic and certificate leaf[subject.OU] = \"$APPLE_TEAM_ID\""
  codesign --verify --strict --verbose=2 "--test-requirement==$daemon_requirement" "$daemon"
  spctl --assess --type execute --verbose=2 "$app"
  xcrun stapler validate "$app"
  # Tauri notarizes the app; notarize and staple the outer download as well.
  xcrun notarytool submit "${dmgs[0]}" --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait
  xcrun stapler staple "${dmgs[0]}"
  xcrun stapler validate "${dmgs[0]}"
  spctl --assess --type open --context context:primary-signature --verbose=2 "${dmgs[0]}"
fi
# Both distributions must carry the same code signature for the daemon's Keychain access.
bun tools/release/build-agent-daemon.ts --archive-from "$daemon"
METHEUS_SMOKE_AGENT_ARCHIVE="$root/.lane/dist/metheus-agent-daemon_${version}_${triple}.tar.gz" \
  METHEUS_SMOKE_EVIDENCE="$root/.lane/macos-app/evidence" bun tools/release/agent-release-smoke.ts
cp "${dmgs[0]}" "$artifact"
(cd "$root/.lane/dist" && shasum -a 256 "$(basename "$artifact")") | tee "$artifact.sha256"
if [[ -n ${TAURI_SIGNING_PRIVATE_KEY:-} ]]; then
  updater="$app.tar.gz"
  [[ -s $updater && -s $updater.sig ]] || { echo 'Missing signed updater archive' >&2; exit 1; }
  archive="$root/.lane/dist/metheus_${version}_${architecture}.app.tar.gz"
  cp "$updater" "$archive"
  cp "$updater.sig" "$archive.sig"
  bun tools/release/check-signature.ts "$archive.sig" "$version"
  (cd "$root/.lane/dist" && shasum -a 256 "$(basename "$archive")") | tee "$archive.sha256"
fi
printf 'mode=%s\narchitecture=%s\nversion=%s\nWKWebView=not-run\n' "$mode" "$architecture" "$version" | tee "$root/.lane/macos-app/evidence/build-$architecture.txt"
