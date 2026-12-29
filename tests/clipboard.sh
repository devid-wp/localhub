#!/usr/bin/env bash
# Release-binary integration. The Wayland commands below are explicitly labeled test fixtures.
set -euo pipefail
umask 077
tmp=$(mktemp -d)
cleanup() {
    for pid in ${agent_pid:-} ${hub:-}; do
        kill -CONT "$pid" 2>/dev/null || true
        kill "$pid" 2>/dev/null || true
    done
    wait || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'echo "Clipboard integration failed at line $LINENO" >&2' ERR
export XDG_STATE_HOME="$tmp/state" LOCALHUB_TOKEN_FILE="$tmp/owner"
export LOCALHUB_ADDR="127.0.0.1:$((20000 + RANDOM % 10000))"
export LOCALHUB_LAN_ADDR="127.0.0.1:$((30000 + RANDOM % 10000))"
unset LOCALHUB_LAN_HOST
H=target/release/localhub-hub
A=target/release/localhub-agent
ca=$XDG_STATE_HOME/localhub/hub/ca.der
base=http://$LOCALHUB_ADDR
lan=https://$LOCALHUB_LAN_ADDR
api=$lan/clipboard/v1
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/owner"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/owner")" > "$tmp/owner-auth"
request() { curl -q --noproxy '*' -sS --max-time 5 "$@"; }
tls() { request --cacert "$tmp/ca.pem" "$@"; }
status() { tls -o /dev/null -w '%{http_code}' "$@"; }
start() {
    "$H" & hub=$!
    for _ in {1..80}; do
        if request -f "$base/health" >/dev/null 2>&1; then return; fi
        sleep .1
    done
    return 1
}
stop() { kill "$hub"; wait "$hub"; hub=; }
agent() {
    local name=$1
    shift
    XDG_STATE_HOME="$tmp/$name" "$A" "$@"
}
pair() {
    local name=$1
    { printf '%s\n' "$lan" "$ca" "$(sha256sum "$ca" | cut -d' ' -f1)"; "$H" code; } | agent "$name" pair
    local id
    id=$(cat "$tmp/$name/localhub/device-id")
    printf 'x-localhub-device: %s\n' "$id" > "$tmp/$name-auth"
    jq -r '"Authorization: Bearer " + .token' "$tmp/$name/localhub/agent/enrollment.json" >> "$tmp/$name-auth"
}
agent_id() { cat "$tmp/$1/localhub/device-id"; }
inbox() { tls -f -H "@$tmp/$1-auth" "$api/state"; }
usage() {
    local pid=$1
    awk '/^VmRSS:/ {printf "%s ",$2}' "/proc/$pid/status"
    awk '{print $14+$15}' "/proc/$pid/stat"
}
profile() {
    local mode=$1 p1=0 p2=0 rss1 rss2 ticks1 ticks2 before1 before2 start_at finish_at hz
    read -r start_at _ < /proc/uptime
    read -r rss1 before1 < <(usage "$hub")
    read -r rss2 before2 < <(usage "$agent_pid")
    for i in {0..10}; do
        read -r rss1 ticks1 < <(usage "$hub")
        read -r rss2 ticks2 < <(usage "$agent_pid")
        if ((rss1 > p1)); then p1=$rss1; fi
        if ((rss2 > p2)); then p2=$rss2; fi
        if ((i < 10)); then sleep 3; fi
    done
    read -r finish_at _ < /proc/uptime
    hz=$(getconf CLK_TCK)
    awk -v mode="$mode" -v secs="$finish_at" -v start="$start_at" -v hz="$hz" \
        -v hub_rss="$p1" -v agent_rss="$p2" -v hub_ticks="$((ticks1-before1))" -v agent_ticks="$((ticks2-before2))" \
        'BEGIN {secs -= start; printf "Idle clipboard %s (%.2fs): hub peak RSS %d KiB, %.3f%% CPU; agent peak RSS %d KiB, %.3f%% CPU\n", mode, secs, hub_rss, hub_ticks * 100 / hz / secs, agent_rss, agent_ticks * 100 / hz / secs}'
}
start
openssl x509 -inform DER -in "$ca" -out "$tmp/ca.pem"
for name in a b c; do pair "$name"; done
id_a=$(agent_id a)
id_b=$(agent_id b)
id_c=$(agent_id c)

{ printf '{"label":"Test phone","code":"%s"}' "$("$H" viewer-code)"; } |
    tls -f -H 'Content-Type: application/json' --data-binary @- "$lan/mobile/v1/pair" > "$tmp/viewer-token"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/viewer-token")" > "$tmp/viewer-auth"
