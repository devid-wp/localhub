#!/usr/bin/env bash
set -euo pipefail
umask 077
tmp=$(mktemp -d)
cleanup() {
    for pid in ${agent:-} ${hub:-}; do
        kill -CONT "$pid" 2>/dev/null || true
        kill "$pid" 2>/dev/null || true
    done
    wait || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'echo "Viewer check failed at line $LINENO" >&2' ERR
export XDG_STATE_HOME="$tmp/hub" LOCALHUB_TOKEN_FILE="$tmp/owner"
export LOCALHUB_ADDR="127.0.0.1:$((20000+RANDOM%10000))"
export LOCALHUB_LAN_ADDR="127.0.0.1:$((30000+RANDOM%10000))"
H=target/release/localhub-hub
A=target/release/localhub-agent
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/owner"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/owner")" > "$tmp/owner-header"
ca=$XDG_STATE_HOME/localhub/hub/ca.der
base=http://$LOCALHUB_ADDR
url=https://$LOCALHUB_LAN_ADDR
api=$url/mobile/v1
request() { curl -q --noproxy '*' -sS --max-time 4 "$@"; }
wait_for() {
    for _ in {1..80}; do
        if "$@" 2>/dev/null; then return 0; fi
        sleep .25
    done
    return 1
}
ready() { request -f "$base/health" >/dev/null; }
start() { "$H" & hub=$!; wait_for ready; }
stop() { kill "$hub"; wait "$hub"; hub=; }
lan() { request --cacert "$tmp/ca.pem" "$@"; }
status() { lan -o /dev/null -w '%{http_code}' "$@"; }
pair() {
    printf '{"label":"Test phone","code":"%s"}' "$1" |
        lan -H 'Content-Type: application/json' --data-binary @- "${@:2}" "$api/pair"
}
view() { lan -f -H "@$tmp/viewer" "$@"; }
is_online() { view "$api/devices" | jq -e '.[0].online == true' >/dev/null; }
is_offline() { view "$api/devices" | jq -e '.[0].online == false' >/dev/null; }

start
openssl x509 -inform DER -in "$ca" -out "$tmp/ca.pem"
code=$("$H" viewer-code)
agent_code=$("$H" code)
[[ $(pair "$agent_code" -o /dev/null -w '%{http_code}') == 401 ]]
printf '%s\n' "$url" "$ca" "$(sha256sum "$ca" | cut -d' ' -f1)" "$agent_code" |
    XDG_STATE_HOME="$tmp/agent" "$A" pair
unset agent_code
id=$(cat "$tmp/agent/localhub/device-id")
jq -r '"Authorization: Bearer "+.token' "$tmp/agent/localhub/agent/enrollment.json" > "$tmp/agent-header"
printf '{"device_id":"%s","code":"%s"}' "$id" "$code" |
    status -H 'Content-Type: application/json' --data-binary @- "$url/api/v1/pair" > "$tmp/agent-pair-status"
[[ $(cat "$tmp/agent-pair-status") == 401 ]]
[[ $(status "$api/devices") == 401 ]]
viewer=$(pair "$code" -f)
[[ $(pair "$code" -o /dev/null -w '%{http_code}') == 401 ]]
printf 'Authorization: Bearer %s\n' "$viewer" > "$tmp/viewer"
unset viewer code
view -I "$api/session" >/dev/null
viewer_id=$("$H" viewer-list | awk '{print $1}')
[[ $viewer_id =~ ^[0-9a-f-]{36}$ ]]
[[ $(stat -c %a "$XDG_STATE_HOME/localhub/hub/viewers.json") == 600 ]]
[[ $(status -H "@$tmp/agent-header" "$api/devices") == 401 ]]
[[ $(status -H "@$tmp/agent-header" "$api/devices/$id/history") == 401 ]]
[[ $(status -H "@$tmp/owner-header" "$api/devices") == 401 ]]
[[ $(status -H "@$tmp/viewer" -X POST "$api/devices") == 405 ]]
[[ $(status -H "@$tmp/viewer" "$url/admin/viewers") == 404 ]]
[[ $(request -o /dev/null -w '%{http_code}' -H "@$tmp/viewer" "$base/admin/viewers") == 401 ]]
[[ $(status -I -H "@$tmp/viewer" "$url/api/v1/identity/$id") == 401 ]]
XDG_STATE_HOME="$tmp/agent" "$A" snapshot > "$tmp/sample"
[[ $(status -H "@$tmp/viewer" -H 'Content-Type: application/json' --data-binary "@$tmp/sample" "$url/api/v1/metrics") == 401 ]]
is_offline
XDG_STATE_HOME="$tmp/agent" "$A" run & agent=$!
wait_for is_online
view "$api/devices/$id" | jq -e '.online and .snapshot.version == 1' >/dev/null
view "$api/devices/$id/history?step=0&limit=120" | jq -e 'length > 0' >/dev/null
if [[ ${LOCALHUB_TEST_MOBILE:-} == 1 ]]; then
    openssl req -x509 -nodes -newkey ec -pkeyopt ec_paramgen_curve:P-256 \
        -subj '/CN=Untrusted test CA' -days 1 -keyout "$tmp/wrong.key" \
        -outform DER -out "$tmp/wrong.der" 2>/dev/null
    VIEWER_TEST_ORIGIN=$url VIEWER_TEST_CA=$ca VIEWER_TEST_WRONG_CA=$tmp/wrong.der \
        VIEWER_TEST_DEVICE=$id VIEWER_TEST_HUB_PID=$hub VIEWER_TEST_AGENT_PID=$agent \
        VIEWER_TEST_HUB_BIN=$PWD/$H CARGO_TARGET_DIR="$PWD/target/mobile-client" \
        cargo test --locked --offline --manifest-path apps/mobile/client/Cargo.toml \
        --test live -- --ignored --nocapture
fi
kill "$agent"; wait "$agent"; agent=
wait_for is_offline
stop
if view "$api/devices" >/dev/null 2>&1; then exit 1; fi
start
wait_for is_offline
"$H" viewer-revoke "$viewer_id"
[[ $(status -H "@$tmp/viewer" "$api/devices") == 401 ]]
[[ $(status -H "@$tmp/viewer" "$api/devices/$id/history") == 401 ]]
[[ -z $("$H" viewer-list) ]]
stop
start
[[ $(status -H "@$tmp/viewer" "$api/devices") == 401 ]]
echo 'Viewer scope, replay, revocation, persistence, real telemetry and offline checks passed'
