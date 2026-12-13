#!/usr/bin/env bash
# Exercise the final image without adding a test layer or using a real provider.
set -euo pipefail
image=${1:?usage: smoke.sh IMAGE}
cd "$(dirname "$0")"
scratch=$(mktemp -d)
name=metheus-smoke-$$
busybox=busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec
cleanup() {
    local status=$?
    if [[ $status != 0 ]]; then docker logs "$name" >&2 || true; fi
    if [[ -n ${subscription:-} ]]; then
        kill "$subscription" 2>/dev/null || true
        wait "$subscription" 2>/dev/null || true
    fi
    docker rm -f "$name-provider" "$name-monitor" >/dev/null 2>&1 || true
    docker rm -fv "$name" >/dev/null 2>&1 || true
    rm -rf "$scratch"
}
trap 'exit 130' INT
trap 'exit 143' TERM
trap cleanup EXIT

docker image inspect "$image" | jq -e '.[0].Config | .User == "metheus" and .Entrypoint == ["tini", "--", "metheus-agent-daemon"]' >/dev/null
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
    -addext subjectAltName=IP:127.0.0.1 -keyout "$scratch/key" -out "$scratch/cert" 2>/dev/null
cat "$scratch/cert" "$scratch/key" > "$scratch/server.pem"
# The temporary directory and the destination TLS directory are both private.
chmod 444 "$scratch/server.pem"
docker create --name "$name" --label metheus.ephemeral=true --hostname metheus-smoke -p 127.0.0.1::8443 \
    --shm-size=1g --cap-drop ALL --security-opt no-new-privileges \
    --security-opt seccomp=browser-seccomp.json \
    -v /opt/desktop/python -e OPENAI_BASE_URL=http://127.0.0.1:5800/v1 "$image" >/dev/null
docker cp "$scratch/server.pem" "$name:/home/daemon/tls/server.pem"
# Watch the interpreter itself from before startup through shutdown, including
# short-lived invocations that a process snapshot would miss. Docker seeds
# this anonymous volume with the image's unmodified project Python on start.
docker run --rm --label metheus.ephemeral=true --volumes-from "$name" --entrypoint true "$image"
docker run -d --name "$name-monitor" --label metheus.ephemeral=true --network none --user 12000 --cap-drop ALL \
    --volumes-from "$name:ro" "$busybox" sh -ec '
        interpreter=/opt/desktop/python/bin/python3.13
        test -x "$interpreter" && exec inotifyd - "$interpreter:r"' >/dev/null
docker exec "$name-monitor" sh -ec 'grep -q ^inotify /proc/1/fdinfo/*'
docker start "$name" >/dev/null
origin="https://$(docker port "$name" 8443/tcp)"
touch "$scratch/headers"
client=(curl -fsS --max-time 45 --cacert "$scratch/cert" -H 'Content-Type: application/json' -H "@$scratch/headers")
request() {
    local path=$1
    shift
    "${client[@]}" "$@" "$origin$path"
}
health=$(request /health --retry 8 --retry-delay 1 --retry-all-errors)
protocol=$(jq -er 'select(.service == "metheus-agent-daemon") | .protocolVersion' <<<"$health")
pair() {
    local code token
    code=$(docker exec "$name" pair-device "$1")
    token=$(request /api/pairing/exchange -d "$(jq -cn --arg code "$code" '{code:$code}')" | jq -er .token)
    printf 'X-Metheus-Protocol-Version: %s\nAuthorization: Bearer %s\n' "$protocol" "$token" > "$scratch/headers"
}
pair Desktop
request /update | jq -e '.state.reason == "self_update_disabled"' >/dev/null

docker exec -i "$name" sh -es <<'SH'
test "$(id -u)" = 12000
test "$(readlink /proc/1/exe)" = /usr/bin/tini
test -z "$(find /usr/local -name '*.py')"
# Every Python command on PATH must resolve to the monitored executable.
for bin in python python3 python3.13; do
    test "$(readlink -f "$(command -v "$bin")")" = /opt/desktop/python/bin/python3.13
done
for bin in metheus-agent-daemon pair-device metheus-bot-screen-executor; do
    test "$(head -c 4 /usr/local/bin/$bin)" = "$(printf '\177ELF')"
done
if dpkg-query -W -f='${Package}\n' | grep -E '^(python3([.-].*)?|haproxy|at-spi2-core|gir1.2-gtk-3.0|libseccomp2)$'; then exit 1; fi
SH
check_processes() {
    docker exec -i "$name" sh -es <<'SH'
for status in /proc/[0-9]*/status; do
    test -r "$status" || continue
    awk '/^Uid:/ && $2 != 12000 {exit 1}' "$status" || test ! -e "$status"
done
SH
}
check_processes
echo 'Verified non-root Rust runtime and paired over native HTTPS'