id_v=$("$H" viewer-list | awk '{print $1}')
[[ $(status "$api/state") == 401 ]]
[[ $(status -H "@$tmp/owner-auth" "$api/state") == 401 ]]
[[ $(status -H "@$tmp/viewer-auth" "$lan/admin/clipboard") == 404 ]]
inbox a | jq -e '.enabled==false and .recipients==[] and .incoming==[]' >/dev/null
inbox viewer | jq -e '.enabled==false and .recipients==[]' >/dev/null
tls -f -H "@$tmp/viewer-auth" "$lan/mobile/v1/devices" | jq -e 'length==3' >/dev/null
[[ $(status -H "@$tmp/viewer-auth" -X POST "$api/inbox/$id_a/accept") == 403 ]]

if [[ ${LOCALHUB_TEST_CLIPBOARD_PROFILE:-} == 1 ]]; then
    XDG_STATE_HOME="$tmp/a" "$A" run & agent_pid=$!
    sleep 5
    profile disabled
fi
"$H" clipboard-grant agent "$id_a"
"$H" clipboard-grant agent "$id_b"
"$H" clipboard-grant viewer "$id_v"
if [[ ${LOCALHUB_TEST_CLIPBOARD_PROFILE:-} == 1 ]]; then
    profile enabled
fi
"$H" clipboard-list > "$tmp/grants"
[[ $(wc -l < "$tmp/grants") == 3 ]]
agent a clipboard list | grep -q "$id_b"
if agent a clipboard list | grep -q "$id_c"; then exit 1; fi

mkdir "$tmp/tools" "$tmp/no-tools"
cat > "$tmp/tools/wl-paste" <<'SH'
#!/bin/sh
# TEST FIXTURE: emulate an explicit text selection without touching the host clipboard.
[ "$*" = "--type text --no-newline" ] || exit 3
exec /usr/bin/cat "$CLIP_FIXTURE_INPUT"
SH
cat > "$tmp/tools/wl-copy" <<'SH'
#!/bin/sh
# TEST FIXTURE: capture bytes passed to wl-copy without touching the host clipboard.
if [ "$*" = "--help" ]; then printf '%s\n' '--sensitive'; exit 0; fi
[ "$*" = "--type text/plain;charset=utf-8 --sensitive" ] || exit 3
[ "$(/usr/bin/stat -f -c '%T' "$TMPDIR")" = tmpfs ] || exit 4
exec /usr/bin/cat > "$CLIP_FIXTURE_OUTPUT"
SH
cat > "$tmp/tools/notify-send" <<'SH'
#!/bin/sh
# TEST FIXTURE: record only the notification arguments.
printf '%s\n' "$@" > "$CLIP_FIXTURE_NOTICE"
SH
chmod 700 "$tmp/tools/"*
export WAYLAND_DISPLAY=localhub-test-fixture
export CLIP_FIXTURE_INPUT="$tmp/text" CLIP_FIXTURE_OUTPUT="$tmp/copied" CLIP_FIXTURE_NOTICE="$tmp/notice"
printf 'TEST FIXTURE: Привіт 👋\nEspañol 日本語\r\n\n' > "$tmp/text"
id=$(PATH="$tmp/tools:$PATH" agent a clipboard send agent "$id_b")
[[ $(status -H "@$tmp/a-auth" "$api/inbox/$id") == 404 ]]
[[ $(status -H "@$tmp/c-auth" "$api/inbox/$id") == 403 ]]
[[ $(status -H "@$tmp/viewer-auth" "$api/inbox/$id") == 404 ]]
inbox b | jq -e --arg id "$id" '.incoming[0].id==$id and (.incoming[0] | has("text") | not)' >/dev/null
PATH="$tmp/tools:$PATH" agent b clipboard inbox --notify > "$tmp/inbox"
grep -q 'Clipboard transfer waiting' "$tmp/notice"
if grep -q 'TEST FIXTURE:' "$tmp/notice" "$tmp/inbox"; then exit 1; fi
if PATH="$tmp/no-tools" agent b clipboard receive "$id" > "$tmp/error" 2>&1; then exit 1; fi
grep -q 'wl-copy is unavailable' "$tmp/error"
tls -f -H "@$tmp/b-auth" "$api/inbox/$id" > "$tmp/preview"
cmp "$tmp/text" "$tmp/preview"
PATH="$tmp/tools:$PATH" agent b clipboard receive "$id"
cmp "$tmp/text" "$tmp/copied"
[[ $(status -H "@$tmp/b-auth" -X POST "$api/inbox/$id/accept") == 404 ]]
[[ $(status -H "@$tmp/b-auth" -X DELETE "$api/inbox/$id") == 404 ]]
if PATH="$tmp/no-tools" agent a clipboard send agent "$id_b" > "$tmp/error" 2>&1; then exit 1; fi
grep -q 'wl-paste is unavailable' "$tmp/error"

