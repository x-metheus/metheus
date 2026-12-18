#!/bin/sh
# BusyBox nc runs this for each request on the test container's loopback.
# Serve the same tool sequence as the daemon's host_tools tests.
set -eu
read -r method path _
[ "$method $path" = 'POST /v1/chat/completions' ]
while read -r header value; do
    case "$header" in
        [Cc]ontent-[Ll]ength:) length=${value%?} ;;
        "$(printf '\r')") break ;;
    esac
done
body=$(head -c "$length")
if ! printf '%s' "$body" | grep -Eq '"stream"[[:space:]]*:[[:space:]]*true'; then
    printf 'HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n'
    exit 1
fi
finish=stop
case "$body" in
    *'after executor exit'*) message='{"role":"assistant","content":"still chatting"}' ;;
    *'project-python-ok'*) message='{"role":"assistant","content":"tools finished"}' ;;
    *'call_shell'*) message='{"role":"assistant","content":"shell failed"}' ;;
    *'load_shell'*) message=$SHELL_CALL; finish=tool_calls ;;
    *) message=$DISCOVER; finish=tool_calls ;;
esac
printf 'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n'
printf 'data: {"id":"chatcmpl-smoke","object":"chat.completion.chunk","created":1,"model":"gpt-4.1-mini","choices":[{"index":0,"delta":%s,"finish_reason":"%s"}]}\n\ndata: [DONE]\n\n' "$message" "$finish"