# The provider fixture shares only the network namespace. It cannot read the
# daemon's files. Only the explicit user workload below invokes Python.
tool_call() {
    jq -cn --arg id "$1" --arg name "$2" --arg args "$3" \
        '{role:"assistant",tool_calls:[{index:0,id:$id,type:"function",function:{name:$name,arguments:$args}}]}'
}
command="mise --version && uv --version && python3 -c 'print(\"project-\" + \"python-ok\")'"
docker run -d --name "$name-provider" --label metheus.ephemeral=true --network "container:$name" --cap-drop ALL \
    -e DISCOVER="$(tool_call load_shell tool_search '{"query":"shell","source":"builtin"}')" \
    -e SHELL_CALL="$(tool_call call_shell shell "$(jq -cn --arg command "$command" '{command:$command}')")" \
    "$busybox" nc -lk -s 127.0.0.1 -p 5800 -e sh -c "$(<smoke-provider.sh)" >/dev/null
request /settings -X PUT -d '{"provider":"openai","model":"gpt-4.1-mini","apiKey":"fixture-only"}' >/dev/null
request /settings/bot-permissions -X PUT -d '{"mode":"run_all","alwaysAsk":[],"allowWithoutAsking":[]}' >/dev/null
bot=$(request /bots -d '{"name":"Smoke"}' | jq -er .id)
chat() {
    local events
    events=$(request "/bots/$bot/messages" -d "$(jq -cn --arg text "$1" '{text:$text}')")
    grep -q 'event: committed' <<<"$events"
    grep -Fq "\"text\":\"$2\"" <<<"$events"
}
[[ -z $(docker logs "$name-monitor") ]]
chat 'Run a shell command in the Agent Workspace to check mise, uv and Python' 'tools finished'
project_use=$(docker logs "$name-monitor")
# The single explicit python3 command should account for exactly one open.
[[ -n $project_use && $project_use != *$'\n'* ]]
echo 'Verified host_tools shell with mise, uv and project Python'

screen=/bots/$bot/computer
request "$screen/open" -X POST | jq -e '.screen == "active"' >/dev/null
request "$screen/thumbnail" | jq -e '.jpeg | startswith("/9j/")' >/dev/null
docker exec -i "$name" sh -es -- "$bot" <<'SH'
test -w "$HOME/.metheus/chromium/$1"
test -w "$HOME/.metheus/workspace/Downloads/$1"
# A Chromium renderer installs its own seccomp filter in addition to Docker's.
for args in /proc/[0-9]*/cmdline; do
    if grep -aq -- '--type=renderer' "$args" && ! grep -aq -- '--no-sandbox' "$args" &&
        grep -Eq '^Seccomp_filters:[[:space:]]+[2-9]' "${args%/*}/status"; then exit 0; fi
done
exit 1
SH
check_processes
control=$screen/control
: > "$scratch/control"
"${client[@]}" -N "$origin$control" > "$scratch/control" &
subscription=$!
transition() {
    local state action=$2
    for ((i=0; i<150; i++)); do
        state=$(awk '/^data: /{last=substr($0,7)} END{print last}' "$scratch/control")
        if [[ $(jq -r .status <<<"$state") == "$1" ]]; then
            if [[ -n $action ]]; then
                request "$control" -d "$(jq -c --arg action "$action" '{connection,revision,action:$action}' <<<"$state")"
            fi
            return
        fi
        sleep 0.1
    done
    echo "Timed out waiting for $1" >&2
    exit 1
}
transition running takeover
transition controlled handback
transition running ''
kill "$subscription"
wait "$subscription" 2>/dev/null || true
echo 'Verified sandboxed Chromium, Takeover and Handback'

docker exec "$name" sh -ec 'for exe in /proc/[0-9]*/exe; do
    if [ "$(readlink "$exe")" = /usr/local/bin/metheus-bot-screen-executor ]; then
        pid=${exe%/exe}; kill "${pid#/proc/}"; exit 0
    fi
done; exit 1'
for ((i=0; i<50; i++)); do
    status=$(request "/bots/$bot/capabilities" | jq -r .botComputer)
    [[ $status == temporarily_unavailable ]] && break
    sleep 0.2
done
[[ $status == temporarily_unavailable ]]
chat 'after executor exit' 'still chatting'
pair Replacement
request "/bots/$bot" | jq -e --arg id "$bot" '.bot.id == $id' >/dev/null
check_processes
docker stop -t 15 "$name" >/dev/null
[[ $(docker inspect -f '{{.State.ExitCode}}' "$name") == 0 ]]
[[ $(docker inspect -f '{{.State.Running}}' "$name-monitor") == true ]]
[[ $(docker logs "$name-monitor") == "$project_use" ]]
echo 'Verified chat and pairing after executor exit, clean shutdown and Python use only for project work'