# Accepted size is 64 KiB, including with the existing smaller metrics-route limit.
head -c 65536 /dev/zero | tr '\0' x > "$tmp/max"
id=$(agent b clipboard send agent "$id_a" --stdin < "$tmp/max")
PATH="$tmp/tools:$PATH" agent a clipboard receive "$id"
cmp "$tmp/max" "$tmp/copied"
cat "$tmp/max" "$tmp/text" > "$tmp/oversized"
window=$(inbox a | jq -er '.send_window')
request_id=$(cat /proc/sys/kernel/random/uuid)
send_raw() {
    local who=$1 kind=$2 to=$3 source=$4
    shift 4
    tls -H "@$tmp/$who-auth" -H 'Content-Type: text/plain; charset=utf-8' \
        -H "x-localhub-clipboard-window: $window" --data-binary "@$source" \
        "$api/outbox/$kind/$to/$request_id" "$@"
}
[[ $(send_raw a agent "$id_b" "$tmp/oversized" -o /dev/null -w '%{http_code}') == 413 ]]
printf '\377' > "$tmp/invalid"
[[ $(send_raw a agent "$id_b" "$tmp/invalid" -o /dev/null -w '%{http_code}') == 400 ]]
[[ $(send_raw a agent "$id_c" "$tmp/text" -o /dev/null -w '%{http_code}') == 404 ]]
id=$(send_raw a viewer "$id_v" "$tmp/text" -f | jq -er .)
[[ $(send_raw a viewer "$id_v" "$tmp/text" -o /dev/null -w '%{http_code}') == 409 ]]
tls -f -H "@$tmp/viewer-auth" -X POST "$api/inbox/$id/accept" > "$tmp/from-agent"
cmp "$tmp/text" "$tmp/from-agent"
[[ $(send_raw a viewer "$id_v" "$tmp/text" -o /dev/null -w '%{http_code}') == 409 ]]
window=$(inbox viewer | jq -er '.send_window')
request_id=$(cat /proc/sys/kernel/random/uuid)
id=$(send_raw viewer agent "$id_a" "$tmp/text" -f | jq -er .)
PATH="$tmp/tools:$PATH" agent a clipboard receive "$id"
cmp "$tmp/text" "$tmp/copied"
if [[ ${LOCALHUB_TEST_CLIPBOARD_MOBILE:-} == 1 ]]; then
    agent a clipboard send viewer "$id_v" --stdin < "$tmp/text" >/dev/null
    CARGO_TARGET_DIR="$PWD/target/mobile-client" CLIP_TEST_CA=$ca \
        CLIP_TEST_TOKEN="$tmp/viewer-token" CLIP_TEST_ORIGIN=$lan \
        cargo test --locked --offline --manifest-path apps/mobile/client/Cargo.toml \
        --test clipboard_live -- --ignored
    id=$(inbox a | jq -er '.incoming[0].id')
    PATH="$tmp/tools:$PATH" agent a clipboard receive "$id"
    cmp "$tmp/text" "$tmp/copied"
fi
id=$(agent a clipboard send agent "$id_b" --stdin < "$tmp/text")
agent b clipboard dismiss "$id"
[[ $(status -H "@$tmp/b-auth" "$api/inbox/$id") == 404 ]]

id=$(agent a clipboard send agent "$id_b" --stdin < "$tmp/text")
kill -STOP "$hub"
if agent b clipboard inbox >/dev/null 2>&1; then exit 1; fi
kill -CONT "$hub"
PATH="$tmp/tools:$PATH" agent b clipboard receive "$id"
cmp "$tmp/text" "$tmp/copied"

id=$(agent a clipboard send agent "$id_b" --stdin < "$tmp/text")
"$H" clipboard-revoke agent "$id_a"
[[ $(status -H "@$tmp/b-auth" "$api/inbox/$id") == 404 ]]
inbox a | jq -e '.enabled == false' >/dev/null
"$H" clipboard-grant agent "$id_a"
id=$(agent a clipboard send agent "$id_b" --stdin < "$tmp/text")
window=$(inbox a | jq -er '.send_window')
stop
start
[[ $(status -H "@$tmp/b-auth" "$api/inbox/$id") == 404 ]]
inbox a | jq -e '.enabled == true' >/dev/null
request_id=$(cat /proc/sys/kernel/random/uuid)
[[ $(send_raw a agent "$id_b" "$tmp/text" -o /dev/null -w '%{http_code}') == 409 ]]
id=$(agent a clipboard send viewer "$id_v" --stdin < "$tmp/text")
"$H" viewer-revoke "$id_v"
[[ $(status -H "@$tmp/viewer-auth" "$api/inbox/$id") == 401 ]]
id=$(agent a clipboard send agent "$id_b" --stdin < "$tmp/text")
"$H" revoke "$id_a"
[[ $(status -H "@$tmp/b-auth" "$api/inbox/$id") == 404 ]]
pair a
inbox a | jq -e '.enabled == false' >/dev/null

if [[ ${LOCALHUB_TEST_CLIPBOARD_EXPIRY:-} == 1 ]]; then
    "$H" clipboard-grant agent "$id_a"
    id=$(agent a clipboard send agent "$id_b" --stdin < "$tmp/text")
    sleep 61
    [[ $(status -H "@$tmp/b-auth" "$api/inbox/$id") == 404 ]]
fi
echo 'Clipboard scope, exact bidirectional text, limits, replay, dismissal, revocation, and reconnect passed'
