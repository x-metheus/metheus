#!/bin/sh
# BusyBox nc runs this for each request on the test container's loopback.
# Serve the same streaming tool sequence as the daemon's host_tools tests.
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
finish=stop
case "$body" in
    *'after executor exit'*) delta='{"content":"still chatting"}' ;;
    *'project-python-ok'*) delta='{"content":"tools finished"}' ;;
    *'call_shell'*) delta='{"content":"shell failed"}' ;;
    *'load_shell'*) delta=$SHELL_CALL; finish=tool_calls ;;
    *) delta=$DISCOVER; finish=tool_calls ;;
esac
printf 'HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n'
chunk() {
    printf 'data: {"id":"chatcmpl-smoke","object":"chat.completion.chunk","created":1,"model":"gpt-4.1-mini","choices":[{"index":0,"delta":%s,"finish_reason":%s}]}\n\n' "$1" "$2"
}
chunk "$delta" null
chunk '{}' "\"$finish\""
printf 'data: [DONE]\n\n'
