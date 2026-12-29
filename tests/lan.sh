#!/usr/bin/env bash
set -euo pipefail
umask 077
tmp=$(mktemp -d)
cleanup() {
    for pid in ${a:-} ${b:-} ${hub:-}; do kill -CONT "$pid" 2>/dev/null || true; kill "$pid" 2>/dev/null || true; done
    wait || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'echo "LAN check failed at line $LINENO" >&2' ERR
export XDG_STATE_HOME="$tmp/main" LOCALHUB_TOKEN_FILE="$tmp/owner"
export LOCALHUB_ADDR="127.0.0.1:$((20000+RANDOM%10000))"
export LOCALHUB_LAN_ADDR="127.0.0.1:$((30000+RANDOM%10000))" LOCALHUB_LAN_HOST=localhost
H=target/release/localhub-hub
A=target/release/localhub-agent
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/owner"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/owner")" > "$tmp/auth"
url=https://$LOCALHUB_LAN_ADDR
base=http://$LOCALHUB_ADDR
ca=$tmp/main/localhub/hub/ca.der
request() { curl -q --noproxy '*' -sS --max-time 3 "$@"; }
local_api() { request -f -H "@$tmp/auth" "$base/api/v1/devices/$1"; }
wait_for() {
    for i in {1..100}; do
        if "$@" 2>/dev/null; then return 0; fi
        sleep .2
    done
    echo "Timed out waiting for $1" >&2
    return 1
}
ready() { request -f "$base/health" >/dev/null; }
start() {
    XDG_STATE_HOME="$tmp/$1" "$H" &
    hub=$!
    wait_for ready
    kill -0 "$hub"
}
stop_hub() { kill "$hub"; wait "$hub" || true; hub=; }
pair() {
    printf '%s\n' "${4:-$url}" "$2" "$(sha256sum "$2" | cut -d' ' -f1)" "$3" |
        XDG_STATE_HOME="$tmp/$1" "$A" pair
}
online() { local_api "$1" | jq -e '.online' >/dev/null; }
start other
stop_hub
start main
openssl x509 -inform DER -in "$ca" -out "$tmp/ca.pem"
lan() { request --cacert "$tmp/ca.pem" -o /dev/null -w '%{http_code}' "$@"; }
[[ $(stat -c %a "$tmp/main/localhub/hub/identity.json") == 600 ]]
[[ $(request -o /dev/null -w '%{http_code}' -X POST "$base/admin/code") == 401 ]]
[[ $(lan -X POST "$url/admin/code") == 404 ]]
code=$("$H" code)
if printf '%s\n' "$url" "$ca" "$(printf '%064d' 0)" "$code" | XDG_STATE_HOME="$tmp/a" "$A" pair; then exit 1; fi
if pair a "$ca" "$code" "http://$LOCALHUB_LAN_ADDR"; then exit 1; fi
if pair a "$tmp/other/localhub/hub/ca.der" "$code"; then exit 1; fi
if pair a "$ca" "$(printf '%064d' 0)"; then exit 1; fi
pair a "$ca" "$code"
if pair b "$ca" "$code"; then exit 1; fi
pair b "$ca" "$("$H" code)" "https://localhost:${LOCALHUB_LAN_ADDR##*:}"
unset code
id_a=$(cat "$tmp/a/localhub/device-id")
id_b=$(cat "$tmp/b/localhub/device-id")
[[ $id_a != "$id_b" ]]
"$H" list | grep -q "$id_b"
cred=$tmp/a/localhub/agent/enrollment.json
[[ $(stat -c %a "$cred") == 600 ]]
jq -r '"Authorization: Bearer "+.token' "$cred" > "$tmp/device"
[[ $(lan -H "@$tmp/device" "$url/api/v1/devices") == 404 ]]
[[ $(lan -H "@$tmp/device" "$url/api/v1/devices/$id_a/history") == 404 ]]
[[ $(request -H "@$tmp/device" -o /dev/null -w '%{http_code}' "$base/api/v1/devices/$id_a/history") == 401 ]]
[[ $(lan -I -H "@$tmp/device" "$url/api/v1/identity/$id_b") == 401 ]]
"$H" doctor
XDG_STATE_HOME="$tmp/a" "$A" doctor
local_api "$id_a" | jq -e '.online==false and .snapshot==null' >/dev/null
[[ $(request -H "@$tmp/device" -o /dev/null -w '%{http_code}' "$base/api/v1/devices") == 401 ]]
post() { lan -H "@$tmp/device" -H 'Content-Type: application/json' --data-binary @- "$url/api/v1/metrics"; }
[[ $(XDG_STATE_HOME="$tmp/b" "$A" snapshot | post) == 401 ]]
XDG_STATE_HOME="$tmp/a" LOCALHUB_INTERVAL_SECS=3 "$A" run &
a=$!
XDG_STATE_HOME="$tmp/b" LOCALHUB_INTERVAL_SECS=12 "$A" run &
b=$!
wait_for online "$id_a"
wait_for online "$id_b"
seen=$(local_api "$id_b" | jq '.last_seen_ms')
sleep 10.5
[[ $(local_api "$id_b" | jq '.last_seen_ms') == "$seen" ]]
online "$id_b"
ps -p "$hub,$a,$b" -o pid,comm,rss,pcpu,etime
kill "$b"
wait "$b"
b=
kill -STOP "$a"
stop_hub
start main
for id in "$id_a" "$id_b"; do
    local_api "$id" | jq -e '.online==false and .snapshot==null and .last_seen_ms==null' >/dev/null
done
"$H" history "$id_a" | grep -qE '^[0-9]+ '
kill -CONT "$a"
wait_for online "$id_a"
kill "$a"
wait "$a"
a=
XDG_STATE_HOME="$tmp/a" "$A" snapshot > "$tmp/body"
# Strip the CLI line terminator to match the compact JSON sent by run.
truncate -s -1 "$tmp/body"
request -f --http1.1 --cacert "$tmp/ca.pem" -o /dev/null \
    -w 'HTTP %{http_code}, JSON body %{size_upload} bytes, HTTP request %{size_request} bytes\n' \
    -H "@$tmp/device" -H 'Content-Type: application/json' -H 'x-localhub-interval: 3' \
    --data-binary "@$tmp/body" "$url/api/v1/metrics"
[[ $(post < "$tmp/body") == 409 ]]
"$H" revoke "$id_a"
if XDG_STATE_HOME="$tmp/a" "$A" doctor >/dev/null; then exit 1; fi
[[ $(post < "$tmp/body") == 401 ]]
stop_hub
start main
[[ $(post < "$tmp/body") == 401 ]]
[[ $( "$H" list | wc -l ) == 1 ]]
[[ $( "$H" list ) == *"$id_b"* ]]
for i in {1..21}; do
    status=$(lan -H 'Content-Type: application/json' --data '{"device_id":"00000000-0000-4000-8000-000000000001","code":"invalid"}' "$url/api/v1/pair")
done
[[ "$status" == 429 ]]
echo 'LAN checks passed'
