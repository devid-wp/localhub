#!/usr/bin/env bash
set -euo pipefail
umask 077
tmp=$(mktemp -d)
cleanup() {
    if [[ -n ${agent:-} ]]; then kill "$agent" || true; fi
    if [[ -n ${hub:-} ]]; then kill "$hub" || true; fi
    wait || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT
export XDG_STATE_HOME="$tmp" LOCALHUB_TOKEN_FILE="$tmp/token"
export LOCALHUB_ADDR="127.0.0.1:$((20000 + RANDOM))" LOCALHUB_INTERVAL_SECS=3
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/token"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/token")" > "$tmp/header"
base=http://$LOCALHUB_ADDR
api=$base/api/v1
request() { curl -q --noproxy '*' --max-time 2 -sS "$@"; }
auth() { request -H "@$tmp/header" "$@"; }
status() { request -o /dev/null -w '%{http_code}' "$@"; }
until_ready() {
    for i in {1..60}; do
        if "$@"; then return 0; fi
        sleep 0.2
    done
    echo "Timeout waiting for $1" >&2
    exit 1
}
failed() { grep -q 'Retrying' "$tmp/log"; }
online() { auth -f "$api/devices/$id" 2>/dev/null | grep -q '"online":true'; }
start_hub() {
    target/release/localhub-hub &
    hub=$!
    until_ready online
    kill -0 "$hub"
}
target/release/localhub-agent snapshot > "$tmp/sample"
id=$(cat "$tmp/localhub/device-id")
grep -q "$id" "$tmp/sample"
target/release/localhub-agent run 2>"$tmp/log" &
agent=$!
until_ready failed
start_hub
[[ $(request -f "$base/health") == ok ]]
[[ $(status "$api/devices") == 401 ]]
[[ $(status -H 'Authorization: Bearer invalid' "$api/devices/$id") == 401 ]]
[[ $(status -X POST "$api/metrics") == 401 ]]
post() { status -H "@$tmp/header" -H 'Content-Type: application/json' --data-binary @- "$api/metrics"; }
[[ $(sed 's/"version":1/"version":2/' "$tmp/sample" | post) == 422 ]]
[[ $(head -c 17000 /dev/zero | post) == 413 ]]
[[ $(post < "$tmp/sample") == 204 ]]
auth -f "$api/devices" | grep -q "$id"
kill "$hub"
wait "$hub" || true
hub=
: > "$tmp/log"
until_ready failed
start_hub
first=$(auth -f "$api/devices/$id")
sleep 10
second=$(auth -f "$api/devices/$id")
[[ "$first" != "$second" ]]
echo "$second"
ps -p "$agent,$hub" -o comm,rss,pcpu,etime
kill -TERM "$agent"
wait "$agent"
agent=
sleep 10.2
auth -f "$api/devices/$id" | grep -q '"online":false'
echo 'Live checks passed'
