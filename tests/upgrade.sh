#!/usr/bin/env bash
# Usage: bash tests/upgrade.sh /path/to/phase2/target/release [core]
set -euo pipefail
umask 077
old=${1:?Pass the Phase 2 release directory}
new=target/release
advanced=false
if [[ ${2:-} == core ]]; then advanced=true; fi
tmp=$(mktemp -d)
cleanup() {
    if [[ -n ${agent:-} ]]; then kill "$agent" || true; fi
    if [[ -n ${hub:-} ]]; then kill "$hub" || true; fi
    wait || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT
export XDG_STATE_HOME="$tmp/state" LOCALHUB_TOKEN_FILE="$tmp/token"
export LOCALHUB_ADDR="127.0.0.1:$((20000+RANDOM%10000))"
export LOCALHUB_LAN_ADDR="127.0.0.1:$((30000+RANDOM%10000))"
unset LOCALHUB_LAN_HOST LOCALHUB_PROCESSES LOCALHUB_LOOPBACK
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/token"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/token")" > "$tmp/auth"
hub_start() {
    "$1/localhub-hub" &
    hub=$!
    for i in {1..50}; do
        if curl -q --noproxy '*' -fs --max-time 1 "http://$LOCALHUB_ADDR/health" >/dev/null; then
            kill -0 "$hub"
            return
        fi
        sleep .1
    done
    exit 1
}
hub_stop() { kill "$hub"; wait "$hub" || true; hub=; }
check() {
    "$1/localhub-agent" run &
    agent=$!
    for i in {1..50}; do
        if curl -q --noproxy '*' -fs --max-time 1 -H "@$tmp/auth" "http://$LOCALHUB_ADDR/api/v1/devices/$id" |
            jq -e --argjson advanced "$2" '.online and .snapshot.version==1 and (.snapshot | has("advanced")==$advanced)' >/dev/null; then
            kill "$agent"
            wait "$agent"
            agent=
            return
        fi
        sleep .2
    done
    exit 1
}
hub_start "$old"
ca=$XDG_STATE_HOME/localhub/hub/ca.der
{
    printf '%s\n' "https://$LOCALHUB_LAN_ADDR" "$ca" "$(sha256sum "$ca" | cut -d' ' -f1)"
    "$old/localhub-hub" code
} | "$old/localhub-agent" pair
id=$(cat "$XDG_STATE_HOME/localhub/device-id")
check "$new" "$advanced"
hub_stop
hub_start "$new"
check "$old" "$advanced"
hub_stop
hub_start "$new"
check "$new" true
echo 'Both TLS upgrade orders passed with the original enrollment'
