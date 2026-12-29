#!/usr/bin/env bash
# Uses a temporary hub name and private IPv4 interface. No host DNS or firewall changes.
set -euo pipefail
umask 077
ip=${1:?Usage: bash tests/discovery.sh PRIVATE_INTERFACE_IPV4}
tmp=$(mktemp -d)
cleanup() {
    for pid in ${agent:-} ${hub:-}; do kill "$pid" 2>/dev/null || true; done
    wait || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'echo "Discovery test failed at line $LINENO" >&2' ERR
export XDG_STATE_HOME="$tmp/hub" LOCALHUB_TOKEN_FILE="$tmp/owner"
export LOCALHUB_ADDR="127.0.0.1:$((20000+RANDOM%10000))"
export LOCALHUB_LAN_ADDR="$ip:$((30000+RANDOM%5000))"
export LOCALHUB_LAN_HOST="localhub-test-${tmp##*.}.local"
LOCALHUB_LAN_HOST=${LOCALHUB_LAN_HOST,,}
H=target/release/localhub-hub
A=target/release/localhub-agent
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/owner"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/owner")" > "$tmp/auth"
ca=$XDG_STATE_HOME/localhub/hub/ca.der
base=http://$LOCALHUB_ADDR
wait_for() {
    for _ in {1..30}; do
        if "$@" 2>/dev/null; then return 0; fi
        sleep .2
    done
    return 1
}
start() { LOCALHUB_DISCOVERY=$1 "$H" & hub=$!; wait_for curl -qsSf "$base/health"; }
stop() { kill "$hub"; wait "$hub"; hub=; }
browse() { "$A" discover | grep -Fq "$LOCALHUB_LAN_HOST:${LOCALHUB_LAN_ADDR##*:}"; }

start 0
if browse; then exit 1; fi
stop
start 1
wait_for browse
{ printf '%s\n' "https://$LOCALHUB_LAN_ADDR" "$ca" "$(sha256sum "$ca" | cut -d' ' -f1)"; "$H" code; } |
    XDG_STATE_HOME="$tmp/agent" "$A" pair
id=$(cat "$tmp/agent/localhub/device-id")
cred=$tmp/agent/localhub/agent/enrollment.json
printf '%s\n' "https://$LOCALHUB_LAN_HOST:${LOCALHUB_LAN_ADDR##*:}" |
    LOCALHUB_DISCOVERY=1 XDG_STATE_HOME="$tmp/agent" "$A" relocate
sha256sum "$cred" > "$tmp/paired.sha"
LOCALHUB_DISCOVERY=1 XDG_STATE_HOME="$tmp/agent" "$A" run & agent=$!
online() { curl -qsSf -H "@$tmp/auth" "$base/api/v1/devices/$id" | jq -e '.online' >/dev/null; }
wait_for online
stop
export LOCALHUB_LAN_ADDR="$ip:$((35000+RANDOM%5000))"
start 1
wait_for browse
wait_for online
sha256sum -c "$tmp/paired.sha"
echo 'Opt-in discovery and trusted recovery after a LAN port change passed'
