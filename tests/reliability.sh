#!/usr/bin/env bash
set -euo pipefail
umask 077
tmp=$(mktemp -d)
trap 'if [[ -n ${hub:-} ]]; then kill "$hub" || true; fi; wait || true; rm -rf -- "$tmp"' EXIT
export LOCALHUB_TOKEN_FILE="$tmp/token" XDG_STATE_HOME="$tmp/state"
export LOCALHUB_ADDR=127.0.0.1:$((20000+RANDOM%10000))
port=$((30000+RANDOM%10000))
export LOCALHUB_LAN_ADDR=127.0.0.1:$port
unset LOCALHUB_LAN_HOST
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/token"
H=target/release/localhub-hub
A=target/release/localhub-agent
fail_if_ok() { if "$@" >/dev/null 2>&1; then echo 'Unexpected success' >&2; exit 1; fi; }
start() {
    "$H" &
    hub=$!
    for i in {1..50}; do
        if "$H" status >/dev/null 2>&1; then return; fi
        sleep .1
    done
    exit 1
}
stop() { kill "$hub"; wait "$hub"; hub=; }
chmod 644 "$tmp/token"
fail_if_ok "$H" check
chmod 600 "$tmp/token"
ln -s "$tmp/token" "$tmp/link"
LOCALHUB_TOKEN_FILE="$tmp/link" fail_if_ok "$H" check
LOCALHUB_LAN_ADDR=0.0.0.0:8888 fail_if_ok "$H" check
LOCALHUB_FINE_SECS=0 fail_if_ok "$H" check
LOCALHUB_INTERVAL_SECS=0 fail_if_ok "$A" check
"$H" check
start
ca=$XDG_STATE_HOME/localhub/hub/ca.der
enrollment=$XDG_STATE_HOME/localhub/agent/enrollment.json
sum=$(sha256sum "$ca" | cut -d' ' -f1)
{ printf '%s\n' "https://$LOCALHUB_LAN_ADDR" "$ca" "$sum"; "$H" code; } | "$A" pair
"$A" check
"$A" doctor >/dev/null
cp "$enrollment" "$tmp/before"
stop
export LOCALHUB_LAN_ADDR=127.0.0.2:$port
fail_if_ok "$H" check
"$H" reissue
start
[[ $(sha256sum "$ca" | cut -d' ' -f1) == "$sum" ]]
printf 'http://%s\n' "$LOCALHUB_LAN_ADDR" | fail_if_ok "$A" relocate
cmp "$tmp/before" "$enrollment"
printf 'https://%s\n' "$LOCALHUB_LAN_ADDR" | "$A" relocate
"$A" doctor >/dev/null
cmp <(jq 'del(.origin)' "$tmp/before") <(jq 'del(.origin)' "$enrollment")
"$H" revoke "$(cat "$XDG_STATE_HOME/localhub/device-id")"
fail_if_ok "$A" doctor
stop
echo 'Permission, IP change and revocation checks passed'
